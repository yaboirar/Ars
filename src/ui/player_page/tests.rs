use super::jobs::Found;
use super::keys::{SPEEDS, act_for, next_speed};
use super::memory::{Recent, Saved};
use super::view::Shape;
use super::*;
use crate::media::playback::{Chapter, Line, Repaint, Run, Tick, VideoInfo};
use egui::Key;

/// Stands in for the engine: it does at once what the real one takes a moment for, and time only
/// moves when a test says so. The name of the file decides what is in it.
pub(super) struct Playback {
    settings: PlaySettings,
    pub info: Info,
    pub at: f64,
    failed: bool,
    new_frame: bool,
}

const LENGTH: f64 = 7200.0;

impl Playback {
    pub fn open(
        _ffmpeg: FfmpegPaths,
        path: PathBuf,
        start: f64,
        settings: PlaySettings,
        _repaint: Repaint,
    ) -> Self {
        let name = file_name(&path);
        let track = |language: &str, codec: &str| Track {
            codec: codec.into(),
            language: Some(language.into()),
            ..Default::default()
        };
        Self {
            settings,
            info: Info {
                duration: Some(LENGTH),
                video: (!name.contains("music")).then(|| VideoInfo {
                    width: 1920,
                    height: 1080,
                    ..Default::default()
                }),
                audio: vec![track("jpn", "flac"), track("eng", "aac")],
                subtitles: vec![track("eng", "ass"), track("spa", "subrip")],
                chapters: (0..3)
                    .map(|i| Chapter {
                        start: f64::from(i) * 2000.0,
                        title: Some(format!("Part {}", i + 1)),
                    })
                    .collect(),
            },
            at: start,
            failed: name.contains("broken"),
            new_frame: true,
        }
    }
    pub fn state(&self) -> State {
        if self.failed {
            State::Failed(crate::media::CANNOT_OPEN.into())
        } else if self.at >= LENGTH {
            State::Ended
        } else if self.settings.paused {
            State::Paused
        } else {
            State::Playing
        }
    }
    pub fn info(&self) -> Option<&Info> {
        (!self.failed).then_some(&self.info)
    }
    pub fn settings(&self) -> &PlaySettings {
        &self.settings
    }
    pub fn snapshot(&self) -> Option<VideoFrame> {
        None
    }
    pub fn position(&self) -> f64 {
        self.at
    }
    pub fn poll(&mut self) -> Tick {
        let shows = !self.failed && self.info.video.is_some();
        let frame = (std::mem::take(&mut self.new_frame) && shows).then(|| {
            let [width, height] = [640_u32, 360];
            // Bright at the top and dark at the bottom, like many pictures are.
            let pixel = |i: u32| {
                let (x, y) = (i % width, i / width);
                let light = 235 - y * 200 / height;
                let band = if (x / 64 + y / 60) % 2 == 0 { 12 } else { 0 };
                [light, light * 3 / 4 + band, light / 2 + x / 8, 255].map(|v| v.min(255) as u8)
            };
            VideoFrame {
                id: 1,
                width,
                height,
                pixels: Arc::new((0..width * height).flat_map(pixel).collect()),
                gpu: None,
            }
        });
        let next = (self.state() == State::Playing).then_some(Duration::from_millis(16));
        Tick { frame, next }
    }
    pub fn play(&mut self) {
        self.settings.paused = false;
    }
    pub fn pause(&mut self) {
        self.settings.paused = true;
    }
    pub fn seek(&mut self, to: f64) {
        self.at = to.clamp(0.0, LENGTH);
    }
    pub fn repeat_from(&mut self, from: f64) {
        self.seek(from);
    }
    pub fn step(&mut self, forward: bool) {
        self.pause();
        self.at += if forward { 0.04 } else { -0.04 };
    }
    pub fn set_volume(&mut self, volume: f32, muted: bool) {
        self.settings.volume = volume;
        self.settings.muted = muted;
    }
    pub fn set_speed(&mut self, speed: f64) {
        self.settings.speed = speed;
    }
    pub fn set_audio(&mut self, track: Option<usize>) {
        self.settings.audio = track;
    }
    pub fn set_subtitle(&mut self, track: Option<usize>) {
        self.settings.subtitle = track;
    }
    pub fn add_subtitle_file(&mut self, file: PathBuf) -> usize {
        self.info.subtitles.push(Track {
            file: Some(file),
            ..Default::default()
        });
        self.info.subtitles.len() - 1
    }
    pub fn set_delays(&mut self, audio: f64, subtitle: f64) {
        self.settings.audio_delay = audio;
        self.settings.subtitle_delay = subtitle;
    }
    pub fn set_size(&mut self, size: [u32; 2]) {
        self.settings.size = size;
    }
    pub fn subtitle_error(&self) -> Option<String> {
        None
    }
    pub fn subtitles(&self) -> Vec<Line> {
        let runs = vec![Run {
            text: "We should be there\nbefore the sun sets.".into(),
            ..Run::default()
        }];
        let line = Line {
            runs,
            align: 2,
            at: None,
        };
        self.settings.subtitle.map(|_| line).into_iter().collect()
    }
}

/// The whole app with a folder of its own, on the player page.
pub(super) struct Stage {
    pub ctx: Context,
    pub app: App,
    root: PathBuf,
    pub size: Vec2,
    pub scale: f32,
    pub time: f64,
}

impl Stage {
    fn new(name: &str) -> Self {
        let mut stage = Self::start(name);
        stage.settle();
        stage
    }

    /// Before the first frame.
    pub fn start(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("ars-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(root.join("app")));
        // Its folder is used, its tour through the pages is not.
        app.smoke = None;
        app.home_tool = HomeTool::Player;
        app.media.ffmpeg_checked = true;
        app.media.ffmpeg_paths = Some(FfmpegPaths {
            ffmpeg: "missing".into(),
            ffprobe: "missing".into(),
        });
        let size = Vec2::new(1080., 740.);
        Self {
            ctx,
            app,
            root,
            size,
            scale: 1.,
            time: 0.,
        }
    }

    pub fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.02;
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        window.native_pixels_per_point = Some(self.scale);
        let app = &mut self.app;
        self.ctx.run(input, |ctx| app.update_ui(ctx))
    }

