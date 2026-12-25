//! The engine of the video player.
//!
//! `Playback` is one open file. The interface owns it and only ever asks quick questions: every
//! call returns at once, and FFmpeg, disks and the sound device are handled on other threads.
//!
//! One thread (`control`) decides everything and never touches pictures or sound itself. Every
//! decoder is an FFmpeg of its own: a jump, another size or another track starts a new one that
//! takes over as soon as it is ready. Readers put pictures into a short queue (`core`), and
//! `poll` takes out what is due by the clock, which follows the sound.
use crate::media::install::FfmpegPaths;
use crate::video_layer::VideoFrame;
use core::{Shared, Stage};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

mod clock;
mod control;
mod core;
mod decode;
#[cfg(windows)]
pub mod native;
mod nut;
mod pixels;
mod probe;
mod sound;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub use native::{GpuFrame, Presenter, SharedDevice};
#[cfg(not(windows))]
#[derive(Clone, Debug)]
pub struct GpuFrame;

/// Asks the interface to draw again. May be called from any thread.
pub type Repaint = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Finding out what is in the file.
    Opening,
    Playing,
    Paused,
    /// Playing, but waiting for pictures after a jump or a slow disk.
    Buffering,
    Ended,
    /// In plain words, ready to show.
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// The number of the stream in the file. Subtitle files added later have none.
    pub stream: Option<u32>,
    pub file: Option<PathBuf>,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub channels: Option<u32>,
    pub is_default: bool,
    pub is_forced: bool,
    /// Subtitles made of pictures (Blu-ray, DVD).
    pub is_picture: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chapter {
    pub start: f64,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// The size to show it at: after rotation, with square pixels.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    pub is_hdr: bool,
    pub is_interlaced: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    /// Unknown for some damaged or still growing files.
    pub duration: Option<f64>,
    /// `None` for music.
    pub video: Option<VideoInfo>,
    pub audio: Vec<Track>,
    pub subtitles: Vec<Track>,
    pub chapters: Vec<Chapter>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// 1 is the volume of the file. Up to 2.
    pub volume: f32,
    pub muted: bool,
    /// From 0.25 to 4.
    pub speed: f64,
    /// Which one of `Info::audio` and `Info::subtitles`. `None` for audio picks the default one;
    /// `None` for subtitles shows none.
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    /// Later when above 0.
    pub audio_delay: f64,
    pub subtitle_delay: f64,
    /// Lets the graphics card decode when it can.
    pub hardware: bool,
    /// The most pixels the picture takes up on the screen.
    pub size: [u32; 2],
    pub paused: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            speed: 1.0,
            audio: None,
            subtitle: None,
            audio_delay: 0.0,
            subtitle_delay: 0.0,
            hardware: true,
            size: [1280, 720],
            paused: false,
        }
    }
}

/// A piece of subtitle text in one style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Red, green, blue. `None` for the normal color.
    pub color: Option<[u8; 3]>,
}

/// One subtitle to show now. `runs` may contain line breaks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub runs: Vec<Run>,
    /// Like the number pad: 1 to 3 at the bottom, 4 to 6 in the middle, 7 to 9 at the top.
    pub align: u8,
    /// Where its anchor goes, from 0 to 1 across and down the picture.
    pub at: Option<[f32; 2]>,
}

/// What `poll` found out.
#[derive(Default)]
pub struct Tick {
    /// Set only when there is a new picture.
    pub frame: Option<VideoFrame>,
    /// When to call `poll` again. `None` while nothing moves.
    pub next: Option<Duration>,
}

/// Counts the threads of the engine.
struct Alive;

static ALIVE: AtomicUsize = AtomicUsize::new(0);

