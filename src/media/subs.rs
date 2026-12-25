//! Reads the subtitles of a video for the player.
//!
//! The subtitles inside a video are spread over all of it, so FFmpeg has to read everything to
//! get them. That runs in the background with the lowest priority, while the part that is shown
//! now comes from short extra runs that start right there.
use super::playback::{Line, Repaint};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

mod ass;
mod beside;
mod charset;
mod feed;
mod folder;

use ass::{Event, Header, Shown, StyleCheck};
pub use beside::beside;
use feed::{Input, Msg, News, Part, Pass};
use folder::Folder;

/// Shown when nothing can be made of the subtitles.
pub const CANNOT_READ: &str = "These subtitles can't be read.";

/// How much a short run reads before and after the place that is shown, in milliseconds.
const BEHIND: i64 = 30_000;
const AHEAD: i64 = 60_000;
/// The next short run starts when less than this is left.
const SPARE: i64 = 15_000;
/// Text can come a little later than the word that FFmpeg has read that far.
const LATE: i64 = 2_000;
/// Files up to this size are read so quickly that short runs would only slow it down.
const SMALL_FILE: u64 = 100 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(100);
/// How long the first short run may hold up the reading of everything.
const HEAD_START: Duration = Duration::from_secs(3);
const NEAR_LIMIT: Duration = Duration::from_secs(20);
const STALLED: Duration = Duration::from_secs(60);
const FONT_LIMIT: Duration = Duration::from_secs(60);
const MAX_TEXT_FILE: u64 = feed::MAX_TEXT as u64;

pub enum Source {
    /// A stream of the video itself.
    Stream(u32),
    File(PathBuf),
}

/// One subtitle track. Dropping it returns at once, the rest is cleaned up in the background.
pub struct SubTrack {
    shared: Arc<Shared>,
    tell: Sender<Msg>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Everything has been read.
    is_done: AtomicBool,
    is_styled: AtomicBool,
    /// The place asked for last, in milliseconds.
    wanted: AtomicI64,
    shown: Mutex<Arc<Shown>>,
    last: Mutex<(Vec<Arc<Event>>, Vec<Line>)>,
    file: Mutex<Option<PathBuf>>,
    fonts: Mutex<Option<PathBuf>>,
    error: Mutex<Option<String>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SubTrack {
    /// Starts reading on another thread. The part around `near` seconds comes first.
    pub fn load(ffmpeg: &Path, video: &Path, source: Source, near: f64, repaint: Repaint) -> Self {
        let (tell, news) = channel();
        let shared = Arc::new(Shared::default());
        shared.wanted.store(in_ms(near), Ordering::Relaxed);
        let (path, stream) = match source {
            Source::Stream(index) => (video.to_owned(), Some(index)),
            Source::File(file) => (file, None),
        };
        let reader = Reader {
            ffmpeg: ffmpeg.to_owned(),
            video: video.to_owned(),
            input: Input {
                path,
                stream,
                fps: None,
                tells_place: false,
            },
            shared: shared.clone(),
            repaint,
            news,
            tell: tell.clone(),
            folder: None,
            header: None,
            check: StyleCheck::default(),
            next_id: 0,
        };
        let started = thread::Builder::new()
            .name("subtitles".into())
            .spawn(move || reader.run());
        if started.is_err() {
            *lock(&shared.error) = Some(CANNOT_READ.into());
        }
        Self { shared, tell }
    }

    /// What to show at `secs`: the lowest layer first, and of several at the same edge of the
    /// picture first the one that goes closest to that edge.
    pub fn at(&self, secs: f64) -> Vec<Line> {
        let at = in_ms(secs);
        let before = self.shared.wanted.swap(at, Ordering::Relaxed);
        if before.abs_diff(at) > 1000 && !self.shared.is_done.load(Ordering::Relaxed) {
            let _ = self.tell.send(Msg::Jumped);
        }
        let shown = lock(&self.shared.shown).clone();
        let events = shown.find(at);
        if events.is_empty() {
            return Vec::new();
        }
        let mut last = lock(&self.shared.last);
        let is_same = last.0.len() == events.len()
            && last.0.iter().zip(&events).all(|(a, b)| Arc::ptr_eq(a, b));
        if !is_same {
            let lines = shown.lines(&events);
            *last = (events, lines);
        }
        last.1.clone()
    }

    /// True when plain text would lose something: signs, karaoke, drawings, exact places. Can
    /// become true while more is being read, but never false again.
    pub fn is_styled(&self) -> bool {
        self.shared.is_styled.load(Ordering::Relaxed)
    }

    /// Everything as one ASS file for FFmpeg's `subtitles` filter, once all of it has been read.
    /// The path is made by Ars and needs no escaping apart from the `:` of a Windows drive, which
    /// is not there when FFmpeg runs in the folder of the file. Deleted with this value.
    pub fn ass_file(&self) -> Option<PathBuf> {
        lock(&self.shared.file).clone()
    }

    /// Fonts that came with the video, for the same filter. A folder beside `ass_file`.
    pub fn fonts_dir(&self) -> Option<PathBuf> {
        lock(&self.shared.fonts).clone()
    }

    /// Set when the subtitles cannot be read.
    pub fn error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }

