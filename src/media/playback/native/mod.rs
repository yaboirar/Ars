//! In-process zero-copy D3D11 + FFmpeg video playback engine.
//!
//! Runs completely inside `Ars.exe` (0 child processes for video + audio). Unsupported edge cases
//! (HDR PQ/HLG, interlaced, rotated videos, 10-bit H.264, non-YUV420, bitmap subtitles, speed !=
//! 1.0, missing DLLs, or hardware decode failure) trigger a seamless fallback to the existing
//! `ffmpeg.exe` engine.
pub mod audio;
#[cfg(windows)]
pub mod d3d11;
pub mod ffi;
#[cfg(not(windows))]
mod plain;
mod probe;
#[cfg(test)]
pub(crate) mod tests;
mod worker;

#[cfg(windows)]
use d3d11::GpuFrame as Picture;
#[cfg(windows)]
pub use d3d11::{GpuFrame, Pace, Presenter, SharedDevice, get_ready};
#[cfg(not(windows))]
use plain::Picture;
#[cfg(not(windows))]
pub use plain::SharedDevice;

use super::clock::{Clock, Heard};
use super::probe::FORMATS;
use super::{Chapter, Info, Line, Repaint, Settings, State, Track, VideoInfo};
use crate::media::audio_out::{Loudness, Position};
use crate::media::install::FfmpegPaths;
use crate::media::subs::{Source, SubTrack};
use crate::video_layer::VideoFrame;
use audio::{Feed, NativeAudio, Resampler};
use ffi::{AVRational, AvCodecCtx, AvDict, AvFormat, AvFrame, AvPacket, FfmpegApi};
use std::collections::VecDeque;
#[cfg(not(windows))]
use std::ffi::CStr;
use std::ffi::{CString, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

const SAME: f64 = 0.002;
/// Decoded pictures that wait to be shown. When only `low` of them are left, they are filled up to
/// `most` in one go: a graphics card needs more power for pictures that come one by one.
#[derive(Clone, Copy)]
struct Queue {
    low: usize,
    most: usize,
}

impl Queue {
    /// Large pictures would take up too much of the memory.
    fn for_size([width, height]: [c_int; 2]) -> Self {
        let (low, most) = match i64::from(width) * i64::from(height) {
            _ if cfg!(not(windows)) => (2, 3),
            0..=2_500_000 => (1, 8),
            2_500_001..=9_000_000 => (1, 6),
            _ => (2, 4),
        };
        Self { low, most }
    }
}

/// Shown pictures that are kept for a step back.
const KEPT_MAX: usize = if cfg!(windows) { 2 } else { 1 };
/// Changes of the size come in dozens while a window is being resized.
#[cfg(not(windows))]
const SIZE_RESTS: Duration = Duration::from_millis(250);
/// The pictures may be behind the sound for this long before the other engine has to help, which
/// can leave some of them out.
#[cfg(not(windows))]
const LATE_LIMIT: Duration = Duration::from_millis(1500);
#[cfg(not(windows))]
const LATE: f64 = 0.35;
/// Surfaces on top of the queue and of the ones FFmpeg needs for itself: those that are kept, the
/// picture on the screen and the one before it, less the three that FFmpeg always adds.
#[cfg(windows)]
const EXTRA_SURFACES: usize = 2;
/// The most that is read ahead for one stream while looking for the other one.
const MAX_VIDEO_PKTS: usize = 4096;
const MAX_VIDEO_BYTES: usize = 64 * 1024 * 1024;
const MAX_AUDIO_PKTS: usize = 8192;
/// A jump in time that is bigger than this is a new recording in the same file.
const JUMP_AHEAD: f64 = 10.0;
const JUMP_BACK: f64 = 0.5;
/// A decoder that only fails this often in a row is done.
const MAX_ERRORS: u32 = 1000;
const MAX_TRACKS: usize = 500;
const MAX_CHAPTERS: usize = 5000;
const MAX_SIDE: u32 = 16_384;
const SOUND_WAIT: Duration = Duration::from_millis(600);

/// Video color signaling carried with each picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoColorSpace {
    Bt601Studio,
    Bt601Full,
    Bt709Studio,
    Bt709Full,
    Bt2020Studio,
}

struct StreamMeta {
    index: i32,
    start_secs: f64,
    color: VideoColorSpace,
    width: u32,
    height: u32,
    /// The clock of this container may start anew in the middle of the file.
    can_jump: bool,
}