impl Alive {
    fn new() -> Self {
        ALIVE.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        ALIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg_attr(test, allow(dead_code))]
enum EngineKind {
    Legacy(Box<LegacyPlayback>),
    #[cfg(windows)]
    Native(Box<native::NativePlayback>),
}

pub struct Playback {
    kind: EngineKind,
    #[cfg(windows)]
    spare: Spare,
}

/// What it takes to go on in the other engine.
#[cfg(windows)]
struct Spare {
    ffmpeg: FfmpegPaths,
    path: PathBuf,
    repaint: Repaint,
    /// The graphics card of the window.
    device: Option<Arc<SharedDevice>>,
    /// The native engine cannot play this file.
    is_native_out: bool,
    /// The subtitle files that were added.
    files: Vec<PathBuf>,
    /// What the engine before this one knew about the file, until this one knows it too.
    known: Option<Info>,
}

struct LegacyPlayback {
    shared: Arc<Shared>,
    settings: Settings,
    /// Only when it differs from what was found in the file.
    info: Option<Info>,
    /// Subtitle files that were added before the file was looked at.
    early: usize,
}

impl LegacyPlayback {
    fn open(
        ffmpeg: FfmpegPaths,
        path: PathBuf,
        start: f64,
        settings: Settings,
        repaint: Repaint,
    ) -> Self {
        let shared = Arc::new(Shared::new(start, settings.clone(), repaint));
        if control::start(Arc::clone(&shared), ffmpeg, path).is_err() {
            let text = crate::media::CANNOT_OPEN.to_owned();
            shared.lock().stage = Stage::Failed(text, false);
        }
        Self {
            shared,
            settings,
            info: None,
            early: 0,
        }
    }

    fn state(&self) -> State {
        self.shared.lock().state()
    }

    fn info(&self) -> Option<&Info> {
        let found = || self.shared.media.get().map(|media| &media.info);
        self.info
            .as_ref()
            .or_else(|| found().filter(|_| self.early == 0))
    }

    fn settings(&self) -> &Settings {
        &self.settings
    }

    fn position(&self) -> f64 {
        self.shared.lock().tick(Instant::now())
    }

    fn poll(&mut self) -> Tick {
        self.add_early_files();
        let mut core = self.shared.lock();
        let (frame, next) = core.poll(Instant::now());
        self.shared.release_quietly(core);
        Tick { frame, next }
    }

    fn play(&mut self) {
        self.settings.paused = false;
        self.change(core::Core::play);
    }

    fn pause(&mut self) {
        self.settings.paused = true;
        self.change(core::Core::pause);
    }

    fn seek(&mut self, to: f64) {
        self.change(|core, now| core.jump(to, now));
    }

    fn step(&mut self, forward: bool) {
        self.settings.paused = true;
        self.change(|core, now| core.step(forward, now));
    }

    fn set_volume(&mut self, volume: f32, muted: bool) {
        self.settings.volume = volume.clamp(0.0, 2.0);
        self.settings.muted = muted;
        self.shared.loudness.set(self.settings.volume, muted);
    }

    fn set_speed(&mut self, speed: f64) {
        self.settings.speed = speed;
        self.change(|core, now| {
            core.tick(now);
            core.settings.speed = speed;
        });
    }

    fn set_audio(&mut self, track: Option<usize>) {
        self.settings.audio = track;
        self.change(|core, _| {
            core.settings.audio = track;
            core.is_last_sound &= core.sound.is_some();
        });
    }

    fn set_subtitle(&mut self, track: Option<usize>) {
        self.settings.subtitle = track;
        self.change(|core, _| {
            core.settings.subtitle = track;
            core.is_subtitle_chosen = true;
        });
    }

    fn add_subtitle_file(&mut self, file: PathBuf) -> usize {
        self.add_early_files();
        let track = Track::of_file(file);
        let mut core = self.shared.lock();
        core.subtitles.push(track);
        let subtitles = core.subtitles.clone();
        drop(core);
        let place = subtitles.len() - 1;
        match self.info() {
            Some(info) => {
                let mut info = info.clone();
                info.subtitles = subtitles;
                self.info = Some(info);
            }
            None => self.early += 1,
        }
        place
    }

    fn add_early_files(&mut self) {
        if self.early == 0 {
            return;
        }
        if let Some(media) = self.shared.media.get() {
            let core = self.shared.lock();
            self.settings.subtitle = core.settings.subtitle;
            self.info = Some(Info {
                subtitles: core.subtitles.clone(),
                ..media.info.clone()
            });
            self.early = 0;
        }
    }

    fn set_delays(&mut self, audio: f64, subtitle: f64) {
        self.settings.audio_delay = audio;
        self.settings.subtitle_delay = subtitle;
        self.change(|core, _| {
            core.settings.audio_delay = audio;
            core.settings.subtitle_delay = subtitle;
        });
    }

    fn set_size(&mut self, size: [u32; 2]) {
        if self.settings.size == size {
            return;
        }
        self.settings.size = size;
        self.change(|core, _| {
            core.settings.size = size;
            core.unpark();
        });
    }

    #[cfg(test)]
    fn set_hardware(&mut self, on: bool) {
        self.settings.hardware = on;
        self.change(|core, _| core.settings.hardware = on);
    }

