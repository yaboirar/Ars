//! These play real videos with the FFmpeg libraries, always muted.
use super::*;

#[test]
fn the_libraries_load_and_decode_d3d11_frame() {
    if ffi::api().is_none() {
        eprintln!("The FFmpeg libraries are not here; skipping native playback test");
        return;
    }
    let trailer = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("dist")
        .join("Ars-trailer.mp4");
    if !trailer.is_file() {
        return;
    }
    let Some(device) = SharedDevice::create() else {
        return;
    };
    let ffmpeg = FfmpegPaths {
        ffmpeg: PathBuf::new(),
        ffprobe: PathBuf::new(),
    };
    let settings = Settings {
        paused: true,
        ..silent()
    };
    let mut pb = NativePlayback::try_open(ffmpeg, trailer, 1.0, settings, Arc::new(|| {}), device)
        .expect("native open");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_frame = None;
    while Instant::now() < deadline {
        let tick = pb.poll();
        if let Some(f) = tick.frame {
            got_frame = Some(f);
            break;
        }
        if pb.hand_over().is_some() {
            panic!("unexpected fallback on H.264 1080p60 Ars-trailer.mp4");
        }
        if let State::Failed(e) = pb.state() {
            panic!("native playback failed: {e}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let frame = got_frame.expect("decoded GPU frame");
    assert_eq!(frame.gpu.is_some(), cfg!(windows));
    assert_eq!((frame.width, frame.height), (1920, 1080));
    let info = pb.info().expect("probe info");
    assert!(info.duration.is_some_and(|d| d > 50.0));
    let snap = seen(&pb);
    assert_eq!(snap.pixels.len(), 1920 * 1080 * 4);
    assert!(
        snap.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0)
    );

    // Step forward and back, then seek.
    let id0 = frame.id;
    pb.step(true);
    let step_deadline = Instant::now() + Duration::from_secs(3);
    let mut stepped = None;
    while Instant::now() < step_deadline {
        if let Some(f) = pb.poll().frame {
            stepped = Some(f);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let f1 = stepped.expect("step forward frame");
    assert_ne!(f1.id, id0);
    pb.step(false);
    let back = pb.poll().frame.expect("step back frame");
    assert_eq!(back.id, id0);

    pb.seek(10.0);
    let seek_deadline = Instant::now() + Duration::from_secs(5);
    let mut sought = None;
    while Instant::now() < seek_deadline {
        if let Some(f) = pb.poll().frame {
            sought = Some(f);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sought.is_some());
    assert!((pb.position() - 10.0).abs() < 1.5, "pos={}", pb.position());
}

#[test]
fn the_libraries_decode_hevc_10bit_sdr_and_respect_speed_fallback() {
    let Some(lab) = Lab::new("hevc10") else {
        return;
    };
    let hevc = lab.make(
        "clip.mkv",
        "-f lavfi -i testsrc2=duration=1:size=1920x1080:rate=24 -c:v libx265 -preset ultrafast \
         -x265-params log-level=none -pix_fmt yuv420p10le",
    );
    let Some(device) = SharedDevice::create() else {
        return;
    };
    let ffmpeg = FfmpegPaths {
        ffmpeg: PathBuf::new(),
        ffprobe: PathBuf::new(),
    };
    // Non-1.0 speed must hand off cleanly rather than opening native audio.
    assert!(
        NativePlayback::try_open(
            ffmpeg.clone(),
            hevc.clone(),
            0.0,
            Settings {
                speed: 1.5,
                ..Settings::default()
            },
            Arc::new(|| {}),
            Arc::clone(&device),
        )
        .is_none()
    );
    let mut pb = NativePlayback::try_open(
        ffmpeg,
        hevc,
        0.0,
        Settings {
            paused: true,
            ..silent()
        },
        Arc::new(|| {}),
        device,
    )
    .expect("native hevc10 open");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got = None;
    while Instant::now() < deadline {
        if let Some(f) = pb.poll().frame {
            got = Some(f);
            break;
        }
        if pb.hand_over().is_some() {
            panic!("unexpected fallback on HEVC 10-bit SDR");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let frame = got.expect("decoded hevc10 GPU frame");
    assert_eq!((frame.width, frame.height), (1920, 1080));
    let snap = seen(&pb);
    assert!(
        snap.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0)
    );
}

#[test]
fn switching_opus_audio_tracks_keeps_video_and_sound_running() {
    let Some(api) = ffi::api() else { return };
    let Some(device) = SharedDevice::create() else {
        return;
    };
    let Some(tools) = crate::media::install::discover_ffmpeg(&crate::engine::data_dir()) else {
        return;
    };
    let ffmpeg_bin = tools.ffmpeg;
    let dir = std::env::temp_dir().join(format!("ars-native-audio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mkv = dir.join("dual_opus.mkv");
    let status = std::process::Command::new(&ffmpeg_bin)
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=6:size=320x180:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=6",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "48",
            "-c:a",
            "libopus",
            "-ac",
            "2",
            "-b:a",
            "64k",
        ])
        .arg(&mkv)
        .status()
        .expect("ffmpeg create dual opus mkv");
    assert!(status.success());

    // Verify Resampler converts OPUS FLTP frames to non-silent s16le PCM.
    let format = open_input(api, &mkv).expect("open mkv");
    let (info, _) = probe::look_at(api, format.0).expect("probe mkv");
    let stream = info.audio[0].stream.unwrap() as i32;
    let mut decoder = worker::Decoder::open(api, &format, stream, None).expect("open opus");
    let mut frame = AvFrame::alloc(api).unwrap();
    let mut swr = None;
    let mut nonzero_samples = 0usize;
    while nonzero_samples <= 100 {
        let packet = AvPacket::alloc(api).unwrap();
        if unsafe { (api.av_read_frame)(format.0, packet.as_mut_ptr()) } < 0 {
            break;
        }
        if packet.stream_index() != stream {
            continue;
        }
        decoder.push(packet);
        while let worker::Next::Frame = decoder.next(api, &mut frame, false) {
            let context = decoder.context.0;
            let swr = swr.get_or_insert_with(|| Resampler::new(api, &frame, context).unwrap());
            let samples = swr.convert(api, &frame).unwrap_or_default();
            let loud = |b: &&[u8; 2]| i16::from_le_bytes(**b).abs() > 100;
            nonzero_samples += samples.as_chunks().0.iter().filter(loud).count();
        }
    }
    assert!(
        nonzero_samples > 100,
        "opus pcm was silent: {nonzero_samples}"
    );
    drop((decoder, format));

    // Play, verify video + audio clock start and move, switch audio track while playing,
    // verify audio starts again AND video continues producing new frames (never freezes).
    let paths = FfmpegPaths {
        ffmpeg: ffmpeg_bin,
        ffprobe: PathBuf::new(),
    };
    let mut pb = NativePlayback::try_open(
        paths,
        mkv,
        0.0,
        Settings {
            paused: false,
            ..silent()
        },
        Arc::new(|| {}),
        device,
    )
    .expect("open dual opus native");

    let wait_playing = |pb: &mut NativePlayback, label: &str| {
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut frames = 0u32;
        let mut started_at = None;
        while Instant::now() < deadline {
            if pb.poll().frame.is_some() {
                frames += 1;
            }
            if pb.hand_over().is_some() {
                panic!("{label}: unexpected fallback");
            }
            let audio_started = pb
                .shared
                .lock()
                .audio
                .as_ref()
                .is_some_and(|a| a.is_started());
            if audio_started && frames >= 2 {
                let pos0 = pb.position();
                if started_at.is_none() {
                    started_at = Some((Instant::now(), pos0, frames));
                } else if let Some((t0, p0, f0)) = started_at
                    && t0.elapsed() > Duration::from_millis(500)
                    && pb.position() > p0 + 0.25
                    && frames > f0 + 3
                {
                    return (pb.position(), frames);
                }
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        let st = pb.shared.lock();
        panic!(
            "{label}: stalled (running={} exact={} frames={frames} q={} audio={} started={})",
            st.running,
            st.exact,
            st.frames.len(),
            st.audio.is_some(),
            st.audio.as_ref().is_some_and(|a| a.is_started())
        );
    };

    let (p1, f1) = wait_playing(&mut pb, "track 0");
    assert!(p1 > 0.2 && f1 >= 5);

    pb.set_audio(Some(1));
    let (p2, f2) = wait_playing(&mut pb, "track 1 after switch");
    assert!(p2 >= p1 && f2 >= 5);

    pb.set_delays(0.15, 0.0);
    let (p3, f3) = wait_playing(&mut pb, "after audio delay change");
    assert!(p3 > 0.2 && f3 >= 5);

    drop(pb);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn speed_changes_and_seeks_never_deadlock() {
    let Some(_) = ffi::api() else { return };
    let Some(device) = SharedDevice::create() else {
        return;
    };
    let trailer = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("dist")
        .join("Ars-trailer.mp4");
    let ffmpeg_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ffmpeg")
        .join("ffmpeg.exe");
    let ffprobe_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ffmpeg")
        .join("ffprobe.exe");
    if !trailer.is_file() || !ffmpeg_bin.is_file() || !ffprobe_bin.is_file() {
        return;
    }
    let paths = FfmpegPaths {
        ffmpeg: ffmpeg_bin,
        ffprobe: ffprobe_bin,
    };
    let mut pb = super::super::Playback::open_light(
        paths,
        trailer,
        19.0,
        Settings {
            paused: false,
            ..silent()
        },
        Arc::new(|| {}),
        Some(device),
    );
    let wait_playing = |pb: &mut super::super::Playback, label: &str, timeout: Duration| -> f64 {
        let t0 = Instant::now();
        let mut frames = 0u32;
        let mut moving_at: Option<(Instant, f64, u32)> = None;
        while t0.elapsed() < timeout {
            if pb.poll().frame.is_some() {
                frames += 1;
            }
            if pb.state() == State::Playing {
                let pos = pb.position();
                if let Some((m0, p0, f0)) = moving_at {
                    if m0.elapsed() > Duration::from_millis(250) && pos > p0 + 0.04 && frames >= f0
                    {
                        eprintln!(
                            "[OK] {label}: {:.0}ms pos={pos:.2} frames={frames} ({})",
                            t0.elapsed().as_secs_f64() * 1000.0,
                            describe(pb)
                        );
                        return pos;
                    }
                } else {
                    moving_at = Some((Instant::now(), pos, frames));
                }
            } else {
                moving_at = None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "[STUCK] {label} after {:.0}ms: state={:?} pos={:.2} frames={frames} | {}",
            t0.elapsed().as_secs_f64() * 1000.0,
            pb.state(),
            pb.position(),
            describe(pb)
        );
    };

    let mut pos = wait_playing(&mut pb, "initial native 1.0x @19s", Duration::from_secs(6));
    pb.seek((pos - 5.0).max(0.0));
    pos = wait_playing(&mut pb, "native -5s seek", Duration::from_secs(6));

    for speed in [0.25, 0.5, 2.0, 4.0] {
        pb.set_speed(speed);
        pos = wait_playing(&mut pb, &format!("speed {speed}x"), Duration::from_secs(8));
        pb.set_speed(1.0);
        let target = if speed < 1.0 {
            (pos - 5.0).max(0.0)
        } else {
            (pos + 5.0).min(45.0)
        };
        pb.seek(target);
        pos = wait_playing(
            &mut pb,
            &format!("{speed}x->1.0x + seek"),
            Duration::from_secs(8),
        );
        assert!(
            matches!(pb.kind, super::super::EngineKind::Native(_)),
            "expected return to native D3D11 engine at 1.0x after {speed}x"
        );
    }

    // Back-to-back rapid seeks and speed flips with zero delay between calls.
    pb.set_speed(0.25);
    pb.set_speed(4.0);
    pb.set_speed(1.0);
    pb.seek((pos - 5.0).max(0.0));
    pb.seek((pos - 10.0).max(0.0));
    pb.seek((pos - 15.0).max(0.0));
    let _ = wait_playing(&mut pb, "rapid speed+seek burst", Duration::from_secs(8));
}

/// A folder of its own with a small video in it. The sound is a tone, but tests play it muted.
struct Lab {
    dir: PathBuf,
    paths: FfmpegPaths,
}

impl Lab {
    fn new(name: &str) -> Option<Self> {
        ffi::api()?;
        let paths = crate::media::install::discover_ffmpeg(&crate::engine::data_dir())?;
        let dir = std::env::temp_dir().join(format!("ars-native-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Some(Self { dir, paths })
    }

    fn make(&self, name: &str, args: &str) -> PathBuf {
        self.try_make(name, args).expect(name)
    }

    /// `None` when this FFmpeg does not have what it takes.
    fn try_make(&self, name: &str, args: &str) -> Option<PathBuf> {
        let clip = self.dir.join(name);
        let made = std::process::Command::new(&self.paths.ffmpeg)
            .current_dir(&self.dir)
            .args(["-v", "error", "-nostdin", "-y"])
            .args(args.split_whitespace())
            .arg(&clip)
            .status()
            .unwrap();
        made.success().then_some(clip)
    }

    fn clip(&self, secs: u32) -> PathBuf {
        self.make("clip.mkv", &test_clip(secs, "libx264 -g 24"))
    }

    fn open(&self, clip: &Path, settings: Settings) -> Option<super::super::Playback> {
        let device = SharedDevice::create()?;
        Some(super::super::Playback::open_light(
            self.paths.clone(),
            clip.to_owned(),
            0.0,
            settings,
            Arc::new(|| {}),
            Some(device),
        ))
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A moving picture of 24 frames a second and a tone.
fn test_clip(secs: u32, codec: &str) -> String {
    format!(
        "-f lavfi -i testsrc2=duration={secs}:size=640x360:rate=24 \
         -f lavfi -i sine=frequency=440:duration={secs} \
         -c:v {codec} -pix_fmt yuv420p -c:a aac -ac 2"
    )
}

/// What is on the screen now.
fn seen(pb: &NativePlayback) -> VideoFrame {
    #[cfg(windows)]
    return pb.snapshot().expect("a picture from the graphics card");
    #[cfg(not(windows))]
    return pb
        .shared
        .lock()
        .shown
        .as_ref()
        .expect("a picture")
        .to_show();
}

fn silent() -> Settings {
    Settings {
        volume: 0.0,
        muted: true,
        // No clip here is larger, so they all stay as they are.
        size: [1920, 1080],
        ..Settings::default()
    }
}

fn describe(pb: &super::super::Playback) -> String {
    match &pb.kind {
        super::super::EngineKind::Legacy(old) => format!("old: {}", old.shared.lock().describe()),
        super::super::EngineKind::Native(native) => {
            let st = native.shared.lock();
            format!(
                "native: {:?} running={} exact={} waiting={} sound={} ends={}/{} steps={} seek={:?}",
                st.stage,
                st.running,
                st.exact,
                st.frames.len(),
                st.audio.is_some(),
                st.video_eof,
                st.audio_eof,
                st.step_budget,
                st.pending_seek,
            )
        }
    }
}

/// Polls like the interface does. Returns how many pictures came.
fn until(
    pb: &mut super::super::Playback,
    what: &str,
    secs: f64,
    mut is_done: impl FnMut(&mut super::super::Playback) -> bool,
) -> usize {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    let mut pictures = 0;
    loop {
        pictures += usize::from(pb.poll().frame.is_some());
        if is_done(pb) {
            return pictures;
        }
        if Instant::now() >= end {
            let (state, at) = (pb.state(), pb.position());
            panic!("{what}: {state:?} at {at:.2}, {}", describe(pb));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn native(pb: &super::super::Playback) -> &NativePlayback {
    match &pb.kind {
        super::super::EngineKind::Native(native) => native,
        super::super::EngineKind::Legacy(_) => panic!("the old engine took over"),
    }
}

#[test]
fn sound_comes_back_after_a_single_step_and_the_video_ends() {
    let Some(lab) = Lab::new("step") else { return };
    let clip = lab.clip(3);
    let start = Settings {
        paused: true,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    until(&mut pb, "opens", 6.0, |pb| {
        pb.state() == State::Paused && pb.info().is_some()
    });
    until(&mut pb, "has sound", 6.0, |pb| {
        native(pb).shared.lock().audio.is_some()
    });
    let before = pb.position();
    pb.step(true);
    until(&mut pb, "steps", 3.0, |pb| pb.position() > before);
    pb.play();
    until(&mut pb, "plays with sound", 3.0, |pb| {
        let st = native(pb).shared.lock();
        st.running && st.audio.as_ref().is_some_and(|a| a.is_started())
    });
    until(&mut pb, "ends", 6.0, |pb| pb.state() == State::Ended);
}

#[test]
fn another_speed_keeps_volume_size_and_subtitles() {
    let Some(lab) = Lab::new("speed") else { return };
    let clip = lab.clip(20);
    let lines = lab.dir.join("clip.srt");
    std::fs::write(&lines, "1\n00:00:00,000 --> 00:00:19,000\nHello\n").unwrap();
    let start = Settings {
        volume: 1.0,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    until(&mut pb, "opens", 6.0, |pb| pb.info().is_some());
    let place = pb.add_subtitle_file(lines.clone());
    pb.set_subtitle(Some(place));
    pb.set_volume(0.25, true);
    pb.set_size([400, 226]);
    let shows = |pb: &mut super::super::Playback| {
        let shown = pb.subtitles();
        shown
            .iter()
            .any(|l| l.runs.iter().any(|r| r.text == "Hello"))
    };
    until(&mut pb, "shows the subtitle", 8.0, shows);
    // There and back: every engine has to know what was chosen.
    for speed in [1.5, 1.0, 2.0, 1.0] {
        pb.set_speed(speed);
        until(&mut pb, "goes on", 10.0, |pb| {
            pb.info().is_some() && pb.state() == State::Playing
        });
        let settings = pb.settings().clone();
        assert_eq!((settings.volume, settings.muted), (0.25, true), "{speed}x");
        assert_eq!(settings.speed, speed);
        assert_eq!(settings.size, [400, 226], "{speed}x");
        let chosen = settings
            .subtitle
            .and_then(|i| pb.info()?.subtitles.get(i)?.file.clone());
        assert_eq!(chosen.as_ref(), Some(&lines), "{speed}x");
        until(&mut pb, "shows the subtitle again", 8.0, shows);
    }
}

#[test]
fn a_video_opened_at_another_speed_comes_back_to_the_light_engine() {
    let Some(lab) = Lab::new("return") else {
        return;
    };
    let clip = lab.clip(20);
    let start = Settings {
        speed: 1.5,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    until(&mut pb, "opens", 8.0, |pb| pb.state() == State::Playing);
    pb.set_speed(1.0);
    until(&mut pb, "goes on", 8.0, |pb| pb.state() == State::Playing);
    native(&pb);
}

/// Plays to the end. Returns the times of all pictures that were decoded, in milliseconds.
fn play_through(pb: &mut super::super::Playback, secs: f64) -> std::collections::BTreeSet<i64> {
    let mut times = std::collections::BTreeSet::new();
    until(pb, "ends", secs, |pb| {
        let st = native(pb).shared.lock();
        let all = st.frames.iter().chain(&st.kept).chain(&st.shown);
        times.extend(all.map(|f| (f.time * 1000.0).round() as i64));
        st.ended
    });
    times
}

/// A damaged spot costs a moment, not the rest of the video or of its sound.
fn damaged(round: u64) {
    let name = format!("damaged-{round}");
    let Some(lab) = Lab::new(&name) else { return };
    let clip = lab.clip(6);
    let mut bytes = std::fs::read(&clip).unwrap();
    let mut seed = round;
    let mut random = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize
    };
    // Not at the start, so the file still opens.
    let (from, to) = (bytes.len() / 4, bytes.len() / 2);
    for _ in 0..60 {
        let at = from + random() % (to - from);
        for byte in &mut bytes[at..at + 12] {
            *byte = random() as u8;
        }
    }
    std::fs::write(&clip, bytes).unwrap();
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    let mut last_picture = 0.0_f64;
    let mut sound_after = false;
    until(&mut pb, "ends", 12.0, |pb| {
        let st = native(pb).shared.lock();
        last_picture = last_picture.max(st.shown.as_ref().map_or(0.0, |f| f.time));
        sound_after |= st.clock.at() > 4.5 && st.audio.as_ref().is_some_and(|a| !a.is_silent());
        st.ended
    });
    assert!(last_picture > 5.8, "froze at {last_picture:.2}");
    assert!(sound_after, "the sound stopped");
}

#[test]
fn a_damaged_spot_does_not_end_the_picture_or_the_sound() {
    std::thread::scope(|s| {
        for round in 1..5 {
            s.spawn(move || damaged(round));
        }
    });
}

#[test]
fn a_video_goes_on_when_its_sound_ends_early() {
    let Some(lab) = Lab::new("sparse") else {
        return;
    };
    // More pictures without sound than are kept in memory.
    let clip = lab.make(
        "clip.mkv",
        "-f lavfi -i testsrc2=duration=100:size=320x180:rate=60 \
         -f lavfi -i sine=duration=2 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac",
    );
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    until(&mut pb, "goes on", 9.0, |pb| pb.position() > 5.0);
    // The same when a jump ends where there is no sound at all.
    pb.seek(20.0);
    until(&mut pb, "goes on after a jump", 6.0, |pb| {
        pb.position() > 22.0
    });
}

#[test]
fn a_gap_in_the_sound_stays_a_gap() {
    let Some(lab) = Lab::new("gap") else { return };
    lab.clip(8);
    let clip = lab.make(
        "gap.mkv",
        "-i clip.mkv -c copy -bsf:a noise=drop='gt(pts*tb\\,2)*lt(pts*tb\\,5)'",
    );
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    let mut silent_from = None;
    until(&mut pb, "ends", 13.0, |pb| {
        let st = native(pb).shared.lock();
        if silent_from.is_none() && st.audio.as_ref().is_some_and(|a| a.is_silent()) {
            silent_from = Some(st.clock.at());
        }
        st.ended
    });
    let at = silent_from.unwrap();
    assert!((7.6..8.4).contains(&at), "the sound was over at {at:.2}");
}

#[test]
fn joined_recordings_play_to_the_end() {
    let Some(lab) = Lab::new("joined") else {
        return;
    };
    // Two recordings behind each other, each with its own time. Television recorders do that.
    let part = lab.make("part.ts", &test_clip(4, "libx264 -g 24"));
    let part = std::fs::read(part).unwrap();
    let clip = lab.dir.join("clip.ts");
    std::fs::write(&clip, [&part[..], &part[..]].concat()).unwrap();
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    let started = Instant::now();
    let pictures = until(&mut pb, "ends", 14.0, |pb| pb.state() == State::Ended);
    let took = started.elapsed().as_secs_f64();
    assert!(
        took > 7.0 && pictures > 150,
        "{pictures} pictures in {took:.1} s"
    );
}

#[test]
fn no_picture_is_lost_with_many_reference_pictures() {
    let codecs = [
        "libsvtav1 -preset 6 -g 96",
        "libvpx-vp9 -deadline good -cpu-used 4 -auto-alt-ref 1 -lag-in-frames 25",
        "libx265 -preset slow -x265-params log-level=none:ref=5:bframes=8",
        "libx264 -preset slow -refs 16 -bf 8",
    ];
    std::thread::scope(|s| {
        for codec in codecs {
            s.spawn(move || {
                let name = codec.split(' ').next().unwrap();
                let Some(lab) = Lab::new(name) else { return };
                let Some(clip) = lab.try_make("clip.mkv", &test_clip(4, codec)) else {
                    println!("{name}: this FFmpeg cannot make it");
                    return;
                };
                let Some(mut pb) = lab.open(&clip, silent()) else {
                    return;
                };
                until(&mut pb, name, 5.0, |pb| pb.info().is_some());
                if matches!(pb.kind, super::super::EngineKind::Legacy(_)) {
                    println!("{name}: played by the other engine");
                    return;
                }
                let times = play_through(&mut pb, 9.0);
                println!("{name}: {} of 96", times.len());
                assert_eq!(times.len(), 96, "{name}");
            });
        }
    });
}

/// What the graphics card can decode is not left to the other engine, and it looks the way the
/// processor would show it.
#[test]
fn the_graphics_card_decodes_all_it_can() {
    // The name, how it is made, its size, its pixels, and the decoder that uses the card.
    let grain = "libsvtav1 -preset 8 -svtav1-params film-grain=25";
    let clips = [
        ("av1", "libsvtav1 -preset 8", [640, 360], "yuv420p", "av1"),
        (
            "av1-10",
            "libsvtav1 -preset 8",
            [1920, 1080],
            "yuv420p10le",
            "av1",
        ),
        ("av1-grain", grain, [1278, 718], "yuv420p10le", "av1"),
        (
            "vp9",
            "libvpx-vp9 -cpu-used 8",
            [1280, 720],
            "yuv420p",
            "vp9",
        ),
        (
            "hevc-10",
            "libx265 -preset fast",
            [1920, 1080],
            "yuv420p10le",
            "hevc",
        ),
        ("h264", "libx264", [1920, 1080], "yuv420p", "h264"),
    ];
    let Some(lab) = Lab::new("card") else { return };
    let ask = |args: String| {
        let mut ffmpeg = std::process::Command::new(&lab.paths.ffmpeg);
        let args = args.split_whitespace();
        ffmpeg
            .current_dir(&lab.dir)
            .args(["-v", "quiet"])
            .args(args);
        ffmpeg.output().unwrap().stdout
    };
    for (name, codec, [w, h], pixels, decoder) in clips {
        let file = format!("{name}.mkv");
        let made = format!(
            "-f lavfi -i testsrc2=duration=1:size={w}x{h}:rate=24 -c:v {codec} -pix_fmt {pixels}"
        );
        let Some(clip) = lab.try_make(&file, &made) else {
            println!("{name}: this FFmpeg cannot make it");
            continue;
        };
        let surface = if pixels.ends_with("10le") {
            "p010le"
        } else {
            "nv12"
        };
        let by_card = ask(format!(
            "-hwaccel d3d11va -hwaccel_output_format d3d11 -c:v {decoder} -i {file} -frames:v 1 \
             -vf hwdownload,format={surface} -f rawvideo -"
        ));
        if cfg!(windows) && by_card.is_empty() {
            println!("{name}: not on this graphics card");
            continue;
        }
        let start = Settings {
            paused: true,
            size: [w, h],
            ..silent()
        };
        let Some(mut pb) = lab.open(&clip, start) else {
            return;
        };
        until(&mut pb, name, 6.0, |pb| pb.info().is_some());
        let is_native = matches!(pb.kind, super::super::EngineKind::Native(_));
        assert!(is_native, "{name} is left to the other engine");
        pb.seek(0.51);
        until(&mut pb, name, 6.0, |pb| native(pb).shared.lock().exact);
        let shown = seen(native(&pb));
        assert_eq!([shown.width, shown.height], [w, h], "{name}");
        let matrix = if h > 576 { "bt709" } else { "bt601" };
        let right = ask(format!(
            "-i {file} -vf select=eq(n\\,12),scale=in_color_matrix={matrix}:flags=bilinear \
             -frames:v 1 -pix_fmt bgra -f rawvideo -"
        ));
        assert_eq!(right.len(), shown.pixels.len(), "{name}");
        let apart = shown.pixels.iter().zip(&right);
        let apart: u64 = apart.map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        let apart = apart as f64 / right.len() as f64;
        println!("{name}: on the graphics card, {apart:.2} of 255 apart");
        assert!(apart < 4.0, "{name} looks wrong");
    }
}

/// Today's cards end at 8192 pixels, and older ones have no AV1 at all.
#[test]
fn av1_plays_when_the_graphics_card_refuses_it() {
    let Some(lab) = Lab::new("refused") else {
        return;
    };
    let wide = "-f lavfi -i testsrc2=duration=1:size=8320x160:rate=24 -c:v libsvtav1 -preset 10";
    let Some(clip) = lab.try_make("clip.mkv", &format!("{wide} -pix_fmt yuv420p")) else {
        println!("this FFmpeg cannot make it");
        return;
    };
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    until(&mut pb, "ends", 15.0, |pb| pb.state() == State::Ended);
    let is_old = matches!(pb.kind, super::super::EngineKind::Legacy(_));
    println!(
        "ended in the {} engine",
        if is_old { "other" } else { "native" }
    );
}

/// The pictures of a screen recording can be seconds apart.
#[test]
fn a_jump_shows_the_picture_that_is_there_at_that_time() {
    let Some(lab) = Lab::new("sparse-pictures") else {
        return;
    };
    // Pictures at 0, 0.04 … 1 and then only every 8 seconds.
    let picture = "testsrc2=duration=33:size=320x180:rate=25,select='lt(t\\,1)+not(mod(n\\,200))'";
    let args = format!(
        "-f lavfi -i {picture} -f lavfi -i sine=duration=33 -fps_mode vfr -c:v libx264 -g 5 \
         -pix_fmt yuv420p -c:a aac"
    );
    let clip = lab.make("clip.mkv", &args);
    let start = Settings {
        paused: true,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    for (to, right) in [
        (12.0, 8.0),
        (15.99, 8.0),
        (16.0, 16.0),
        (0.5, 0.48),
        (33.0, 32.0),
    ] {
        pb.seek(to);
        until(&mut pb, "jumps", 6.0, |pb| native(pb).shared.lock().exact);
        let shown = native(&pb).shared.lock().shown.as_ref().unwrap().time;
        assert!(
            (shown - right).abs() < 0.03,
            "{shown:.2} instead of {right} at {to}"
        );
    }
}

/// Recordings from television start at any time and do not list their whole pictures.
#[test]
fn a_jump_in_a_recording_is_fast_and_exact() {
    let Some(lab) = Lab::new("recording") else {
        return;
    };
    let part = test_clip(60, "libx264 -g 120 -preset ultrafast");
    let clip = lab.make("clip.ts", &format!("{part} -output_ts_offset 5000"));
    let start = Settings {
        paused: true,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    until(&mut pb, "opens", 6.0, |pb| native(pb).shared.lock().exact);
    for to in [51.3, 21.9, 58.0, 4.9] {
        let started = Instant::now();
        pb.seek(to);
        until(&mut pb, "jumps", 6.0, |pb| native(pb).shared.lock().exact);
        let shown = native(&pb).shared.lock().shown.as_ref().unwrap().time;
        println!("{to}: {shown:.3} after {:.0?}", started.elapsed());
        assert!((to - 0.05..=to + 0.01).contains(&shown), "{shown} at {to}");
    }
}

#[cfg(windows)]
#[test]
fn the_other_engine_goes_on_when_the_graphics_card_is_gone() {
    let Some(lab) = Lab::new("device") else {
        return;
    };
    let clip = lab.clip(20);
    let Some(mut pb) = lab.open(&clip, silent()) else {
        return;
    };
    pb.seek(8.0);
    until(&mut pb, "plays", 6.0, |pb| pb.position() > 8.5);
    // A new one, as after a reset of the card.
    let old = pb.position();
    pb.use_device(SharedDevice::create());
    assert!(pb.info().is_some(), "the length must not disappear");
    until(&mut pb, "goes on with another card", 6.0, |pb| {
        pb.position() > old + 0.3 && native(pb).shared.lock().shown.is_some()
    });
    // And then none at all.
    pb.use_device(None);
    assert!(pb.info().is_some(), "the length must not disappear");
    let mut pixels = false;
    while !pixels {
        until(&mut pb, "goes on", 8.0, |pb| pb.state() == State::Playing);
        pixels = pb.poll().frame.is_some_and(|f| !f.pixels.is_empty());
    }
    assert!((8.4..14.0).contains(&pb.position()), "{}", pb.position());
}

#[test]
fn a_saved_picture_has_the_shape_that_is_seen() {
    let Some(lab) = Lab::new("shape") else { return };
    let part = test_clip(1, "libx264 -vf scale=540:360,setsar=4/3");
    let clip = lab.make("clip.mkv", &part);
    let start = Settings {
        paused: true,
        size: [720, 360],
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    until(&mut pb, "shows", 6.0, |pb| {
        native(pb).shared.lock().shown.is_some()
    });
    let picture = seen(native(&pb));
    assert_eq!([picture.width, picture.height], [720, 360]);
    assert_eq!(picture.pixels.len(), 720 * 360 * 4);
    let last = picture.pixels.as_chunks::<4>().0.iter().rev().take(720);
    assert!(last.into_iter().any(|p| p[..3] != [0; 3]));
}

/// The sound that was handed over, without a device.
fn heard(parts: &[(f64, f64)]) -> f64 {
    let loudness = Arc::new(Loudness::new(0.0, true));
    let audio = Arc::new(NativeAudio::open(10.0, loudness));
    let mut feed = Feed::new(audio);
    for &(at, secs) in parts {
        let samples = (secs * 48_000.0).round() as usize;
        feed.add(Some(at), &vec![1; samples * 4]);
        while feed.close_gap() {}
    }
    (feed.end() * 1000.0).round() / 1000.0
}

#[test]
fn sound_is_handed_over_for_its_own_time() {
    // It begins before the place that was jumped to, so its beginning is cut off.
    assert_eq!(heard(&[(9.9, 0.3)]), 10.2);
    // It begins later, or has a gap: silence.
    assert_eq!(heard(&[(10.5, 0.5)]), 11.0);
    assert_eq!(heard(&[(10.0, 0.5), (14.0, 0.5)]), 14.5);
    // Rough time stamps are left alone, or it would crackle.
    assert_eq!(heard(&[(10.0, 0.5), (10.54, 0.5)]), 11.0);
    // What comes twice is heard once.
    assert_eq!(heard(&[(10.0, 1.0), (10.5, 1.0)]), 11.5);
    assert_eq!(heard(&[(10.0, 1.0), (10.2, 0.1)]), 11.0);
}

/// A decoded picture on the graphics card, for tests of the window.
#[cfg(windows)]
pub(crate) fn one_picture(device: &Arc<SharedDevice>) -> Option<VideoFrame> {
    // Several tests ask for one at the same time.
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let lab = Lab::new(&format!("one-picture-{count}"))?;
    let start = Settings {
        paused: true,
        ..silent()
    };
    let (tools, clip) = (lab.paths.clone(), lab.clip(1));
    let device = Some(Arc::clone(device));
    let mut pb =
        super::super::Playback::open_light(tools, clip, 0.0, start, Arc::new(|| {}), device);
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        if let Some(frame) = pb.poll().frame {
            return frame.gpu.is_some().then_some(frame);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// Where the processor makes the pictures, they follow the window, also while nothing moves.
#[cfg(not(windows))]
#[test]
fn pictures_are_as_large_as_the_window() {
    let Some(lab) = Lab::new("window") else {
        return;
    };
    let clip = lab.make(
        "clip.mkv",
        "-f lavfi -i testsrc2=duration=8:size=1920x1080:rate=24 -c:v libx264 -preset ultrafast \
         -pix_fmt yuv420p",
    );
    let start = Settings {
        size: [800, 450],
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    let size = |pb: &super::super::Playback| {
        let st = native(pb).shared.lock();
        st.shown
            .as_ref()
            .map(|s| [s.picture.width, s.picture.height])
    };
    until(&mut pb, "plays", 6.0, |pb| pb.position() > 0.5);
    assert_eq!(size(&pb), Some([800, 450]));
    pb.set_size([1280, 720]);
    until(&mut pb, "grows", 2.0, |pb| size(pb) == Some([1280, 720]));
    assert_eq!(pb.state(), State::Playing);
    pb.pause();
    let at = pb.position();
    pb.set_size([640, 360]);
    until(&mut pb, "shrinks", 3.0, |pb| size(pb) == Some([640, 360]));
    assert_eq!(pb.state(), State::Paused);
    assert!((pb.position() - at).abs() < 0.1, "{at} {}", pb.position());
}

/// A jump leaves out what nobody sees, and still ends at the exact picture.
#[test]
fn a_long_way_to_a_picture_is_shortened() {
    let Some(lab) = Lab::new("shorter") else {
        return;
    };
    let clip = lab.make("clip.mkv", &test_clip(12, "libx264 -g 600 -bf 3"));
    let start = Settings {
        paused: true,
        ..silent()
    };
    let Some(mut pb) = lab.open(&clip, start) else {
        return;
    };
    for to in [10.0, 3.5, 11.25, 0.75] {
        pb.seek(to);
        until(&mut pb, "jumps", 6.0, |pb| native(pb).shared.lock().exact);
        let shown = native(&pb).shared.lock().shown.as_ref().unwrap().time;
        assert!((shown - to).abs() < 0.03, "{shown} instead of {to}");
    }
}
