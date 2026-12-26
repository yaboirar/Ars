//! What the interface, the controller and the readers of pictures share.
//!
//! Everything here is quick, because the interface waits for the lock. Whatever could take a
//! while goes to `trash`, which the controller empties.
use super::clock::Clock;
use super::decode::{Burn, Look};
use super::probe::Media;
use super::sound::Sound;
use super::{Repaint, Settings, State, Track};
use crate::media::audio_out::Loudness;
use crate::media::sandbox::Guarded;
use crate::media::subs::SubTrack;
use crate::video_layer::VideoFrame;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Pictures that wait for their turn, in bytes. FFmpeg has more of them ready, and there they take
/// up less than half as much.
const QUEUE: usize = 8 * 1024 * 1024;
/// Pictures kept to step back to while paused, in bytes.
const KEPT: usize = 24 * 1024 * 1024;
pub const MOST_KEPT: usize = 8;
/// Two times this close are the same.
const SAME: f64 = 0.002;
/// A picture from the way to the wanted place is only shown when the right one takes longer.
const GLIMPSE_AFTER: Duration = Duration::from_millis(100);
/// After this long, the first picture there is will do.
const IMPATIENT: Duration = Duration::from_millis(400);
/// When no later picture comes for this long, the last one is taken for the right one.
const SURE_AFTER: Duration = Duration::from_millis(250);
/// Jumps this close to each other belong to one movement of the hand.
const SCRUBBING: Duration = Duration::from_millis(300);
/// Pictures start without the sound when it takes this much longer.
const SOUND_LIMIT: Duration = Duration::from_millis(800);
/// A picture this late means that playback has to wait.
const STARVED: f64 = 1.5;
/// Without a call to `poll` for this long, nobody is watching.
const UNWATCHED: Duration = Duration::from_millis(1000);

pub struct Picture {
    pub time: f64,
    /// From the way to the wanted place.
    is_glimpse: bool,
    pub frame: VideoFrame,
}

impl Picture {
    pub fn new(time: f64, size: [u32; 2], pixels: Arc<Vec<u8>>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            time,
            is_glimpse: false,
            frame: VideoFrame {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                width: size[0],
                height: size[1],
                pixels,
                gpu: None,
            },
        }
    }
}

/// A running FFmpeg that may be handed from thread to thread.
pub struct Process(pub Guarded);

// The handles in it are only numbers, and every use takes the whole value.
unsafe impl Send for Process {}

/// One run of the picture decoder.
pub struct Feed {
    pub id: u64,
    /// Which jump it belongs to.
    pub place: u64,
    pub look: Look,
    /// Every picture from here on is wanted.
    pub from: f64,
    pub started: Instant,
    pub pictures: VecDeque<Picture>,
    pub glimpse: Option<(Picture, Instant)>,
    /// How many wanted pictures came.
    pub came: u32,
    /// When the first of them came.
    pub came_first: Option<Instant>,
    /// Where the last wanted one belongs.
    pub reached: f64,
    /// When anything last came.
    pub moved: Instant,
    pub is_over: bool,
    /// Since when the reader waits for room.
    pub full_since: Option<Instant>,
    /// How long it has waited for room.
    pub full_for: Duration,
    /// Something of it was on the screen.
    pub was_shown: bool,
    /// Keeps the subtitles that FFmpeg reads.
    pub _subs: Option<Arc<SubTrack>>,
    pub process: Option<Process>,
}

impl Feed {
    /// The last picture that belongs on the screen at `at`, once that is certain.
    fn exact(&self, at: f64, step: f64) -> Option<usize> {
        let count = self.pictures.partition_point(|p| p.time <= at + SAME);
        let last = count.checked_sub(1);
        let is_sure = count < self.pictures.len()
            || self.is_over
            || last.is_some_and(|i| {
                at - self.pictures[i].time < step * 0.6
                    || self.moved.elapsed() > SURE_AFTER
                    || self.is_full()
            });
        // Nothing that early: the first one there is.
        let first = (!self.pictures.is_empty()).then_some(0);
        last.or(first).filter(|_| is_sure)
    }

