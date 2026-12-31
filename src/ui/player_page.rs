//! The player: a window that is all picture. What can be done with it comes with the mouse.
//!
//! The engine (`media::playback`) and all jobs that touch a disk run on other threads. Nothing in
//! here waits for them: each frame asks how far they are and draws that.
#[cfg(test)]
mod attack;
mod controls;
mod jobs;
mod keys;
mod list;
mod memory;
mod menus;
mod names;
mod playlist;
#[cfg(test)]
mod shots;
mod smoke;
#[cfg(test)]
mod tests;
mod view;

use super::media_parts::*;
use super::media_views::ThumbState;
use super::*;
use crate::i18n::{self, tr_message};
#[cfg(not(test))]
use crate::media::playback::Playback;
use crate::media::playback::{self, Info, Settings as PlaySettings, State, Track};
use crate::media::tracks::lang_matches;
use crate::media::{install::FfmpegPaths, language_display, trim};
use crate::video_layer::{self, VideoFrame};
use controls::Places;
use jobs::{Event, Jobs, Pick, SubtitleFile};
use keys::Act;
pub(crate) use memory::window_size;
use memory::{Memory, Subtitles};
use menus::MenuPage;
use names::Name;
use playlist::{Playlist, Repeat, file_name};
#[cfg(test)]
use tests::Playback;
use view::View;

/// How long the mouse has to rest before the controls go away, in seconds.
const HIDE_AFTER: f64 = 2.5;
/// Shorter waits are not worth a sign on the screen.
const WAIT_SIGN_AFTER: f64 = 0.4;
/// How long a note like "Volume 85%" stays.
const NOTE_SECS: f64 = 1.1;
const NOTE_FADE: f64 = 0.25;
/// How often the place in the video is written down while it plays.
const NOTE_PLACE_EVERY: f64 = 10.0;
/// Whoever did not answer whether to go on where they stopped may still want to, the next time.
const KEEP_OLD_PLACE: f64 = 60.0;

/// "0:02:00", always with hours, so two minutes never look like two seconds.
fn clock(secs: f64) -> String {
    trim::format_timestamp(secs.max(0.0).floor())
}

/// What the window needs between two runs of the interface.
pub(crate) struct NextPicture {
    /// `None` when it is still too early for another one.
    pub frame: Option<VideoFrame>,
    /// When to ask again.
    pub next: Instant,
}

/// One open file.
struct Session {
    path: PathBuf,
    name: String,
    /// `None` while another page is open, or FFmpeg is still missing.
    playback: Option<Playback>,
    /// What the engine starts with when it is opened (again).
    settings: PlaySettings,
    state: State,
    info: Option<Arc<Info>>,
    /// The engine was told about the tracks, after it found out what is in the file.
    tracks_ready: bool,
    /// Somebody chose the tracks of this video, so nothing else may.
    by_hand: bool,
    at: f64,
    frame: Option<VideoFrame>,
    waiting_since: Option<f64>,
    noted_at: f64,
    label: Name,
    /// The window has taken the shape of the picture.
    is_fitted: bool,
    /// Another tool works on the file. It is opened again when somebody goes on watching.
    is_lent: bool,
    /// Subtitle files that go with this video, and their languages.
    subtitle_files: Vec<SubtitleFile>,
    /// How many of them the engine has.
    subtitles_added: usize,
    /// A subtitle file that was dropped or picked is shown at once.
    show_last_subtitle: bool,
    repeat_from: Option<f64>,
    repeat_to: Option<f64>,
    cover: Option<egui::TextureHandle>,
    cover_asked: bool,
    /// Since when a picture in full size is awaited, to save it.
    saving_since: Option<f64>,
    /// Saved resume timestamp offered in a VLC-style top prompt while playback starts at 0:00.
    resume_offer: Option<(f64, f64)>,
    /// Nobody has said yet whether the place from the last time still counts.
    has_old_place: bool,
    /// What was last said about subtitles that cannot be shown.
    subtitle_error: Option<String>,
    /// When the next picture comes. The window shows it without running the interface again.
    next_picture: Option<Instant>,
    /// The place in the video from which on the interface looks different.
    redraw_at: f64,
    /// The subtitles that are on the screen.
    lines: Vec<playback::Line>,
}

impl Session {
    fn new(path: PathBuf, at: f64, settings: PlaySettings) -> Self {
        let label = Name::of(&path);
        Self {
            name: file_name(&path),
            path,
            playback: None,
            settings,
            state: State::Opening,
            info: None,
            tracks_ready: false,
            by_hand: false,
            at,
            frame: None,
            waiting_since: None,
            noted_at: at,
            label,
            is_fitted: false,
            is_lent: false,
            subtitle_files: Vec::new(),
            subtitles_added: 0,
            show_last_subtitle: false,
            repeat_from: None,
            repeat_to: None,
            cover: None,
            cover_asked: false,
            saving_since: None,
            resume_offer: None,
            has_old_place: false,
            subtitle_error: None,
            next_picture: None,
            redraw_at: f64::INFINITY,
            lines: Vec::new(),
        }
    }

    fn settings(&self) -> &PlaySettings {
        match &self.playback {
            Some(playback) => playback.settings(),
            None => &self.settings,
        }
    }

    fn length(&self) -> Option<f64> {
        let length = self.info.as_ref()?.duration?;
        (length.is_finite() && length > 0.0).then_some(length)
    }

    fn is_playing(&self) -> bool {
        matches!(self.state, State::Playing | State::Buffering)
            || (self.state == State::Opening && !self.settings().paused)
    }

    fn know_subtitles(&mut self, files: Vec<SubtitleFile>) {
        for file in files {
            if self.subtitle_files.iter().all(|f| f.path != file.path) {
                self.subtitle_files.push(file);
            }
        }
    }

    fn is_music(&self) -> bool {
        self.info.as_ref().is_some_and(|info| info.video.is_none())
    }

    fn start(&mut self, ffmpeg: FfmpegPaths, size: [u32; 2], ctx: &Context) {
        let repaint = ctx.clone();
        let mut settings = self.settings.clone();
        settings.size = size;
        // It is set again once the added files are known to the engine.
        settings.subtitle = None;
        #[cfg(not(test))]
        let playback = Playback::open_light(
            ffmpeg,
            self.path.clone(),
            self.at,
            settings,
            Arc::new(move || repaint.request_repaint()),
            #[cfg(windows)]
            video_layer::d3d11_device(ctx),
            #[cfg(not(windows))]
            crate::media::playback::SharedDevice::create(),
        );
        #[cfg(test)]
        let playback = Playback::open(
            ffmpeg,
            self.path.clone(),
            self.at,
            settings,
            Arc::new(move || repaint.request_repaint()),
        );
        self.playback = Some(playback);
        self.state = State::Opening;
        self.tracks_ready = false;
        self.subtitles_added = 0;
    }

    /// Gives back the file and everything that reads it. `start` goes on from here, paused.
    fn rest(&mut self) {
        if let Some(playback) = self.playback.take() {
            let subtitle = if self.tracks_ready {
                // `start` adds the files again, behind the tracks of the video.
                let chosen = playback.settings().subtitle;
                let tracks = playback.info().map_or(&[][..], |i| &i.subtitles);
                chosen.and_then(|i| playback::place_of(tracks, i, false))
            } else {
                self.settings.subtitle
            };
            self.settings = PlaySettings {
                subtitle,
                ..playback.settings().clone()
            };
        }
        self.settings.paused = true;
        self.waiting_since = None;
        self.saving_since = None;
        if self.is_playing() || self.state == State::Opening {
            self.state = State::Paused;
        }
    }