    fn subtitles(&self) -> Vec<Line> {
        let (track, at) = {
            let mut core = self.shared.lock();
            if core.has_burned_subtitles() || core.settings.subtitle.is_none() {
                return Vec::new();
            }
            let track = core.subs.as_ref().and_then(|subs| subs.track.clone());
            let at = core.tick(Instant::now()) - core.settings.subtitle_delay;
            (track, at)
        };
        track.map_or_else(Vec::new, |track| track.at(at))
    }

    fn subtitle_error(&self) -> Option<String> {
        let track = {
            let core = self.shared.lock();
            core.subs.as_ref().and_then(|subs| subs.track.clone())
        };
        track.and_then(|track| track.error())
    }

    fn change(&self, change: impl FnOnce(&mut core::Core, Instant)) {
        let mut core = self.shared.lock();
        change(&mut core, Instant::now());
        core.call();
        self.shared.release(core);
    }
}

impl Drop for LegacyPlayback {
    fn drop(&mut self) {
        let mut core = self.shared.lock();
        core.is_closing = true;
        core.stop_all();
        core.call();
        self.shared.release_quietly(core);
    }
}

impl Playback {
    /// Opens `path` and starts at `start` seconds. Returns at once; problems show up in `state`.
    #[cfg(any(not(windows), test))]
    pub fn open(
        ffmpeg: FfmpegPaths,
        path: PathBuf,
        start: f64,
        settings: Settings,
        repaint: Repaint,
    ) -> Self {
        let start = sane(start, 0.0..=f64::MAX, 0.0);
        let settings = settings.sane();
        Self {
            #[cfg(windows)]
            spare: Spare {
                ffmpeg: ffmpeg.clone(),
                path: path.clone(),
                repaint: Arc::clone(&repaint),
                device: None,
                is_native_out: false,
                files: Vec::new(),
                known: None,
            },
            kind: EngineKind::Legacy(Box::new(LegacyPlayback::open(
                ffmpeg, path, start, settings, repaint,
            ))),
        }
    }

    /// Opens `path` using the zero-copy in-process D3D11 + FFmpeg LGPLv3 engine when available,
    /// falling back transparently to the legacy `ffmpeg.exe` engine otherwise.
    #[cfg(windows)]
    #[cfg_attr(test, allow(dead_code))]
    pub fn open_with_d3d11(
        ffmpeg: FfmpegPaths,
        path: PathBuf,
        start: f64,
        settings: Settings,
        repaint: Repaint,
        device: Option<Arc<SharedDevice>>,
    ) -> Self {
        let start = sane(start, 0.0..=f64::MAX, 0.0);
        let settings = settings.sane();
        let spare = Spare {
            ffmpeg,
            path,
            repaint,
            device,
            is_native_out: false,
            files: Vec::new(),
            known: None,
        };
        let native = spare.native(start, &settings);
        let kind = native.unwrap_or_else(|| spare.legacy(start, settings));
        Self { kind, spare }
    }

    /// Goes on in the other engine when this one cannot do what was asked for, and comes back as
    /// soon as it can: the native one needs far less of the computer.
    #[cfg(windows)]
    fn choose_engine(&mut self) {
        match &self.kind {
            EngineKind::Native(native) => {
                if let Some(to) = native.hand_over() {
                    self.spare.is_native_out |= to.is_final;
                    let settings = self.settings_to_go_on();
                    let legacy = self.spare.legacy(to.at, settings);
                    self.go_on_in(legacy);
                }
            }
            EngineKind::Legacy(legacy) => {
                if !matches!(legacy.state(), State::Failed(_))
                    && !self.shows_picture_subtitle()
                    && let Some(native) =
                        (self.spare).native(self.position(), &self.settings_to_go_on())
                {
                    self.go_on_in(native);
                }
            }
        }
    }

    /// The subtitle has another place in the other engine, so it is chosen there again.
    #[cfg(windows)]
    fn settings_to_go_on(&self) -> Settings {
        Settings {
            subtitle: None,
            ..self.settings().clone()
        }
    }

    #[cfg(windows)]
    fn shows_picture_subtitle(&self) -> bool {
        let chosen = self.settings().subtitle;
        let track = chosen.and_then(|i| self.info()?.subtitles.get(i));
        track.is_some_and(|t| t.is_picture)
    }