    fn is_full(&self) -> bool {
        let bytes = self
            .pictures
            .front()
            .map_or(1, |p| p.frame.pixels.len().max(1));
        self.pictures.len() >= (QUEUE / bytes).clamp(3, 16)
    }

    /// Leaves out what would be covered by a later picture anyway.
    fn drop_late(&mut self, at: f64) -> Vec<Picture> {
        let mut late = Vec::new();
        while self.pictures.get(1).is_some_and(|p| p.time <= at + SAME) {
            late.extend(self.pictures.pop_front());
        }
        late
    }
}

pub struct Subs {
    /// Which one of `Core::subtitles`.
    pub index: usize,
    /// `None` when they are part of the pictures from the start.
    pub track: Option<Arc<SubTrack>>,
}

/// Ending these can take a moment.
pub enum Trash {
    Feed(Box<Feed>),
    Sound(Box<Sound>),
    Subs(Subs),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Opening,
    Open,
    /// `true` when another place in the file may still work.
    Failed(String, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// For pictures and sound.
    Waiting,
    /// Or paused, which `Settings` tells.
    Running,
    Ended,
}

/// Numbers for tests and measurements.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub shown: u32,
    /// Came too late to be seen.
    pub missed: u32,
    /// When the first picture after the last jump was there.
    pub first_at: Option<Instant>,
    /// The same for the right picture.
    pub exact_at: Option<Instant>,
}

pub struct Core {
    pub stage: Stage,
    pub settings: Settings,
    /// Goes up with every jump. Whatever belongs to an earlier one is not used any more.
    pub place: u64,
    pub jumped: Option<Instant>,
    pub is_scrubbing: bool,
    /// The last jump started a part again. No other picture may come in between.
    pub is_repeating: bool,
    pub clock: Clock,
    pub run: Run,
    pub video: Option<Feed>,
    /// Takes over from `video` without a gap as soon as it can.
    pub next_video: Option<Feed>,
    /// No other decoder follows after these.
    pub is_last_video: bool,
    pub sound: Option<Sound>,
    pub next_sound: Option<Sound>,
    pub is_last_sound: bool,
    pub shown: Option<Picture>,
    /// `poll` has not handed out `shown` yet.
    is_new: bool,
    /// The right picture for this place is on the screen.
    pub is_exact: bool,
    /// Since when only the sound is missing to go on.
    ready_since: Option<Instant>,
    /// What was on the screen before, the newest last.
    kept: VecDeque<Picture>,
    /// Steps to do once pictures are there.
    steps: u32,
    /// Decode a few pictures more, to step back to.
    pub is_stepping_back: bool,
    /// Memory to use again.
    spare: Option<Arc<Vec<u8>>>,
    pub subtitles: Vec<Track>,
    pub subs: Option<Subs>,
    /// Decoders were stopped because nothing happened for a long time.
    pub is_parked: bool,
    pub touched: Instant,
    polled: Instant,
    pub trash: Vec<Trash>,
    pub is_closing: bool,
    /// Seconds from one picture to the next. 0 without pictures.
    pub step: f64,
    pub has_sound: bool,
    pub duration: Option<f64>,
    pub counts: Counts,
    wants_redraw: bool,
    made_room: bool,
    pub has_work: bool,
    /// `Settings::subtitle` was chosen after the file was opened.
    pub is_subtitle_chosen: bool,
}

pub struct Shared {
    core: Mutex<Core>,
    /// Wakes up the readers of pictures.
    room: Condvar,
    /// Wakes up the controller.
    pub work: Condvar,
    pub repaint: Repaint,
    pub loudness: Arc<Loudness>,
    pub media: OnceLock<Media>,
}