    /// Takes in what the engine did since the last frame. Returns true when the end was reached.
    fn poll(&mut self, now: f64, ctx: &Context) -> bool {
        let Some(playback) = &mut self.playback else {
            return false;
        };
        #[cfg(all(windows, not(test)))]
        playback.use_device(video_layer::d3d11_device(ctx));
        let was_playing = self.state != State::Ended && !playback.settings().paused;
        let tick = playback.poll();
        if let Some(frame) = tick.frame {
            self.frame = Some(frame);
        }
        self.state = playback.state();
        self.at = playback.position();
        self.redraw_at = f64::INFINITY;
        self.next_picture = None;
        if let Some(wait) = tick.next {
            if self.state == State::Playing && video_layer::is_direct(ctx) {
                self.next_picture = Some(Instant::now() + wait);
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        if playback.info() != self.info.as_deref() {
            self.info = playback.info().cloned().map(Arc::new);
        }
        if matches!(self.state, State::Opening | State::Buffering) {
            let since = *self.waiting_since.get_or_insert(now);
            let left = WAIT_SIGN_AFTER - (now - since);
            // After that the sign itself turns, which needs a few pictures per second.
            ctx.request_repaint_after(Duration::from_secs_f64(left.max(0.04)));
        } else {
            self.waiting_since = None;
        }
        was_playing && self.state == State::Ended
    }

    /// Goes on to the next picture without the interface. `None` when that has to run, because
    /// anything but the picture has changed.
    fn poll_picture(&mut self) -> Option<NextPicture> {
        self.next_picture.take()?;
        let playback = self.playback.as_mut()?;
        let tick = playback.poll();
        if let Some(frame) = &tick.frame {
            self.frame = Some(frame.clone());
        }
        let at = playback.position();
        let is_later = at > std::mem::replace(&mut self.at, at) - 0.25;
        let is_same = is_later
            && at < self.redraw_at.min(self.repeat_to.unwrap_or(f64::INFINITY))
            && (at - self.noted_at).abs() <= NOTE_PLACE_EVERY
            && self.saving_since.is_none()
            && self.state == playback.state()
            && playback.info() == self.info.as_deref()
            && playback.subtitle_error() == self.subtitle_error
            && playback.subtitles() == self.lines;
        let next = Instant::now() + tick.next.filter(|_| is_same)?;
        self.next_picture = Some(next);
        Some(NextPicture {
            frame: tick.frame,
            next,
        })
    }

    /// The size of the picture, once, as soon as it is known.
    fn new_shape(&mut self) -> Option<Vec2> {
        let video = self.info.as_ref()?.video.as_ref()?;
        let size = Vec2::new(video.width as f32, video.height as f32);
        let is_new = !std::mem::replace(&mut self.is_fitted, true);
        (is_new && size.x > 0. && size.y > 0.).then_some(size)
    }

    /// Repeats the part that begins at the first mark. It ends at the second one, or else with the
    /// video. Returns whether it went back.
    fn keep_in_part(&mut self) -> bool {
        let (Some(from), Some(playback)) = (self.repeat_from, &mut self.playback) else {
            return false;
        };
        let ended = self.state == State::Ended;
        // Whoever goes on further behind it wants to leave it.
        let is_over = |to: f64| self.at >= to && self.at < to + 5.0;
        if !ended && !self.repeat_to.is_some_and(is_over) {
            return false;
        }
        playback.repeat_from(from);
        if ended {
            playback.play();
        }
        self.at = from;
        self.state = playback.state();
        true
    }

    /// What is wrong with the chosen subtitles, once.
    fn new_subtitle_error(&mut self) -> Option<String> {
        let error = self.playback.as_ref()?.subtitle_error();
        if error == self.subtitle_error {
            return None;
        }
        self.subtitle_error.clone_from(&error);
        error
    }

    /// Tells the engine about subtitle files that turned up.
    fn add_subtitle_files(&mut self) {
        if let Some(playback) = &mut self.playback {
            for file in &self.subtitle_files[self.subtitles_added..] {
                let mut known = playback.info().into_iter().flat_map(|i| &i.subtitles);
                if known.all(|t| t.file.as_ref() != Some(&file.path)) {
                    playback.add_subtitle_file(file.path.clone());
                }
            }
            self.subtitles_added = self.subtitle_files.len();
        }
    }

    /// Picks the tracks: the ones chosen for this video, or else the languages that were chosen
    /// for the one before it.
    fn choose_tracks(&mut self, audio: Option<&str>, subtitles: &Subtitles) {
        self.add_subtitle_files();
        let first = !std::mem::replace(&mut self.tracks_ready, true);
        let Some(playback) = &mut self.playback else {
            return;
        };
        let Some(info) = playback.info() else { return };
        let count = info.subtitles.len();
        if self.by_hand {
            if std::mem::take(&mut self.show_last_subtitle) {
                playback.set_subtitle(count.checked_sub(1));
            } else if first {
                playback.set_subtitle(self.settings.subtitle.filter(|i| *i < count));
            }
            return;
        }
        let speaks = |t: &Track, wanted: &str| lang_matches(t.language.as_deref(), wanted);
        let usual = info.audio.iter().position(|t| t.is_default).unwrap_or(0);
        let now = playback.settings().audio.unwrap_or(usual);
        let audio = audio.and_then(|wanted| info.audio.iter().position(|t| speaks(t, wanted)));
        let audio = audio.filter(|i| *i != now);
        let files = &self.subtitle_files;
        let language = |t: &Track| match subtitle_file(files, t) {
            Some(file) => file.language.clone(),
            None => t.language.clone(),
        };
        let all = &info.subtitles;
        let subtitle = match subtitles {
            Subtitles::Off => None,
            Subtitles::On(wanted) if !wanted.is_empty() => {
                let speaks = |t: &Track| lang_matches(language(t).as_deref(), wanted);
                // "Signs & songs" is also in the right language, but it is not what was read.
                let full = all.iter().position(|t| speaks(t) && !t.is_forced);
                full.or_else(|| all.iter().position(speaks))
            }
            Subtitles::On(_) => (!all.is_empty()).then_some(0),
            // A subtitle file next to the video was put there to be read.
            Subtitles::Auto => all
                .iter()
                .position(|t| t.file.is_some())
                .or_else(|| all.iter().position(|t| t.is_default || t.is_forced)),
        };
        if audio.is_some() {
            playback.set_audio(audio);
        }
        if playback.settings().subtitle != subtitle {
            playback.set_subtitle(subtitle);
        }
    }
}

struct Note {
    text: String,
    since: f64,
    jump: Option<f64>,
}

/// The seek bar while it is held.
struct Seeking {
    at: f64,
    /// It was playing, so it goes on when the bar is let go.
    resume: bool,
    moved: bool,
}

/// Files that were sent right after each other.
#[derive(Default)]
struct Sent {
    files: Vec<PathBuf>,
    last: Option<Instant>,
    times: u32,
    /// How many of these times are in the list by now.
    known: u32,
}

#[derive(Default)]
pub(crate) struct Player {
    session: Option<Session>,
    list: Playlist,
    memory: Memory,
    /// Files that came before what the player remembers was read.
    early: Option<(Vec<PathBuf>, Pick)>,
    sent: Sent,
    jobs: Jobs,
    /// FFmpeg was tried with fewer rights, so the first video does not wait for that.
    is_prepared: bool,
    /// Why nothing opened, shown on the empty page.
    problem: Option<&'static str>,
    view: View,
    fullscreen: bool,
    /// Always on top, as asked for and as the window is now.
    on_top: [bool; 2],
    list_open: bool,
    shows_time_left: bool,
    note: Option<Note>,
    seeking: Option<Seeking>,
    wheel: f32,
    /// The mouse, and when it last moved.
    mouse: Option<Pos2>,
    mouse_moved: f64,
    menu: MenuPage,
    audio_tab: bool,
    dragged: Option<usize>,
    /// The entry the playlist was last scrolled to.
    list_shows: Option<usize>,
    /// There is no room for all buttons, so some are in the menu.
    is_small: bool,
    /// The picture area in real pixels, to open a file in the right size at once.
    pixels: [u32; 2],
    tour: smoke::Tour,
}

impl App {
    pub(super) fn on_player_page(&self) -> bool {
        self.page == Page::Home && self.home_tool == HomeTool::Player
    }

    /// The page has no margins and no background: the picture lies below the interface.
    pub(super) fn player_shows_picture(&self) -> bool {
        self.on_player_page() && self.player.session.is_some()
    }

    pub(super) fn player_is_fullscreen(&self) -> bool {
        self.player_shows_picture() && self.player.fullscreen
    }

    /// Plays files that came from outside. Windows starts Ars once for every file when several are
    /// opened together, so the ones that come right after each other are one list.
    pub(crate) fn play_sent_files(&mut self, files: Vec<PathBuf>, ctx: &Context) {
        const TOGETHER: Duration = Duration::from_millis(1500);
        let now = Instant::now();
        let sent = &mut self.player.sent;
        if sent.last.is_none_or(|last| now - last >= TOGETHER) {
            *sent = Sent::default();
        }
        sent.last = Some(now);
        sent.times += 1;
        sent.files.extend(files);
        let (files, pick) = (sent.files.clone(), Pick::Sent(sent.times));
        self.play(files, pick, ctx);
    }

    /// Plays files, or puts a subtitle file on the open video.
    pub(crate) fn play_files(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        self.play(paths, Pick::Play, ctx);
    }

    fn play(&mut self, paths: Vec<PathBuf>, pick: Pick, ctx: &Context) {
        if paths.is_empty() {
            return;
        }
        self.home_tool = HomeTool::Player;
        self.navigate(Page::Home, ctx);
        self.media.ensure_ffmpeg_checked(&self.data);
        if self.player.memory.is_loaded() {
            self.player.jobs.look_at(paths, pick, ctx);
        } else {
            self.player.early = Some((paths, pick));
        }
        ctx.request_repaint();
    }

    /// When the window should call `player_next_picture`.
    pub(crate) fn player_picture_due(&self) -> Option<Instant> {
        let session = self.player.session.as_ref()?;
        session.next_picture.filter(|_| self.on_player_page())
    }

    /// The next picture of the video, below an interface that stays as it is. `None` when the
    /// interface has to run.
    pub(crate) fn player_next_picture(&mut self) -> Option<NextPicture> {
        self.player.session.as_mut()?.poll_picture()
    }

    /// Runs every frame, whatever page is open.
    pub(super) fn player_tick(&mut self, ctx: &Context) {
        let visible = self.on_player_page();
        if visible && !self.player.memory.is_loaded() && !self.player.jobs.asked_to_load {
            let file = self.data.join("player.json");
            self.player.jobs.load(file, ctx);
        }
        while let Some(event) = self.player.jobs.next() {
            self.player_event(event, ctx);
        }
        if !visible {
            self.player_rest(ctx);
            return;
        }
        let [wanted, is] = &mut self.player.on_top;
        if *wanted != *is {
            *is = *wanted;
            send_on_top(*wanted, ctx);
        }
        let now = ctx.input(|i| i.time);
        let ffmpeg = self.media.ffmpeg_paths.clone();
        let player = &mut self.player;
        if let Some(ffmpeg) = &ffmpeg
            && !std::mem::replace(&mut player.is_prepared, true)
        {
            jobs::prepare(ffmpeg.clone());
        }
        let Some(session) = &mut player.session else {
            video_layer::keep_awake(false);
            return;
        };
        let failed = matches!(session.state, State::Failed(_));
        if session.playback.is_none()
            && !session.is_lent
            && !failed
            && player.pixels != [0; 2]
            && let Some(ffmpeg) = ffmpeg
        {
            session.start(ffmpeg, player.pixels, ctx);
        }
        let ended = session.poll(now, ctx);
        let shape = session.new_shape();
        if session.info.is_some()
            && (!session.tracks_ready || session.subtitles_added < session.subtitle_files.len())
        {
            let saved = &player.memory.saved;
            session.choose_tracks(saved.audio.as_deref(), &saved.subtitles);
        }
        let ended = !session.keep_in_part() && ended;
        let subtitle_error = session.new_subtitle_error();
        if (session.at - session.noted_at).abs() > NOTE_PLACE_EVERY {
            self.player_note_place();
        }
        if let Some(shape) = shape {
            self.player_fit_window(shape, ctx);
        }
        if let Some(text) = subtitle_error {
            self.player_say(tr_message(ctx, &text), ctx);
        }
        self.player_save_when_ready(now, ctx);
        if ended {
            self.player_ended(ctx);
        }
        let playing = self.player.session.as_ref().is_some_and(|s| {
            let moves = matches!(s.state, State::Playing | State::Buffering);
            moves && !s.is_music()
        });
        video_layer::keep_awake(playing);
    }

    /// Another page is open: the video waits, and its file is free for the other tools.
    fn player_rest(&mut self, ctx: &Context) {
        if self.player.fullscreen {
            self.player_fullscreen(false, ctx);
        }
        if std::mem::take(&mut self.player.on_top[1]) {
            send_on_top(false, ctx);
        }
        video_layer::keep_awake(false);
        self.player.seeking = None;
        let playback = self.player.session.as_ref().map(|s| &s.playback);
        if playback.is_some_and(Option::is_some) {
            self.player_note_place();
            if let Some(session) = &mut self.player.session {
                session.rest();
            }
        }
    }

    fn player_event(&mut self, event: Event, ctx: &Context) {
        match event {
            Event::Loaded(file, saved) => {
                self.player.memory.loaded(file, *saved);
                if let Some((files, pick)) = self.player.early.take() {
                    self.player.jobs.look_at(files, pick, ctx);
                }
            }
            Event::Picked(Pick::Play, files) if !files.is_empty() => self.play_files(files, ctx),
            Event::Picked(pick, files) if !files.is_empty() => {
                self.player.jobs.look_at(files, pick, ctx);
            }
            Event::Picked(..) => {}
            Event::Found(found, pick) => self.player_found(found, pick, ctx),
            Event::Neighbours(of, files) => self.player.list.surround(&of, files),
            Event::Subtitles(of, files) => {
                if let Some(session) = self.player.session.as_mut().filter(|s| s.path == of) {
                    session.know_subtitles(files);
                }
            }
            Event::PictureSaved(true) => self.player_say(tr(ctx, "Picture saved").into(), ctx),
            Event::PictureSaved(false) => {
                let text = tr(ctx, "The picture could not be saved.").to_owned();
                self.player_say(text, ctx);
            }
            Event::Cover(of, image) => {
                let session = self.player.session.as_mut().filter(|s| s.path == of);
                if let Some(session) = session.filter(|_| image.width > 0) {
                    let size = [image.width as usize, image.height as usize];
                    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, &image.rgba);
                    let options = egui::TextureOptions::LINEAR;
                    session.cover = Some(ctx.load_texture("player_cover", pixels, options));
                }
            }
        }
    }

    fn player_found(&mut self, found: jobs::Found, pick: Pick, ctx: &Context) {
        for path in &found.missing {
            self.player.memory.saved.recent.retain(|r| r.path != *path);
        }
        let subtitles: Vec<SubtitleFile> = found
            .subtitles
            .into_iter()
            .map(|path| SubtitleFile {
                path,
                language: None,
            })
            .collect();
        if let Some(session) = &mut self.player.session
            && !subtitles.is_empty()
            && (found.files.is_empty() || pick == Pick::Subtitles)
        {
            session.know_subtitles(subtitles);
            session.show_last_subtitle = true;
            session.by_hand = true;
            // Lets the next tick look at the tracks, also when the file was there already.
            session.subtitles_added = session.subtitles_added.min(session.subtitle_files.len());
            return;
        }
        if found.files.is_empty() {
            self.player.problem = Some(if found.missing.is_empty() {
                "There is nothing to play in there."
            } else {
                "This file is gone."
            });
            return;
        }
        if let Pick::Sent(times) = pick {
            let known = std::mem::replace(&mut self.player.sent.known, times);
            if known > times {
                // The answer to an earlier question came late.
                self.player.sent.known = known;
                return;
            }
            if known > 0 {
                self.player.list.replace_others(found.files);
                return;
            }
        }
        if pick == Pick::Add {
            self.player.list.add(found.files);
            return;
        }
        let first = found.first.unwrap_or_else(|| found.files[0].clone());
        self.player.list.set(found.files);
        self.player.list.begin_with(&first);
        if found.alone {
            self.player.jobs.find_neighbours(first.clone(), ctx);
        }
        self.player_open(first, ctx);
        if let Some(session) = &mut self.player.session {
            session.know_subtitles(subtitles);
        }
    }

    /// Opens a file of the playlist and plays it.
    fn player_open(&mut self, path: PathBuf, ctx: &Context) {
        self.player_note_place();
        let player = &mut self.player;
        let saved = &player.memory.saved;
        let at = saved.start_of(&path);
        let settings = PlaySettings {
            volume: saved.volume,
            muted: saved.muted,
            speed: saved.speed,
            ..Default::default()
        };
        player.problem = None;
        player.seeking = None;
        player.jobs.find_subtitles(path.clone(), ctx);
        let mut session = Session::new(path, 0.0, settings);
        if at > 0.0 {
            session.resume_offer = Some((at, ctx.input(|i| i.time)));
            session.has_old_place = true;
        }
        player.session = Some(session);
        // Say what it is called, for a moment.
        player.mouse_moved = ctx.input(|i| i.time);
        ctx.request_repaint();
    }

    fn player_go(&mut self, index: usize, ctx: &Context) {
        if let Some(path) = self.player.list.go(index) {
            self.player_open(path, ctx);
        }
    }

    pub(crate) fn stop_player(&mut self) {
        self.player.session = None;
    }

    fn player_close(&mut self, ctx: &Context) {
        self.player_note_place();
        self.player_fullscreen(false, ctx);
        self.player.session = None;
        self.player.list.clear();
        self.player.list_open = false;
    }

    fn player_ended(&mut self, ctx: &Context) {
        self.player_note_place();
        let saved = &self.player.memory.saved;
        let (repeat, shuffle) = (saved.repeat, saved.shuffle);
        if repeat == Repeat::One {
            self.player_replay();
        } else if let Some(next) = self.player.list.after(repeat, shuffle) {
            self.player_go(next, ctx);
        }
    }

    fn player_replay(&mut self) {
        let session = self.player.session.as_mut();
        if let Some(playback) = session.and_then(|s| s.playback.as_mut()) {
            playback.seek(0.0);
            playback.play();
        }
    }

    /// Notes where the video is, for the next time.
    fn player_note_place(&mut self) {
        let player = &mut self.player;
        if let Some(session) = &mut player.session
            && !matches!(session.state, State::Failed(_))
            && session.info.is_some()
        {
            let at = if session.state == State::Ended {
                0.0
            } else {
                session.at
            };
            let is_done = session.state == State::Ended;
            if session.has_old_place && session.at < KEEP_OLD_PLACE && !is_done {
                player.memory.save();
                return;
            }
            session.noted_at = session.at;
            let length = session.length();
            // Songs start from the beginning, long recordings go on where they stopped.
            let song = session.is_music() && length.is_none_or(|l| l < 900.0);
            let at = if song { 0.0 } else { at };
            player.memory.saved.note(&session.path, at, length);
        }
        player.memory.save();
    }

    /// Writes down everything the player remembers. Called when Ars closes.
    pub(crate) fn save_player(&mut self) {
        if self.is_player {
            let size = [self.settings.window_width, self.settings.window_height];
            self.player.memory.saved.window = Some(size);
        }
        self.player_note_place();
    }

    fn player_say(&mut self, text: String, ctx: &Context) {
        let since = ctx.input(|i| i.time);
        self.player.note = Some(Note {
            text,
            since,
            jump: None,
        });
        ctx.request_repaint();
    }

    fn player_say_jump(&mut self, secs: f64, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        let prev = self
            .player
            .note
            .as_ref()
            .filter(|n| now - n.since < NOTE_SECS + NOTE_FADE)
            .and_then(|n| n.jump)
            // Only stack consecutive jumps in the same direction; reversing resets instead of
            // summing to "0 s" while playback has moved in between.
            .filter(|p| p.signum() == secs.signum())
            .unwrap_or(0.0);
        let total = prev + secs;
        let text = tr(ctx, "{count} s").replace("{count}", &format!("{total:+.0}"));
        self.player.note = Some(Note {
            text,
            since: now,
            jump: Some(total),
        });
        ctx.request_repaint();
    }

    /// Gives the picture the shape of the video, so there is no empty room beside it.
    fn player_fit_window(&self, video: Vec2, ctx: &Context) {
        if !self.is_player || self.player.fullscreen {
            return;
        }
        let bar = Vec2::new(0., controls::WINDOW_BAR_H);
        let (now, normal, screen) = ctx.input(|i| {
            let v = i.viewport();
            let normal = v.maximized != Some(true) && v.fullscreen != Some(true);
            (i.content_rect().size() - bar, normal, v.monitor_size)
        });
        let shape = video.x / video.y;
        if !normal || (now.x / now.y - shape).abs() < 0.01 {
            return;
        }
        // About as big as before, never bigger than the screen.
        let most = screen.map_or(now * 1.5, |s| s / ctx.zoom_factor() * 0.92 - bar);
        let width = (now.x * now.y * shape).sqrt();
        let width = width.min(most.x).min(most.y * shape).max(480.);
        let size = Vec2::new(width, (width / shape).max(300.)) + bar;
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size.round()));
    }

    fn player_fullscreen(&mut self, on: bool, ctx: &Context) {
        let real_fs = ctx.input(|i| i.viewport().fullscreen) == Some(true);
        if self.player.fullscreen != on || (!on && real_fs) {
            self.player.fullscreen = on;
            self.player.mouse_moved = ctx.input(|i| i.time);
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
            ctx.request_repaint();
        }
    }

    /// Saves the picture that is on the screen. A video that stands still gives it in full size.
    fn player_save_picture(&mut self, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        let Some(session) = &mut self.player.session else {
            return;
        };
        let Some(frame) = &session.frame else { return };
        let full = session.info.as_ref().and_then(|i| i.video.as_ref());
        // One on the graphics card always has its full size.
        let small = frame.gpu.is_none() && full.is_some_and(|v| frame.width < v.width);
        if small && session.state == State::Paused && session.playback.is_some() {
            session.saving_since = Some(now);
            ctx.request_repaint();
            return;
        }
        self.player_save_now(ctx);
    }

    fn player_save_now(&mut self, ctx: &Context) {
        let Some(session) = &self.player.session else {
            return;
        };
        let frame = match &session.frame {
            Some(frame) if frame.gpu.is_some() => {
                session.playback.as_ref().and_then(Playback::snapshot)
            }
            frame => frame.clone(),
        };
        if let Some(frame) = frame {
            let (path, at) = (session.path.clone(), session.at);
            self.player.jobs.save_picture(frame, &path, at, ctx);
        } else {
            self.player_event(Event::PictureSaved(false), ctx);
        }
    }

    fn player_save_when_ready(&mut self, now: f64, ctx: &Context) {
        let Some(session) = &mut self.player.session else {
            return;
        };
        let Some(since) = session.saving_since else {
            return;
        };
        let video = session.info.as_ref().and_then(|i| i.video.as_ref());
        let width = video.map_or(0, |v| v.width);
        let ready = session.frame.as_ref().is_some_and(|f| f.width >= width);
        // The engine may have a good reason not to go that far. Then the small one has to do.
        if ready || now - since > 1.5 || session.state != State::Paused {
            session.saving_since = None;
            self.player_save_now(ctx);
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn player_act(&mut self, act: Act, ctx: &Context) {
        match act {
            Act::Fullscreen => {
                let on = !self.player.fullscreen;
                return self.player_fullscreen(on, ctx);
            }
            Act::LeaveFullscreen => return self.player_fullscreen(false, ctx),
            Act::Next | Act::Previous => {
                let saved = &self.player.memory.saved;
                let (repeat, shuffle) = (saved.repeat, saved.shuffle);
                let list = &mut self.player.list;
                let index = if act == Act::Next {
                    list.after(repeat, shuffle)
                } else {
                    list.before(repeat, shuffle)
                };
                if let Some(index) = index {
                    self.player_go(index, ctx);
                }
                return;
            }
            Act::SavePicture => return self.player_save_picture(ctx),
            _ => {}
        }
        let player = &mut self.player;
        let Some(session) = &mut player.session else {
            return;
        };
        if std::mem::take(&mut session.is_lent) {
            // Back from another tool: the next frame opens the file again.
            session.settings.paused = act != Act::Toggle;
            ctx.request_repaint();
            return;
        }
        let length = session.length();
        let Some(playback) = &mut session.playback else {
            return;
        };
        let ended = session.state == State::Ended;
        let paused = playback.settings().paused;
        let at = session.at;
        let mut go_to = |to: f64| {
            let to = to.clamp(0.0, length.unwrap_or(f64::MAX));
            playback.seek(to);
            if ended {
                playback.play();
            }
            session.at = to;
        };
        let mut say = None;
        match act {
            Act::Toggle if ended => go_to(0.0),
            Act::Toggle if paused => playback.play(),
            Act::Toggle => {
                playback.pause();
                self.player_note_place();
            }
            Act::Jump(secs) if length.is_some() => {
                go_to(at + secs);
                self.player_keep_settings();
                return self.player_say_jump(secs, ctx);
            }
            Act::Part(part) => {
                if let Some(length) = length {
                    go_to(length * part);
                    say = Some(clock(length * part));
                }
            }
            Act::Start => go_to(0.0),
            Act::End => {
                if let Some(length) = length {
                    // It stops there. Going on would open the next file at once.
                    go_to((length - 0.5).max(0.0));
                    playback.pause();
                }
            }
            Act::Step(forward) => playback.step(forward),
            Act::Louder(by) => {
                let steps = (f64::from(playback.settings().volume) * 20.0).round();
                let volume = steps / 20.0 + f64::from(by);
                let volume = (volume.clamp(0.0, 2.0) * 100.0).round() / 100.0;
                playback.set_volume(volume as f32, false);
                let percent = format!("{:.0}", volume * 100.0);
                say = Some(tr(ctx, "Volume {count}%").replace("{count}", &percent));
            }
            Act::Mute => {
                let (volume, muted) = (playback.settings().volume, playback.settings().muted);
                playback.set_volume(volume, !muted);
                let percent = format!("{:.0}", volume * 100.0);
                say = Some(if muted {
                    tr(ctx, "Volume {count}%").replace("{count}", &percent)
                } else {
                    tr(ctx, "Muted").to_owned()
                });
            }
            Act::Faster(_) | Act::Speed(_) => {
                let now = playback.settings().speed;
                let speed = match act {
                    Act::Faster(faster) => keys::next_speed(now, faster),
                    Act::Speed(speed) => speed,
                    _ => now,
                };
                playback.set_speed(speed);
                say = Some(tr(ctx, "Speed {count}x").replace("{count}", &speed.to_string()));
            }
            Act::NextAudio => {
                let count = session.info.as_ref().map_or(0, |i| i.audio.len());
                if count > 1 {
                    let now = audio_track(session).unwrap_or(0);
                    self.player_audio((now + 1) % count, ctx);
                }
                return;
            }
            Act::NextSubtitle => {
                let count = session.info.as_ref().map_or(0, |i| i.subtitles.len());
                let next = match session.settings().subtitle {
                    None => (count > 0).then_some(0),
                    Some(i) => (i + 1 < count).then_some(i + 1),
                };
                return self.player_subtitle(next, ctx);
            }
            Act::SubtitleTiming(by) | Act::AudioTiming(by) => {
                let of_audio = matches!(act, Act::AudioTiming(_));
                let settings = playback.settings();
                let (mut audio, mut subtitle) = (settings.audio_delay, settings.subtitle_delay);
                let delay = if of_audio { &mut audio } else { &mut subtitle };
                // Tenths, without the crumbs that adding them up leaves.
                let moved = ((*delay + by) * 10.0).round() / 10.0;
                *delay = if by == 0.0 { 0.0 } else { moved };
                let text = timing(delay.clamp(-60.0, 60.0));
                playback.set_delays(audio.clamp(-60.0, 60.0), subtitle.clamp(-60.0, 60.0));
                let what = if of_audio {
                    "Audio timing {count} s"
                } else {
                    "Subtitle timing {count} s"
                };
                say = Some(tr(ctx, what).replace("{count}", &text));
            }
            Act::RepeatPart => {
                let at = session.at;
                let text = match (session.repeat_from, session.repeat_to) {
                    // There is nothing to repeat behind the end.
                    (None, _) if session.length().is_some_and(|end| at > end - 1.0) => return,
                    (None, _) => {
                        session.repeat_from = Some(at);
                        "Repeat from {count}"
                    }
                    (Some(from), None) if at > from + 0.2 => {
                        session.repeat_to = Some(at);
                        "Repeat until {count}"
                    }
                    _ => {
                        session.repeat_from = None;
                        session.repeat_to = None;
                        "Repeat off"
                    }
                };
                say = Some(tr(ctx, text).replace("{count}", &clock(at)));
            }
            Act::StopRepeating => {
                session.repeat_from = None;
                session.repeat_to = None;
                say = Some(tr(ctx, "Repeat off").to_owned());
            }
            _ => {}
        }
        self.player_keep_settings();
        if let Some(text) = say {
            self.player_say(text, ctx);
        }
        ctx.request_repaint();
    }

    /// Volume, sound and speed are the same for the next video.
    fn player_keep_settings(&mut self) {
        let player = &mut self.player;
        if let Some(session) = &player.session {
            let settings = session.settings();
            let saved = &mut player.memory.saved;
            saved.volume = settings.volume;
            saved.muted = settings.muted;
            saved.speed = settings.speed;
        }
    }

    fn player_audio(&mut self, index: usize, ctx: &Context) {
        let Some(session) = &mut self.player.session else {
            return;
        };
        let Some(info) = session.info.clone() else {
            return;
        };
        let (Some(track), Some(playback)) = (info.audio.get(index), &mut session.playback) else {
            return;
        };
        playback.set_audio(Some(index));
        session.by_hand = true;
        self.player.memory.saved.audio = track.language.clone().filter(|l| !l.is_empty());
        let name = track_name(ctx, track, None, index);
        let text = tr(ctx, "Audio: {name}").replace("{name}", &name);
        self.player_say(text, ctx);
    }

    fn player_subtitle(&mut self, index: Option<usize>, ctx: &Context) {
        let Some(session) = &mut self.player.session else {
            return;
        };
        let info = session.info.clone();
        let track = index.and_then(|i| Some((i, info.as_ref()?.subtitles.get(i)?)));
        let Some(playback) = &mut session.playback else {
            return;
        };
        playback.set_subtitle(track.map(|(i, _)| i));
        session.by_hand = true;
        let text = if let Some((i, track)) = track {
            let file = subtitle_file(&session.subtitle_files, track);
            let language = file.map_or(&track.language, |f| &f.language).clone();
            let language = language.unwrap_or_default();
            self.player.memory.saved.subtitles = Subtitles::On(language);
            let name = track_name(ctx, track, file, i);
            tr(ctx, "Subtitles: {name}").replace("{name}", &name)
        } else {
            self.player.memory.saved.subtitles = Subtitles::Off;
            tr(ctx, "Subtitles off").to_owned()
        };
        self.player_say(text, ctx);
    }

    /// Hands the video over to another tool of Ars.
    fn player_open_in(&mut self, tool: HomeTool, ctx: &Context) {
        let Some(path) = self.player.session.as_ref().map(|s| s.path.clone()) else {
            return;
        };
        let flag = match tool {
            HomeTool::Rename => "--files",
            HomeTool::Remux => "--remux",
            HomeTool::Compress => "--compress",
            HomeTool::TrimJoin => "--trim",
            HomeTool::Crop => "--crop",
            HomeTool::Diagnose => "--diagnose",
            HomeTool::Recover => "--recover",
            HomeTool::Tracks => "--tracks",
            HomeTool::Player => return,
        };
        // The other tool may want to change the file, so nothing here may still have it open.
        self.player_rest(ctx);
        if let Some(session) = &mut self.player.session {
            session.is_lent = true;
        }
        crate::open_other_window(flag, vec![path]);
        ctx.request_repaint();
    }

    fn player_keys(&mut self, ctx: &Context) {
        // A text field, or a menu that Esc has to close first.
        if ctx.wants_keyboard_input() || egui::Popup::is_any_open(ctx) {
            return;
        }
        let mut acts = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|event| {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                let act = keys::act_for(*key, *modifiers, *repeat);
                let known = act.is_some();
                acts.extend(act);
                !known
            });
        });
        for act in acts {
            self.player_act(act, ctx);
        }
    }

    pub(super) fn player_ui(&mut self, ui: &mut Ui) {
        if self.player.session.is_none() {
            return self.player_empty(ui);
        }
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        // A click that closes a menu does nothing else.
        let menu_open = egui::Popup::is_any_open(&ctx);
        self.player_keys(&ctx);

        // On top of a video only this can be read, whatever the app looks like.
        let p = Self::palette_of(true);
        let page = ui.max_rect();
        let stage = if self.player.fullscreen {
            page
        } else {
            page.with_min_y(page.top() + controls::WINDOW_BAR_H)
        };
        let places = Places::new(page, self.player.list_open, self.player.fullscreen);
        let pixels = video_layer::pixel_size(&ctx, stage);
        // Only a graphics card makes pictures smaller for free.
        let pixels = if cfg!(windows) {
            screen_pixels(&ctx, pixels)
        } else {
            pixels
        };
        if std::mem::replace(&mut self.player.pixels, pixels) == [0; 2] {
            ctx.request_repaint();
        }

        let shown = self.player_controls_stay(&places, menu_open, now, &ctx);
        self.player_picture(ui, stage, menu_open, p);
        // The part of the picture that nothing is on top of.
        let mut free = stage;
        if shown {
            free = places.free.with_max_y(places.floor());
            free.max.x = places.list.map_or(free.right(), |list| list.left());
        }
        let strength = ctx.animate_bool_with_time(Id::new("player_controls"), shown, 0.16);
        if strength > 0. {
            let mut painter = ui.painter().clone();
            painter.multiply_opacity(strength);
            controls::shade(&painter, page, &places);
        }
        // The shade is for the controls, not for what is read.
        self.player_captions(ui, stage, free);
        self.player_state(ui, free, p);
        if strength > 0. {
            let mut on_top = ui.new_child(egui::UiBuilder::new().max_rect(page));
            on_top.multiply_opacity(strength);
            if let Some(list) = places.list {
                self.player_list(&mut on_top, list, p);
            }
            self.player_controls(&mut on_top, page, &places, p);
        }
        if !self.player.fullscreen {
            self.player_window_bar(ui, page, p);
        }
        self.player_resume_bar(ui, free, now);
        self.player_note(ui, free, now, p);
        let mouse = ctx.input(|i| i.pointer.latest_pos());
        if !shown && mouse.is_some_and(|mouse| stage.contains(mouse)) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
    }

    /// The controls go away when the mouse rests, unless somebody needs them.
    fn player_controls_stay(
        &mut self,
        places: &Places,
        menu_open: bool,
        now: f64,
        ctx: &Context,
    ) -> bool {
        let mouse = ctx.input(|i| i.pointer.latest_pos());
        let pressed = ctx.input(|i| i.pointer.any_down());
        if mouse != self.player.mouse || pressed {
            self.player.mouse = mouse;
            self.player.mouse_moved = now;
        }
        let stands = self.player.session.as_ref().is_some_and(|s| {
            matches!(s.state, State::Failed(_) | State::Ended | State::Paused) || s.is_music()
        });
        if menu_open
            || stands
            || self.player.seeking.is_some()
            || self.player.dragged.is_some()
            || mouse.is_some_and(|mouse| places.is_over_controls(mouse))
        {
            return true;
        }
        let left = HIDE_AFTER - (now - self.player.mouse_moved);
        if left > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        left > 0.0
    }

    fn player_picture(&mut self, ui: &mut Ui, stage: Rect, menu_open: bool, p: Palette) {
        let ctx = ui.ctx().clone();
        let resp = ui.interact(stage, Id::new("player_picture"), Sense::click_and_drag());
        let player = &mut self.player;
        let Some(session) = &mut player.session else {
            return;
        };
        let video = session.info.as_ref().and_then(|i| i.video.as_ref());
        let mut size = video.map(|v| Vec2::new(v.width as f32, v.height as f32));
        if size.is_none()
            && let Some(frame) = &session.frame
        {
            size = Some(Vec2::new(frame.width as f32, frame.height as f32));
        }
        let black = Color32::BLACK;
        let place = size.map(|size| {
            let ppp = ctx.pixels_per_point();
            let r = player.view.picture(stage, size);
            let snap = |v: f32| (v * ppp).round() / ppp;
            Rect::from_min_max(
                Pos2::new(snap(r.left()), snap(r.top())),
                Pos2::new(snap(r.right()), snap(r.bottom())),
            )
        });
        if let (Some(_place), Some(playback)) = (place, &mut session.playback) {
            let whole = session.saving_since.and(video).map(|v| [v.width, v.height]);
            let target = whole.unwrap_or(player.pixels);
            playback.set_size(target);
        }
        if let (Some(place), Some(frame)) = (place, session.frame.as_ref()) {
            // Nothing may be painted where the picture goes: it lies below the interface.
            let seen = place.intersect(stage);
            for edge in [
                stage.with_max_y(seen.top()),
                stage.with_min_y(seen.bottom()),
                seen.with_min_x(stage.left()).with_max_x(seen.left()),
                seen.with_max_x(stage.right()).with_min_x(seen.right()),
            ] {
                if edge.width() > 0. && edge.height() > 0. {
                    ui.painter().rect_filled(edge, 0., black);
                }
            }
            let mut canvas = ui.new_child(egui::UiBuilder::new().max_rect(stage));
            canvas.set_clip_rect(stage.intersect(ui.clip_rect()));
            video_layer::show(&canvas, place, frame);
        } else {
            ui.painter().rect_filled(stage, 0., black);
        }

        let zoomed = player.view.zoom > 1.0;
        if zoomed && let Some(size) = size {
            if resp.dragged() {
                player.view.move_by(resp.drag_delta(), stage, size);
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
        // The window can be moved by the picture, which is most of it.
        let moves_window = !zoomed && !player.fullscreen;
        let mut acts = Vec::new();
        if resp.clicked() && !menu_open {
            acts.push(Act::Toggle);
        }
        // The second click has undone what the first one did.
        if resp.double_clicked() {
            acts.push(Act::Fullscreen);
        }
        // Hovered is false when the mouse is on something that lies on the picture.
        if resp.hovered() && !menu_open {
            let (ctrl, wheel, zoom) = ctx.input(|i| {
                let wheel = i.smooth_scroll_delta.y;
                (i.modifiers.ctrl, wheel, i.zoom_delta())
            });
            if zoom != 1.0 {
                player.view.zoom_to(player.view.zoom * zoom);
            } else if !ctrl {
                acts.extend(wheel_steps(&mut player.wheel, wheel).map(Act::Louder));
            }
        }
        for act in acts {
            self.player_act(act, &ctx);
        }
        if moves_window && resp.drag_started_by(egui::PointerButton::Primary) {
            self.start_window_drag(&ctx);
        }
        self.player_context_menu(&resp, p);
    }

    fn player_captions(&mut self, ui: &Ui, area: Rect, free: Rect) {
        let Some(session) = &mut self.player.session else {
            return;
        };
        let lines = session.playback.as_ref().map(Playback::subtitles);
        session.lines = lines.unwrap_or_default();
        let lines = &session.lines;
        if lines.is_empty() {
            return;
        }
        let video = session.info.as_ref().and_then(|i| i.video.as_ref());
        let size = video.map_or(Vec2::ZERO, |v| Vec2::new(v.width as f32, v.height as f32));
        let place = if size == Vec2::ZERO {
            area
        } else {
            self.player.view.picture(area, size).intersect(area)
        };
        let place = Rect {
            max: Pos2::new(place.right().min(free.right()), place.bottom()),
            ..place
        };
        view::draw_subtitles(ui.painter(), ui.ctx(), place, lines, free.bottom());
    }

    /// What there is to say when no picture moves: opening, waiting, failed or music.
    fn player_state(&mut self, ui: &mut Ui, area: Rect, p: Palette) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let Some(session) = &self.player.session else {
            return;
        };
        let c = area.center();
        if session.is_music() && !matches!(session.state, State::Failed(_)) {
            self.player_music(ui, area, p);
            return;
        }
        match &session.state {
            State::Failed(text) => {
                let text = tr_message(&ctx, text);
                self.player_failed(ui, area, &text, p);
            }
            _ if session.playback.is_none() && self.media.ffmpeg_paths.is_none() => {
                // FFmpeg comes with Ars. This is the rare case that it has to be fetched first.
                if let Some((text, color)) = self.bar_note(&ctx, HomeTool::Player, p) {
                    ui.painter()
                        .text(c, Align2::CENTER_CENTER, text, semibold(13.5), color);
                }
                if self.media.ffmpeg_error.is_some() {
                    let place =
                        Rect::from_center_size(c + Vec2::new(0., 34.), Vec2::new(110., 32.));
                    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(place));
                    let label = tr(&ctx, "Try again");
                    if secondary_button(&mut place, label, Vec2::new(110., 32.), p, true).clicked()
                    {
                        self.start_ffmpeg_download(&ctx);
                    }
                }
            }
            _ if session
                .waiting_since
                .is_some_and(|since| now - since >= WAIT_SIGN_AFTER) =>
            {
                ui.painter()
                    .circle_filled(c, 24., Color32::from_black_alpha(120));
                icons::waiting(ui.painter(), c, 11., now, Color32::from_white_alpha(230));
            }
            _ => {}
        }
    }

    fn player_failed(&mut self, ui: &mut Ui, area: Rect, text: &str, p: Palette) {
        let ctx = ui.ctx().clone();
        let c = area.center();
        let width = (area.width() - 48.).clamp(160., 420.);
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), semibold(14.), p.text, width);
        job.halign = egui::Align::Center;
        let galley = ui.painter().layout_job(job);
        let saved = &self.player.memory.saved;
        let (_, more) = (self.player.list).has_neighbours(saved.repeat, saved.shuffle);
        let session = self.player.session.as_ref();
        let fixable = session.is_some_and(|s| jobs::other_tools_open(&s.path));
        let mut buttons = Vec::new();
        if more {
            buttons.push("Try next");
        }
        if fixable {
            buttons.push("Diagnose & Fix");
        }
        let sizes: Vec<Vec2> = buttons
            .iter()
            .map(|b| {
                let min = Vec2::new(96., 34.);
                squircle::button_size(ui.painter(), tr(&ctx, b), button_font(), min)
            })
            .collect();
        let gap = if buttons.is_empty() { 0. } else { 18. };
        let height = galley.size().y + gap + sizes.first().map_or(0., |s| s.y);
        let top = c.y - height * 0.5;
        let below = top + galley.size().y + gap;
        ui.painter().galley(Pos2::new(c.x, top), galley, p.text);
        let total = sizes.iter().map(|s| s.x).sum::<f32>() + 8. * sizes.len().max(1) as f32 - 8.;
        let mut x = c.x - total * 0.5;
        let mut clicked = None;
        for (i, (label, size)) in buttons.iter().zip(sizes).enumerate() {
            let place = Rect::from_min_size(Pos2::new(x, below), size);
            x = place.right() + 8.;
            let mut place = ui.new_child(egui::UiBuilder::new().max_rect(place));
            let resp = if i == 0 {
                primary_button(&mut place, tr(&ctx, label), size, p, true)
            } else {
                secondary_button(&mut place, tr(&ctx, label), size, p, true)
            };
            if resp.clicked() {
                clicked = Some(*label);
            }
        }
        match clicked {
            Some("Try next") => self.player_act(Act::Next, &ctx),
            Some(_) => self.player_open_in(HomeTool::Diagnose, &ctx),
            None => {}
        }
    }

    /// Music has no picture of its own: its cover, or a note, and what it is called.
    fn player_music(&mut self, ui: &Ui, area: Rect, p: Palette) {
        let ctx = ui.ctx().clone();
        let ffmpeg = self.media.ffmpeg_paths.clone();
        let player = &mut self.player;
        let Some(session) = &mut player.session else {
            return;
        };
        if !session.cover_asked
            && let Some(ffmpeg) = ffmpeg
        {
            session.cover_asked = true;
            player.jobs.find_cover(session.path.clone(), ffmpeg, &ctx);
        }
        let side = (area.height() - 90.)
            .min(area.width() - 60.)
            .clamp(56., 240.);
        let c = area.center() - Vec2::new(0., 18.);
        let square = Rect::from_center_size(c, Vec2::splat(side));
        let bottom = if let Some(cover) = &session.cover {
            let size = cover.size_vec2();
            let size = size * (side / size.x.max(size.y).max(1.));
            let place = Rect::from_center_size(c, size);
            egui::Image::from_texture((cover.id(), size))
                .corner_radius(8.)
                .paint_at(ui, place);
            place.bottom()
        } else {
            let line = Stroke::new(1.0_f32, p.line.gamma_multiply(0.65));
            squircle::paint_squircle(ui.painter(), square, 8., p.surface, line);
            icons::note(ui.painter(), c, side / 38., p.muted);
            square.bottom()
        };
        let name = i18n::display(&session.label.title);
        let font = semibold(14.);
        let width = (area.width() - 40.).max(60.);
        let galley = one_line(ui.painter(), &name, font, p.text, width);
        let at = Pos2::new(c.x - galley.size().x * 0.5, bottom + 16.);
        ui.painter().galley(at, galley, p.text);
    }

    /// "Volume 85%" and the like, for a moment, in the corner of the picture.
    /// Matches Ars's main window title bar in normal and maximized modes so they read as a
    /// real window, clearly distinct from zero-chrome edge-to-edge full screen.
    fn player_window_bar(&mut self, ui: &mut Ui, page: Rect, p: Palette) {
        let bar_h = controls::WINDOW_BAR_H;
        let ctx = ui.ctx().clone();
        let bar = Rect::from_min_max(page.min, Pos2::new(page.right(), page.top() + bar_h));
        let drag_w = (bar.width() - 132.).max(0.);
        let drag_rect = Rect::from_min_size(bar.min, Vec2::new(drag_w, bar_h));
        let painter = ui.painter();
        painter.rect_filled(bar, 0., p.title_bar);
        let logo_rect = Rect::from_min_size(
            Pos2::new((bar.left() + 14.).round(), (bar.center().y - 9.).round()),
            Vec2::splat(18.),
        );
        painter.image(
            self.logo.id(),
            logo_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        painter.text(
            Pos2::new(logo_rect.right() + 8., bar.center().y),
            Align2::LEFT_CENTER,
            PLAYER_NAME,
            semibold(13.),
            p.text,
        );
        let div_y = bar.bottom().round() - 0.5;
        painter.line_segment(
            [Pos2::new(bar.left(), div_y), Pos2::new(bar.right(), div_y)],
            Stroke::new(1_f32, p.line.gamma_multiply(0.55)),
        );
        let resp = ui.interact(
            drag_rect,
            Id::new("player_window_bar"),
            Sense::click_and_drag(),
        );
        if resp.double_clicked() {
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if resp.drag_started_by(egui::PointerButton::Primary) {
            self.start_window_drag(&ctx);
        }
        Self::window_buttons(ui, page.right_top(), bar_h, p);
    }

    /// Quiet smoked-glass prompt in the top-left corner asking whether to jump to the saved
    /// position while starting at 0:00. Matches `player_note` so it stays out of the way.
    fn player_resume_bar(&mut self, ui: &Ui, area: Rect, now: f64) {
        const SHOW_SECS: f64 = 12.0;
        let ctx = ui.ctx().clone();
        let Some((target, since)) = self.player.session.as_ref().and_then(|s| s.resume_offer)
        else {
            return;
        };
        let elapsed = now - since;
        if elapsed >= SHOW_SECS {
            if let Some(session) = &mut self.player.session {
                session.resume_offer = None;
            }
            return;
        }
        ctx.request_repaint_after(Duration::from_secs_f64((SHOW_SECS - elapsed).max(0.05)));
        let text = tr(&ctx, "Continue from {count}?").replace("{count}", &clock(target));
        let yes_label = tr(&ctx, "Continue");
        let label_g = ui.painter().layout_no_wrap(
            text,
            FontId::proportional(12.5),
            Color32::from_white_alpha(228),
        );
        let yes_g = ui
            .painter()
            .layout_no_wrap(yes_label.into(), semibold(12.), Color32::WHITE);
        let yes_w = yes_g.size().x + 18.;
        let close_w = 22.;
        let bar_h = 32.;
        let bar_w = (label_g.size().x + yes_w + close_w + 34.).min((area.width() - 28.).max(180.));
        let bar = Rect::from_min_size(
            Pos2::new(area.left() + 14., area.top() + 12.),
            Vec2::new(bar_w, bar_h),
        );
        let painter = ui.painter();
        squircle::paint_squircle_filled(
            painter,
            bar,
            6.5,
            Color32::from_rgba_unmultiplied(18, 18, 18, 224),
        );
        let close_r = Rect::from_center_size(
            Pos2::new(bar.right() - 16., bar.center().y),
            Vec2::splat(close_w),
        );
        let yes_r = Rect::from_min_max(
            Pos2::new(close_r.left() - 6. - yes_w, bar.center().y - 11.),
            Pos2::new(close_r.left() - 6., bar.center().y + 11.),
        );
        let text_room = (yes_r.left() - bar.left() - 20.).max(40.);
        paint_truncated_text(
            painter,
            Pos2::new(bar.left() + 12., bar.center().y),
            text_room,
            label_g.text(),
            FontId::proportional(12.5),
            Color32::from_white_alpha(228),
        );
        let yes_resp = ui.interact(yes_r, Id::new("player_resume_yes"), Sense::click());
        let yes_bg = if yes_resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            Color32::from_white_alpha(48)
        } else {
            Color32::from_white_alpha(26)
        };
        squircle::paint_squircle_filled(painter, yes_r, 5., yes_bg);
        painter.galley(yes_r.center() - yes_g.size() * 0.5, yes_g, Color32::WHITE);
        let close_resp = ui.interact(close_r, Id::new("player_resume_no"), Sense::click());
        if close_resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            squircle::paint_squircle_filled(painter, close_r, 5., Color32::from_white_alpha(22));
        }
        let x_col = if close_resp.hovered() {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(155)
        };
        icons::close(painter, close_r.center(), 4., 1.35, x_col);
        if (yes_resp.clicked() || close_resp.clicked())
            && let Some(session) = &mut self.player.session
        {
            session.resume_offer = None;
            session.has_old_place = false;
            if yes_resp.clicked() {
                session.at = target;
                if let Some(playback) = &mut session.playback {
                    playback.seek(target);
                    playback.play();
                }
            }
            ctx.request_repaint();
        }
    }

    fn player_note(&mut self, ui: &Ui, area: Rect, now: f64, p: Palette) {
        let Some(note) = &self.player.note else {
            return;
        };
        let age = now - note.since;
        if age >= NOTE_SECS + NOTE_FADE {
            self.player.note = None;
            return;
        }
        let opacity = (1.0 - (age - NOTE_SECS) / NOTE_FADE).clamp(0.0, 1.0) as f32;
        let next = if age < NOTE_SECS {
            NOTE_SECS - age
        } else {
            0.03
        };
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(next.max(0.001)));
        let mut painter = ui.painter().clone();
        painter.multiply_opacity(opacity);
        let most = (area.width() - 60.).max(60.);
        let galley = one_line(&painter, &note.text, semibold(12.5), p.text, most);
        let size = galley.size();
        let top_pad = if self
            .player
            .session
            .as_ref()
            .is_some_and(|s| s.resume_offer.is_some())
        {
            40.
        } else {
            0.
        };
        let place = Rect::from_min_size(
            area.min + Vec2::new(14., 12. + top_pad),
            size + Vec2::new(20., 12.),
        );
        squircle::paint_squircle_filled(&painter, place, 6.5, p.title_bar);
        painter.galley(place.center() - size * 0.5, galley, p.text);
    }

    /// Nothing is open: the last videos to go on with, or a place to drop one.
    fn player_empty(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let area = ui.available_rect_before_wrap();
        let note = match self.player.problem {
            Some(text) => Some((tr(&ctx, text).to_owned(), p.danger)),
            None => self.bar_note(&ctx, HomeTool::Player, p),
        };
        if self.player.memory.saved.recent.is_empty() {
            let clicked = drop_area(
                ui,
                area,
                Id::new(("player", "empty_drop")),
                icons::player_tool,
                "Drop a video here",
                true,
                p,
            );
            if clicked {
                self.player.jobs.ask(Pick::Play, self.native_window, &ctx);
            }
        } else {
            self.player_home(ui, area, p);
        }
        if let Some((text, color)) = note {
            let font = FontId::proportional(12.);
            let at = Pos2::new(area.center().x, area.bottom() - 16.);
            ui.painter()
                .text(at, Align2::CENTER_CENTER, text, font, color);
        }
    }

    /// What was watched before, to go on with it.
    fn player_home(&mut self, ui: &mut Ui, area: Rect, p: Palette) {
        let ctx = ui.ctx().clone();
        let compact = is_compact_ui(&ctx);
        let head = area.with_max_y(area.top() + if compact { 28. } else { 32. });
        let mut links = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(head)
                .layout(Layout::right_to_left(egui::Align::Center)),
        );
        links.spacing_mut().item_spacing.x = 4.;
        let mut link = |name: &str, label: &str| {
            let text = tr(links.ctx(), label);
            let resp = ghost_action(&mut links, &("player", name), text, true, p);
            (resp.clicked(), resp.rect.left())
        };
        let clear = link("clear", "Clear").0;
        let (mut pick, left) = link("files", "+ Files");
        let title = tr(&ctx, "Continue watching");
        let font = heading(if compact { 16. } else { 17. });
        let title = one_line(ui.painter(), title, font, p.text, left - head.left() - 8.);
        let at = Pos2::new(head.left(), head.center().y - title.size().y * 0.5);
        ui.painter().galley(at, title, p.text);
        let y = (head.bottom() + if compact { 6. } else { 8. }).round() + 0.5;
        let line = Stroke::new(1.0_f32, p.line.gamma_multiply(0.45));
        ui.painter().hline(area.x_range(), y, line);

        let body = Rect::from_min_max(
            Pos2::new(area.left() - 12., y + 8.),
            Pos2::new(area.right() + 12., area.bottom()),
        );
        let thumb = if compact {
            Vec2::new(64., 36.)
        } else {
            Vec2::new(80., 45.)
        };
        let row_h = thumb.y + 18.;
        let recent = &self.player.memory.saved.recent;
        let mut open = None;
        let mut wanted = Vec::new();
        let mut scroll = ui.new_child(egui::UiBuilder::new().max_rect(body));
        scroll.spacing_mut().item_spacing.y = 0.;
        egui::ScrollArea::vertical()
            .id_salt("player_home")
            .auto_shrink([false, false])
            .show_rows(&mut scroll, row_h, recent.len() + 1, |ui, rows| {
                for index in rows {
                    let size = Vec2::new(ui.available_width(), row_h);
                    let (row, _) = ui.allocate_exact_size(size, Sense::hover());
                    let row = row.shrink2(Vec2::new(0., 1.));
                    let Some(recent) = recent.get(index) else {
                        pick |= open_row(ui, row, thumb.x, p);
                        continue;
                    };
                    let picture = match self.media.thumbs.get(&recent.path) {
                        Some(ThumbState::Ready(picture)) => Some(picture),
                        Some(_) => None,
                        None => {
                            let length = (recent.length > 0.0).then_some(recent.length);
                            wanted.push((recent.path.clone(), length));
                            None
                        }
                    };
                    if recent_row(ui, row, thumb, index, recent, picture, p) {
                        open = Some(recent.path.clone());
                    }
                }
            });
        let has_ffmpeg = self.media.ffmpeg_paths.is_some();
        self.media.request_thumbs_batch(wanted, has_ffmpeg, &ctx);
        if clear {
            self.player.memory.saved.recent.clear();
            self.player.memory.save();
        }
        if pick {
            self.player.jobs.ask(Pick::Play, self.native_window, &ctx);
        }
        if let Some(path) = open {
            self.play_files(vec![path], &ctx);
        }
    }
}

