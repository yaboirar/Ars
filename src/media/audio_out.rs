//! Plays sound on the default device and says how far it is.
//!
//! One thread reads the pipe, another one feeds the device, so neither a slow file nor a slow
//! device holds up the other or the caller.
mod feed;
#[cfg(target_os = "linux")]
mod linux;
mod sink;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod wasapi;

use feed::Frame;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub const RATE: u32 = 48_000;
/// Two channels of 16 bits.
pub const FRAME_BYTES: usize = 4;

/// Sound that has to be there before playing starts: 100 ms.
const PREROLL: usize = RATE as usize / 10;
/// The most sound kept from the pipe: 1 second. Reading goes on below `INBOX_LOW`.
const INBOX_FULL: usize = RATE as usize;
const INBOX_LOW: usize = INBOX_FULL / 4 * 3;
/// A sound driver that does not answer at all for this long is given up.
const HUNG: Duration = Duration::from_secs(4);
/// It gets this long to show up again, because the computer may have been asleep.
const HUNG_CHECK: Duration = Duration::from_secs(1);

/// Loudness, changed from any thread and heard right away.
pub struct Loudness {
    volume: AtomicU32,
    muted: AtomicBool,
}

impl Loudness {
    pub fn new(volume: f32, muted: bool) -> Self {
        let loudness = Self {
            volume: AtomicU32::new(0),
            muted: AtomicBool::new(muted),
        };
        loudness.set(volume, muted);
        loudness
    }

    pub fn set(&self, volume: f32, muted: bool) {
        let volume = if volume.is_nan() { 0.0 } else { volume };
        self.volume
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// 0 when muted.
    pub fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f32::from_bits(self.volume.load(Ordering::Relaxed))
        }
    }
}

/// How much has been heard, in seconds of sound since the start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    Playing(f64),
    /// No more sound will come: it ended, or there is no working device.
    Stopped {
        secs: f64,
        at: Instant,
    },
}

/// What the device had played at one moment.
#[derive(Clone, Copy)]
struct Heard {
    sound: u64,
    /// How far it goes on from there by itself.
    ahead: u64,
    at: Instant,
}

impl Heard {
    fn still(sound: u64) -> Self {
        Self {
            sound,
            ahead: 0,
            at: Instant::now(),
        }
    }

    fn by(&self, now: Instant) -> u64 {
        let since = now.saturating_duration_since(self.at).as_secs_f64();
        self.sound + ((since * f64::from(RATE)) as u64).min(self.ahead)
    }
}

struct State {
    /// Sound from the pipe that waits for the device.
    inbox: VecDeque<Frame>,
    /// Nothing more comes from the pipe.
    ended: bool,
    started: bool,
    paused: bool,
    /// Both threads should go away.
    quit: bool,
    ready: bool,
    heard: Heard,
    /// The position stands still here, and the sound goes on from here.
    hold: Option<u64>,
    /// The last position told, which must not go backwards.
    reported: u64,
    stopped: Option<Instant>,
    /// When the device thread was last seen. `None` while it has nothing to do.
    busy: Option<Instant>,
    /// Since when the device thread seems to hang.
    hung_since: Option<Instant>,
}

impl State {
    fn count(&mut self, now: Instant) -> u64 {
        let count = self.hold.unwrap_or_else(|| self.heard.by(now));
        self.reported = self.reported.max(count);
        self.reported
    }

    fn hold_here(&mut self, now: Instant) {
        if self.hold.is_none() {
            self.hold = Some(self.count(now));
        }
    }

    /// Ends it for good. The first call counts.
    fn stop(&mut self, at: Instant) {
        if self.stopped.is_none() {
            self.count(at);
            self.stopped = Some(at);
        }
        self.ready = true;
        self.quit = true;
        self.inbox = VecDeque::new();
    }

    /// Gives up on a sound driver that never comes back from a call.
    fn check_device(&mut self, now: Instant) {
        let hangs = self
            .busy
            .is_some_and(|seen| now.saturating_duration_since(seen) >= HUNG);
        if !hangs {
            self.hung_since = None;
        } else if self.stopped.is_none() {
            let since = *self.hung_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= HUNG_CHECK {
                self.stop(now);
            }
        }
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(State {
                inbox: VecDeque::new(),
                ended: false,
                started: false,
                paused: false,
                quit: false,
                ready: false,
                heard: Heard::still(0),
                hold: None,
                reported: 0,
                stopped: None,
                busy: None,
                hung_since: None,
            }),
            changed: Condvar::new(),
        }
    }

    /// Only ever held for a moment, so the interface may use it too.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes up the reader when it is worth it.
    fn space_made(&self, state: &State) {
        if state.inbox.len() <= INBOX_LOW {
            self.changed.notify_all();
        }
    }
}