struct QueuedFrame {
    time: f64,
    id: u64,
    picture: Arc<Picture>,
}

impl QueuedFrame {
    fn to_show(&self) -> VideoFrame {
        VideoFrame {
            id: self.id,
            width: self.picture.width,
            height: self.picture.height,
            #[cfg(windows)]
            pixels: Arc::new(Vec::new()),
            #[cfg(windows)]
            gpu: Some(Arc::clone(&self.picture)),
            #[cfg(not(windows))]
            pixels: Arc::clone(&self.picture.pixels),
            #[cfg(not(windows))]
            gpu: None,
        }
    }
}

struct SharedState {
    stage: Stage,
    settings: Settings,
    info: Option<Info>,
    subtitles: Vec<Track>,
    clock: Clock,
    running: bool,
    ended: bool,
    /// True once the seek target frame is on screen (or we reached EOF).
    exact: bool,
    frames: VecDeque<QueuedFrame>,
    queue: Queue,
    kept: VecDeque<QueuedFrame>,
    shown: Option<QueuedFrame>,
    is_new: bool,
    video_eof: bool,
    audio_eof: bool,
    audio: Option<Arc<NativeAudio>>,
    subs: Option<Arc<SubTrack>>,
    ready_since: Option<Instant>,
    seek_gen: u64,
    pending_seek: Option<f64>,
    step_budget: u32,
    step_back_mode: bool,
    /// Steps have moved the picture away from the sound.
    is_sound_dropped: bool,
    is_subtitle_chosen: bool,
    has_new_subtitle: bool,
    /// The worker was told something since it last looked.
    is_woken: bool,
    closing: bool,
    /// When the pictures should have got another size.
    #[cfg(not(windows))]
    resized: Option<Instant>,
    /// Since when they come too late.
    #[cfg(not(windows))]
    late_since: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Opening,
    Open,
    /// The other engine goes on from here.
    HandOver(HandOver),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandOver {
    pub at: f64,
    /// This engine cannot play the file at all, so there is no way back.
    pub is_final: bool,
}

struct Shared {
    state: Mutex<SharedState>,
    work: Condvar,
    repaint: Repaint,
    loudness: Arc<Loudness>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the state, so the worker cannot miss it while it is about to wait.
    fn wake_worker(&self, st: &mut SharedState) {
        st.is_woken = true;
        self.work.notify_all();
    }

    fn repaint(&self) {
        (self.repaint)();
    }
}

pub struct NativePlayback {
    shared: Arc<Shared>,
    settings: Settings,
    info: Option<Info>,
    early: usize,
}

/// Clears playback queues and invalidates in-flight decode work for a seek or track reset.
fn reset_for_seek(st: &mut SharedState, at: f64) {
    st.ended = false;
    st.running = false;
    st.exact = false;
    st.step_budget = 0;
    st.step_back_mode = false;
    st.is_sound_dropped = false;
    st.ready_since = None;
    st.seek_gen += 1;
    st.pending_seek = Some(at);
    st.clock.set(at);
    st.frames.clear();
    st.kept.clear();
    if let Some(a) = st.audio.take() {
        a.out.set_paused(true);
    }
    st.video_eof = false;
    st.audio_eof = false;
}

impl NativePlayback {
    /// Returns `None` immediately when the FFmpeg DLLs or a shared D3D11 device are unavailable.
    pub fn try_open(
        ffmpeg: FfmpegPaths,
        path: PathBuf,
        start: f64,
        settings: Settings,
        repaint: Repaint,
        device: Arc<SharedDevice>,
    ) -> Option<Self> {
        let api = ffi::api()?;
        if !is_normal(settings.speed) || !settings.hardware {
            return None;
        }
        let shared = Arc::new(Shared {
            loudness: Arc::new(Loudness::new(settings.volume, settings.muted)),
            state: Mutex::new(SharedState {
                stage: Stage::Opening,
                settings: settings.clone(),
                info: None,
                subtitles: Vec::new(),
                clock: Clock::new(start),
                running: false,
                ended: false,
                exact: false,
                frames: VecDeque::new(),
                queue: Queue::for_size([0; 2]),
                kept: VecDeque::new(),
                shown: None,
                is_new: false,
                video_eof: false,
                audio_eof: false,
                audio: None,
                subs: None,
                ready_since: None,
                seek_gen: 1,
                pending_seek: Some(start),
                step_budget: 0,
                step_back_mode: false,
                is_sound_dropped: false,
                is_subtitle_chosen: false,
                has_new_subtitle: false,
                is_woken: false,
                closing: false,
                #[cfg(not(windows))]
                resized: None,
                #[cfg(not(windows))]
                late_since: None,
            }),
            work: Condvar::new(),
            repaint,
        });
        let worker_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("ars-native-play".into())
            .spawn(move || {
                if worker::run(&worker_shared, api, &device, &ffmpeg, &path).is_none() {
                    let mut st = worker_shared.lock();
                    let at = st.clock.at();
                    hand_over(&mut st, at, true);
                    drop(st);
                    worker_shared.repaint();
                }
            })
            .ok()?;
        Some(Self {
            shared,
            settings,
            info: None,
            early: 0,
        })
    }