/// A video on the start page, drawn like in the lists of the other tools.
struct Row<'a> {
    picture: Option<&'a egui::TextureHandle>,
    /// Both are ready to be drawn.
    title: &'a str,
    detail: &'a str,
    is_hovered: bool,
    /// Where the text has to end.
    right: f32,
}

impl Row<'_> {
    /// Returns true when not all of the title could be shown.
    fn paint(&self, ui: &Ui, place: Rect, thumb: Vec2, p: Palette) -> bool {
        let painter = ui.painter();
        if self.is_hovered {
            squircle::paint_squircle_filled(painter, place, 8., blend(p.text, p.input, 0.04));
        }
        let y = place.center().y;
        let c = Pos2::new(place.left() + 12. + thumb.x * 0.5, y);
        let thumb = Rect::from_center_size(c, thumb);
        paint_thumb(ui, thumb, self.picture, p, 5., true);
        let left = thumb.right() + 11.;
        let room = (self.right - left).max(20.);
        let (title, detail) = (self.title, self.detail);
        let (font, small) = (semibold(13.), FontId::proportional(11.5));
        if detail.is_empty() {
            return paint_truncated_text(painter, Pos2::new(left, y), room, title, font, p.text);
        }
        let at = Pos2::new(left, y + 9.);
        paint_truncated_text(painter, at, room, detail, small, p.muted);
        let at = Pos2::new(left, y - 8.);
        paint_truncated_text(painter, at, room, title, font, p.text)
    }
}

