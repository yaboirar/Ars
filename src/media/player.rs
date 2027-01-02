//! Hardware-synced real-time preview player for Trim & Join.
//!
//! Decodes scaled RGBA video frames and 48 kHz stereo PCM audio from FFmpeg, waits for both
//! streams to pre-roll their first packet off-thread before starting playback, drives video
//! frame presentation directly from the clock of the sound device, carries on by wall time once the
//! sound is over, and supports 0 ms in-place Pause / Resume without re-spawning FFmpeg.
use super::audio_out::{AudioOut, Loudness, Position};
use super::ffmpeg::{FFMPEG_INPUT_FORMAT_WHITELIST, FFMPEG_PROTOCOL_WHITELIST, ffmpeg_file_arg};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_PREVIEW_W: u32 = 768;
const MAX_PREVIEW_H: u32 = 432;
const MAX_PREVIEW_FPS: f64 = 24.0;

pub fn preview_dimensions(src_w: u32, src_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (640, 360);
    }
    let scale = (MAX_PREVIEW_W as f64 / src_w as f64)
        .min(MAX_PREVIEW_H as f64 / src_h as f64)
        .min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(src_w as f64 * scale), even(src_h as f64 * scale))
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(super::vram_cache::BACKGROUND_PROCESS_FLAGS);
}