    /// All of it has been read, or as much as there is to get.
    pub fn is_done(&self) -> bool {
        self.shared.is_done.load(Ordering::Relaxed)
    }
}

impl Drop for SubTrack {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = self.tell.send(Msg::Stop);
    }
}

fn in_ms(secs: f64) -> i64 {
    (secs * 1000.0).round() as i64
}

/// Asked to stop.
struct Stopped;

/// The thread behind a `SubTrack`.
struct Reader {
    ffmpeg: PathBuf,
    video: PathBuf,
    input: Input,
    shared: Arc<Shared>,
    repaint: Repaint,
    news: Receiver<Msg>,
    tell: Sender<Msg>,
    folder: Option<Folder>,
    header: Option<Arc<Header>>,
    check: StyleCheck,
    next_id: u32,
}

/// What came out of one run of FFmpeg so far.
struct Run {
    pass: Pass,
    from: i64,
    reached: i64,
    events: Vec<Arc<Event>>,
    started: Instant,
    /// When something last came.
    moved: Instant,
}

impl Run {
    fn new(pass: Pass, from: i64) -> Self {
        let now = Instant::now();
        Self {
            pass,
            from,
            reached: from,
            events: Vec::new(),
            started: now,
            moved: now,
        }
    }
}

/// Everything known while reading.
#[derive(Default)]
struct Progress {
    full: Option<Run>,
    near: Option<Run>,
    /// From earlier short runs.
    extra: Vec<Arc<Event>>,
    /// The parts that short runs have read, in milliseconds.
    parts: Vec<(i64, i64)>,
    is_dirty: bool,
    is_too_much: bool,
}

impl Progress {
    /// How far everything around `at` is known, or `None` when nothing is there yet.
    fn known_until(&self, at: i64) -> Option<i64> {
        let full = self.full.as_ref().map(|run| (0, run.reached));
        let near = self.near.as_ref().map(|run| (run.from, run.reached));
        let parts = self.parts.iter().copied().chain(full).chain(near);
        parts
            .filter(|(from, to)| (*from..*to).contains(&at))
            .map(|(_, to)| to)
            .max()
    }

    /// What has been read by everything together, without the same event twice.
    fn events(&self) -> Vec<Arc<Event>> {
        let mut events = self.full.as_ref().map_or(Vec::new(), |r| r.events.clone());
        let full = events.last().map_or(i64::MIN, |event| event.start);
        let near = self.near.iter().flat_map(|run| &run.events);
        let mut others: Vec<_> = self.extra.iter().chain(near).cloned().collect();
        if others.is_empty() {
            return events;
        }
        // The short runs repeat what the full one has found by now, and each other.
        others.retain(|event| event.start >= full);
        let mut seen: HashSet<(i64, i64, &str)> = HashSet::new();
        let mut new = Vec::new();
        for event in &others {
            if seen.insert((event.start, event.end, &event.body)) {
                new.push(event.clone());
            }
        }
        events.extend(new);
        events
    }
}

impl Reader {
    fn run(mut self) {
        let result = self.read();
        self.shared.is_done.store(true, Ordering::Relaxed);
        if result.is_ok() {
            (self.repaint)();
            while !matches!(self.news.recv(), Ok(Msg::Stop) | Err(_)) {}
        }
    }