    /// Runs until everything that was started on another thread is back.
    fn settle(&mut self) {
        for _ in 0..500 {
            let _ = self.frame(vec![]);
            if self.app.player.jobs.running == 0 {
                let _ = self.frame(vec![]);
                let _ = self.frame(vec![]);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("a job never came back");
    }

    pub fn files(&self, names: &[&str]) -> Vec<PathBuf> {
        let folder = self.root.join("videos");
        std::fs::create_dir_all(&folder).unwrap();
        let path = |name: &&str| folder.join(name);
        for name in names {
            std::fs::write(path(name), b"x").unwrap();
        }
        names.iter().map(path).collect()
    }

    fn play(&mut self, names: &[&str]) {
        let files = self.files(names);
        self.app.play_files(files, &self.ctx.clone());
        self.settle();
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            let _ = self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
    }

    fn press(&mut self, key: Key) {
        self.key(key, Modifiers::NONE);
    }

    fn button(&mut self, pos: Pos2, button: egui::PointerButton, pressed: bool) {
        let _ = self.frame(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }

    fn click(&mut self, pos: Pos2) {
        for pressed in [true, false] {
            self.button(pos, egui::PointerButton::Primary, pressed);
        }
    }

    fn click_id(&mut self, id: impl std::hash::Hash) {
        let rect = self.rect(id);
        self.click(rect.center());
    }

    pub fn rect(&mut self, id: impl std::hash::Hash) -> Rect {
        // What is asked for is one frame old.
        let _ = self.frame(vec![]);
        let _ = self.frame(vec![]);
        let found = self.ctx.read_response(Id::new(id));
        found.expect("nothing with this id is on the page").rect
    }

    fn has(&mut self, id: &str) -> bool {
        // Long enough for what fades away.
        for _ in 0..12 {
            let _ = self.frame(vec![]);
        }
        self.ctx.read_response(Id::new(id)).is_some()
    }

    fn session(&self) -> &Session {
        self.app.player.session.as_ref().expect("a video is open")
    }

    pub fn engine(&mut self) -> &mut Playback {
        let session = self.app.player.session.as_mut().unwrap();
        session.playback.as_mut().expect("the engine runs")
    }

    fn set(&mut self) -> PlaySettings {
        self.engine().settings().clone()
    }

    fn texts(&mut self) -> Vec<(String, Rect)> {
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    let place = t.galley.rect.translate(t.pos.to_vec2());
                    out.push((t.galley.job.text.clone(), place));
                }
                egui::Shape::Vec(all) => all.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for shape in self.frame(vec![]).shapes {
            walk(&shape.shape, &mut out);
        }
        out
    }

    fn shows(&mut self, text: &str) -> bool {
        self.texts().iter().any(|(t, _)| t == text)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.app.player = Player::default();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn the_keyboard_does_what_the_list_of_shortcuts_says() {
    let mut s = Stage::new("keys");
    s.play(&["a.mkv"]);
    assert!(!s.set().paused);
    s.press(Key::Space);
    assert!(s.set().paused);
    s.press(Key::K);
    assert!(!s.set().paused);
    s.engine().at = 1000.0;
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    for (key, modifiers, to) in [
        (Key::ArrowRight, Modifiers::NONE, 1005.0),
        (Key::ArrowLeft, Modifiers::NONE, 1000.0),
        (Key::ArrowRight, ctrl, 1060.0),
        (Key::ArrowLeft, ctrl, 1000.0),
        (Key::L, Modifiers::NONE, 1010.0),
        (Key::J, Modifiers::NONE, 1000.0),
        (Key::Num5, Modifiers::NONE, 3600.0),
        (Key::Num0, Modifiers::NONE, 0.0),
        (Key::End, Modifiers::NONE, 7199.5),
        (Key::Home, Modifiers::NONE, 0.0),
        // Never before the start.
        (Key::ArrowLeft, Modifiers::NONE, 0.0),
    ] {
        s.key(key, modifiers);
        assert_eq!(s.engine().at, to, "{key:?}");
    }
    // Let the clamped ArrowLeft toast fade before testing stacked jumps.
    s.time += NOTE_SECS + NOTE_FADE + 0.1;
    let _ = s.frame(vec![]);
    s.press(Key::ArrowRight);
    assert!(s.shows("+5 s"));
    s.press(Key::ArrowRight);
    assert!(s.shows("+10 s"));
    s.press(Key::ArrowRight);
    assert!(s.shows("+15 s"));
    // Reversing direction resets cleanly instead of subtracting or showing "0 s".
    s.press(Key::ArrowLeft);
    assert!(s.shows("-5 s") && !s.shows("+10 s"));
    s.press(Key::ArrowLeft);
    assert!(s.shows("-10 s"));
    s.press(Key::ArrowLeft);
    assert!(s.shows("-15 s"));
    s.press(Key::ArrowRight);
    assert!(s.shows("+5 s") && !s.shows("0 s"));
    s.time += NOTE_SECS + NOTE_FADE + 0.1;
    let _ = s.frame(vec![]);
    s.press(Key::Period);
    assert!(s.set().paused && s.engine().at > 0.0);
    s.press(Key::ArrowDown);
    s.press(Key::ArrowDown);
    assert!((s.set().volume - 0.9).abs() < 1e-6);
    assert!(s.shows("Volume 90%"));
    s.press(Key::M);
    assert!(s.set().muted && s.shows("Muted"));
    s.press(Key::ArrowUp);
    assert!(!s.set().muted && (s.set().volume - 0.95).abs() < 1e-6);
    s.press(Key::CloseBracket);
    assert_eq!(s.set().speed, 1.25);
    assert!(s.shows("Speed 1.25x"));
    s.press(Key::OpenBracket);
    s.press(Key::OpenBracket);
    assert_eq!(s.set().speed, 0.75);
    s.press(Key::Backspace);
    assert_eq!(s.set().speed, 1.0);
    for expected in [Some(0), Some(1), None] {
        s.press(Key::V);
        assert_eq!(s.set().subtitle, expected);
    }
    s.press(Key::B);
    assert_eq!(s.set().audio, Some(1));
    for _ in 0..3 {
        s.press(Key::H);
    }
    assert_eq!(s.set().subtitle_delay, 0.3);
    s.press(Key::G);
    assert_eq!(s.set().subtitle_delay, 0.2);
    // The same keys do nothing on another page.
    s.app.home_tool = HomeTool::Remux;
    let _ = s.frame(vec![]);
    s.press(Key::Space);
    s.press(Key::M);
    assert!(s.session().playback.is_none() && !s.session().settings.muted);
}

#[test]
fn keys_are_left_alone_while_somebody_types() {
    let mut s = Stage::new("typing");
    s.play(&["a.mkv"]);
    s.ctx
        .memory_mut(|m| m.request_focus(Id::new("some text field")));
    let output = s.ctx.clone();
    assert!(output.wants_keyboard_input());
    s.app.player_keys(&output);
    assert!(!s.set().paused);
    for key in [Key::Space, Key::M, Key::F] {
        assert_eq!(act_for(key, Modifiers::ALT, false), None);
        assert_eq!(act_for(key, Modifiers::CTRL, false), None);
        assert_eq!(act_for(key, Modifiers::NONE, true), None, "held {key:?}");
    }
    assert!(act_for(Key::ArrowUp, Modifiers::NONE, true).is_some());
}

#[test]
fn speeds_go_up_and_down_and_stop_at_the_ends() {
    let mut speed = SPEEDS[0];
    for expected in &SPEEDS[1..] {
        speed = next_speed(speed, true);
        assert_eq!(speed, *expected);
    }
    assert_eq!(next_speed(speed, true), 4.0);
    assert_eq!(next_speed(0.25, false), 0.25);
    assert_eq!(next_speed(1.1, false), 1.0);
}

#[test]
fn a_click_pauses_and_a_double_click_fills_the_screen() {
    let mut s = Stage::new("clicks");
    s.play(&["a.mkv"]);
    let middle = s.rect("player_picture").center();
    s.click(middle);
    assert!(s.set().paused);
    s.time += 1.0;
    s.click(middle);
    assert!(!s.set().paused);
    s.time += 1.0;
    s.click(middle);
    s.click(middle);
    assert!(s.app.player.fullscreen && !s.set().paused);
    assert_eq!(s.rect("player_picture").size(), s.size);
    assert!(!s.has("sidebar_collapse_btn"));
    s.press(Key::Escape);
    assert!(!s.app.player.fullscreen);
    assert!(s.has("player_window_bar"));
    // Full screen hides the window bar completely; exiting brings it right back.
    s.press(Key::F);
    assert!(s.app.player.fullscreen);
    assert!(!s.has("player_window_bar"));
    s.press(Key::Escape);
    assert!(!s.app.player.fullscreen && s.has("player_window_bar"));
    // A click that only closes a menu does not pause.
    s.time += 1.0;
    let _ = s.frame(vec![]);
    s.click_id("player_more");
    let _ = s.frame(vec![]);
    assert!(egui::Popup::is_any_open(&s.ctx));
    let corner = s.rect("player_picture").min + Vec2::splat(20.);
    s.click(corner);
    assert!(!egui::Popup::is_any_open(&s.ctx) && !s.set().paused);
}

#[test]
fn in_full_screen_the_controls_go_away_and_come_back() {
    let mut s = Stage::new("hide");
    s.play(&["a.mkv", "b.mkv"]);
    s.press(Key::F);
    assert_eq!(s.rect("player_picture").size(), s.size);
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(500., 300.))]);
    assert!(s.has("player_play"));
    s.time += HIDE_AFTER + 0.1;
    let output = s.frame(vec![]);
    let _ = s.frame(vec![]);
    assert!(!s.has("player_play"));
    assert_eq!(output.platform_output.cursor_icon, egui::CursorIcon::None);
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(510., 300.))]);
    let _ = s.frame(vec![]);
    assert!(s.has("player_play"));
    // They stay while the mouse is on them.
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(700., 680.))]);
    s.time += 60.;
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    assert!(s.has("player_play"));
    // And while the video stands still.
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(500., 300.))]);
    s.press(Key::Space);
    s.time += 60.;
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    assert!(s.has("player_play"));
    // In a window it is the same.
    s.press(Key::Space);
    s.press(Key::Escape);
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(505., 300.))]);
    assert!(s.has("player_play") && s.has("player_seek"));
    s.time += 60.;
    let _ = s.frame(vec![]);
    assert!(!s.has("player_play") && !s.has("player_seek"));
    assert!(s.has("player_window_bar"));
    // Below the window, the mouse is not on them.
    let below = Pos2::new(505., s.size.y + 40.);
    let _ = s.frame(vec![egui::Event::PointerMoved(below)]);
    s.time += 60.;
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    assert!(!s.has("player_play"));
}