    /// Set when the other engine has to go on.
    pub fn hand_over(&self) -> Option<HandOver> {
        let stage = self.shared.lock().stage;
        match stage {
            Stage::HandOver(to) => Some(to),
            _ => None,
        }
    }

    pub fn state(&self) -> State {
        let st = self.shared.lock();
        if st.stage != Stage::Open {
            State::Opening
        } else if st.ended {
            State::Ended
        } else if st.settings.paused {
            State::Paused
        } else if st.running && !st.clock.is_held(Instant::now()) {
            State::Playing
        } else {
            State::Buffering
        }
    }

    pub fn info(&self) -> Option<&Info> {
        self.info.as_ref()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn position(&self) -> f64 {
        let mut st = self.shared.lock();
        advance_clock(&mut st, Instant::now())
    }

    pub fn poll(&mut self) -> super::Tick {
        let now = Instant::now();
        let mut st = self.shared.lock();
        if (self.info.is_none() || self.early > 0)
            && let Some(mut info) = st.info.clone()
        {
            info.subtitles.clone_from(&st.subtitles);
            self.settings.subtitle = st.settings.subtitle;
            self.info = Some(info);
            self.early = 0;
        }
        if st.stage != Stage::Open {
            return super::Tick {
                frame: None,
                next: (st.stage == Stage::Opening).then_some(Duration::from_millis(16)),
            };
        }
        let at = advance_clock(&mut st, now);
        #[cfg(not(windows))]
        look_after(&self.shared, &mut st, at, now);
        if st.running {
            if let Some(a) = &st.audio
                && a.out.is_ready()
                && !a.is_started()
            {
                a.start_once();
                st.clock.expect_sound();
            }
            if show_frames(&mut st, at) && st.frames.len() <= st.queue.low {
                self.shared.wake_worker(&mut st);
            }
            let audio_done = st.audio.as_ref().is_none_or(|a| a.is_silent());
            if st.video_eof && st.frames.is_empty() && st.audio_eof && audio_done && !st.ended {
                st.ended = true;
                st.running = false;
                st.clock.pause();
                self.shared.repaint();
            }
        } else if !st.ended {
            if !st.exact {
                // Only a later picture shows that there is no better one.
                let sure = st.frames.back().is_some_and(|f| f.time > at + SAME) || st.video_eof;
                if sure && !st.frames.is_empty() {
                    if !show_frames(&mut st, at)
                        && let Some(first) = st.frames.pop_front()
                    {
                        show_frame(&mut st, first);
                    }
                    st.exact = true;
                    if st.step_back_mode
                        && let Some(t) = st.shown.as_ref().map(|s| s.time)
                    {
                        st.clock.set(t);
                    }
                    st.step_back_mode = false;
                    self.shared.wake_worker(&mut st);
                } else if st.video_eof && st.frames.is_empty() {
                    st.exact = true;
                }
            }
            while st.exact && st.step_budget > 0 && st.settings.paused {
                let Some(next) = st.frames.pop_front() else {
                    if st.video_eof {
                        st.step_budget = 0;
                    }
                    break;
                };
                st.step_budget -= 1;
                let t = next.time;
                show_frame(&mut st, next);
                st.clock.set(t);
                self.shared.wake_worker(&mut st);
            }
            if !st.settings.paused && st.exact {
                let needs_audio =
                    st.info.as_ref().is_some_and(|i| !i.audio.is_empty()) && !st.audio_eof;
                let audio_ready = st.audio.as_ref().is_some_and(|a| a.out.is_ready());
                let since = *st.ready_since.get_or_insert(now);
                if !needs_audio || audio_ready || now.saturating_duration_since(since) > SOUND_WAIT
                {
                    if let Some(a) = &st.audio
                        && audio_ready
                    {
                        a.start_once();
                        st.clock.expect_sound();
                    }
                    st.ready_since = None;
                    st.running = true;
                    st.clock.run(now);
                    self.shared.wake_worker(&mut st);
                }
            }
        }
        let frame = std::mem::take(&mut st.is_new)
            .then(|| st.shown.as_ref().map(QueuedFrame::to_show))
            .flatten();
        #[cfg(not(windows))]
        let is_resizing = st.resized.is_some();
        #[cfg(windows)]
        let is_resizing = false;
        let next = if st.running {
            let wait = st
                .frames
                .front()
                .map_or(0.01, |f| (f.time - st.clock.at()).clamp(0.001, 0.25));
            Some(Duration::from_secs_f64(wait))
        } else if !st.ended && !st.settings.paused {
            Some(Duration::from_millis(4))
        } else if st.step_budget > 0 {
            Some(Duration::from_millis(8))
        } else if is_resizing {
            Some(Duration::from_millis(50))
        } else {
            None
        };
        super::Tick { frame, next }
    }

    pub fn play(&mut self) {
        self.settings.paused = false;
        let mut st = self.shared.lock();
        st.settings.paused = false;
        if st.ended {
            reset_for_seek(&mut st, 0.0);
        } else if st.is_sound_dropped {
            let at = st.clock.at();
            reset_for_seek(&mut st, at);
        }
        // `poll` starts it, as soon as there is something to show and to hear.
        if let Some(a) = &st.audio {
            a.out.set_paused(false);
        }
        self.shared.wake_worker(&mut st);
        self.shared.repaint();
    }

    pub fn pause(&mut self) {
        self.settings.paused = true;
        let mut st = self.shared.lock();
        advance_clock(&mut st, Instant::now());
        st.settings.paused = true;
        st.running = false;
        st.clock.pause();
        if let Some(a) = &st.audio {
            a.out.set_paused(true);
        }
        self.shared.wake_worker(&mut st);
        self.shared.repaint();
    }

    pub fn seek(&mut self, to: f64) {
        let mut st = self.shared.lock();
        let dur = st.info.as_ref().and_then(|i| i.duration);
        let to = if to.is_finite() { to.max(0.0) } else { 0.0 };
        let to = dur.map_or(to, |d| to.min(d));
        reset_for_seek(&mut st, to);
        self.shared.wake_worker(&mut st);
        self.shared.repaint();
    }

    pub fn step(&mut self, forward: bool) {
        self.settings.paused = true;
        let mut st = self.shared.lock();
        advance_clock(&mut st, Instant::now());
        st.settings.paused = true;
        if st.ended && forward {
            return;
        }
        st.ended = false;
        st.running = false;
        st.clock.pause();
        if let Some(a) = st.audio.take() {
            a.out.set_paused(true);
            st.is_sound_dropped = true;
        }
        if forward {
            st.step_budget = (st.step_budget + 1).min(10);
        } else if st.step_budget > 0 {
            st.step_budget -= 1;
        } else if st.exact
            && let Some(prev) = st.kept.pop_back()
        {
            let t = prev.time;
            if let Some(cur) = st.shown.replace(prev) {
                st.frames.push_front(cur);
            }
            st.is_new = true;
            st.clock.set(t);
        } else {
            let step = st
                .info
                .as_ref()
                .and_then(|i| i.video.as_ref())
                .map_or(1.0 / 24.0, |v| 1.0 / v.fps.max(1.0));
            let to = (st.clock.at() - step).max(0.0);
            reset_for_seek(&mut st, to);
            st.step_back_mode = true;
        }
        self.shared.wake_worker(&mut st);
        self.shared.repaint();
    }

    pub fn set_volume(&mut self, volume: f32, muted: bool) {
        self.settings.volume = volume.clamp(0.0, 2.0);
        self.settings.muted = muted;
        self.shared.loudness.set(self.settings.volume, muted);
    }

    /// `speed` is one that the engine can do, or `hand_over` says where the other one goes on.
    pub fn set_speed(&mut self, speed: f64) {
        self.settings.speed = speed;
        if !is_normal(speed) {
            // The other engine changes the speed without changing the pitch.
            let mut st = self.shared.lock();
            let at = advance_clock(&mut st, Instant::now());
            hand_over(&mut st, at, false);
            self.shared.wake_worker(&mut st);
        }
    }

    pub fn set_audio(&mut self, track: Option<usize>) {
        let usual = self.info.as_ref().map_or(0, usual_audio);
        let before = self.settings.audio.unwrap_or(usual);
        self.settings.audio = track;
        let mut st = self.shared.lock();
        st.settings.audio = track;
        if track.unwrap_or(usual) != before {
            let at = advance_clock(&mut st, Instant::now());
            reset_for_seek(&mut st, at);
            self.shared.wake_worker(&mut st);
            self.shared.repaint();
        }
    }

    pub fn set_subtitle(&mut self, track: Option<usize>) {
        self.settings.subtitle = track;
        let mut st = self.shared.lock();
        st.settings.subtitle = track;
        st.is_subtitle_chosen = true;
        st.has_new_subtitle = true;
        if st.is_picture_subtitle() {
            let at = advance_clock(&mut st, Instant::now());
            hand_over(&mut st, at, false);
        }
        self.shared.wake_worker(&mut st);
        self.shared.repaint();
    }

    pub fn add_subtitle_file(&mut self, file: PathBuf) -> usize {
        let track = Track::of_file(file);
        let mut st = self.shared.lock();
        st.subtitles.push(track);
        let idx = st.subtitles.len() - 1;
        let subs = st.subtitles.clone();
        drop(st);
        if let Some(info) = &mut self.info {
            info.subtitles = subs;
        } else {
            self.early += 1;
        }
        idx
    }

    pub fn set_delays(&mut self, audio: f64, subtitle: f64) {
        let audio_changed = (self.settings.audio_delay - audio).abs() > 0.001;
        self.settings.audio_delay = audio;
        self.settings.subtitle_delay = subtitle;
        let mut st = self.shared.lock();
        st.settings.audio_delay = audio;
        st.settings.subtitle_delay = subtitle;
        if audio_changed {
            let at = advance_clock(&mut st, Instant::now());
            reset_for_seek(&mut st, at);
            self.shared.wake_worker(&mut st);
            self.shared.repaint();
        }
    }

    pub fn set_size(&mut self, size: [u32; 2]) {
        // The GPU video processor scales directly from the full-size decoded surface on every
        // present, so changing the window size costs nothing and needs zero decoder restart.
        #[cfg(not(windows))]
        if self.settings.size != size && size.iter().all(|side| *side >= 16) {
            let mut st = self.shared.lock();
            st.settings.size = size;
            st.resized = Some(Instant::now());
            self.shared.wake_worker(&mut st);
        }
        self.settings.size = size;
    }

    pub fn subtitles(&self) -> Vec<Line> {
        let (track, at) = {
            let mut st = self.shared.lock();
            if st.settings.subtitle.is_none() {
                return Vec::new();
            }
            let at = advance_clock(&mut st, Instant::now()) - st.settings.subtitle_delay;
            (st.subs.clone(), at)
        };
        track.map_or_else(Vec::new, |t| t.at(at))
    }

    pub fn subtitle_error(&self) -> Option<String> {
        let track = self.shared.lock().subs.clone();
        track.and_then(|t| t.error())
    }

    /// Reads back the current GPU frame into a CPU BGRA `VideoFrame` only when explicitly asked
    /// (e.g. Save Picture). It has the shape that is seen, also when the file stores another one.
    #[cfg(windows)]
    pub fn snapshot(&self) -> Option<VideoFrame> {
        let (id, gpu) = {
            let st = self.shared.lock();
            let shown = st.shown.as_ref()?;
            (shown.id, Arc::clone(&shown.picture))
        };
        let stored = VideoFrame {
            id,
            width: gpu.width,
            height: gpu.height,
            pixels: Arc::new(gpu.snapshot_bgra()?),
            gpu: None,
        };
        let width = self.info.as_ref()?.video.as_ref()?.width;
        if width == stored.width {
            return Some(stored);
        }
        let mut pixels = vec![0; width as usize * stored.height as usize * 4];
        let all = [0, 0, width as i32, stored.height as i32];
        let rows = pixels.as_chunks_mut().0;
        crate::video_layer::draw(rows, width as usize, all, all, &stored);
        Some(VideoFrame {
            width,
            pixels: Arc::new(pixels),
            ..stored
        })
    }
}

impl Drop for NativePlayback {
    fn drop(&mut self) {
        let mut st = self.shared.lock();
        st.closing = true;
        st.audio = None;
        st.subs = None;
        st.frames.clear();
        st.kept.clear();
        st.shown = None;
        self.shared.wake_worker(&mut st);
    }
}

impl SharedState {
    /// These are drawn into the picture by the other engine.
    fn is_picture_subtitle(&self) -> bool {
        let chosen = self.settings.subtitle.and_then(|i| self.subtitles.get(i));
        chosen.is_some_and(|t| t.is_picture)
    }
}

pub fn is_normal(speed: f64) -> bool {
    (speed - 1.0).abs() <= 0.001
}

fn usual_audio(info: &Info) -> usize {
    info.audio.iter().position(|t| t.is_default).unwrap_or(0)
}

/// Lets the other engine go on. The first call counts.
fn hand_over(st: &mut SharedState, at: f64, is_final: bool) {
    if !st.closing {
        st.stage = Stage::HandOver(HandOver { at, is_final });
        st.closing = true;
    }
}

/// The processor does not have endless time. A picture that stands still is made again when the
/// window has another size, and the other engine takes over from one that is too slow.
#[cfg(not(windows))]
fn look_after(shared: &Shared, st: &mut SharedState, at: f64, now: Instant) {
    let is_still = st.settings.paused && st.exact && st.step_budget == 0;
    if let Some(since) = st.resized
        && (st.running || now.saturating_duration_since(since) > SIZE_RESTS)
    {
        st.resized = None;
        if is_still && let Some(time) = st.shown.as_ref().map(|shown| shown.time) {
            reset_for_seek(st, time.max(0.0));
            shared.wake_worker(st);
        }
    }
    // The next picture is always there before its time when the processor is fast enough.
    let newest = st.frames.back().or(st.shown.as_ref());
    let behind = newest.map_or(0.0, |picture| at - picture.time);
    let is_late = st.running && !st.video_eof && behind > LATE;
    if !is_late {
        st.late_since = None;
    } else if now.saturating_duration_since(*st.late_since.get_or_insert(now)) > LATE_LIMIT {
        hand_over(st, at, true);
        shared.wake_worker(st);
    }
}

fn advance_clock(st: &mut SharedState, now: Instant) -> f64 {
    let heard = st.audio.as_ref().map(|a| Heard {
        base: a.base,
        speed: 1.0,
        position: a.out.position(),
    });
    // Only follow hardware audio clock once it has begun producing audio.
    let heard = heard.filter(|h| !matches!(h.position, Position::Playing(0.0)));
    st.clock.advance(now, heard, st.settings.speed)
}

/// Shows everything that is due at `at`. Returns whether there was anything.
fn show_frames(st: &mut SharedState, at: f64) -> bool {
    let mut any = false;
    while let Some(frame) = st.frames.pop_front_if(|f| f.time <= at + SAME) {
        show_frame(st, frame);
        any = true;
    }
    any
}

fn show_frame(st: &mut SharedState, frame: QueuedFrame) {
    st.is_new = true;
    if let Some(prev) = st.shown.replace(frame) {
        st.kept.push_back(prev);
        while st.kept.len() > KEPT_MAX {
            st.kept.pop_front();
        }
    }
}

#[cfg(windows)]
unsafe extern "C" fn pick_d3d11_format(_ctx: *mut c_void, pix_fmts: *const c_int) -> c_int {
    unsafe {
        let mut p = pix_fmts;
        while !p.is_null() && *p != ffi::AV_PIX_FMT_NONE {
            if *p == ffi::AV_PIX_FMT_D3D11 {
                return ffi::AV_PIX_FMT_D3D11;
            }
            p = p.add(1);
        }
        ffi::AV_PIX_FMT_NONE
    }
}

fn open_input(api: &FfmpegApi, path: &Path) -> Option<AvFormat> {
    let url = ffi::c_path_arg(path)?;
    let mut opts = AvDict::new();
    // Strict local-file sandbox matching Ars's existing engine.
    opts.set(api, c"protocol_whitelist", c"file");
    opts.set(api, c"format_whitelist", &CString::new(FORMATS).ok()?);
    let mut fmt = null_mut();
    let ret =
        unsafe { (api.avformat_open_input)(&mut fmt, url.as_ptr(), null(), opts.as_mut_ptr()) };
    if ret < 0 || fmt.is_null() {
        return None;
    }
    let fmt = AvFormat(fmt);
    let found = unsafe { (api.avformat_find_stream_info)(fmt.0, null_mut()) };
    (found >= 0).then_some(fmt)
}
