//! The thread that starts, watches and ends everything.
use super::core::{Core, Feed, Need, Picture, Process, Run, Shared, Stage, Subs, Trash};
use super::decode::{self, Burn, Engine, Look, MOST_LEFT_OUT, Start};
use super::nut::NutReader;
use super::pixels::Converter;
use super::probe::{self, Media, VideoStream};
use super::sound::{Now, Sound, Tune};
use crate::media::CANNOT_OPEN;
use crate::media::install::FfmpegPaths;
use crate::media::sandbox::spawn_reader;
use crate::media::subs::{Source, SubTrack};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

const CUT_SHORT: &str = "The rest of this video is damaged and can't be played.";

/// How far to go on after damage, in seconds. Starts over once it plays again.
const SKIPS: [f64; 7] = [0.0, 0.5, 2.0, 5.0, 15.0, 45.0, 120.0];
/// A hand that rests this long on the seek bar means it.
const RESTS: Duration = Duration::from_millis(40);
/// Sound only follows when the hand stays longer.
const SOUND_RESTS: Duration = Duration::from_millis(120);
/// Changes of the size come in dozens while a window is being resized.
const SIZE_RESTS: Duration = Duration::from_millis(250);
const TUNE_RESTS: Duration = Duration::from_millis(120);
/// How long a graphics card gets to show that it can do it.
const CARD_LIMIT: Duration = Duration::from_secs(4);
/// How long to wait for the next picture. A sleeping hard disk needs about 10 seconds.
const STUCK: Duration = Duration::from_secs(12);
/// The same while the decoder is working hard.
const STUCK_BUSY: Duration = Duration::from_secs(40);
/// How long another decoder may take to get to where playback is.
const CATCH_UP: Duration = Duration::from_millis(2500);
const SOUND_STUCK: Duration = Duration::from_secs(12);
/// Decoders are stopped after this long without anything to do.
const PARK_AFTER: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(100);
const SWAP_WAIT: Duration = Duration::from_secs(1);
/// After this many damaged places in a row, the graphics card is no longer trusted.
const CARD_TRIES: usize = 2;

enum Job {
    Video {
        start: Start,
        look: Look,
        is_next: bool,
    },
    Sound {
        tune: Tune,
        from: f64,
        is_next: bool,
        /// Something else plays meanwhile, so begin where that is by then.
        follows: bool,
    },
    Subtitles(Option<usize>),
    Cover([u32; 2]),
}

/// Something that only counts once it stays the same for a while.
struct Settled<T> {
    value: T,
    wanted: T,
    since: Instant,
}

impl<T: Clone + PartialEq> Settled<T> {
    fn new(value: T) -> Self {
        Self {
            wanted: value.clone(),
            value,
            since: Instant::now(),
        }
    }

    /// The new value counts right away.
    fn now(&mut self, wanted: T) -> T {
        self.value = wanted.clone();
        self.wanted = wanted;
        self.value.clone()
    }

    fn after(&mut self, wanted: T, rests: Duration, now: Instant) -> T {
        if self.wanted != wanted {
            self.wanted = wanted;
            self.since = now;
        }
        if now.saturating_duration_since(self.since) >= rests {
            self.value = self.wanted.clone();
        }
        self.value.clone()
    }

    fn is_changing(&self) -> bool {
        self.value != self.wanted
    }
}

pub struct Controller {
    shared: Arc<Shared>,
    paths: FfmpegPaths,
    path: PathBuf,
    media: Arc<Media>,
    filters: Arc<HashSet<String>>,
    /// Graphics engines that have not failed with this file.
    engines: Vec<Engine>,
    /// This engine has shown a picture of this file.
    works: Option<Engine>,
    left_out: u8,
    /// The last one, to notice when it gets easier.
    speed: f64,
    /// Since when pictures come too late.
    late_since: Option<Instant>,
    /// When to try more again, and how long to wait the next time.
    better_at: Instant,
    better_wait: Duration,
    size: Settled<[u32; 2]>,
    tune: Settled<Option<Tune>>,
    subtitle_delay: Settled<i64>,
    /// How long a decoder takes until the first picture.
    start_time: f64,
    /// The same with subtitles in the picture. Windows does not let a program with so few
    /// rights use its list of fonts, so that FFmpeg has to look at all of them every time.
    burn_time: f64,
    /// Failed decoders in a row, without anything playable in between.
    video_tries: usize,
    sound_tries: usize,
    /// Something of this file could be shown or heard.
    has_worked: bool,
    /// Something in the file is damaged.
    is_damaged: bool,
    /// How often subtitles in the picture kept it from working, and where the last time.
    burn_tries: u32,
    no_burn_at: u64,
    /// When to try again after another decoder could not take over, and how long to wait then.
    swap_at: Instant,
    swap_wait: Duration,
    /// The jump that the counts of tries belong to.
    place: u64,
    cover: Option<[u32; 2]>,
    next_id: u64,
    /// The process that was looked at last, how much it had worked by then and when.
    busy: Option<(u64, Duration, Instant, bool)>,
}