impl Shared {
    pub fn new(start: f64, settings: Settings, repaint: Repaint) -> Self {
        let now = Instant::now();
        Self {
            loudness: Arc::new(Loudness::new(settings.volume, settings.muted)),
            core: Mutex::new(Core {
                stage: Stage::Opening,
                settings,
                place: 1,
                jumped: None,
                is_scrubbing: false,
                is_repeating: false,
                clock: Clock::new(start),
                run: Run::Waiting,
                video: None,
                next_video: None,
                is_last_video: false,
                sound: None,
                next_sound: None,
                is_last_sound: false,
                shown: None,
                is_new: false,
                is_exact: false,
                ready_since: None,
                kept: VecDeque::new(),
                steps: 0,
                is_stepping_back: false,
                spare: None,
                subtitles: Vec::new(),
                subs: None,
                is_parked: false,
                touched: now,
                polled: now,
                trash: Vec::new(),
                is_closing: false,
                step: 0.0,
                has_sound: false,
                duration: None,
                counts: Counts::default(),
                wants_redraw: false,
                made_room: false,
                has_work: false,
                is_subtitle_chosen: false,
            }),
            room: Condvar::new(),
            work: Condvar::new(),
            repaint,
            media: OnceLock::new(),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets go of the lock and wakes up whoever has something to do now.
    pub fn release(&self, core: MutexGuard<'_, Core>) {
        if self.wake(core) {
            (self.repaint)();
        }
    }

    /// The same for the interface, which draws anyway.
    pub fn release_quietly(&self, core: MutexGuard<'_, Core>) {
        self.wake(core);
    }

    fn wake(&self, mut core: MutexGuard<'_, Core>) -> bool {
        let wants_redraw = std::mem::take(&mut core.wants_redraw);
        let made_room = std::mem::take(&mut core.made_room);
        let has_work = std::mem::take(&mut core.has_work) || !core.trash.is_empty();
        drop(core);
        if made_room {
            self.room.notify_all();
        }
        if has_work {
            self.work.notify_all();
        }
        wants_redraw
    }
}

/// What a reader should do with the picture it just got.
pub enum Need {
    /// Nobody wants anything from this decoder any more.
    Nothing,
    NotThis,
    /// With memory for it.
    This(Arc<Vec<u8>>),
}

/// The side of the readers.
impl Shared {
    pub fn need(&self, id: u64, time: f64, len: usize) -> Need {
        let now = Instant::now();
        let mut core = self.lock();
        let at = core.tick(now);
        let is_running = core.clock.is_running();
        let step = core.step;
        let is_next = core.next_video.as_ref().is_some_and(|f| f.id == id);
        let Some(feed) = core.feed(id) else {
            return Need::Nothing;
        };
        let since = now.saturating_duration_since(feed.moved);
        feed.moved = now;
        if time >= feed.from {
            feed.reached = time;
            feed.came = feed.came.saturating_add(1);
            feed.came_first.get_or_insert(now);
            // Too late anyway. One now and then shows that it goes on.
            let is_late = is_running && time + step * 2.0 + 0.05 < at;
            let is_seldom = since > Duration::from_millis(80) || feed.came.is_multiple_of(8);
            if is_late && (is_next || !is_seldom) {
                return Need::NotThis;
            }
        } else if is_next {
            return Need::NotThis;
        }
        // Unless somebody else holds on to it.
        let is_free = |spare: &Arc<Vec<u8>>| spare.len() == len && Arc::strong_count(spare) == 1;
        let memory = core.spare.take().filter(is_free);
        drop(core);
        Need::This(memory.unwrap_or_else(|| Arc::new(vec![0; len])))
    }

    /// Hands over a picture. Waits until there is room for the next one.
    pub fn deliver(&self, id: u64, mut picture: Picture) {
        let mut core = self.lock();
        let now = Instant::now();
        let Some(feed) = core.feed(id) else {
            return;
        };
        if picture.time < feed.from {
            picture.is_glimpse = true;
            let since = feed.glimpse.take().map_or(now, |(_, since)| since);
            feed.glimpse = Some((picture, since));
        } else {
            feed.pictures.push_back(picture);
        }
        let is_starved = !core.clock.is_running() || core.next_video.is_some();
        if is_starved {
            core.advance(now, false);
            core.has_work = true;
        }
        self.release(core);

        let mut core = self.lock();
        loop {
            let Some(feed) = core.feed(id) else {
                return;
            };
            if !feed.is_full() {
                if let Some(since) = feed.full_since.take() {
                    feed.full_for += since.elapsed();
                }
                return;
            }
            feed.full_since.get_or_insert_with(Instant::now);
            core = self.room.wait(core).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// No more pictures come from this decoder.
    pub fn finish(&self, id: u64) {
        let mut core = self.lock();
        if let Some(feed) = core.feed(id) {
            feed.is_over = true;
            feed.moved = Instant::now();
            core.has_work = true;
            core.advance(Instant::now(), false);
        }
        self.release(core);
    }

    /// The picture that belongs to music.
    pub fn show_cover(&self, picture: Picture) {
        let mut core = self.lock();
        core.shown = Some(picture);
        core.is_new = true;
        core.wants_redraw = true;
        self.release(core);
    }
}

impl Core {
    fn feed(&mut self, id: u64) -> Option<&mut Feed> {
        if self.is_closing {
            return None;
        }
        let feeds = self.video.iter_mut().chain(&mut self.next_video);
        feeds.into_iter().find(|feed| feed.id == id)
    }

    pub fn has_pictures(&self) -> bool {
        self.step > 0.0
    }

    /// Asks the controller to have a look.
    pub fn call(&mut self) {
        self.has_work = true;
        self.touched = Instant::now();
    }

    /// Somebody has to be woken up.
    pub fn has_news(&self) -> bool {
        self.wants_redraw || self.made_room
    }

    pub fn redraw(&mut self) {
        self.wants_redraw = true;
    }

    pub fn state(&self) -> State {
        match &self.stage {
            Stage::Opening => State::Opening,
            Stage::Failed(text, _) => State::Failed(text.clone()),
            Stage::Open => match self.run {
                Run::Ended => State::Ended,
                _ if self.settings.paused => State::Paused,
                Run::Waiting => State::Buffering,
                Run::Running if self.clock.is_held(Instant::now()) => State::Buffering,
                Run::Running => State::Playing,
            },
        }
    }

    /// Brings the clock up to date.
    pub fn tick(&mut self, now: Instant) -> f64 {
        let heard = self.sound.as_ref().and_then(Sound::heard);
        self.clock.advance(now, heard, self.settings.speed)
    }

    pub fn throw_away(&mut self, trash: Trash) {
        if let Trash::Feed(feed) = &trash {
            // It may wait for room that never comes.
            self.made_room |= feed.full_since.is_some();
        }
        self.trash.push(trash);
    }

    fn drop_video(&mut self) {
        let feeds = [self.video.take(), self.next_video.take()];
        for feed in feeds.into_iter().flatten() {
            self.throw_away(Trash::Feed(Box::new(feed)));
        }
    }

    fn drop_sound(&mut self) {
        let sounds = [self.sound.take(), self.next_sound.take()];
        for sound in sounds.into_iter().flatten() {
            sound.set_paused(true);
            self.throw_away(Trash::Sound(Box::new(sound)));
        }
    }

    pub fn stop_all(&mut self) {
        self.drop_video();
        self.drop_sound();
        self.made_room = true;
    }

    fn recycle(&mut self, picture: Picture) {
        // One is enough, and an older one may be from before the size changed.
        self.spare = Some(picture.frame.pixels);
    }

    pub fn jump(&mut self, to: f64, now: Instant) {
        if matches!(self.stage, Stage::Failed(_, false)) {
            return;
        }
        if matches!(self.stage, Stage::Failed(..)) {
            self.stage = Stage::Open;
        }
        let to = if to.is_finite() { to.max(0.0) } else { 0.0 };
        let to = self.duration.map_or(to, |end| to.min(end));
        self.is_scrubbing = self
            .jumped
            .is_some_and(|last| now.saturating_duration_since(last) < SCRUBBING);
        self.is_repeating = false;
        self.jumped = Some(now);
        self.place += 1;
        self.clock.set(to);
        self.run = Run::Waiting;
        self.is_exact = false;
        self.is_last_video = false;
        self.is_last_sound = false;
        self.is_parked = false;
        self.is_stepping_back = false;
        self.steps = 0;
        self.counts.first_at = None;
        self.counts.exact_at = None;
        self.drop_sound();
        // One that is on its way to an earlier place still brings a picture to show while the
        // hand is moving.
        let is_loading = self
            .video
            .as_ref()
            .is_some_and(|f| !f.was_shown && !f.is_over);
        if !is_loading {
            self.drop_video();
        } else if let Some(next) = self.next_video.take() {
            self.throw_away(Trash::Feed(Box::new(next)));
        }
        while let Some(picture) = self.kept.pop_front() {
            self.recycle(picture);
        }
        self.call();
    }

    pub fn play(&mut self, now: Instant) {
        self.settings.paused = false;
        if self.run == Run::Ended {
            self.jump(0.0, now);
        }
        self.unpark();
        // Perhaps there is a device again.
        let is_lost = |sound: &Sound| sound.is_silent() && !sound.is_over();
        if self.sound.as_ref().is_some_and(is_lost) {
            self.drop_sound();
            self.is_last_sound = false;
        }
        if self.run == Run::Running {
            if self.sound.as_ref().is_some_and(|sound| !sound.is_started) || self.has_moved() {
                // Pictures were stepped through, so the sound has to start anew.
                self.run = Run::Waiting;
            } else {
                if let Some(sound) = &self.sound {
                    sound.set_paused(false);
                }
                self.clock.run(now);
            }
        }
        self.call();
        self.advance(now, false);
    }

    /// The sound does not belong to this place any more.
    fn has_moved(&self) -> bool {
        self.has_sound && self.sound.is_none() && !self.is_last_sound
    }

    pub fn unpark(&mut self) {
        if self.is_parked {
            self.is_parked = false;
            self.is_last_video = false;
            self.is_last_sound = false;
            if self.run == Run::Running {
                self.run = Run::Waiting;
                self.is_exact = false;
            }
        }
    }

    pub fn pause(&mut self, now: Instant) {
        self.tick(now);
        self.settings.paused = true;
        self.clock.pause();
        for sound in self.sound.iter().chain(&self.next_sound) {
            sound.set_paused(true);
        }
        self.call();
    }

    pub fn step(&mut self, forward: bool, now: Instant) {
        self.pause(now);
        if !self.has_pictures() || self.stage != Stage::Open {
            return;
        }
        if self.run == Run::Ended {
            if forward {
                return;
            }
            self.run = Run::Running;
            self.is_last_video = false;
        }
        self.unpark();
        self.drop_sound();
        self.is_last_sound = false;
        if forward {
            self.steps = (self.steps + 1).min(10);
            self.advance(now, false);
        } else if self.steps > 0 {
            self.steps -= 1;
        } else if self.is_exact
            && let Some(before) = self.kept.pop_back()
        {
            let time = before.time;
            let after = self.shown.replace(before);
            if let (Some(feed), Some(after)) = (&mut self.video, after) {
                feed.pictures.push_front(after);
            }
            self.is_new = true;
            self.wants_redraw = true;
            self.clock.set(time);
        } else {
            let shown = self.shown.as_ref().filter(|_| self.is_exact);
            let to = shown.map_or(self.clock.at() - self.step, |p| p.time - SAME * 2.0);
            self.jump(to, now);
            self.is_scrubbing = false;
            self.is_stepping_back = true;
        }
        self.call();
    }

    fn show(&mut self, picture: Picture, now: Instant) {
        self.counts.shown += 1;
        self.counts.first_at.get_or_insert(now);
        self.is_new = true;
        if !self.clock.is_running() {
            self.wants_redraw = true;
        }
        let Some(before) = self.shown.replace(picture) else {
            return;
        };
        let bytes = before.frame.pixels.len().max(1);
        let most = (KEPT / bytes).clamp(1, MOST_KEPT);
        let most = if self.clock.is_running() {
            most.min(2)
        } else {
            most
        };
        let fits = !before.is_glimpse
            && self.kept.back().is_none_or(|p| p.time < before.time)
            && self.shown.as_ref().is_some_and(|p| before.time < p.time);
        if !fits {
            while let Some(old) = self.kept.pop_front() {
                self.recycle(old);
            }
            self.recycle(before);
            return;
        }
        self.kept.push_back(before);
        while self.kept.len() > most {
            if let Some(old) = self.kept.pop_front() {
                self.recycle(old);
            }
        }
    }

    /// Does everything that is due. `is_watched` when the interface asks.
    pub fn advance(&mut self, now: Instant, is_watched: bool) {
        if self.is_closing || self.stage != Stage::Open {
            return;
        }
        let at = self.tick(now);
        self.change_video(at);
        self.change_sound(at);
        if self.clock.is_running() {
            if is_watched {
                self.show_due(at, now);
            }
            self.check_starved(at);
            return;
        }
        if self.run != Run::Ended {
            self.show_waiting(at, now);
        }
        if self.run == Run::Waiting && !self.settings.paused {
            self.try_start(now);
        }
    }

    /// Lets another decoder take over once it has what belongs on the screen.
    fn change_video(&mut self, at: f64) {
        let place = self.place;
        let is_running = self.clock.is_running();
        let step = self.step;
        let Some(next) = &mut self.next_video else {
            return;
        };
        let late = next.drop_late(if is_running { at } else { f64::MIN });
        self.made_room |= !late.is_empty();
        let is_due = next.pictures.front().is_some_and(|p| p.time <= at + SAME);
        // With most of it left out, the next picture can be far away.
        let is_sparse = next.look.left_out >= super::decode::MOST_LEFT_OUT;
        let is_up_to_date = next.reached + step * 2.0 >= at || next.is_over || is_sparse;
        let is_ready = if is_running {
            is_due && is_up_to_date
        } else {
            next.exact(at, step).is_some()
        };
        let is_old = next.place != place;
        for picture in late {
            self.recycle(picture);
        }
        if is_old || is_ready {
            let next = self.next_video.take();
            if is_old {
                if let Some(next) = next {
                    self.throw_away(Trash::Feed(Box::new(next)));
                }
                return;
            }
            if let Some(old) = std::mem::replace(&mut self.video, next) {
                self.throw_away(Trash::Feed(Box::new(old)));
            }
            self.is_exact &= is_running;
            self.has_work = true;
        }
    }

    fn change_sound(&mut self, at: f64) {
        let is_running = self.clock.is_running();
        let Some(next) = &mut self.next_sound else {
            return;
        };
        if !next.is_ready() || !is_running {
            return;
        }
        if next.is_silent() {
            // Ended without any sound.
            if let Some(next) = self.next_sound.take() {
                self.throw_away(Trash::Sound(Box::new(next)));
            }
            self.is_last_sound = true;
            self.has_work = true;
            return;
        }
        let base = next.base().unwrap_or(next.from);
        if at + 0.015 * next.tune.speed < base {
            return;
        }
        next.start();
        self.clock.expect_sound();
        let next = self.next_sound.take();
        if let Some(old) = std::mem::replace(&mut self.sound, next) {
            old.set_paused(true);
            self.throw_away(Trash::Sound(Box::new(old)));
        }
        self.has_work = true;
    }

    fn show_due(&mut self, at: f64, now: Instant) {
        let Some(feed) = &mut self.video else {
            return;
        };
        let count = feed.pictures.partition_point(|p| p.time <= at + SAME);
        let due: Vec<_> = feed.pictures.drain(..count).collect();
        feed.was_shown |= count > 0;
        self.made_room |= count > 0;
        self.counts.missed += (count as u32).saturating_sub(1);
        for picture in due {
            self.show(picture, now);
        }
    }

    /// Playback has to wait when pictures stay away.
    fn check_starved(&mut self, at: f64) {
        let is_starved = self.video.as_ref().is_some_and(|feed| {
            feed.pictures.is_empty()
                && !feed.is_over
                && at - feed.reached.max(feed.from) > STARVED * self.settings.speed.max(1.0)
                && feed.moved.elapsed().as_secs_f64() > STARVED
                && feed.look.left_out < super::decode::MOST_LEFT_OUT
        });
        if is_starved {
            self.clock.pause();
            for sound in self.sound.iter().chain(&self.next_sound) {
                sound.set_paused(true);
            }
            self.run = Run::Waiting;
            self.is_exact = false;
            self.wants_redraw = true;
            self.has_work = true;
        }
    }

    /// Nothing moves: finds the right picture for this place.
    fn show_waiting(&mut self, at: f64, now: Instant) {
        let (place, step) = (self.place, self.step);
        let can_glimpse = self.is_scrubbing;
        let Some(feed) = &mut self.video else {
            return;
        };
        if feed.place != place {
            // Of an earlier jump, but the hand is still moving.
            let first = feed.pictures.pop_front().map(|p| (p, now));
            if let Some((picture, _)) = first.or(feed.glimpse.take())
                && !feed.was_shown
            {
                feed.was_shown = true;
                self.show(picture, now);
                self.has_work = true;
            }
            return;
        }
        if !self.is_exact {
            if let Some(last) = feed.exact(at, step) {
                feed.was_shown = true;
                feed.glimpse = None;
                let due: Vec<_> = feed.pictures.drain(..=last).collect();
                self.made_room = true;
                for picture in due {
                    self.show(picture, now);
                }
                self.is_exact = true;
                self.counts.exact_at.get_or_insert(now);
                self.has_work = true;
                if self.is_stepping_back
                    && let Some(shown) = &self.shown
                {
                    self.clock.set(shown.time);
                }
            } else if let Some((picture, since)) = feed.glimpse.take_if(|_| !self.is_stepping_back)
            {
                let is_over = feed.is_over && feed.pictures.is_empty();
                let is_long = now.saturating_duration_since(since) >= GLIMPSE_AFTER
                    || self
                        .jumped
                        .is_some_and(|t| now.saturating_duration_since(t) > IMPATIENT);
                // One is enough, unless nothing better comes.
                let is_welcome = !self.is_repeating && (can_glimpse || is_long);
                if is_over || !feed.was_shown && is_welcome {
                    feed.was_shown = true;
                    self.show(picture, now);
                } else {
                    feed.glimpse = Some((picture, since));
                }
            }
            // Nothing better will come.
            self.is_exact |= self.is_last_video && self.video_is_empty();
            return;
        }
        // Some came after all that fit even better.
        while let Some(feed) = &mut self.video
            && let Some(picture) = feed.pictures.pop_front_if(|p| p.time <= at + SAME)
        {
            self.made_room = true;
            self.show_later(picture, now);
        }
        while self.steps > 0 && self.settings.paused {
            let Some(feed) = &mut self.video else {
                return;
            };
            let Some(picture) = feed.pictures.pop_front() else {
                if feed.is_over && self.is_last_video {
                    self.steps = 0;
                }
                return;
            };
            self.made_room = true;
            self.steps -= 1;
            let time = picture.time;
            if self.show_later(picture, now) {
                self.clock.set(time);
            }
        }
    }

    /// Unless something later is already there.
    fn show_later(&mut self, picture: Picture, now: Instant) -> bool {
        let is_later = self.shown.as_ref().is_none_or(|p| picture.time > p.time);
        if is_later {
            self.show(picture, now);
        } else {
            self.recycle(picture);
        }
        is_later
    }

    /// How long until a glimpse may be shown.
    pub fn glimpse_in(&self, now: Instant) -> Option<Duration> {
        let feed = self
            .video
            .as_ref()
            .filter(|f| !self.is_exact && !self.is_repeating && !f.was_shown)?;
        let (_, since) = feed.glimpse.as_ref()?;
        Some(GLIMPSE_AFTER.saturating_sub(now.saturating_duration_since(*since)))
    }

    /// Whether everything is there to go on, apart from the sound.
    fn has_what_it_needs(&self) -> bool {
        !self.has_pictures()
            || self.is_exact
            || (self.is_last_video && self.next_video.is_none() && self.video_is_empty())
    }

    pub fn video_is_empty(&self) -> bool {
        self.video
            .as_ref()
            .is_none_or(|feed| feed.is_over && feed.pictures.is_empty())
    }

    fn try_start(&mut self, now: Instant) {
        if !self.has_what_it_needs() {
            self.ready_since = None;
            return;
        }
        let since = *self.ready_since.get_or_insert(now);
        let is_late = self.has_pictures() && now.saturating_duration_since(since) > SOUND_LIMIT;
        let needs_sound = self.has_sound && !(self.is_last_sound && self.sound.is_none());
        let is_ready = self.sound.as_ref().is_some_and(Sound::is_ready);
        if needs_sound && !is_ready && !is_late {
            return;
        }
        if let Some(sound) = self.sound.as_mut().filter(|_| is_ready) {
            if sound.is_started {
                sound.set_paused(false);
            } else {
                sound.start();
            }
            self.clock.expect_sound();
        } else if let Some(late) = self.sound.take() {
            // The controller opens another one that begins further on.
            self.throw_away(Trash::Sound(Box::new(late)));
        }
        let is_silent = self.sound.as_ref().is_none_or(Sound::is_silent);
        if is_silent && let Some(shown) = &self.shown {
            // Nothing can be played before the first picture there is.
            let gap = shown.time - self.clock.at();
            if gap > 0.3 && self.is_exact {
                self.clock.set(shown.time);
            }
        }
        self.run = Run::Running;
        self.ready_since = None;
        self.is_stepping_back = false;
        self.clock.run(now);
        self.wants_redraw = true;
        self.has_work = true;
    }

    /// The newest picture, if `poll` has not returned it yet, and when to ask again.
    pub fn poll(&mut self, now: Instant) -> (Option<VideoFrame>, Option<Duration>) {
        let was_watched = self.is_watched(now);
        self.polled = now;
        if !was_watched && self.clock.is_running() {
            // The controller finds out whether the pictures are still up to date.
            self.has_work = true;
        }
        self.advance(now, true);
        let frame = std::mem::take(&mut self.is_new)
            .then(|| self.shown.as_ref().map(|p| p.frame.clone()))
            .flatten();
        let next = (self.clock.is_running() && self.stage == Stage::Open).then(|| {
            let speed = self.settings.speed.max(0.1);
            let front = self.video.as_ref().and_then(|feed| feed.pictures.front());
            let wait = match front {
                Some(front) => (front.time - self.clock.at()) / speed,
                None if self.has_pictures() && !self.video_is_empty() => 0.01,
                None => 0.25,
            };
            Duration::from_secs_f64(wait.clamp(0.001, 0.25))
        });
        (frame, next)
    }

    /// Everything that matters when a test fails.
    #[cfg(test)]
    pub fn describe(&self) -> String {
        let feed = |feed: &Option<Feed>| {
            feed.as_ref().map(|f| {
                format!(
                    "[place {} from {:.3} came {} reached {:.3} waiting {:?} over {} {:?}]",
                    f.place,
                    f.from,
                    f.came,
                    f.reached,
                    f.pictures.iter().map(|p| p.time).collect::<Vec<_>>(),
                    f.is_over,
                    f.look
                )
            })
        };
        format!(
            "{:?} {:?} place {} exact {} shown {:?} new {} kept {:?} steps {} last {} {} sound {:?} \
             next {:?} parked {}\nvideo {:?}\nnext {:?}\n{:?}",
            self.stage,
            self.run,
            self.place,
            self.is_exact,
            self.shown.as_ref().map(|p| p.time),
            self.is_new,
            self.kept.iter().map(|p| p.time).collect::<Vec<_>>(),
            self.steps,
            self.is_last_video,
            self.is_last_sound,
            self.sound.as_ref().map(Sound::heard),
            self.next_sound.is_some(),
            self.is_parked,
            feed(&self.video),
            feed(&self.next_video),
            self.counts,
        )
    }

    pub fn is_watched(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.polled) < UNWATCHED
    }

    /// The subtitles are part of the picture that is on the screen.
    pub fn has_burned_subtitles(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(|feed| feed.look.burn != Burn::None)
    }
}