#[test]
fn standing_still_costs_nothing() {
    let mut s = Stage::new("idle");
    s.play(&["a.mkv"]);
    s.press(Key::Space);
    s.time += 5.;
    for _ in 0..3 {
        let _ = s.frame(vec![]);
    }
    let output = s.frame(vec![]);
    let wait = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    assert!(wait > Duration::from_secs(60), "repaints after {wait:?}");
}

#[test]
fn leaving_the_page_frees_the_file_and_coming_back_goes_on() {
    let mut s = Stage::new("leave");
    s.play(&["a.mkv"]);
    s.press(Key::V);
    s.engine().at = 1234.0;
    s.press(Key::F);
    s.app.navigate(Page::Settings, &s.ctx.clone());
    let _ = s.frame(vec![]);
    assert!(s.session().playback.is_none());
    assert!(!s.app.player.fullscreen);
    s.app.navigate(Page::Home, &s.ctx.clone());
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    let set = s.set();
    assert!(set.paused && set.subtitle == Some(0));
    assert_eq!(s.engine().at, 1234.0);
}

#[test]
fn a_season_plays_on_by_itself_in_the_same_languages() {
    let mut s = Stage::new("season");
    s.files(&["E10.mkv", "E2.mkv", "E1.mkv", "E2.en.srt"]);
    s.play(&["E1.mkv"]);
    let names = |s: &Stage| -> Vec<String> {
        s.app
            .player
            .list
            .items()
            .iter()
            .map(|i| i.name.clone())
            .collect()
    };
    assert_eq!(names(&s), ["E1.mkv", "E2.mkv", "E10.mkv"]);
    s.press(Key::B);
    s.press(Key::V);
    s.press(Key::V);
    assert_eq!((s.set().audio, s.set().subtitle), (Some(1), Some(1)));
    s.engine().at = LENGTH;
    s.settle();
    assert_eq!(s.session().name, "E2.mkv");
    assert_eq!((s.set().audio, s.set().subtitle), (Some(1), Some(1)));
    assert!(!s.set().paused);
    // The last one stops, and can be played again.
    s.press(Key::N);
    s.settle();
    assert_eq!(s.session().name, "E10.mkv");
    s.engine().at = LENGTH;
    s.settle();
    assert_eq!(s.session().state, State::Ended);
    s.click_id("player_play");
    let _ = s.frame(vec![]);
    assert_eq!(
        (s.engine().at, s.session().state.clone()),
        (0.0, State::Playing)
    );
    s.press(Key::P);
    s.settle();
    assert_eq!(s.session().name, "E2.mkv");
    // What was watched to the end starts again from the beginning.
    assert_eq!(s.engine().at, 0.0);
}