pub fn start(shared: Arc<Shared>, paths: FfmpegPaths, path: PathBuf) -> std::io::Result<()> {
    let size = shared.lock().settings.size;
    std::thread::Builder::new()
        .name("ars-player".into())
        .spawn(move || {
            let _count = super::Alive::new();
            let now = Instant::now();
            Controller {
                shared,
                paths,
                path,
                media: Arc::new(Media::default()),
                filters: Arc::default(),
                engines: Vec::new(),
                works: None,
                left_out: 0,
                speed: 1.0,
                late_since: None,
                better_at: now,
                better_wait: Duration::from_secs(20),
                size: Settled::new(size),
                tune: Settled::new(None),
                subtitle_delay: Settled::new(0),
                start_time: 0.35,
                burn_time: 2.5,
                video_tries: 0,
                sound_tries: 0,
                has_worked: false,
                is_damaged: false,
                burn_tries: 0,
                no_burn_at: 0,
                swap_at: now,
                swap_wait: SWAP_WAIT,
                place: 0,
                cover: None,
                next_id: 0,
                busy: None,
            }
            .run();
        })
        .map(|_| ())
}

impl Controller {
    fn run(mut self) {
        self.open();
        let shared = Arc::clone(&self.shared);
        loop {
            let mut core = shared.lock();
            let now = Instant::now();
            core.has_work = false;
            core.advance(now, false);
            let job = if core.is_closing {
                None
            } else {
                self.decide(&mut core, now)
            };
            let is_closing = core.is_closing;
            if is_closing {
                core.stop_all();
                if let Some(subs) = core.subs.take() {
                    core.throw_away(Trash::Subs(subs));
                }
            }
            let trash = std::mem::take(&mut core.trash);
            if trash.is_empty() && job.is_none() && !is_closing && !core.has_news() {
                let wait = self.wait_time(&core, now);
                // Woken up for every change, and nothing was missed because of the lock.
                match wait {
                    Some(wait) => drop(
                        shared
                            .work
                            .wait_timeout(core, wait)
                            .unwrap_or_else(PoisonError::into_inner),
                    ),
                    None => drop(
                        shared
                            .work
                            .wait(core)
                            .unwrap_or_else(PoisonError::into_inner),
                    ),
                }
                continue;
            }
            shared.release(core);
            reap(trash);
            if is_closing {
                return;
            }
            if let Some(job) = job {
                self.perform(job);
            }
        }
    }

    fn open(&mut self) {
        let shared = Arc::clone(&self.shared);
        let ffmpeg = self.paths.ffmpeg.clone();
        let filters = std::thread::Builder::new()
            .name("ars-player-filters".into())
            .spawn(move || probe::filters(&ffmpeg));
        let result = probe::probe(&self.paths, &self.path, &|| shared.lock().is_closing);
        let filters = filters.ok().and_then(|filters| filters.join().ok());
        self.filters = filters.unwrap_or_default();
        let mut core = shared.lock();
        match result {
            Err(text) => core.stage = Stage::Failed(text, false),
            Ok(media) => {
                if let Some(video) = &media.video {
                    core.step = video.step();
                    self.engines = decode::engines(video, &self.filters);
                }
                core.has_sound = !media.info.audio.is_empty();
                core.duration = media.info.duration;
                let first = core.subtitles.len();
                core.subtitles.extend(media.info.subtitles.iter().cloned());
                // Files that were added before count from 0.
                if !core.is_subtitle_chosen {
                    core.settings.subtitle = core.settings.subtitle.map(|index| index + first);
                }
                let at = core.clock.at();
                let end = media.info.duration.unwrap_or(f64::MAX);
                core.clock.set(at.clamp(0.0, end.max(0.0)));
                core.stage = Stage::Open;
                let _ = shared.media.set(media.clone());
                self.media = Arc::new(media);
            }
        }
        core.redraw();
        shared.release(core);
    }

    /// How long to wait when there is nothing to do.
    fn wait_time(&self, core: &Core, now: Instant) -> Option<Duration> {
        if core.stage != Stage::Open || core.is_parked || core.run == Run::Ended {
            return None;
        }
        let is_changing =
            self.size.is_changing() || self.tune.is_changing() || self.subtitle_delay.is_changing();
        let is_waiting = core.run == Run::Waiting && !core.settings.paused;
        let needs_picture = core.has_pictures() && !core.is_exact;
        let needs_sound = core.has_sound && core.sound.is_none() && !core.is_last_sound;
        let is_reading = core
            .subs
            .as_ref()
            .is_some_and(|subs| subs.track.as_ref().is_some_and(|track| !track.is_done()));
        let wait = if is_waiting {
            // The sound does not tell when it is ready.
            Duration::from_millis(4)
        } else if is_changing || needs_picture || needs_sound || core.next_sound.is_some() {
            Duration::from_millis(15)
        } else if core.clock.is_running() || core.next_video.is_some() || is_reading {
            TICK
        } else {
            PARK_AFTER.saturating_sub(now.saturating_duration_since(core.touched)) + TICK
        };
        let glimpse = core.glimpse_in(now).unwrap_or(wait);
        Some(wait.min(glimpse.max(Duration::from_millis(1))))
    }