#[cfg(target_os = "linux")]
fn hide_console(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn hide_console(_cmd: &mut Command) {}

/// Seconds of playback so far. Follows the sound while there is any, then wall time from where
/// the sound stopped. Never goes backwards.
#[derive(Debug, Default)]
struct PlaybackClock {
    elapsed: f64,
    /// While running, the moment `elapsed` was last brought up to date.
    updated: Option<Instant>,
    on_wall_time: bool,
}

impl PlaybackClock {
    fn advance(&mut self, now: Instant, audio: Option<Position>) -> f64 {
        let Some(updated) = self.updated else {
            return self.elapsed;
        };
        let wall_from = match audio {
            Some(Position::Playing(secs)) => {
                self.elapsed = self.elapsed.max(secs);
                now
            }
            Some(Position::Stopped { secs, at }) if !self.on_wall_time => {
                self.on_wall_time = true;
                self.elapsed = self.elapsed.max(secs);
                updated.max(at)
            }
            _ => updated,
        };
        self.elapsed += now.saturating_duration_since(wall_from).as_secs_f64();
        self.updated = Some(now);
        self.elapsed
    }

    fn pause(&mut self, now: Instant, audio: Option<Position>) {
        self.advance(now, audio);
        self.updated = None;
    }

    fn run(&mut self, now: Instant) {
        self.updated.get_or_insert(now);
    }
}

pub struct PreviewPlayer {
    pub path: PathBuf,
    pub start_secs: f64,
    pub stop_at_secs: Option<f64>,
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub last_pts: f64,
    pub paused: bool,
    pub ended: bool,
    prerolled: bool,
    clock: PlaybackClock,
    got_frame: bool,
    video_ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    video_rx: Option<mpsc::Receiver<(f64, Vec<u8>)>>,
    recycle_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    pending: Option<(f64, Vec<u8>)>,
    video_child: Option<Child>,
    audio_child: Option<Child>,
    sound: Option<AudioOut>,
    #[cfg(windows)]
    job: Option<super::process::JobGuard>,
    reader: Option<JoinHandle<()>>,
}

impl PreviewPlayer {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        ffmpeg: &Path,
        path: &Path,
        start_secs: f64,
        stop_at_secs: Option<f64>,
        duration_secs: f64,
        src_w: u32,
        src_h: u32,
        src_fps: Option<f64>,
        has_audio: bool,
        muted: bool,
    ) -> Result<Self, String> {
        let start = start_secs.clamp(0.0, (duration_secs - 0.05).max(0.0));
        let fps = src_fps
            .filter(|f| f.is_finite() && *f > 1.0)
            .unwrap_or(MAX_PREVIEW_FPS)
            .min(MAX_PREVIEW_FPS);
        let (width, height) = preview_dimensions(src_w, src_h);
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "Invalid video frame size.".to_owned())?;

        let clip_len = stop_at_secs.map(|end| (end - start).max(0.1));

        // One process for the pictures and one for the sound, both from the same place.
        let open = || {
            let mut command = Command::new(ffmpeg);
            command
                .args(["-nostdin", "-v", "error"])
                .args(["-protocol_whitelist", FFMPEG_PROTOCOL_WHITELIST])
                .args(["-format_whitelist", FFMPEG_INPUT_FORMAT_WHITELIST]);
            if start > 0.01 {
                command.args(["-ss", &format!("{start:.3}")]);
            }
            command.arg("-i").arg(ffmpeg_file_arg(path));
            if let Some(len) = clip_len {
                command.args(["-t", &format!("{len:.3}")]);
            }
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            hide_console(&mut command);
            command
        };
        let scale = format!("fps={fps:.3}:start_time=0,scale={width}:{height}:flags=fast_bilinear");
        let mut video_child = open()
            .args([
                "-map", "0:v:0", "-an", "-sn", "-dn", "-threads", "2", "-vf", &scale,
            ])
            .args(["-pix_fmt", "rgba", "-f", "rawvideo"])
            .args(["-flush_packets", "1", "pipe:1"])
            .spawn()
            .map_err(|e| format!("Could not start preview playback ({e})."))?;

        #[cfg(windows)]
        let job = super::process::JobGuard::create();
        #[cfg(windows)]
        if let Some(j) = &job {
            j.assign(&video_child);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let video_ready = Arc::new(AtomicBool::new(false));

        let mut audio_child = None;
        let mut sound = None;
        if !muted && has_audio {
            let child = open()
                .args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-threads", "1"])
                .args(["-af", "aresample=48000:async=1:first_pts=0"])
                .args(["-ac", "2", "-ar", "48000", "-f", "s16le"])
                .args(["-flush_packets", "1", "pipe:1"])
                .spawn();
            if let Ok(mut child) = child {
                #[cfg(windows)]
                if let Some(j) = &job {
                    j.assign(&child);
                }
                if let Some(pcm_out) = child.stdout.take() {
                    let loudness = Arc::new(Loudness::new(1.0, false));
                    sound = Some(AudioOut::open(Box::new(pcm_out), loudness));
                }
                audio_child = Some(child);
            }
        }
        let stdout = video_child
            .stdout
            .take()
            .ok_or_else(|| "Could not read preview frames.".to_owned())?;
        let stop_flag = Arc::clone(&stop);
        let v_ready_flag = Arc::clone(&video_ready);
        let (tx, rx) = mpsc::sync_channel::<(f64, Vec<u8>)>(4);
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let reader = std::thread::spawn(move || {
            let mut br = BufReader::with_capacity(256 * 1024, stdout);
            let mut idx: u64 = 0;
            while !stop_flag.load(Ordering::Relaxed) {
                let mut buf = recycle_rx
                    .try_recv()
                    .unwrap_or_else(|_| vec![0u8; frame_bytes]);
                if buf.len() != frame_bytes {
                    buf.resize(frame_bytes, 0);
                }
                if br.read_exact(&mut buf).is_err() {
                    v_ready_flag.store(true, Ordering::Release);
                    break;
                }
                let pts = start + idx as f64 / fps;
                idx += 1;
                v_ready_flag.store(true, Ordering::Release);
                if tx.send((pts, buf)).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            path: path.to_path_buf(),
            start_secs: start,
            stop_at_secs,
            duration_secs,
            width,
            height,
            last_pts: start,
            paused: false,
            ended: false,
            prerolled: false,
            clock: PlaybackClock::default(),
            got_frame: false,
            video_ready,
            stop,
            video_rx: Some(rx),
            recycle_tx: Some(recycle_tx),
            pending: None,
            video_child: Some(video_child),
            audio_child,
            sound,
            #[cfg(windows)]
            job,
            reader: Some(reader),
        })
    }

    /// Returns a consumed RGBA frame buffer to the reader thread's warm pool (zero per-frame allocs).
    pub fn recycle_frame(&self, buf: Vec<u8>) {
        if let Some(rtx) = &self.recycle_tx {
            let _ = rtx.try_send(buf);
        }
    }

    pub fn set_paused(&mut self, pause: bool) {
        if self.paused == pause || self.ended {
            return;
        }
        self.paused = pause;
        if let Some(sound) = &self.sound {
            sound.set_paused(pause);
        }
        let now = Instant::now();
        if pause {
            self.clock.pause(now, self.audio_position());
        } else if self.prerolled {
            self.clock.run(now);
        }
    }

    fn audio_position(&self) -> Option<Position> {
        self.sound.as_ref().map(AudioOut::position)
    }

    fn end(&mut self) {
        self.ended = true;
        if let Some(sound) = &self.sound {
            sound.set_paused(true);
        }
    }

    /// Returns the latest frame due for display (dropping stale ones) and when to repaint next.
    pub fn poll(&mut self) -> (Option<(f64, Vec<u8>)>, Option<Duration>) {
        if self.ended {
            return (None, None);
        }
        if !self.prerolled {
            let is_heard = self.sound.as_ref().is_none_or(AudioOut::is_ready);
            if !is_heard || !self.video_ready.load(Ordering::Acquire) {
                return (None, Some(Duration::from_millis(8)));
            }
            if let Some(sound) = &self.sound {
                sound.start();
            }
            self.prerolled = true;
            if !self.paused {
                self.clock.run(Instant::now());
            }
        }

        if self.paused {
            return (None, None);
        }

        let audio = self.audio_position();
        let target_pts = self.start_secs + self.clock.advance(Instant::now(), audio);
        let limit = self
            .stop_at_secs
            .unwrap_or(self.duration_secs)
            .min(self.duration_secs);
        self.last_pts = target_pts.min(limit);
        if target_pts >= limit {
            self.end();
            return (None, Some(Duration::ZERO));
        }

        let mut latest = None;
        let mut video_over = false;
        if let Some((pts, buf)) = self.pending.take() {
            if pts <= target_pts + 0.018 {
                latest = Some((pts, buf));
            } else {
                self.pending = Some((pts, buf));
            }
        }
        if self.pending.is_none()
            && let Some(rx) = &self.video_rx
        {
            loop {
                match rx.try_recv() {
                    Ok((pts, buf)) => {
                        self.got_frame = true;
                        if pts <= target_pts + 0.018 {
                            if let Some((_, dropped)) = latest.replace((pts, buf))
                                && let Some(rtx) = &self.recycle_tx
                            {
                                let _ = rtx.try_send(dropped);
                            }
                        } else {
                            self.pending = Some((pts, buf));
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        video_over = true;
                        break;
                    }
                }
            }
        }
        // The last picture stays until the end is reached. With neither picture nor sound there
        // is nothing to wait for.
        let has_sound = matches!(audio, Some(Position::Playing(_)));
        if video_over && !self.got_frame && !has_sound {
            self.end();
        }
        let wait = if let Some((pts, _)) = &self.pending {
            Some(Duration::from_secs_f64(
                (*pts - target_pts).clamp(0.006, 0.045),
            ))
        } else if self.ended {
            None
        } else {
            Some(Duration::from_millis(12))
        };
        (latest, wait)
    }
}

impl Drop for PreviewPlayer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Drop the receiver FIRST so a reader thread blocked in sync_channel::send unblocks immediately.
        drop(self.video_rx.take());
        drop(self.recycle_tx.take());
        self.sound = None;
        #[cfg(windows)]
        if let Some(j) = self.job.take() {
            j.terminate();
            drop(j);
        }
        let mut video_child = self.video_child.take();
        let mut audio_child = self.audio_child.take();
        let reader = self.reader.take();
        let _ = std::thread::Builder::new()
            .name("ars-player-reap".into())
            .spawn(move || {
                if let Some(vc) = video_child.as_mut() {
                    let _ = vc.kill();
                    let _ = vc.wait();
                }
                if let Some(ac) = audio_child.as_mut() {
                    let _ = ac.kill();
                    let _ = ac.wait();
                }
                if let Some(h) = reader {
                    let _ = h.join();
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_dimensions_preserve_aspect_and_stay_even() {
        assert_eq!(preview_dimensions(1920, 1080), (768, 432));
        let (w, h) = preview_dimensions(1080, 1920);
        assert!(w % 2 == 0 && h % 2 == 0 && h == 432 && w < h);
        assert_eq!(preview_dimensions(320, 240), (320, 240));
    }

    #[test]
    fn real_ffmpeg_player_decodes_frames_pauses_and_stops_cleanly() {
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("ars-player-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        let ok = Command::new(&paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:rate=24:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src)
            .output()
            .unwrap();
        assert!(ok.status.success());

        let mut player = PreviewPlayer::start(
            &paths.ffmpeg,
            &src,
            0.0,
            None,
            2.0,
            320,
            180,
            Some(24.0),
            false,
            true,
        )
        .unwrap();
        let mut got = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let (frame, _) = player.poll();
            if let Some((_, bytes)) = frame {
                assert_eq!(bytes.len(), (player.width * player.height * 4) as usize);
                got = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(got, "expected at least one decoded preview frame");
        player.set_paused(true);
        let pts_paused = player.last_pts;
        std::thread::sleep(Duration::from_millis(120));
        let (while_paused, wait) = player.poll();
        assert!(while_paused.is_none() && wait.is_none());
        assert!((player.last_pts - pts_paused).abs() < 1e-6);
        player.set_paused(false);
        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_player_while_channel_full_never_deadlocks() {
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("ars-player-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        let ok = Command::new(&paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:rate=24:duration=5",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo:d=5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&src)
            .output()
            .unwrap();
        assert!(ok.status.success());

        let player = PreviewPlayer::start(
            &paths.ffmpeg,
            &src,
            0.0,
            None,
            5.0,
            320,
            180,
            Some(24.0),
            true,
            true,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let started = Instant::now();
        drop(player);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "PreviewPlayer::drop blocked the caller thread: {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn real_sound_prerolls_and_plays_synced() {
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("ars-winmm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("silent.mp4");
        let ok = Command::new(&paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:rate=24:duration=3",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo:d=3",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&src)
            .output()
            .unwrap();
        assert!(ok.status.success());

        let mut player = PreviewPlayer::start(
            &paths.ffmpeg,
            &src,
            0.0,
            Some(2.0),
            3.0,
            320,
            180,
            Some(24.0),
            true,
            false,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_frame = false;
        while Instant::now() < deadline {
            let (f, _) = player.poll();
            if f.is_some() {
                saw_frame = true;
            }
            if saw_frame && player.last_pts > 0.15 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_frame, "player should decode synced video frames");
        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn at(base: Instant, secs: f64) -> Instant {
        base + Duration::from_secs_f64(secs)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn player_clock_hands_over_to_wall_time_where_the_sound_stopped() {
        let t = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.run(t);
        let playing = |secs| Some(Position::Playing(secs));
        assert!(close(clock.advance(at(t, 0.5), playing(0.45)), 0.45));
        assert!(close(clock.advance(at(t, 1.0), playing(0.95)), 0.95));
        let stopped = Some(Position::Stopped {
            secs: 1.0,
            at: at(t, 1.05),
        });
        assert!(close(clock.advance(at(t, 1.06), stopped), 1.01));
        assert!(close(clock.advance(at(t, 3.05), stopped), 3.0));
    }

    #[test]
    fn player_clock_never_goes_backwards() {
        let t = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.run(t);
        // A slow device holds the start, then the clock follows it.
        for (now, secs, want) in [
            (0.4, 0.0, 0.0),
            (1.2, 0.0, 0.0),
            (1.3, 0.1, 0.1),
            (1.4, 0.05, 0.1),
            (1.5, 0.3, 0.3),
        ] {
            let got = clock.advance(at(t, now), Some(Position::Playing(secs)));
            assert!(close(got, want), "{got} at {now}");
        }
        let stopped = Some(Position::Stopped {
            secs: 0.2,
            at: at(t, 1.5),
        });
        assert!(close(clock.advance(at(t, 1.6), stopped), 0.4));
    }

    #[test]
    fn player_clock_pauses_around_the_end_of_the_sound() {
        let t = Instant::now();
        let stopped = Some(Position::Stopped {
            secs: 1.0,
            at: at(t, 1.0),
        });
        // Paused before the sound ended, which is only noticed after resuming.
        let mut clock = PlaybackClock::default();
        clock.run(t);
        clock.pause(at(t, 0.99), Some(Position::Playing(0.99)));
        assert!(close(clock.advance(at(t, 5.0), stopped), 0.99));
        clock.run(at(t, 6.0));
        assert!(close(clock.advance(at(t, 6.5), stopped), 1.5));
        // Paused again on wall time.
        clock.pause(at(t, 7.0), stopped);
        clock.run(at(t, 9.0));
        assert!(close(clock.advance(at(t, 9.25), stopped), 2.25));

        // Paused after the sound ended, with no update in between.
        let mut clock = PlaybackClock::default();
        clock.run(t);
        clock.advance(at(t, 0.9), Some(Position::Playing(0.9)));
        clock.pause(at(t, 1.4), stopped);
        clock.run(at(t, 8.0));
        assert!(close(clock.advance(at(t, 8.1), stopped), 1.5));
    }

    #[test]
    fn player_clock_runs_on_wall_time_without_sound() {
        let t = Instant::now();
        let mut clock = PlaybackClock::default();
        assert!(close(clock.advance(at(t, 1.0), None), 0.0));
        clock.run(at(t, 1.0));
        assert!(close(clock.advance(at(t, 1.5), None), 0.5));
        // The device never opened, before the clock was started.
        let mut clock = PlaybackClock::default();
        clock.run(at(t, 1.0));
        let never = Some(Position::Stopped { secs: 0.0, at: t });
        assert!(close(clock.advance(at(t, 1.5), never), 0.5));
    }

    /// Plays a clip with silent sound to its end. Returns the seconds it took from the first
    /// movement, pauses left out, and the final position.
    fn play_to_end(
        name: &str,
        video_secs: f64,
        audio_secs: f64,
        duration_secs: f64,
        pauses: &[f64],
    ) -> Option<(f64, f64)> {
        let paths = super::super::install::discover_ffmpeg(&crate::engine::data_dir())?;
        let dir = std::env::temp_dir().join(format!("ars-player-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mkv");
        let ok = Command::new(&paths.ffmpeg)
            .args(["-nostdin", "-y", "-f", "lavfi", "-i"])
            .arg(format!(
                "testsrc=size=320x180:rate=24:duration={video_secs}"
            ))
            .args(["-f", "lavfi", "-i"])
            .arg(format!("anullsrc=r=48000:cl=stereo:d={audio_secs}"))
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&src)
            .output()
            .unwrap();
        assert!(ok.status.success());

        let mut player = PreviewPlayer::start(
            &paths.ffmpeg,
            &src,
            0.0,
            None,
            duration_secs,
            320,
            180,
            Some(24.0),
            true,
            false,
        )
        .unwrap();
        let opened = Instant::now();
        let mut pauses = pauses.iter().copied().peekable();
        let mut paused_for = Duration::ZERO;
        let mut first_move = None;
        let mut last = (Instant::now(), 0.0);
        while !player.ended {
            assert!(
                opened.elapsed() < Duration::from_secs(20),
                "{name}: stuck at {}",
                player.last_pts
            );
            player.poll();
            let now = Instant::now();
            let pts = player.last_pts;
            let step = pts - last.1;
            assert!(step >= 0.0, "{name}: went back from {} to {pts}", last.1);
            let polled = (now - last.0).as_secs_f64();
            assert!(
                step <= polled + 0.15,
                "{name}: jumped from {} to {pts}",
                last.1
            );
            last = (now, pts);
            if pts > 0.0 {
                first_move.get_or_insert(now);
            }
            if pauses.next_if(|p| pts >= *p).is_some() {
                let from = Instant::now();
                player.set_paused(true);
                std::thread::sleep(Duration::from_millis(400));
                player.poll();
                assert!(close(player.last_pts, pts), "{name}: moved while paused");
                player.set_paused(false);
                paused_for += from.elapsed();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = (first_move.unwrap().elapsed() - paused_for).as_secs_f64();
        let end = player.last_pts;
        println!(
            "{name}: ended at {end:.3}s after {took:.3}s of playback, sound {:?}",
            player.audio_position()
        );
        drop(player);
        let _ = std::fs::remove_dir_all(&dir);
        Some((took, end))
    }

    #[test]
    fn real_player_reaches_the_end_whatever_the_sound_length() {
        for (name, audio_secs) in [("a1", 1.0), ("a3.7", 3.7), ("a4", 4.0)] {
            let Some((took, end)) = play_to_end(name, 4.0, audio_secs, 4.0, &[]) else {
                return;
            };
            assert!((3.99..=4.01).contains(&end), "{name}: {end}");
            assert!((3.5..5.0).contains(&took), "{name}: {took}");
        }
    }

    #[test]
    fn real_player_pauses_before_and_after_the_sound_ends() {
        let Some((took, end)) = play_to_end("pauses", 3.0, 1.0, 3.0, &[0.5, 0.97, 2.0]) else {
            return;
        };
        assert!((2.99..=3.01).contains(&end), "{end}");
        assert!((2.5..4.0).contains(&took), "{took}");
    }

    #[test]
    fn real_player_holds_the_last_picture_until_the_end() {
        for (name, audio_secs) in [("long-duration", 0.5), ("long-sound", 2.0)] {
            let Some((took, end)) = play_to_end(name, 1.0, audio_secs, 2.0, &[]) else {
                return;
            };
            assert!((1.99..=2.01).contains(&end), "{name}: {end}");
            assert!((1.5..3.0).contains(&took), "{name}: {took}");
        }
    }

    #[test]
    fn real_player_ends_at_once_when_nothing_can_be_read() {
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let missing = std::env::temp_dir().join("ars-player-no-such-file.mp4");
        let mut player = PreviewPlayer::start(
            &paths.ffmpeg,
            &missing,
            0.0,
            None,
            60.0,
            320,
            180,
            None,
            true,
            false,
        )
        .unwrap();
        let opened = Instant::now();
        while !player.ended {
            assert!(opened.elapsed() < Duration::from_secs(10));
            player.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(player.last_pts < 1.0, "{}", player.last_pts);
    }
}