    fn read(&mut self) -> Result<(), Stopped> {
        self.prepare()?;
        let size = std::fs::metadata(crate::engine::extended_path(&self.input.path));
        let is_small = size.is_ok_and(|meta| meta.len() <= SMALL_FILE);
        let is_stream = self.input.stream.is_some();
        self.input.tells_place = is_stream && !feed::has_index(&self.input.path);
        let start = Instant::now();
        let mut progress = Progress::default();
        let mut fonts: Option<Run> = None;
        let (mut wants_fonts, mut has_fonts) = (is_stream, false);
        let (mut full_tries, mut near_misses) = (0, 0);
        let mut next_near = start;
        let mut next_show = start;
        let mut full: Option<Vec<Arc<Event>>> = None;
        let mut failed = false;

        while full.is_none() && !failed {
            let now = Instant::now();
            let wanted = self.shared.wanted.load(Ordering::Relaxed).max(0);

            // A short run for the place that is shown.
            let may_be_near = is_stream
                && near_misses < 3
                && now >= next_near
                && (!is_small || start.elapsed() > HEAD_START);
            if may_be_near {
                let known = progress.known_until(wanted);
                let near = progress.near.as_ref();
                let is_coming =
                    near.is_some_and(|run| (run.from..run.from + BEHIND + AHEAD).contains(&wanted));
                if known.is_none_or(|to| to < wanted.saturating_add(SPARE)) && !is_coming {
                    Self::end_near(&mut progress, false, &mut near_misses);
                    let from = known.unwrap_or(wanted - BEHIND).max(0) / 1000;
                    match self.start(Part::Near(from)) {
                        Ok(pass) => progress.near = Some(Run::new(pass, from * 1000)),
                        Err(_) => near_misses += 1,
                    }
                    next_near = now + Duration::from_millis(250);
                }
            }

            // Everything, from the start.
            let is_held_up = progress.near.is_some() && start.elapsed() < HEAD_START;
            if progress.full.is_none() && !is_held_up && full_tries < 2 {
                full_tries += 1;
                if let Ok(pass) = self.start(Part::All {
                    is_quiet: !is_small,
                }) {
                    progress.full = Some(Run::new(pass, 0));
                }
            }

            if progress.is_dirty && now >= next_show {
                self.show(progress.events(), wanted);
                progress.is_dirty = false;
                next_show = now + now.elapsed().mul_f32(20.0).max(Duration::from_millis(80));
            }

            match self.wait(if progress.is_dirty {
                next_show.saturating_duration_since(now).min(TICK)
            } else {
                TICK
            })? {
                Some((id, News::End)) => {
                    if fonts.as_ref().is_some_and(|run| run.pass.id == id) {
                        has_fonts = true;
                        self.end_fonts(fonts.take());
                    } else if progress.near.as_ref().is_some_and(|run| run.pass.id == id) {
                        Self::end_near(&mut progress, true, &mut near_misses);
                    } else if progress.full.as_ref().is_some_and(|run| run.pass.id == id) {
                        let mut run = progress.full.take();
                        let is_good = run.as_mut().is_some_and(|run| run.pass.ended_well());
                        let events = run.map_or(Vec::new(), |run| {
                            run.pass.finish();
                            run.events
                        });
                        if is_good || !events.is_empty() {
                            full = Some(events);
                        } else if self.input.tells_place {
                            // Perhaps it was the pictures that FFmpeg could not make sense of.
                            self.input.tells_place = false;
                            full_tries = full_tries.min(1);
                        } else {
                            failed = true;
                        }
                    }
                }
                Some((id, news)) => {
                    self.take(&mut progress, id, news);
                    for _ in 0..4096 {
                        match self.news.try_recv() {
                            Ok(Msg::News(id, News::End)) => {
                                let _ = self.tell.send(Msg::News(id, News::End));
                                break;
                            }
                            Ok(Msg::News(id, news)) => self.take(&mut progress, id, news),
                            Ok(Msg::Stop) => return Err(Stopped),
                            Ok(Msg::Jumped) => {}
                            Err(_) => break,
                        }
                    }
                }
                None => {}
            }

            if progress.near.as_ref().is_some_and(|run| {
                run.reached > run.from + BEHIND + AHEAD + LATE || run.started.elapsed() > NEAR_LIMIT
            }) {
                Self::end_near(&mut progress, false, &mut near_misses);
            }
            if let Some(run) = &progress.full
                && run.moved.elapsed() > STALLED
            {
                progress.extra.extend(run.events.iter().cloned());
                progress.parts.push((0, run.reached));
                progress
                    .full
                    .take()
                    .into_iter()
                    .for_each(|run| run.pass.finish());
            }
            if progress.is_too_much {
                full = progress.full.take().map(|run| {
                    run.pass.finish();
                    run.events
                });
            }
            // Nothing runs and nothing more will be tried: only the short runs go on.
            failed |= progress.full.is_none()
                && full.is_none()
                && full_tries >= 2
                && (near_misses >= 3 || !is_stream);
            if wants_fonts
                && self.check.is_styled
                && self.header.as_ref().is_some_and(|h| h.is_native)
            {
                wants_fonts = false;
                fonts = self.start_fonts();
            }
        }

        let is_too_much = progress.is_too_much;
        if let Some(run) = progress.near.take() {
            run.pass.finish();
        }
        let is_empty = full.as_ref().is_none_or(Vec::is_empty) && progress.extra.is_empty();
        if failed && is_empty {
            *lock(&self.shared.error) = Some(CANNOT_READ.into());
        }
        if let Some(events) = full {
            let wanted = self.shared.wanted.load(Ordering::Relaxed);
            self.show(events.clone(), wanted);
            while fonts
                .as_ref()
                .is_some_and(|run| run.started.elapsed() < FONT_LIMIT)
            {
                if let Some((id, News::End)) = self.wait(TICK)?
                    && fonts.as_ref().is_some_and(|run| run.pass.id == id)
                {
                    has_fonts = true;
                    break;
                }
            }
            if has_fonts || fonts.is_some() {
                self.end_fonts(fonts.take());
            }
            if !is_too_much {
                let _ = self.write_file(events);
            }
        }
        Ok(())
    }