    /// Replaces the engine. The one before it cleans up after itself, without anyone waiting.
    #[cfg(windows)]
    fn go_on_in(&mut self, kind: EngineKind) {
        let chosen = self.settings().subtitle;
        let known = self.info().cloned();
        let place = match &known {
            Some(info) => chosen.and_then(|i| place_of(&info.subtitles, i, true)),
            None => chosen,
        };
        self.kind = kind;
        for file in self.spare.files.clone() {
            self.add_to_engine(file);
        }
        if place.is_some() {
            self.set_engine_subtitle(place);
        }
        // Files that are added before the video is open stand in front of its own tracks.
        self.spare.known = known.map(|mut info| {
            info.subtitles.sort_by_key(|t| t.file.is_none());
            info
        });
    }

    /// Call on every redraw. When the window has got another graphics card, or none any more, all
    /// pictures on the old one are gone. It goes on from the same place.
    #[cfg(windows)]
    #[cfg_attr(test, allow(dead_code))]
    pub fn use_device(&mut self, device: Option<Arc<SharedDevice>>) {
        let address = |device: &Option<Arc<SharedDevice>>| device.as_ref().map(Arc::as_ptr);
        if address(&device) == address(&self.spare.device) {
            return;
        }
        self.spare.device = device;
        if let EngineKind::Native(native) = &self.kind {
            let (at, settings) = (native.position(), self.settings_to_go_on());
            let native = self.spare.native(at, &settings);
            let next = native.unwrap_or_else(|| self.spare.legacy(at, settings));
            self.go_on_in(next);
        }
    }

    pub fn state(&self) -> State {
        match &self.kind {
            EngineKind::Legacy(l) => l.state(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.state(),
        }
    }

    /// `None` until the file has been looked at. Grows when a subtitle file is added.
    pub fn info(&self) -> Option<&Info> {
        match &self.kind {
            #[cfg(windows)]
            EngineKind::Legacy(l) => l.info().or(self.spare.known.as_ref()),
            #[cfg(not(windows))]
            EngineKind::Legacy(l) => l.info(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.info().or(self.spare.known.as_ref()),
        }
    }

    pub fn settings(&self) -> &Settings {
        match &self.kind {
            EngineKind::Legacy(l) => l.settings(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.settings(),
        }
    }

    /// Seconds into the file. After `seek` this is the new place right away.
    pub fn position(&self) -> f64 {
        match &self.kind {
            EngineKind::Legacy(l) => l.position(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.position(),
        }
    }

    /// Call on every redraw.
    pub fn poll(&mut self) -> Tick {
        #[cfg(windows)]
        if let EngineKind::Native(_) = self.kind {
            self.choose_engine();
        }
        match &mut self.kind {
            EngineKind::Legacy(l) => l.poll(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.poll(),
        }
    }

    pub fn play(&mut self) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.play(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.play(),
        }
    }

    pub fn pause(&mut self) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.pause(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.pause(),
        }
    }

    /// Many calls in a row (dragging the seek bar) are fine: only the last one counts.
    pub fn seek(&mut self, to: f64) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.seek(to),
            #[cfg(windows)]
            EngineKind::Native(n) => n.seek(to),
        }
    }

    /// Pauses and moves on by one picture, or back by one.
    pub fn step(&mut self, forward: bool) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.step(forward),
            #[cfg(windows)]
            EngineKind::Native(n) => n.step(forward),
        }
    }