#[test]
fn a_subtitle_file_beside_the_video_or_dropped_on_it_is_shown() {
    let mut s = Stage::new("subtitles");
    s.files(&["film.srt", "other.ass"]);
    s.play(&["film.mkv"]);
    assert_eq!(s.set().subtitle, Some(2));
    let other = s.files(&["other.ass"]);
    s.app.play_files(other, &s.ctx.clone());
    s.settle();
    assert_eq!(s.set().subtitle, Some(3));
    assert_eq!(s.session().name, "film.mkv");
    s.click_id("player_tracks");
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    for text in [
        "English",
        "Spanish",
        "Subtitle file",
        "Off",
        "Add subtitle file",
    ] {
        assert!(s.shows(text), "{text}");
    }
}

#[test]
fn a_video_goes_on_where_it_stopped_unless_that_is_off() {
    let mut s = Stage::new("resume");
    s.play(&["a.mkv"]);
    s.engine().at = 2530.0;
    let _ = s.frame(vec![]);
    let ctx = s.ctx.clone();
    s.app.player_close(&ctx);
    let _ = s.frame(vec![]);
    assert!(s.shows("78 min left"));
    s.click_id(("player_recent", 0));
    s.settle();
    assert_eq!(s.engine().at, 0.0);
    assert!(s.shows("Continue from 0:42:10?"));
    s.click_id("player_resume_yes");
    s.settle();
    assert_eq!(s.engine().at, 2530.0);

    // It is written down, and read again the next time Ars starts.
    s.app.save_player();
    s.app.player = Player::default();
    s.settle();
    assert_eq!(s.app.player.memory.saved.recent[0].at, 2530.0);

    s.app.player.memory.saved.resume = false;
    s.play(&["a.mkv"]);
    assert_eq!(s.engine().at, 0.0);
}

#[test]
fn a_question_nobody_answered_does_not_lose_the_place() {
    let mut s = Stage::new("unanswered");
    let ctx = s.ctx.clone();
    // Where it is when it is closed, and what is remembered after that.
    for (at, kept) in [(2530.0, 2530.0), (30.0, 2530.0), (90.0, 90.0)] {
        s.play(&["a.mkv"]);
        s.engine().at = at;
        let _ = s.frame(vec![]);
        s.app.player_close(&ctx);
        assert_eq!(s.app.player.memory.saved.recent[0].at, kept, "{at}");
    }
    // The cross says that it is not wanted.
    s.play(&["a.mkv"]);
    s.click_id("player_resume_no");
    s.engine().at = 30.0;
    let _ = s.frame(vec![]);
    s.app.player_close(&ctx);
    assert_eq!(s.app.player.memory.saved.recent[0].at, 30.0);
}

#[test]
fn the_window_takes_the_shape_of_the_picture() {
    let mut s = Stage::start("shape");
    s.app.is_player = true;
    s.app.play_files(s.files(&["a.mkv"]), &s.ctx.clone());
    let mut size = None;
    for _ in 0..300 {
        let out = s.frame(vec![]);
        let commands = out.viewport_output.into_values().flat_map(|v| v.commands);
        size = size.or(commands.into_iter().find_map(|c| match c {
            ViewportCommand::InnerSize(size) => Some(size),
            _ => None,
        }));
        std::thread::sleep(Duration::from_millis(2));
    }
    // The bar with the name of Ars is above the picture.
    let size = size.expect("a new size") - Vec2::new(0., controls::WINDOW_BAR_H);
    assert!((size.x / size.y - 16. / 9.).abs() < 0.01, "{size:?}");
}