/// A video that was watched before: its picture, its name, and how much of it is left.
fn recent_row(
    ui: &Ui,
    row: Rect,
    thumb: Vec2,
    index: usize,
    recent: &memory::Recent,
    picture: Option<&egui::TextureHandle>,
    p: Palette,
) -> bool {
    const BAR_W: f32 = 72.;
    let ctx = ui.ctx();
    let resp = ui.interact(row, Id::new(("player_recent", index)), Sense::click());
    if resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let name = Name::of(&recent.path);
    i18n::load_fonts_for(ctx, &name.title);
    let mut detail = name.detail(ctx);
    if detail.is_empty()
        && let Some(folder) = recent.path.parent().and_then(Path::file_name)
    {
        let folder = folder.to_string_lossy();
        i18n::load_fonts_for(ctx, &folder);
        detail = i18n::display(&folder).into_owned();
    }
    let mut right = row.right() - 14.;
    let left = ((recent.length - recent.at) / 60.0).ceil();
    let started = recent.length > 0.0 && recent.at > 0.0;
    let state = if started {
        tr(ctx, "{count} min left").replace("{count}", &format!("{left:.0}"))
    } else if recent.length > 0.0 {
        clock(recent.length)
    } else {
        String::new()
    };
    let font = FontId::proportional(12.);
    let state = ui.painter().layout_no_wrap(state, font, p.muted);
    let y = row.center().y;
    let at = Pos2::new(right - state.size().x, y - state.size().y * 0.5);
    ui.painter().galley(at, state, p.muted);
    // Above each other, however long the text after them is.
    let end = (at.x - 14.).min(right - 84.);
    right = at.x - 16.;
    if started && row.width() > 420. {
        let bar = Rect::from_min_max(Pos2::new(end - BAR_W, y - 2.), Pos2::new(end, y + 2.));
        let part = (recent.at / recent.length).clamp(0.03, 1.0) as f32;
        progress_line(ui.painter(), bar, part, blend(p.text, p.bg, 0.15), p);
        right = bar.left() - 16.;
    }
    let shown = Row {
        picture,
        title: &name.heading(),
        detail: &detail,
        is_hovered: resp.hovered(),
        right,
    };
    let cut = shown.paint(ui, row, thumb, p);
    let clicked = resp.clicked();
    if cut {
        resp.on_hover_text(i18n::display(&file_name(&recent.path)));
    }
    clicked
}