    fn decide(&mut self, core: &mut Core, now: Instant) -> Option<Job> {
        if core.stage != Stage::Open {
            return None;
        }
        let idle = now.saturating_duration_since(core.touched);
        let rests = core.settings.paused || core.run == Run::Ended;
        if rests && !core.is_parked && idle > PARK_AFTER && core.trash.is_empty() {
            core.stop_all();
            core.is_parked = true;
        }
        if self.place != core.place {
            self.place = core.place;
            self.video_tries = 0;
            self.sound_tries = 0;
            self.swap_at = now;
            self.swap_wait = SWAP_WAIT;
        }
        if core.settings.speed < self.speed {
            self.left_out = 0;
        }
        self.speed = core.settings.speed;
        let subtitles = Self::decide_subtitles(core);
        if subtitles.is_some() || core.is_parked {
            return subtitles;
        }
        if core.run == Run::Ended {
            return None;
        }
        let job = self.decide_video(core, now);
        if job.is_some() || core.stage != Stage::Open {
            return job;
        }
        let job = self.decide_sound(core, now);
        if job.is_none() {
            self.check_end(core);
        }
        job
    }

    fn decide_subtitles(core: &Core) -> Option<Job> {
        let wanted = core
            .settings
            .subtitle
            .filter(|index| *index < core.subtitles.len());
        let has = core.subs.as_ref().map(|subs| subs.index);
        (wanted != has).then_some(Job::Subtitles(wanted))
    }

    fn engine(&self, core: &Core, _video: &VideoStream) -> Engine {
        match self.engines.first().filter(|_| core.settings.hardware) {
            Some(first) => *first,
            None => Engine::Software,
        }
    }

    fn look(&mut self, core: &Core, video: &VideoStream, now: Instant) -> Look {
        let size = core.settings.size;
        let size = if size[0] < 16 || size[1] < 16 {
            self.size.value
        } else if core
            .video
            .as_ref()
            .is_none_or(|feed| feed.place != core.place)
        {
            self.size.now(size)
        } else {
            self.size.after(size, SIZE_RESTS, now)
        };
        // While nothing moves there is time for everything.
        let left_out = if core.settings.paused {
            0
        } else {
            self.left_out
        };
        let room = match left_out {
            0 | 1 => size,
            2 => [size[0].min(1280), size[1].min(1280)],
            _ => [size[0].min(960), size[1].min(960)],
        };
        let speed = core.settings.speed;
        let rate = video.fps * speed;
        let most = match left_out {
            0 => 120.0,
            // Half of them still looks smooth.
            1 if rate > 75.0 => 60.0,
            _ => 30.0,
        };
        let gap = if rate > most * 1.25 {
            (0.75 / most * speed * 1e6) as u32
        } else {
            0
        };
        Look {
            size: decode::fit(video.shown(), room),
            engine: self.engine(core, video),
            burn: self.burn(core, now),
            gap,
            left_out,
        }
    }

    fn burn(&mut self, core: &Core, now: Instant) -> Burn {
        let delay = (core.settings.subtitle_delay * 1000.0).round() as i64;
        let delay = self.subtitle_delay.after(delay, SIZE_RESTS, now);
        let Some(subs) = &core.subs else {
            return Burn::None;
        };
        if self.burn_tries >= 3 || self.no_burn_at == core.place {
            return Burn::None;
        }
        let Some(track) = core.subtitles.get(subs.index) else {
            return Burn::None;
        };
        if track.is_picture
            && let Some(stream) = track.stream
        {
            if !self.filters.contains("overlay") {
                return Burn::None;
            }
            let of_media = &self.media.info.subtitles;
            let place = of_media.iter().position(|t| t.stream == Some(stream));
            return Burn::Pictures {
                stream,
                canvas: place.and_then(|i| self.media.canvases.get(i).copied().flatten()),
                delay,
            };
        }
        let styled = subs.track.as_ref().filter(|track| track.is_styled());
        match styled.and_then(|track| Some((track.ass_file()?, track.fonts_dir()))) {
            Some((file, fonts)) if self.filters.contains("subtitles") => {
                Burn::Text { file, fonts, delay }
            }
            _ => Burn::None,
        }
    }

    fn start_at(&self, video: &VideoStream, look: &Look, at: f64, kept: usize) -> Start {
        let step = video.step();
        let lead = (step * 2.5).clamp(0.04, 0.5).max(step * kept as f64);
        let end = video.end.or(self.media.info.duration);
        // Close to the end there has to be something to show.
        let at = end.map_or(at, |end| at.min(end - step * 2.0));
        Start {
            from: (at - lead).max(0.0),
            run_up: run_up(video, look),
        }
    }