#[test]
fn the_memory_is_bounded_and_survives_a_damaged_file() {
    let mut saved = Saved::default();
    for i in 0..200 {
        saved.note(Path::new(&format!("{i}.mkv")), 100.0, Some(1000.0));
    }
    assert_eq!(saved.recent.len(), 60);
    assert_eq!(saved.recent[0].path, Path::new("199.mkv"));
    saved.note(Path::new("150.mkv"), 200.0, Some(1000.0));
    assert_eq!(saved.recent.len(), 60);
    assert_eq!(saved.start_of(Path::new("150.mkv")), 200.0);
    // The start and the credits are no places to go back to.
    for at in [5.0, 990.0, f64::NAN] {
        saved.note(Path::new("150.mkv"), at, Some(1000.0));
        assert_eq!(saved.start_of(Path::new("150.mkv")), 0.0);
    }
    let file = std::env::temp_dir().join(format!("ars-memory-{}.json", std::process::id()));
    for (text, volume) in [
        ("{ damaged", 1.0),
        (r#"{"volume": 900, "speed": -3, "unknown": 1}"#, 2.0),
        (r#"{"volume": 0.5}"#, 0.5),
    ] {
        std::fs::write(&file, text).unwrap();
        let read = Saved::load(&file);
        assert_eq!(read.volume, volume, "{text}");
        assert!((0.25..=4.0).contains(&read.speed) && read.recent.is_empty());
    }
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn a_file_that_fails_offers_the_next_one() {
    let mut s = Stage::new("failed");
    s.play(&["broken.mkv", "good.mkv"]);
    assert!(matches!(s.session().state, State::Failed(_)));
    assert!(s.shows("This video is damaged and can't be opened."));
    let texts = s.texts();
    // The sidebar has the same words.
    let place = |text: &str| texts.iter().rev().find(|(t, _)| t == text).unwrap().1;
    assert!(place("Diagnose & Fix").left() > place("Try next").right());
    s.click(place("Try next").center());
    s.settle();
    assert_eq!(s.session().name, "good.mkv");
    // A failed file does not end up among the recent ones.
    let recent = &s.app.player.memory.saved.recent;
    assert!(
        recent
            .iter()
            .all(|r: &Recent| !r.path.ends_with("broken.mkv"))
    );
}

#[test]
fn files_that_are_gone_say_so() {
    let mut s = Stage::new("gone");
    let gone = s.root.join("gone.mkv");
    s.app.player.memory.saved.note(&gone, 100.0, Some(1000.0));
    s.app.play_files(vec![gone], &s.ctx.clone());
    s.settle();
    assert!(s.shows("This file is gone."));
    assert!(s.app.player.memory.saved.recent.is_empty());
    let found = Found::default();
    let ctx = s.ctx.clone();
    s.app.player_found(found, Pick::Play, &ctx);
    assert!(s.shows("There is nothing to play in there."));
}

#[test]
fn a_part_repeats_between_two_marks() {
    let mut s = Stage::new("part");
    s.play(&["a.mkv"]);
    s.engine().at = 100.0;
    let _ = s.frame(vec![]);
    s.press(Key::A);
    s.engine().at = 130.0;
    let _ = s.frame(vec![]);
    s.press(Key::A);
    let _ = s.frame(vec![]);
    assert_eq!(s.engine().at, 100.0);
    s.engine().at = 131.0;
    let _ = s.frame(vec![]);
    assert_eq!(s.engine().at, 100.0);
    s.press(Key::A);
    s.engine().at = 131.0;
    let _ = s.frame(vec![]);
    assert_eq!(s.engine().at, 131.0);
}

/// Without a second mark, it once did nothing at all.
#[test]
fn a_part_without_an_end_repeats_until_the_end_of_the_video() {
    let mut s = Stage::new("part-open");
    s.play(&["a.mkv", "b.mkv"]);
    let name = |s: &Stage| s.app.player.session.as_ref().unwrap().path.clone();
    let first = name(&s);
    // Also when the whole video would repeat.
    for repeat in [Repeat::Off, Repeat::One, Repeat::All] {
        s.app.player.memory.saved.repeat = repeat;
        s.engine().at = 100.0;
        let _ = s.frame(vec![]);
        s.press(Key::A);
        for _ in 0..3 {
            s.engine().at = LENGTH;
            let _ = s.frame(vec![]);
            assert_eq!((s.engine().at, s.set().paused), (100.0, false));
            assert_eq!(name(&s), first, "the next video must wait");
        }
        s.press(Key::A);
        assert_eq!(s.app.player.session.as_ref().unwrap().repeat_from, None);
    }
    // A part that ends with the video does not open the next one either.
    s.app.player.memory.saved.repeat = Repeat::Off;
    s.engine().at = LENGTH - 30.0;
    let _ = s.frame(vec![]);
    s.press(Key::A);
    s.engine().at = LENGTH - 0.01;
    let _ = s.frame(vec![]);
    s.press(Key::A);
    s.engine().at = LENGTH;
    let _ = s.frame(vec![]);
    assert_eq!((s.engine().at, name(&s)), (LENGTH - 30.0, first.clone()));
    // And once it is off, the next one comes.
    let ctx = s.ctx.clone();
    s.app.player_act(Act::StopRepeating, &ctx);
    s.engine().at = LENGTH;
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    assert_ne!(name(&s), first);
}

/// The window shows the pictures itself, and only comes back when anything else changes.
#[test]
fn the_interface_rests_while_only_the_picture_changes() {
    let mut s = Stage::new("rests");
    s.play(&["a.mkv", "b.mkv"]);
    video_layer::draw_directly(&s.ctx);
    // Moves on by `by` seconds. Returns whether the interface had to run for it.
    let goes_on = |s: &mut Stage, by: f64| {
        assert!(
            s.app.player_picture_due().is_some(),
            "nobody would come back"
        );
        s.engine().at += by;
        s.engine().new_frame = true;
        let next = s.app.player_next_picture();
        if next.is_none() {
            let _ = s.frame(vec![]);
        }
        next.is_none_or(|next| next.frame.is_none())
    };
    let _ = s.frame(vec![egui::Event::PointerMoved(Pos2::new(300., 200.))]);
    s.engine().at = 100.0;
    let _ = s.frame(vec![]);
    assert!(!goes_on(&mut s, 0.04) && !goes_on(&mut s, 0.04));
    assert!(goes_on(&mut s, 1.0), "the time on the bar is another one");
    // Nobody touches the mouse, so the bar goes away.
    for _ in 0..6 {
        s.time += 1.0;
        let _ = s.frame(vec![]);
    }
    assert!(!goes_on(&mut s, 3.0) && !goes_on(&mut s, 3.0));
    s.engine().settings.subtitle = Some(0);
    assert!(goes_on(&mut s, 0.04), "a subtitle comes");
    assert!(!goes_on(&mut s, 0.04));
    let at = s.engine().at;
    s.app.player.session.as_mut().unwrap().repeat_from = Some(at);
    s.app.player.session.as_mut().unwrap().repeat_to = Some(at + 1.0);
    assert!(goes_on(&mut s, 1.1), "the part starts again");
    assert_eq!(s.engine().at, at);
    s.app.player.session.as_mut().unwrap().repeat_from = None;
    s.app.player.session.as_mut().unwrap().repeat_to = None;
    s.engine().settings.paused = true;
    assert!(s.app.player_next_picture().is_none());
    let _ = s.frame(vec![]);
    assert!(s.app.player_picture_due().is_none());
}

#[test]
fn dragging_the_seek_bar_waits_with_the_sound_and_goes_on() {
    let mut s = Stage::new("seek");
    s.play(&["a.mkv"]);
    let bar = s.rect("player_seek");
    let at = |part: f32| Pos2::new(bar.left() + bar.width() * part, bar.center().y);
    let primary = egui::PointerButton::Primary;
    s.button(at(0.5), primary, true);
    let _ = s.frame(vec![]);
    assert!((s.engine().at - 3600.0).abs() < 5.0 && !s.set().paused);
    let _ = s.frame(vec![egui::Event::PointerMoved(at(0.25))]);
    assert!((s.engine().at - 1800.0).abs() < 5.0 && s.set().paused);
    let _ = s.frame(vec![egui::Event::PointerMoved(at(-3.0))]);
    assert_eq!(s.engine().at, 0.0);
    s.button(at(0.75), primary, false);
    let _ = s.frame(vec![]);
    assert!(!s.set().paused && s.app.player.seeking.is_none());
}

#[test]
fn the_playlist_can_be_sorted_cut_down_and_shuffled() {
    let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
    let names =
        |list: &Playlist| -> String { list.items().iter().map(|i| i.name.as_str()).collect() };
    let mut list = Playlist::default();
    list.set(files(&["a", "b", "c", "d"]));
    assert_eq!(list.current(), Some(0));
    list.move_before(0, 3);
    assert_eq!((names(&list).as_str(), list.current()), ("bcad", Some(2)));
    list.move_before(3, 0);
    assert_eq!((names(&list).as_str(), list.current()), ("dbca", Some(3)));
    assert_eq!(list.after(Repeat::Off, false), None);
    assert_eq!(list.after(Repeat::All, false), Some(0));
    assert_eq!(list.before(Repeat::Off, false), Some(2));
    list.remove(1);
    list.add(files(&["c", "e"]));
    assert_eq!((names(&list).as_str(), list.current()), ("dcae", Some(2)));
    // What plays can leave the list; the next one is then the first.
    list.remove(2);
    assert_eq!(list.current(), None);
    assert_eq!(list.after(Repeat::Off, false), Some(0));

    // Shuffled, every file comes once, and "previous" goes back the way it came.
    list.set(files(&["1", "2", "3", "4", "5", "6"]));
    let mut order = vec![0];
    while let Some(next) = list.after(Repeat::Off, true) {
        list.go(next);
        order.push(next);
    }
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [0, 1, 2, 3, 4, 5]);
    for expected in order.iter().rev().skip(1) {
        let before = list.before(Repeat::Off, true);
        assert_eq!(before, Some(*expected));
        list.go(before.unwrap());
    }
    assert_eq!(list.before(Repeat::Off, true), None);
    assert_eq!(list.after(Repeat::Off, true), Some(order[1]));

    // The rest of the folder only joins a video that was opened alone.
    list.set(files(&["b"]));
    list.surround(Path::new("b"), files(&["a", "b", "c"]));
    assert_eq!((names(&list).as_str(), list.current()), ("abc", Some(1)));
    list.surround(Path::new("b"), files(&["x", "b"]));
    assert_eq!(names(&list), "abc");
}

#[test]
fn playlist_rows_move_with_the_mouse() {
    let mut s = Stage::new("rows");
    s.play(&["a.mkv", "b.mkv", "c.mkv"]);
    s.click_id("player_list");
    let _ = s.frame(vec![]);
    let _ = s.frame(vec![]);
    let id = |s: &Stage, i: usize| ("player_item", s.app.player.list.items()[i].id);
    let row = |s: &mut Stage, i: usize| {
        let id = id(s, i);
        s.rect(id)
    };
    let (from, to) = (row(&mut s, 0).center(), row(&mut s, 2).center());
    s.button(from, egui::PointerButton::Primary, true);
    let _ = s.frame(vec![egui::Event::PointerMoved(from + Vec2::new(0., 20.))]);
    let _ = s.frame(vec![egui::Event::PointerMoved(to + Vec2::new(0., 12.))]);
    s.button(to + Vec2::new(0., 12.), egui::PointerButton::Primary, false);
    let names: Vec<_> = s.app.player.list.items().iter().map(|i| &i.name).collect();
    assert_eq!(names, ["b.mkv", "c.mkv", "a.mkv"]);
    assert_eq!(s.session().name, "a.mkv");
    s.time += 1.0;
    let second = row(&mut s, 1).center();
    s.click(second);
    s.settle();
    assert_eq!(s.session().name, "c.mkv");
}

#[test]
fn the_wheel_moves_the_volume_in_even_steps() {
    let mut sum = 0.0;
    assert_eq!(wheel_steps(&mut sum, 58.0), Some(0.05));
    assert_eq!(wheel_steps(&mut sum, -116.0), Some(-0.1));
    // The other renderers send a bit less for a notch.
    assert_eq!(wheel_steps(&mut sum, 40.0), Some(0.05));
    // A touchpad.
    let steps = (0..20).filter_map(|_| wheel_steps(&mut sum, 6.0)).count();
    assert_eq!(steps, 3);
    assert_eq!(wheel_steps(&mut sum, 0.0), None);
    assert_eq!(sum, 0.0);
}

/// Every button and text of the bar stays inside it, and none of them touch.
#[test]
fn nothing_overlaps_at_any_size() {
    let sizes = [
        (480., 360.),
        (560., 420.),
        (640., 480.),
        (800., 600.),
        (1080., 740.),
        (1920., 1080.),
    ];
    let mut s = Stage::new("sizes");
    s.play(&[
        "A very long name of a video that does not fit anywhere at all S01E01 [1080p].mkv",
        "b.mkv",
        "c.mkv",
    ]);
    s.press(Key::V);
    let ctx = s.ctx.clone();
    s.app.player_act(Act::Speed(1.75), &ctx);
    // While it stands still, the controls stay.
    s.press(Key::Space);
    for language in ["en-US", "de", "ru", "ar"] {
        i18n::configure(&s.ctx, language);
        for (w, h) in sizes {
            for (compact, zoom) in [(false, 100), (true, 100), (false, 200)] {
                for list_open in [false, true] {
                    s.size = Vec2::new(w, h);
                    s.app.settings.compact_ui = compact;
                    s.app.settings.zoom_percent = zoom;
                    s.app.player.list_open = list_open;
                    s.app.player.note = None;
                    let what = format!("{language} {w}x{h} compact {compact} zoom {zoom}");
                    // The zoom changes the size of the page, so the frame has to be told.
                    s.ctx.set_zoom_factor(1.);
                    for _ in 0..3 {
                        let _ = s.frame(vec![]);
                        s.size = Vec2::new(w, h) / s.ctx.zoom_factor();
                    }
                    check_bar(&mut s, &what);
                    s.size = Vec2::new(w, h);
                }
            }
        }
    }
}

fn check_bar(s: &mut Stage, what: &str) {
    let page = Rect::from_min_size(Pos2::ZERO, s.size).expand(0.6);
    let top_bar = if s.app.player.fullscreen {
        0.
    } else {
        controls::WINDOW_BAR_H
    };
    let expected_pic = Vec2::new(s.size.x, s.size.y - top_bar);
    let picture = s.rect("player_picture");
    assert!(
        (picture.size() - expected_pic).length() < 0.5,
        "{what}: {picture:?}"
    );
    assert!((picture.top() - top_bar).abs() < 0.5, "{what}: {picture:?}");
    let seek = s.rect("player_seek");
    // In full screen the taskbar comes up at the edge, so nothing may be there.
    let mut free = page.with_max_y(s.size.y - 16.);
    assert!(
        free.contains_rect(seek) && seek.width() > 60.,
        "{what}: {seek:?}"
    );
    if s.app.player.list_open {
        let list = s.rect("player_list_area");
        assert!(page.contains_rect(list), "{what}: {list:?}");
        assert!(
            (list.top() - top_bar).abs() < 0.5,
            "{what}: list overlaps or leaves a gap below bar: {list:?}"
        );
        assert!(!list.shrink(0.1).intersects(seek), "{what}: {list:?}");
        if list.bottom() > seek.top() {
            free.max.x = list.left() + 0.1;
        } else {
            free.min.y = list.bottom() - 0.1;
        }
    }
    let ids = [
        "Go to the start",
        "Previous video",
        "Back 5 seconds",
        "player_play",
        "Forward 5 seconds",
        "Next video",
        "Go to the end",
        "player_time",
        "player_speed",
        "player_volume",
        "player_tracks",
        "player_list",
        "player_more",
        "player_full",
    ];
    let read = |id: &&'static str| Some((*id, s.ctx.read_response(Id::new(*id))?.rect));
    let mut places: Vec<(&str, Rect)> = ids.iter().filter_map(read).collect();
    places.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
    for (id, place) in &places {
        assert!(
            free.contains_rect(*place),
            "{what}: {id} {place:?} {free:?}"
        );
        assert!(!place.shrink(0.1).intersects(seek), "{what}: {id}");
    }
    places.retain(|p| p.0 != "player_time");
    for pair in places.windows(2) {
        let ((a, left), (b, right)) = (pair[0], pair[1]);
        assert!(
            left.right() <= right.left() + 0.1,
            "{what}: {a} runs into {b}"
        );
    }
    let play = places.iter().find(|p| p.0 == "player_play").unwrap().1;
    let middle = s.app.player.list_open || (play.center().x - s.size.x * 0.5).abs() < 0.6;
    assert!(middle, "{what}: play is not in the middle");
    if free.width() > 470. {
        for id in [
            "Previous video",
            "Back 5 seconds",
            "Forward 5 seconds",
            "Next video",
        ] {
            assert!(places.iter().any(|p| p.0 == id), "{what}: {id} is missing");
        }
    }
    for id in ["player_play", "player_more", "player_full"] {
        assert!(places.iter().any(|p| p.0 == id), "{what}: {id} is missing");
    }
    let wide = !s.app.player.is_small;
    for id in ["player_volume", "player_tracks"] {
        assert_eq!(places.iter().any(|p| p.0 == id), wide, "{what}: {id}");
    }
    let has_list = places.iter().any(|p| p.0 == "player_list");
    assert_eq!(has_list, wide || s.app.player.list_open, "{what}");
}

#[test]
fn menus_open_inside_the_smallest_window() {
    let mut s = Stage::new("menus");
    s.play(&["a.mkv", "b.mkv"]);
    s.size = Vec2::new(480., 360.);
    let _ = s.frame(vec![]);
    for page in [
        MenuPage::Main,
        MenuPage::Tracks,
        MenuPage::Speed,
        MenuPage::Chapters,
        MenuPage::Picture,
        MenuPage::Tools,
        MenuPage::Shortcuts,
    ] {
        egui::Popup::close_all(&s.ctx);
        let _ = s.frame(vec![]);
        s.click_id("player_more");
        s.app.player.menu = page;
        for _ in 0..4 {
            let _ = s.frame(vec![]);
        }
        let place = s
            .ctx
            .memory(|m| m.area_rect(menus::popup_id("player_more")));
        let place = place.expect("the menu is open");
        let window = Rect::from_min_size(Pos2::ZERO, s.size);
        assert!(window.contains_rect(place), "{page:?}: {place:?}");
    }
}

#[test]
fn the_menu_has_what_a_small_window_has_no_room_for() {
    let mut s = Stage::new("more");
    s.play(&["a.mkv", "b.mkv"]);
    for (width, is_small) in [(480., true), (1080., false)] {
        s.size = Vec2::new(width, 360.);
        let _ = s.frame(vec![]);
        s.click_id("player_more");
        for _ in 0..3 {
            let _ = s.frame(vec![]);
        }
        assert_eq!(s.has("player_volume"), !is_small);
        for text in ["Volume", "Subtitles and audio", "Up next"] {
            assert_eq!(s.shows(text), is_small, "{text}");
        }
        assert!(s.shows("Speed") && s.shows("Next video"));
        egui::Popup::close_all(&s.ctx);
    }
}

#[test]
fn right_click_menu_offers_file_actions() {
    let mut s = Stage::new("context");
    s.play(&["a.mkv", "b.mkv"]);
    let pic = s.rect("player_picture");
    for pressed in [true, false] {
        let _ = s.frame(vec![
            egui::Event::PointerMoved(pic.center()),
            egui::Event::PointerButton {
                pos: pic.center(),
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    for _ in 0..3 {
        let _ = s.frame(vec![]);
    }
    let reveal = if cfg!(windows) {
        "Show in File Explorer"
    } else {
        "Show in folder"
    };
    assert!(s.shows(reveal));
    assert!(s.shows("Copy file path"));
    assert!(s.shows("Subtitles and audio"));
    assert!(!s.shows("Close video"));
    egui::Popup::close_all(&s.ctx);
}

#[test]
fn the_buttons_beside_play_move_through_the_video_and_the_files() {
    let mut s = Stage::new("transport");
    s.play(&["a.mkv", "b.mkv", "c.mkv"]);
    s.engine().at = 100.0;
    s.click_id("Forward 5 seconds");
    assert_eq!(s.engine().at, 105.0);
    s.click_id("Back 5 seconds");
    s.click_id("Back 5 seconds");
    assert_eq!(s.engine().at, 95.0);
    s.click_id("Go to the start");
    assert_eq!(s.engine().at, 0.0);
    // At the end it waits, and does not run into the next file.
    s.click_id("Go to the end");
    s.settle();
    assert_eq!(s.engine().at, LENGTH - 0.5);
    assert!(s.set().paused && s.session().name == "a.mkv");
    s.click_id("Previous video");
    s.settle();
    assert_eq!(s.session().name, "a.mkv");
    s.click_id("Next video");
    s.settle();
    s.click_id("Next video");
    s.settle();
    assert_eq!(s.session().name, "c.mkv");
    s.click_id("Previous video");
    s.settle();
    assert_eq!(s.session().name, "b.mkv");
}

/// Windows starts Ars once for every file of a selection, in any order.
#[test]
fn files_that_are_sent_together_become_one_list() {
    let mut s = Stage::new("sent");
    let files = s.files(&["E1.mkv", "E2.mkv", "E10.mkv", "not chosen.mkv"]);
    let ctx = s.ctx.clone();
    let names = |s: &Stage| -> Vec<String> {
        let items = s.app.player.list.items().iter();
        items.map(|i| i.name.clone()).collect()
    };
    // One right after the other, before the first one is even open.
    for file in [2, 0, 1] {
        s.app.play_sent_files(vec![files[file].clone()], &ctx);
    }
    s.settle();
    assert_eq!(names(&s), ["E1.mkv", "E2.mkv", "E10.mkv"]);
    assert_eq!(s.session().name, "E10.mkv");
    assert_eq!(s.app.player.list.current(), Some(2));
    // And with a moment in between, while the first one plays.
    s.app.player.sent = Sent::default();
    s.app.play_sent_files(vec![files[1].clone()], &ctx);
    s.settle();
    s.engine().at = 50.0;
    s.app.play_sent_files(vec![files[0].clone()], &ctx);
    s.settle();
    assert_eq!(names(&s), ["E1.mkv", "E2.mkv"]);
    assert_eq!(s.session().name, "E2.mkv");
    assert_eq!(s.engine().at, 50.0);
    // A single file later brings its folder, as always.
    s.app.player.sent = Sent::default();
    s.app.play_sent_files(vec![files[0].clone()], &ctx);
    s.settle();
    assert_eq!(names(&s).len(), 4);
    assert_eq!(s.session().name, "E1.mkv");
}

#[test]
fn the_volume_button_opens_a_slider() {
    let mut s = Stage::new("volume");
    s.play(&["a.mkv"]);
    s.click_id("player_volume");
    let slider = s.rect("player_volume_slider");
    s.click(slider.center());
    assert!((s.set().volume - 0.5).abs() < 0.02 && s.shows("50%"));
    s.click_id("player_mute");
    assert!(s.set().muted && s.shows("0%"));
    // One video alone has no list.
    assert!(!s.has("player_list"));
}

/// The player is a window of its own: nothing of the tools shows up in it.
#[test]
fn the_player_and_the_tools_do_not_share_a_window() {
    let mut s = Stage::new("windows");
    s.app.is_player = true;
    let _ = s.frame(vec![]);
    assert!(s.shows("Ars Player") && !s.has("open_player") && !s.has("sidebar_collapse_btn"));
    s.play(&["[Group] Show - 03 (1080p).mkv"]);
    assert!(s.shows("Show") && s.shows("Episode 3"));
    assert!(!s.has("open_player") && !s.has("sidebar_collapse_btn"));

    let mut tools = Stage::new("tools");
    tools.app.home_tool = HomeTool::Remux;
    let _ = tools.frame(vec![]);
    let _ = tools.frame(vec![]);
    assert!(tools.has("open_player") && tools.has("sidebar_collapse_btn"));
    assert!(tools.shows("Ars") && !tools.shows("Video Player"));
}

/// Another tool gets the file for itself, until somebody goes on watching.
#[test]
fn a_file_that_another_tool_works_on_is_let_go() {
    let mut s = Stage::new("lent");
    s.play(&["a.mkv"]);
    s.engine().at = 600.0;
    let _ = s.frame(vec![]);
    let ctx = s.ctx.clone();
    s.app.player_rest(&ctx);
    s.app.player.session.as_mut().unwrap().is_lent = true;
    for _ in 0..3 {
        let _ = s.frame(vec![]);
    }
    assert!(s.session().playback.is_none());
    s.press(Key::Space);
    let _ = s.frame(vec![]);
    assert!(!s.set().paused && (s.engine().at - 600.0).abs() < 1.0);
}

#[test]
fn the_view_starts_plain_and_names_every_shape_once() {
    assert_eq!(View::default().shape, Shape::ALL[0].0);
    for (i, (shape, _)) in Shape::ALL.iter().enumerate() {
        assert!(Shape::ALL[..i].iter().all(|(other, _)| other != shape));
    }
}

#[test]
fn a_track_is_named_by_what_is_known_about_it() {
    let ctx = Context::default();
    i18n::configure(&ctx, "en-US");
    let name = |language: Option<&str>, title: Option<&str>| {
        let track = Track {
            language: language.map(str::to_owned),
            title: title.map(str::to_owned),
            ..Default::default()
        };
        track_name(&ctx, &track, None, 1)
    };
    assert_eq!(name(Some("eng"), None), "English");
    assert_eq!(name(Some("eng"), Some("Signs")), "English · Signs");
    assert_eq!(name(Some("eng"), Some("English (SDH)")), "English (SDH)");
    assert_eq!(name(Some("und"), None), "Track 2");
    assert_eq!(name(None, Some(" Commentary ")), "Commentary");
}

/// On Linux the processor makes the pictures smaller, so none is larger than it is shown.
#[cfg(not(windows))]
#[test]
fn a_picture_is_only_as_large_as_the_window() {
    let mut s = Stage::new("window-size");
    s.play(&["clip.mkv"]);
    for size in [Vec2::new(800., 450.), Vec2::new(1280., 700.)] {
        s.size = size;
        s.frame(Vec::new());
        let below_bar = size.y - controls::WINDOW_BAR_H;
        assert_eq!(s.set().size, [size.x as u32, below_bar as u32]);
    }
}

#[cfg(windows)]
#[test]
fn resizing_window_keeps_decode_size_at_screen_resolution() {
    let mut s = Stage::new("resize");
    s.play(&["clip.mkv"]);
    // Simulate a 1920x1080 screen at 125% DPI (1536x864 logical points).
    let run_at = |s: &mut Stage, win: Vec2, monitor_logical: Vec2, native_dpi: f32, zoom: f32| {
        s.size = win / zoom;
        s.ctx.set_zoom_factor(zoom);
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, s.size)),
            time: Some(s.time),
            ..Default::default()
        };
        let info = raw.viewports.entry(raw.viewport_id).or_default();
        info.monitor_size = Some(monitor_logical);
        info.native_pixels_per_point = Some(native_dpi);
        let _ = s.ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| s.app.player_ui(ui));
        });
        s.time += 1.0 / 60.0;
        s.set().size
    };
    let mon_1080 = Vec2::new(1536.0, 864.0);
    assert_eq!(
        run_at(&mut s, Vec2::new(800.0, 450.0), mon_1080, 1.25, 1.0),
        [1920, 1080]
    );
    assert_eq!(
        run_at(&mut s, Vec2::new(1920.0, 1080.0), mon_1080, 1.25, 1.0),
        [1920, 1080]
    );
    assert_eq!(
        run_at(&mut s, Vec2::new(640.0, 360.0), mon_1080, 1.25, 1.5),
        [1920, 1080]
    );
    // Moving to a larger monitor updates the decode size.
    assert_eq!(
        run_at(
            &mut s,
            Vec2::new(1280.0, 720.0),
            Vec2::new(2560.0, 1440.0),
            1.0,
            1.0
        ),
        [2560, 1440]
    );
}