/// The last row of the start page. Returns true when it was clicked.
fn open_row(ui: &Ui, row: Rect, thumb_w: f32, p: Palette) -> bool {
    let row = row.with_max_y(row.top() + 40.);
    let resp = ui.interact(row, Id::new("player_open_row"), Sense::click());
    let ink = if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), row, 8., blend(p.text, p.input, 0.04));
        p.text
    } else {
        p.muted
    };
    let y = row.center().y;
    icons::plus(
        ui.painter(),
        Pos2::new(row.left() + 12. + thumb_w * 0.5, y),
        ink,
    );
    let at = Pos2::new(row.left() + 12. + thumb_w + 11., y);
    let text = tr(ui.ctx(), "Open a video");
    paint_truncated_text(
        ui.painter(),
        at,
        row.right() - at.x - 12.,
        text,
        semibold(12.5),
        ink,
    );
    resp.clicked()
}

/// One step for every notch of the wheel. A touchpad sends many small moves that add up first.
fn wheel_steps(sum: &mut f32, moved: f32) -> Option<f32> {
    /// One notch, as the window passes it on.
    const NOTCH: f32 = 58.;
    if moved == 0. || (*sum > 0.) != (moved > 0.) {
        *sum = 0.;
    }
    *sum += moved;
    if sum.abs() < NOTCH * 0.6 {
        return None;
    }
    let steps = (*sum / NOTCH).round();
    let steps = if steps == 0. { sum.signum() } else { steps };
    *sum = 0.;
    Some(steps * 0.05)
}