    fn decide_video(&mut self, core: &mut Core, now: Instant) -> Option<Job> {
        let media = Arc::clone(&self.media);
        let Some(video) = &media.video else {
            return self.decide_cover(core, now);
        };
        let at = core.clock.at();
        let kept = if core.is_stepping_back {
            super::core::MOST_KEPT
        } else {
            0
        };
        let look = self.look(core, video, now);
        // The first picture must not wait for the fonts. Until they are there, the interface
        // shows the text.
        let quick_look = || Look {
            burn: match &look.burn {
                Burn::Text { .. } => Burn::None,
                burn => burn.clone(),
            },
            ..look.clone()
        };
        let Some(feed) = &core.video else {
            if core.is_last_video {
                return None;
            }
            return Some(Job::Video {
                start: self.start_at(video, &look, at, kept),
                look: quick_look(),
                is_next: false,
            });
        };
        if feed.place != core.place {
            let since = core
                .jumped
                .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
            let is_slow = feed.started.elapsed() > Duration::from_secs(2);
            if feed.was_shown || feed.is_over || since >= RESTS || is_slow {
                let old = core.video.take()?;
                core.throw_away(Trash::Feed(Box::new(old)));
                return Some(Job::Video {
                    start: self.start_at(video, &look, at, kept),
                    look: quick_look(),
                    is_next: false,
                });
            }
            return None;
        }
        if let Some(job) = self.watch_video(core, video, &look, now) {
            return Some(job);
        }
        let feed = core.video.as_ref()?;
        let current = core.next_video.as_ref().unwrap_or(feed);
        let is_at_end = feed.is_over && core.is_last_video && core.clock.is_running();
        if core.next_video.is_none() && !core.is_exact {
            // First things first.
            return None;
        }
        if current.look == look || is_at_end || now < self.swap_at {
            return None;
        }
        if let Some(next) = core.next_video.take() {
            core.throw_away(Trash::Feed(Box::new(next)));
        }
        Some(self.replace_video(core, video, look, at))
    }

    /// Another decoder for the same place, while the current one goes on.
    fn replace_video(&self, core: &Core, video: &VideoStream, look: Look, at: f64) -> Job {
        let start = if core.clock.is_running() {
            let start_time = if matches!(look.burn, Burn::Text { .. }) {
                self.burn_time
            } else {
                self.start_time
            };
            let ahead = (start_time + 0.1).clamp(0.2, 6.0) * core.settings.speed;
            self.start_at(video, &look, at + ahead, 0)
        } else {
            self.start_at(video, &look, at, 0)
        };
        Job::Video {
            start,
            look,
            is_next: true,
        }
    }

    fn watch_video(
        &mut self,
        core: &mut Core,
        video: &VideoStream,
        look: &Look,
        now: Instant,
    ) -> Option<Job> {
        let at = core.clock.at();
        let step = video.step();
        let feed = core.video.as_ref()?;
        if let Some(first) = feed.came_first
            && matches!(feed.look.burn, Burn::Text { .. })
        {
            let took = first.saturating_duration_since(feed.started);
            self.burn_time = took.as_secs_f64();
        }
        if feed.came > 0 {
            self.has_worked = true;
            if self.works != Some(feed.look.engine) {
                self.works = Some(feed.look.engine);
                let first = feed.moved.saturating_duration_since(feed.started);
                self.start_time = first.as_secs_f64().clamp(0.1, 1.5);
            }
        }
        if feed.came > 0 && feed.reached - feed.from > 3.0 {
            self.video_tries = 0;
        }

        // The one that should take over has its own trouble.
        if let Some(next) = &core.next_video {
            // Also when everything it had was too late.
            let is_empty = next.is_over && next.pictures.is_empty();
            // It does not even get to where playback is by now.
            let is_too_slow = core.clock.is_running()
                && core.is_watched(now)
                && next
                    .came_first
                    .is_some_and(|first| first.elapsed() > CATCH_UP)
                && next.reached < core.clock.at();
            if is_too_slow && self.left_out < MOST_LEFT_OUT {
                self.left_out += 1;
                self.better_at = now + self.better_wait;
                let old = core.next_video.take()?;
                core.throw_away(Trash::Feed(Box::new(old)));
                let look = self.look(core, video, now);
                return Some(self.replace_video(core, video, look, at));
            }
            let is_stuck = !next.is_over && next.full_since.is_none() && self.is_stuck(next, now);
            if !is_empty && !is_stuck {
                return None;
            }
            let (engine, from) = (next.look.engine, next.from);
            let old = core.next_video.take()?;
            if self.blames_subtitles(&old, core.place) {
                core.throw_away(Trash::Feed(Box::new(old)));
                return None;
            }
            core.throw_away(Trash::Feed(Box::new(old)));
            if engine != Engine::Software && self.works != Some(engine) {
                self.give_up(engine, video);
                return None;
            }
            self.swap_at = now + self.swap_wait;
            self.swap_wait *= 2;
            if self.is_end(video.end, from + step) || self.video_tries >= SKIPS.len() {
                core.is_last_video |= core.video.as_ref().is_some_and(|feed| feed.is_over);
                return None;
            }
        }

        let feed = core.video.as_ref()?;
        let engine = feed.look.engine;
        if feed.is_over {
            if core.is_last_video {
                return None;
            }
            if feed.came == 0 && (engine != Engine::Software || feed.look.burn != Burn::None) {
                let old = core.video.take()?;
                if !self.blames_subtitles(&old, core.place) {
                    self.give_up(engine, video);
                }
                core.throw_away(Trash::Feed(Box::new(old)));
                return None;
            }
            let reached = if feed.came > 0 {
                feed.reached + step
            } else {
                feed.from + step
            };
            if self.is_end(video.end, reached) {
                core.is_last_video = true;
                return None;
            }
            self.is_damaged = true;
            let Some(skip) = SKIPS.get(self.video_tries) else {
                core.is_last_video = true;
                return None;
            };
            self.video_tries += 1;
            if engine != Engine::Software && self.video_tries >= CARD_TRIES {
                self.engines.clear();
            }
            let from = reached.max(at) + skip;
            if *skip > 0.0 && self.is_end(video.end, from) {
                core.is_last_video = true;
                return None;
            }
            let look = Look {
                engine: self.engine(core, video),
                ..look.clone()
            };
            return Some(Job::Video {
                start: Start {
                    from,
                    run_up: run_up(video, &look),
                },
                look,
                is_next: true,
            });
        }

        if feed.full_since.is_none() && self.is_stuck(feed, now) {
            if engine != Engine::Software && feed.came == 0 {
                self.give_up(engine, video);
                let old = core.video.take()?;
                core.throw_away(Trash::Feed(Box::new(old)));
                return None;
            }
            self.is_damaged = true;
            let skip = SKIPS.get(self.video_tries);
            self.video_tries += 1;
            let old = core.video.take()?;
            core.throw_away(Trash::Feed(Box::new(old)));
            let Some(skip) = skip else {
                core.is_last_video = true;
                return None;
            };
            return Some(Job::Video {
                start: self.start_at(video, look, at + skip, 0),
                look: look.clone(),
                is_next: false,
            });
        }
        self.watch_speed(core, video, look, now)
    }