    /// The next news, or `None` when there was none in time.
    fn wait(&self, time: Duration) -> Result<Option<(u32, News)>, Stopped> {
        if self.shared.stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        match self.news.recv_timeout(time) {
            Ok(Msg::News(id, news)) => Ok(Some((id, news))),
            Ok(Msg::Jumped) | Err(RecvTimeoutError::Timeout) => Ok(None),
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => Err(Stopped),
        }
    }

    fn start(&mut self, part: Part) -> std::io::Result<Pass> {
        self.next_id += 1;
        feed::start(&self.ffmpeg, &self.input, part, self.next_id, &self.tell)
    }

    fn take(&mut self, progress: &mut Progress, id: u32, news: News) {
        let run = match (&mut progress.full, &mut progress.near) {
            (Some(run), _) if run.pass.id == id => run,
            (_, Some(run)) if run.pass.id == id => run,
            _ => return,
        };
        run.moved = Instant::now();
        match news {
            News::Header(text) => {
                if self.header.is_none() {
                    self.header = Some(Arc::new(Header::parse(&text)));
                }
            }
            News::Event(mut event) => {
                let header = self.header.get_or_insert_default().clone();
                self.check.add(&header, &mut event);
                if self.check.is_styled {
                    self.shared.is_styled.store(true, Ordering::Relaxed);
                }
                run.reached = run.reached.max(event.start);
                // A line of no length was switched off by whoever wrote it. Other kinds just do
                // not say when a line ends.
                if header.is_native && event.end == ass::OPEN {
                    return;
                }
                run.events.push(Arc::new(event));
                progress.is_dirty = true;
            }
            News::Reached(at) => run.reached = run.reached.max(at - LATE),
            News::TooMuch => progress.is_too_much = true,
            News::End => {}
        }
    }

    /// Stops the short run and keeps what it found.
    fn end_near(progress: &mut Progress, is_whole: bool, misses: &mut u32) {
        let Some(run) = progress.near.take() else {
            return;
        };
        run.pass.finish();
        let is_miss = run.reached == run.from && (is_whole || run.started.elapsed() > NEAR_LIMIT);
        *misses = if is_miss { *misses + 1 } else { 0 };
        // At the end of the file there is nothing after the last one.
        let to = if is_whole {
            run.reached.max(run.from + BEHIND + AHEAD)
        } else {
            run.reached
        };
        progress.parts.push((run.from, to));
        progress.extra.extend(run.events);
        // Only grows this far when reading everything does not work.
        if progress.extra.len() > feed::MAX_EVENTS / 4 {
            progress.extra.clear();
            progress.parts.clear();
        }
    }