fn send_on_top(on: bool, ctx: &Context) {
    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if on {
        egui::WindowLevel::AlwaysOnTop
    } else {
        egui::WindowLevel::Normal
    }));
}

/// The track that plays: the chosen one, or the one the file starts with.
fn audio_track(session: &Session) -> Option<usize> {
    let audio = &session.info.as_ref()?.audio;
    let usual = || audio.iter().position(|t| t.is_default);
    let track = session.settings().audio.or_else(usual).unwrap_or(0);
    (track < audio.len()).then_some(track)
}

fn subtitle_file<'a>(files: &'a [SubtitleFile], track: &Track) -> Option<&'a SubtitleFile> {
    let path = track.file.as_ref()?;
    files.iter().find(|f| f.path == *path)
}

/// Physical pixel size of the monitor showing this window, so resizing or toggling full screen
/// never changes the decoded size or restarts FFmpeg.
fn screen_pixels(ctx: &Context, fallback: [u32; 2]) -> [u32; 2] {
    let screen = ctx.input(|i| {
        let v = i.viewport();
        let native = i
            .raw
            .viewports
            .get(&i.raw.viewport_id)
            .and_then(|info| info.native_pixels_per_point)
            .unwrap_or_else(|| ctx.pixels_per_point() / ctx.zoom_factor().max(0.1));
        v.monitor_size.map(|s| s * native)
    });
    match screen {
        Some(s) if s.x >= 16.0 && s.y >= 16.0 => [s.x.round() as u32, s.y.round() as u32],
        _ => fallback,
    }
}

/// "+0.3", or "0.0" when nothing is moved.
fn timing(delay: f64) -> String {
    if delay.abs() < 0.05 {
        "0.0".into()
    } else {
        format!("{delay:+.1}")
    }
}

/// "English · Signs & songs", or "Track 2" when the file does not say.
fn track_name(ctx: &Context, track: &Track, file: Option<&SubtitleFile>, index: usize) -> String {
    let language = file.map_or(&track.language, |f| &f.language).as_deref();
    let language = language
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("und"))
        .map(|l| {
            let name = language_display(l);
            tr(ctx, &name).to_owned()
        });
    let title = track.title.as_deref().map(str::trim);
    let title = title.filter(|t| !t.is_empty()).map(|t| i18n::display(t));
    match (language, title) {
        // "English (Signs)" already says which language it is.
        (Some(language), Some(title)) if title.contains(&language) => title.into_owned(),
        (Some(language), Some(title)) => format!("{language} · {title}"),
        (Some(language), None) => language,
        (None, Some(title)) => title.into_owned(),
        (None, None) => tr(ctx, "Track {count}").replace("{count}", &(index + 1).to_string()),
    }
}