    /// Leaves out some of the picture when this computer cannot keep up, and tries more again
    /// later.
    fn watch_speed(
        &mut self,
        core: &mut Core,
        video: &VideoStream,
        look: &Look,
        now: Instant,
    ) -> Option<Job> {
        let feed = core.video.as_ref()?;
        if !core.clock.is_running() || core.next_video.is_some() {
            self.late_since = None;
            return None;
        }
        let at = core.clock.at();
        let speed = core.settings.speed;
        let behind = at - feed.reached.max(feed.from);
        let is_late = behind > 0.25 * speed.max(0.5) && feed.look.left_out < MOST_LEFT_OUT;
        if is_late && feed.full_since.is_some() {
            // It was asleep because nobody was watching.
            if core.is_watched(now) {
                return Some(self.replace_video(core, video, look.clone(), at));
            }
            return None;
        }
        if is_late && core.is_watched(now) {
            let since = *self.late_since.get_or_insert(now);
            if now.saturating_duration_since(since) > Duration::from_millis(900) {
                self.late_since = None;
                self.left_out += 1;
                self.better_at = now + self.better_wait;
                let look = self.look(core, video, now);
                return Some(self.replace_video(core, video, look, at));
            }
            return None;
        }
        self.late_since = None;
        if self.left_out > 0 && now >= self.better_at {
            // It has to have been waiting most of the time.
            let lived = feed.started.elapsed();
            let is_easy = lived > Duration::from_secs(5) && feed.full_for > lived.mul_f32(0.6);
            self.better_at = now + self.better_wait;
            if is_easy {
                self.better_wait = (self.better_wait * 2).min(Duration::from_secs(600));
                self.left_out -= 1;
            }
        }
        None
    }

    /// Whether it may have been the subtitles that kept this decoder from working.
    fn blames_subtitles(&mut self, feed: &Feed, place: u64) -> bool {
        let has_burn = feed.look.burn != Burn::None;
        if has_burn {
            self.burn_tries += 1;
            self.no_burn_at = place;
        }
        has_burn
    }

    fn give_up(&mut self, engine: Engine, video: &VideoStream) {
        self.engines.retain(|e| *e != engine);
        if !self.has_worked {
            decode::remember_useless(engine, video);
        }
    }

    /// Whether `at` is about where it should end.
    fn is_end(&self, end: Option<f64>, at: f64) -> bool {
        let Some(end) = end.or(self.media.info.duration) else {
            return true;
        };
        at >= end - (end * 0.02).clamp(0.75, 5.0)
    }