/// Tells that the pipe is done, however the reading ends.
struct EndNotice<'a>(&'a Shared);

impl Drop for EndNotice<'_> {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.changed.notify_all();
    }
}

/// Moves sound from the pipe to the inbox until either side is done.
fn read_pipe(mut pcm: Box<dyn Read + Send>, shared: &Shared) {
    let _notice = EndNotice(shared);
    let mut bytes = [0u8; 16 * 1024];
    let mut kept = 0;
    let mut sound: Vec<Frame> = Vec::new();
    loop {
        {
            let mut state = shared.lock();
            if state.inbox.len() >= INBOX_FULL {
                while !state.quit && state.inbox.len() > INBOX_LOW {
                    state = shared.wait(state);
                }
            }
            if state.quit {
                return;
            }
        }
        let count = match pcm.read(&mut bytes[kept..]) {
            Ok(0) => return,
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let filled = kept + count;
        let (frames, rest) = bytes[..filled].as_chunks::<FRAME_BYTES>();
        kept = rest.len();
        sound.clear();
        sound.extend(
            frames
                .iter()
                .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]),
        );
        let mut state = shared.lock();
        if state.quit {
            return;
        }
        state.inbox.extend(&sound);
        drop(state);
        shared.changed.notify_all();
        bytes.copy_within(filled - kept..filled, 0);
    }
}

/// Sound from a pipe on its way to the default device. Dropping it ends the sound; the caller
/// never waits for anything.
pub struct AudioOut {
    shared: Arc<Shared>,
}

impl AudioOut {
    /// Reads 48 kHz stereo 16-bit little-endian sound from `pcm` on another thread. It fills up
    /// a little and then waits for `start`.
    pub fn open(pcm: Box<dyn Read + Send>, loudness: Arc<Loudness>) -> Self {
        #[cfg(windows)]
        let device = wasapi::Stream::open;
        #[cfg(target_os = "linux")]
        let device = linux::Stream::open;
        Self::open_on(pcm, loudness, device)
    }

    fn open_on<D: sink::Device>(
        pcm: Box<dyn Read + Send>,
        loudness: Arc<Loudness>,
        device: impl FnMut() -> Result<D, sink::Trouble> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::new());
        let for_reader = Arc::clone(&shared);
        let for_device = Arc::clone(&shared);
        let started = std::thread::Builder::new()
            .name("ars-sound-pipe".into())
            .spawn(move || read_pipe(pcm, &for_reader))
            .and_then(|_| {
                std::thread::Builder::new()
                    .name("ars-sound".into())
                    .spawn(move || sink::run(for_device, loudness, device))
            });
        if started.is_err() {
            shared.lock().stop(Instant::now());
            shared.changed.notify_all();
        }
        Self { shared }
    }

    /// Whether `start` would be heard at once. Also true when no sound will ever come.
    pub fn is_ready(&self) -> bool {
        let mut state = self.shared.lock();
        state.check_device(Instant::now());
        state.ready
    }

    pub fn start(&self) {
        self.shared.lock().started = true;
        self.shared.changed.notify_all();
    }

    /// The position stands still at once. Later the sound goes on from exactly there.
    pub fn set_paused(&self, paused: bool) {
        let mut state = self.shared.lock();
        if state.paused == paused {
            return;
        }
        state.paused = paused;
        if paused {
            state.hold_here(Instant::now());
        }
        drop(state);
        self.shared.changed.notify_all();
    }

    pub fn position(&self) -> Position {
        let now = Instant::now();
        let mut state = self.shared.lock();
        state.check_device(now);
        let count = match state.stopped {
            Some(_) => state.reported,
            None => state.count(now),
        };
        let secs = count as f64 / f64::from(RATE);
        match state.stopped {
            Some(at) => Position::Stopped { secs, at },
            None => Position::Playing(secs),
        }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.changed.notify_all();
    }
}
