//! The sound between FFmpeg and the sound device.
use super::clock::Heard;
use super::core::Process;
use crate::media::audio_out::{AudioOut, FRAME_BYTES, Loudness, Position, RATE};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What needs another decoder to change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tune {
    pub track: usize,
    pub speed: f64,
    pub delay: f64,
}

/// What the pipe has told so far.
#[derive(Default)]
struct Pipe {
    /// Where the first frame belongs that was passed on.
    base: Mutex<Option<f64>>,
    /// Bytes that came from FFmpeg.
    came: AtomicU64,
    is_over: AtomicBool,
    /// Since when it waits for FFmpeg.
    waiting: Mutex<Option<Instant>>,
}

/// Where playback is now, asked when the first sound comes in.
pub type Now = Box<dyn Fn() -> f64 + Send>;

/// Passes on the sound, beginning with the moment that is right by then.
struct Tap<R> {
    input: R,
    pipe: Arc<Pipe>,
    from: f64,
    speed: f64,
    /// Bytes of silence to begin with.
    silence: usize,
    now: Option<Now>,
    /// The start of a frame that came in parts.
    kept: Vec<u8>,
}

/// The time a new sound needs until it can be heard.
const START_UP: f64 = 0.05;

impl<R: Read> Tap<R> {
    fn fill(&mut self, buf: &mut [u8]) -> usize {
        *lock(&self.pipe.waiting) = Some(Instant::now());
        let count = loop {
            match self.input.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                result => break result.unwrap_or(0),
            }
        };
        *lock(&self.pipe.waiting) = None;
        self.pipe.came.fetch_add(count as u64, Ordering::Relaxed);
        if count == 0 {
            self.pipe.is_over.store(true, Ordering::Release);
        }
        count
    }

    /// Reads past what has already been played by another sound.
    fn catch_up(&mut self, now: &Now) {
        let mut bytes = [0; 8192];
        let first = self.fill(&mut bytes);
        let ahead = now() + START_UP * self.speed - self.from;
        let skip = (ahead.max(0.0) / self.speed * f64::from(RATE)) as usize * FRAME_BYTES;
        let mut got = first;
        let mut start = 0;
        let mut end = first;
        while got < skip && end > start {
            start = 0;
            end = self.fill(&mut bytes);
            got += end;
        }
        let over = got.saturating_sub(skip).min(end - start);
        self.kept = bytes[end - over..end].to_vec();
        let skipped = (got - over) / FRAME_BYTES;
        self.from += skipped as f64 / f64::from(RATE) * self.speed;
    }
}

impl<R: Read> Read for Tap<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(now) = self.now.take() {
            self.catch_up(&now);
        }
        lock(&self.pipe.base).get_or_insert(self.from);
        if self.silence > 0 {
            let count = self.silence.min(buf.len());
            buf[..count].fill(0);
            self.silence -= count;
            return Ok(count);
        }
        if !self.kept.is_empty() {
            let count = self.kept.len().min(buf.len());
            buf[..count].copy_from_slice(&self.kept[..count]);
            self.kept.drain(..count);
            return Ok(count);
        }
        Ok(self.fill(buf))
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One run of a sound track, from one place on.
pub struct Sound {
    pub tune: Tune,
    /// Where it was started, in seconds of the file.
    pub from: f64,
    /// The same place in the sound track, which can be delayed.
    in_file: f64,
    pub is_started: bool,
    out: AudioOut,
    pipe: Arc<Pipe>,
    /// Stopped before the device, so that nobody waits for the pipe.
    process: Option<Process>,
}