    fn is_stuck(&mut self, feed: &Feed, now: Instant) -> bool {
        let still = now.saturating_duration_since(feed.moved.max(feed.started));
        // Even if a HW decoder worked earlier, a seek that hangs before yielding its first frame
        // must fall back quickly rather than spinning for 12-40 seconds. Subtitles in the picture
        // take that long by themselves, because FFmpeg looks at all fonts first.
        let waits_for_fonts = matches!(feed.look.burn, Burn::Text { .. });
        let is_unproven =
            feed.look.engine != Engine::Software && feed.came == 0 && !waits_for_fonts;
        if is_unproven {
            return still > CARD_LIMIT;
        }
        if still < STUCK / 2 {
            return false;
        }
        // Takes a closer look every two seconds.
        let is_due = self.busy.is_none_or(|(id, _, since, _)| {
            id != feed.id || now.saturating_duration_since(since) > Duration::from_secs(2)
        });
        if is_due {
            let worked = feed.process.as_ref().and_then(|p| worked(&p.0.child));
            let worked = worked.unwrap_or_default();
            let is_busy = self.busy.is_some_and(|(id, before, _, _)| {
                id == feed.id && worked.saturating_sub(before) > Duration::from_millis(200)
            });
            self.busy = Some((feed.id, worked, now, is_busy));
        }
        let is_busy = self.busy.is_some_and(|(_, _, _, is_busy)| is_busy);
        still > if is_busy { STUCK_BUSY } else { STUCK }
    }

    fn decide_cover(&mut self, core: &Core, now: Instant) -> Option<Job> {
        let (_, stored) = self.media.cover?;
        let size = core.settings.size;
        let size = if self.cover.is_none() {
            self.size.now(size)
        } else {
            self.size.after(size, SIZE_RESTS, now)
        };
        if size[0] < 16 || size[1] < 16 {
            return None;
        }
        let size = decode::fit(stored, size);
        (self.cover != Some(size)).then_some(Job::Cover(size))
    }

    fn decide_sound(&mut self, core: &mut Core, now: Instant) -> Option<Job> {
        let tracks = &self.media.info.audio;
        if tracks.is_empty() {
            return None;
        }
        let first = tracks.iter().position(|t| t.is_default).unwrap_or(0);
        let track = core.settings.audio.unwrap_or(first).min(tracks.len() - 1);
        let wanted = Some(Tune {
            track,
            speed: core.settings.speed,
            delay: core.settings.audio_delay,
        });
        let is_running = core.clock.is_running();
        let at = core.clock.at();
        let Some(sound) = &core.sound else {
            if core.is_last_sound || core.next_sound.is_some() {
                return None;
            }
            let since = core
                .jumped
                .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
            if core.is_scrubbing && since < SOUND_RESTS {
                return None;
            }
            return Some(Job::Sound {
                tune: self.tune.now(wanted)?,
                from: at,
                is_next: is_running,
                follows: is_running,
            });
        };
        let tune = self.tune.after(wanted, TUNE_RESTS, now)?;
        let current = core.next_sound.as_ref().unwrap_or(sound);
        if current.tune != tune {
            self.sound_tries = 0;
            core.is_last_sound = false;
            if let Some(next) = core.next_sound.take() {
                core.throw_away(Trash::Sound(Box::new(next)));
            }
            if is_running {
                return Some(Job::Sound {
                    tune,
                    from: at,
                    is_next: true,
                    follows: true,
                });
            }
            // Opened again right here.
            let old = core.sound.take()?;
            core.throw_away(Trash::Sound(Box::new(old)));
            return None;
        }
        if current.is_stuck(SOUND_STUCK) {
            self.is_damaged = true;
            self.sound_tries += 1;
            let is_hopeless = self.sound_tries > 3;
            let old = if core.next_sound.is_some() {
                core.next_sound.take()
            } else {
                core.sound.take()
            };
            core.throw_away(Trash::Sound(Box::new(old?)));
            core.is_last_sound = is_hopeless;
            return None;
        }
        if core.next_sound.is_some() || core.is_last_sound {
            return None;
        }
        self.has_worked |= sound.has_come();
        if sound.reached() - sound.from > 3.0 {
            self.sound_tries = 0;
        }
        if sound.is_over() {
            let end = self.media.audio_ends.get(tune.track).copied().flatten();
            let reached = sound.reached() - tune.delay;
            let skip = SKIPS.get(self.sound_tries).copied();
            let is_useful = |skip: &f64| !self.is_end(end, reached.max(at) + skip);
            let Some(skip) = skip.filter(is_useful) else {
                core.is_last_sound = true;
                return None;
            };
            self.sound_tries += 1;
            self.is_damaged = true;
            return Some(Job::Sound {
                tune,
                from: sound.reached().max(at) + skip,
                is_next: true,
                follows: is_running,
            });
        }
        if sound.is_silent() {
            // There is no device to play it on.
            core.is_last_sound = true;
        }
        None
    }