    pub fn set_volume(&mut self, volume: f32, muted: bool) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_volume(volume, muted),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_volume(volume, muted),
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        let speed = sane_speed(speed);
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_speed(speed),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_speed(speed),
        }
        #[cfg(windows)]
        self.choose_engine();
    }

    pub fn set_audio(&mut self, track: Option<usize>) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_audio(track),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_audio(track),
        }
    }

    pub fn set_subtitle(&mut self, track: Option<usize>) {
        self.set_engine_subtitle(track);
        #[cfg(windows)]
        self.choose_engine();
    }

    fn set_engine_subtitle(&mut self, track: Option<usize>) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_subtitle(track),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_subtitle(track),
        }
    }

    /// Adds a subtitle file and returns its place in `Info::subtitles`.
    pub fn add_subtitle_file(&mut self, file: PathBuf) -> usize {
        #[cfg(windows)]
        self.spare.files.push(file.clone());
        let place = self.add_to_engine(file);
        #[cfg(windows)]
        if let Some(info) = &mut self.spare.known
            && self.spare.files.len() == place + 1
        {
            // The engine still looks at the video, whose own tracks all move by one.
            let track = Track::of_file(self.spare.files[place].clone());
            info.subtitles.insert(place, track);
            if let Some(chosen) = self.settings().subtitle.filter(|i| *i >= place) {
                self.set_engine_subtitle(Some(chosen + 1));
            }
        }
        place
    }

    fn add_to_engine(&mut self, file: PathBuf) -> usize {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.add_subtitle_file(file),
            #[cfg(windows)]
            EngineKind::Native(n) => n.add_subtitle_file(file),
        }
    }

    pub fn set_delays(&mut self, audio: f64, subtitle: f64) {
        let [audio, subtitle] = [audio, subtitle].map(sane_delay);
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_delays(audio, subtitle),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_delays(audio, subtitle),
        }
    }

    /// The size of the picture on the screen, in real pixels. Fine to call on every redraw.
    pub fn set_size(&mut self, size: [u32; 2]) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_size(size),
            #[cfg(windows)]
            EngineKind::Native(n) => n.set_size(size),
        }
    }

    #[cfg(test)]
    fn set_hardware(&mut self, on: bool) {
        match &mut self.kind {
            EngineKind::Legacy(l) => l.set_hardware(on),
            #[cfg(windows)]
            EngineKind::Native(_) => {}
        }
    }

    /// Subtitle text for the interface to draw. Empty when the subtitles are part of the picture.
    pub fn subtitles(&self) -> Vec<Line> {
        match &self.kind {
            EngineKind::Legacy(l) => l.subtitles(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.subtitles(),
        }
    }

    /// Set when the chosen subtitles cannot be read.
    pub fn subtitle_error(&self) -> Option<String> {
        match &self.kind {
            EngineKind::Legacy(l) => l.subtitle_error(),
            #[cfg(windows)]
            EngineKind::Native(n) => n.subtitle_error(),
        }
    }

    /// Reads back the current GPU frame into CPU BGRA bytes on demand (for Save Picture).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn snapshot(&self) -> Option<VideoFrame> {
        match &self.kind {
            EngineKind::Legacy(_) => None,
            #[cfg(windows)]
            EngineKind::Native(n) => n.snapshot(),
        }
    }

    #[cfg(test)]
    fn shared(&self) -> &Arc<Shared> {
        match &self.kind {
            EngineKind::Legacy(l) => &l.shared,
            #[cfg(windows)]
            EngineKind::Native(_) => unreachable!("legacy tests only"),
        }
    }
}

#[cfg(windows)]
impl Spare {
    fn legacy(&self, at: f64, settings: Settings) -> EngineKind {
        EngineKind::Legacy(Box::new(LegacyPlayback::open(
            self.ffmpeg.clone(),
            self.path.clone(),
            at,
            settings,
            Arc::clone(&self.repaint),
        )))
    }

    /// `None` when the other engine has to do it.
    fn native(&self, at: f64, settings: &Settings) -> Option<EngineKind> {
        if self.is_native_out {
            return None;
        }
        let native = native::NativePlayback::try_open(
            self.ffmpeg.clone(),
            self.path.clone(),
            at,
            settings.clone(),
            Arc::clone(&self.repaint),
            self.device.clone()?,
        )?;
        Some(EngineKind::Native(Box::new(native)))
    }
}

impl Track {
    fn of_file(file: PathBuf) -> Self {
        let name = file.file_name();
        Self {
            title: name.map(|name| name.to_string_lossy().into_owned()),
            file: Some(file),
            ..Default::default()
        }
    }
}

/// Where track `index` would be if all subtitle files came first, or else last.
pub fn place_of(tracks: &[Track], index: usize, files_first: bool) -> Option<usize> {
    let is_file = tracks.get(index)?.file.is_some();
    let (same, others): (Vec<_>, Vec<_>) =
        (tracks.iter().enumerate()).partition(|(_, t)| t.file.is_some() == is_file);
    let before = same.iter().filter(|(i, _)| *i < index).count();
    Some(
        before
            + if is_file == files_first {
                0
            } else {
                others.len()
            },
    )
}

impl Settings {
    fn sane(self) -> Self {
        Self {
            volume: self.volume.clamp(0.0, 2.0),
            speed: sane_speed(self.speed),
            ..self
        }
    }
}

fn sane(value: f64, range: std::ops::RangeInclusive<f64>, usual: f64) -> f64 {
    if value.is_finite() {
        value.clamp(*range.start(), *range.end())
    } else {
        usual
    }
}

fn sane_speed(speed: f64) -> f64 {
    sane(speed, 0.25..=4.0, 1.0)
}

fn sane_delay(delay: f64) -> f64 {
    sane(delay, -3600.0..=3600.0, 0.0)
}