    /// Puts `events` where `SubTrack::at` finds them.
    fn show(&self, events: Vec<Arc<Event>>, wanted: i64) {
        let Some(header) = &self.header else {
            return;
        };
        let new = Arc::new(Shown::new(header.clone(), events));
        let old = std::mem::replace(&mut *lock(&self.shared.shown), new.clone());
        let bodies = |shown: &Shown| {
            let events = shown.find(wanted);
            events.iter().map(|e| e.body.clone()).collect::<Vec<_>>()
        };
        if bodies(&old) != bodies(&new) {
            (self.repaint)();
        }
    }

    /// Makes a separate file readable for FFmpeg when it is not.
    fn prepare(&mut self) -> Result<(), Stopped> {
        if self.input.stream.is_some() {
            return Ok(());
        }
        let path = crate::engine::extended_path(&self.input.path);
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_TEXT_FILE) {
            return Ok(());
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return Ok(());
        };
        let name = self.input.path.file_stem().unwrap_or_default();
        let language = beside::language(&name.to_string_lossy().to_lowercase());
        let Some(text) = charset::read(&bytes, language.as_deref()) else {
            return Ok(());
        };
        if counts_pictures(&text) {
            // What FFmpeg takes when nobody says anything else.
            self.input.fps = self.fps()?.or(Some(24_000.0 / 1001.0));
        }
        let is_plain = std::str::from_utf8(&bytes).is_ok();
        if !is_plain && let Some(folder) = self.folder() {
            let extension = path.extension().and_then(|e| e.to_str());
            let extension = extension
                .filter(|e| e.len() <= 4 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or("srt");
            let path = folder.join(format!("text.{extension}"));
            if std::fs::write(&path, text.as_bytes()).is_ok() {
                self.input.path = path;
            }
        }
        Ok(())
    }

    /// The speed of the video, for the files that say 25 instead of one second.
    fn fps(&self) -> Result<Option<f64>, Stopped> {
        let (tell, answer) = channel();
        let Ok(_process) = feed::start_fps(&self.ffmpeg, &self.video, tell) else {
            return Ok(None);
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(fps) => return Ok(fps),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.shared.stop.load(Ordering::Relaxed) {
                return Err(Stopped);
            }
        }
        Ok(None)
    }

    fn folder(&mut self) -> Option<&Path> {
        if self.folder.is_none() {
            self.folder = Folder::new().ok();
        }
        self.folder.as_ref().map(|folder| folder.path.as_path())
    }

    fn start_fonts(&mut self) -> Option<Run> {
        let folder = self.folder()?.join("fonts");
        self.next_id += 1;
        let pass = feed::start_fonts(
            &self.ffmpeg,
            &self.input.path,
            folder,
            self.next_id,
            &self.tell,
        );
        pass.ok().map(|pass| Run::new(pass, 0))
    }

    fn end_fonts(&mut self, run: Option<Run>) {
        if let Some(run) = run {
            run.pass.finish();
        }
        let fonts = self.folder.as_ref().map(|folder| folder.path.join("fonts"));
        *lock(&self.shared.fonts) = fonts.filter(|fonts| fonts.is_dir());
    }

    fn write_file(&mut self, events: Vec<Arc<Event>>) -> Option<()> {
        let header = self.header.clone()?;
        let path = self.folder()?.join("subs.ass");
        let file = std::fs::File::create_new(&path).ok()?;
        let mut file = std::io::BufWriter::new(file);
        let events = ass::for_file(&header, events);
        header.write_file(&events, &mut file).ok()?;
        file.into_inner().ok()?;
        *lock(&self.shared.file) = Some(path);
        Some(())
    }
}

/// MicroDVD: `{25}{75}Hello`, without a first line that says how many pictures a second has.
fn counts_pictures(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    let parts = |line: &str| {
        let (from, rest) = line.strip_prefix('{')?.split_once('}')?;
        let (to, text) = rest.strip_prefix('{')?.split_once('}')?;
        let from: u32 = from.parse().ok()?;
        (to.is_empty() || to.parse::<u32>().is_ok()).then(|| (from, text.to_owned()))
    };
    parts(first).is_some_and(|(from, text)| from > 1 || text.trim().parse::<f32>().is_err())
}

#[cfg(test)]
mod tests;