    fn check_end(&mut self, core: &mut Core) {
        let is_open = core.run == Run::Running || core.run == Run::Waiting;
        let no_pictures = !core.has_pictures()
            || core.is_last_video && core.next_video.is_none() && core.video_is_empty();
        let is_silent = core.sound.as_ref().is_none_or(Sound::is_silent);
        let no_sound =
            !core.has_sound || core.is_last_sound && core.next_sound.is_none() && is_silent;
        // Whatever is still on its way, there is nothing it could be good for.
        let end = core.duration.unwrap_or(f64::MAX) + 3.0 * core.settings.speed.max(1.0);
        let is_far_beyond = core.clock.at() > end && core.video_is_empty() && is_silent;
        if !is_open || (!no_pictures || !no_sound) && !is_far_beyond {
            return;
        }
        if core.settings.paused && core.run == Run::Waiting && self.has_worked {
            return;
        }
        let at = core.clock.at();
        core.clock.pause();
        if !self.has_worked && core.shown.is_none() {
            core.stage = Stage::Failed(CANNOT_OPEN.into(), false);
        } else if self.is_damaged && !self.is_end(None, at) {
            core.stage = Stage::Failed(CUT_SHORT.into(), true);
            core.run = Run::Ended;
        } else {
            core.clock.set(core.duration.map_or(at, |end| end.max(at)));
            core.run = Run::Ended;
        }
        core.stop_all();
        core.redraw();
    }

    fn perform(&mut self, job: Job) {
        match job {
            Job::Video {
                start,
                look,
                is_next,
            } => self.start_video(start, look, is_next),
            Job::Sound {
                tune,
                from,
                is_next,
                follows,
            } => self.start_sound(tune, from, is_next, follows),
            Job::Subtitles(index) => self.start_subtitles(index),
            Job::Cover(size) => self.start_cover(size),
        }
    }

    fn start_video(&mut self, start: Start, look: Look, is_next: bool) {
        let media = Arc::clone(&self.media);
        let Some(video) = &media.video else {
            return;
        };
        let (place, subs) = {
            let core = self.shared.lock();
            let subs = core.subs.as_ref().and_then(|subs| subs.track.clone());
            (core.place, subs)
        };
        let ffmpeg = &self.paths.ffmpeg;
        let started = Instant::now();
        let mut process = decode::video_command(ffmpeg, &media, video, &look, start, &self.filters)
            .and_then(|mut command| spawn_reader(&mut command))
            .ok()
            .map(Process);
        let output = process.as_mut().and_then(|p| p.0.child.stdout.take());
        self.next_id += 1;
        let id = self.next_id;
        let layout = decode::layout(video, &look);
        let converter = Converter::new(layout, look.size[0], look.size[1], video.colors);
        let size = look.size;
        let feed = Feed {
            id,
            place,
            look,
            from: start.from,
            started,
            pictures: Default::default(),
            glimpse: None,
            came: 0,
            came_first: None,
            reached: start.from,
            moved: started,
            is_over: output.is_none(),
            full_since: None,
            full_for: Duration::ZERO,
            was_shown: false,
            _subs: subs,
            process,
        };
        let mut core = self.shared.lock();
        if is_next && place == core.place {
            if let Some(old) = core.next_video.replace(feed) {
                core.throw_away(Trash::Feed(Box::new(old)));
            }
        } else if core.video.is_none() {
            core.video = Some(feed);
        } else {
            core.throw_away(Trash::Feed(Box::new(feed)));
        }
        self.shared.release(core);
        let Some(output) = output else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let reader = std::thread::Builder::new()
            .name("ars-player-pictures".into())
            .spawn(move || {
                let _count = super::Alive::new();
                let _end = AtEnd(&shared, id);
                let mut input = NutReader::new(output);
                let mut raw = vec![0; converter.raw_len()];
                while let Ok(Some(time)) = input.next(&mut raw) {
                    match shared.need(id, time, converter.out_len()) {
                        Need::Nothing => break,
                        Need::NotThis => {}
                        Need::This(mut memory) => {
                            match Arc::get_mut(&mut memory) {
                                Some(out) => converter.convert(&raw, out),
                                None => continue,
                            }
                            shared.deliver(id, Picture::new(time, size, memory));
                        }
                    }
                }
            });
        if reader.is_err() {
            self.shared.finish(id);
        }
    }

    fn start_sound(&mut self, tune: Tune, from: f64, is_next: bool, follows: bool) {
        let Some(track) = self.media.info.audio.get(tune.track) else {
            return;
        };
        let stream = track.stream.unwrap_or_default();
        let place = self.shared.lock().place;
        let in_file = (from - tune.delay).max(0.0);
        let ffmpeg = &self.paths.ffmpeg;
        let command = decode::audio_command(ffmpeg, &self.media, stream, in_file, tune.speed);
        let now = follows.then(|| {
            let shared = Arc::downgrade(&self.shared);
            Box::new(move || {
                let shared = shared.upgrade();
                shared.map_or(from, |shared| shared.lock().tick(Instant::now()))
            }) as Now
        });
        let loudness = Arc::clone(&self.shared.loudness);
        let sound = command
            .and_then(|mut command| spawn_reader(&mut command))
            .ok()
            .and_then(|process| Sound::open(Process(process), tune, from, in_file, now, loudness));
        let mut core = self.shared.lock();
        let Some(sound) = sound else {
            core.is_last_sound = true;
            return self.shared.release(core);
        };
        if place != core.place {
            core.throw_away(Trash::Sound(Box::new(sound)));
        } else if is_next || core.clock.is_running() {
            if let Some(old) = core.next_sound.replace(sound) {
                core.throw_away(Trash::Sound(Box::new(old)));
            }
        } else if let Some(old) = core.sound.replace(sound) {
            core.throw_away(Trash::Sound(Box::new(old)));
        }
        self.shared.release(core);
    }