impl Sound {
    /// `now` is asked where to begin, when the sound is meant to take over from another one.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        mut process: Process,
        tune: Tune,
        from: f64,
        in_file: f64,
        now: Option<Now>,
        loudness: Arc<Loudness>,
    ) -> Option<Self> {
        let input = process.0.child.stdout.take()?;
        let pipe = Arc::new(Pipe::default());
        // With a delay, the very start of the video has no sound yet.
        let early = (tune.delay - from).max(0.0);
        let silence = (early / tune.speed * f64::from(RATE)) as usize * FRAME_BYTES;
        let tap = Tap {
            input,
            pipe: Arc::clone(&pipe),
            from,
            speed: tune.speed,
            silence,
            now: now.filter(|_| silence == 0),
            kept: Vec::new(),
        };
        Some(Self {
            tune,
            from,
            in_file,
            is_started: false,
            out: AudioOut::open(Box::new(tap), loudness),
            pipe,
            process: Some(process),
        })
    }

    /// Where the first sound belongs, once that is known.
    pub fn base(&self) -> Option<f64> {
        *lock(&self.pipe.base)
    }

    pub fn is_ready(&self) -> bool {
        self.out.is_ready()
    }

    pub fn start(&mut self) {
        self.is_started = true;
        self.out.start();
    }

    pub fn set_paused(&self, paused: bool) {
        self.out.set_paused(paused);
    }

    pub fn heard(&self) -> Option<Heard> {
        self.is_started.then(|| Heard {
            base: self.base().unwrap_or(self.from),
            speed: self.tune.speed,
            position: self.out.position(),
        })
    }

    /// No more sound comes, for whatever reason.
    pub fn is_silent(&self) -> bool {
        matches!(self.out.position(), Position::Stopped { .. })
    }

    /// FFmpeg has nothing more. The device may still have some to play.
    pub fn is_over(&self) -> bool {
        self.pipe.is_over.load(Ordering::Acquire)
    }

    pub fn has_come(&self) -> bool {
        self.pipe.came.load(Ordering::Relaxed) > 0
    }

    /// How far into the file FFmpeg came.
    pub fn reached(&self) -> f64 {
        let secs =
            self.pipe.came.load(Ordering::Relaxed) as f64 / (f64::from(RATE) * FRAME_BYTES as f64);
        self.in_file + self.tune.delay + secs * self.tune.speed
    }

    /// FFmpeg has not sent anything for this long although it should.
    pub fn is_stuck(&self, limit: Duration) -> bool {
        lock(&self.pipe.waiting).is_some_and(|since| since.elapsed() > limit)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        // Without the process, the pipe ends and the threads behind it as well.
        drop(self.process.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts up, one per frame.
    fn counting(frames: u32) -> Vec<u8> {
        (0..frames).flat_map(u32::to_le_bytes).collect()
    }

    fn tap(input: &[u8], silence: usize, now: Option<f64>) -> Tap<&[u8]> {
        Tap {
            input,
            pipe: Arc::default(),
            from: 10.0,
            speed: 2.0,
            silence,
            now: now.map(|now| Box::new(move || now) as Now),
            kept: Vec::new(),
        }
    }

    #[test]
    fn sound_begins_where_the_other_one_is_by_then() {
        let input = counting(RATE);
        // 0.25 seconds of sound have passed, and it needs a moment to start.
        let mut tap = tap(&input, 0, Some(10.5));
        let mut out = Vec::new();
        tap.read_to_end(&mut out).unwrap();
        let first = u32::from_le_bytes(out[..4].try_into().unwrap());
        assert!(first.abs_diff(RATE * 3 / 10) <= 1, "{first}");
        assert_eq!(out.len(), (RATE - first) as usize * FRAME_BYTES);
        let base = lock(&tap.pipe.base).unwrap();
        assert!((base - 10.6).abs() < 0.001, "{base}");
        assert!(tap.pipe.is_over.load(Ordering::Relaxed));
    }

    #[test]
    fn sound_that_ends_before_its_turn_is_just_over() {
        let input = counting(1000);
        let mut out = Vec::new();
        tap(&input, 0, Some(99.0)).read_to_end(&mut out).unwrap();
        assert!(out.is_empty());
        tap(&input, 0, Some(3.0)).read_to_end(&mut out).unwrap();
        assert_eq!(out, input);
    }

    #[test]
    fn sound_can_begin_with_silence() {
        let input = counting(100);
        let mut out = Vec::new();
        tap(&input, 4000, None).read_to_end(&mut out).unwrap();
        assert!(out[..4000].iter().all(|b| *b == 0));
        assert_eq!(out[4000..], input);
    }
}