    fn start_subtitles(&mut self, index: Option<usize>) {
        let (track, at) = {
            let core = self.shared.lock();
            let track = index.and_then(|i| core.subtitles.get(i).cloned());
            (track, core.clock.at() - core.settings.subtitle_delay)
        };
        let source = track
            .as_ref()
            .filter(|track| !track.is_picture)
            .and_then(|track| {
                let file = track.file.clone().map(Source::File);
                file.or(track.stream.map(Source::Stream))
            });
        let subs = index.zip(track).map(|(index, _)| Subs {
            index,
            track: source.map(|source| {
                let shared = Arc::downgrade(&self.shared);
                let repaint = Arc::new(move || {
                    if let Some(shared) = shared.upgrade() {
                        // The controller has to know as well, for the ones with styles.
                        let mut core = shared.lock();
                        core.call();
                        core.redraw();
                        shared.release(core);
                    }
                });
                let ffmpeg = &self.paths.ffmpeg;
                Arc::new(SubTrack::load(
                    ffmpeg,
                    &self.path,
                    source,
                    at.max(0.0),
                    repaint,
                ))
            }),
        });
        let mut core = self.shared.lock();
        if let Some(old) = std::mem::replace(&mut core.subs, subs) {
            core.throw_away(Trash::Subs(old));
        }
        core.redraw();
        self.shared.release(core);
    }

    fn start_cover(&mut self, size: [u32; 2]) {
        self.cover = Some(size);
        let Some((stream, _)) = self.media.cover else {
            return;
        };
        let command = decode::cover_command(&self.paths.ffmpeg, &self.media, stream, size);
        let Ok(mut command) = command else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        // Without it there is just no picture.
        let _ = std::thread::Builder::new()
            .name("ars-player-cover".into())
            .spawn(move || {
                let _count = super::Alive::new();
                let is_canceled = || shared.lock().is_closing;
                let limit = Duration::from_secs(20);
                let Ok(answer) = probe::ask(&mut command, limit, &is_canceled) else {
                    return;
                };
                let [w, h] = size;
                let colors = decode::plain_colors();
                let converter = Converter::new(super::pixels::Layout::Bgra, w, h, colors);
                let mut raw = vec![0; converter.raw_len()];
                if let Ok(Some(_)) = NutReader::new(&answer[..]).next(&mut raw) {
                    let mut out = vec![0; converter.out_len()];
                    converter.convert(&raw, &mut out);
                    shared.show_cover(Picture::new(0.0, size, Arc::new(out)));
                }
            });
    }
}

/// Subtitles made of pictures are only found when reading begins before they appear.
fn run_up(video: &VideoStream, look: &Look) -> f64 {
    let is_needed = matches!(look.burn, Burn::Pictures { .. });
    video.run_up.max(if is_needed { 5.0 } else { 0.0 })
}

/// Tells that no more pictures come, however the reader ends.
struct AtEnd<'a>(&'a Shared, u64);

impl Drop for AtEnd<'_> {
    fn drop(&mut self) {
        self.0.finish(self.1);
    }
}

/// Ends processes on another thread, because that can take a moment.
fn reap(trash: Vec<Trash>) {
    if trash.is_empty() {
        return;
    }
    let mut trash = trash;
    for item in &mut trash {
        if let Trash::Feed(feed) = item
            && let Some(process) = &mut feed.process
        {
            process.0.kill();
        }
    }
    let _ = std::thread::Builder::new()
        .name("ars-player-reap".into())
        .spawn(move || {
            let _count = super::Alive::new();
            for item in trash {
                match item {
                    Trash::Feed(feed) => drop(feed),
                    Trash::Sound(sound) => drop(sound),
                    Trash::Subs(subs) => drop(subs),
                }
            }
        });
}

/// How long a process has kept the processor busy so far.
#[cfg(windows)]
pub fn worked(child: &Child) -> Option<Duration> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let [mut created, mut ended, mut system, mut user] = [zero; 4];
    let is_ok = unsafe {
        GetProcessTimes(
            child.as_raw_handle(),
            &mut created,
            &mut ended,
            &mut system,
            &mut user,
        )
    };
    let nanos = |time: FILETIME| {
        (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)).saturating_mul(100)
    };
    (is_ok != 0).then(|| Duration::from_nanos(nanos(system).saturating_add(nanos(user))))
}

#[cfg(target_os = "linux")]
pub fn worked(child: &Child) -> Option<Duration> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).ok()?;
    // The name can hold anything, so count from the bracket after it.
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    // Counted in steps of 10 ms.
    Some(Duration::from_millis((user + system).saturating_mul(10)))
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn worked(_child: &Child) -> Option<Duration> {
    None
}
