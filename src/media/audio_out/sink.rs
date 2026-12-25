//! Keeps a sound device fed, whatever happens to the pipe or the device.
use super::feed::{FADE, Frame, SILENCE, Sample, Shaper, Timeline};
use super::{Heard, Loudness, PREROLL, RATE, Shared};
use std::collections::VecDeque;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

/// How long to look for a working device when opening, and in the middle of the sound.
const FIRST_PATIENCE: Duration = Duration::from_millis(500);
const PATIENCE: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_millis(100);
/// A device that has sound but does not move. Long enough for a Bluetooth headset to wake up.
const STALL_LIMIT: Duration = Duration::from_secs(2);
/// How long a fade may take on its way through the device.
const FADE_LIMIT: Duration = Duration::from_millis(150);
/// Sound kept after it was given to the device, to repeat what a pause or a lost device cut off.
const HISTORY: usize = RATE as usize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Trouble {
    /// There is nothing to play sound on.
    NoDevice,
    Failed,
}

/// One stream on a sound device. Only used on the thread that opened it.
pub trait Device {
    /// How many frames fit now. Waits a moment for room while playing.
    fn room(&mut self) -> Result<usize, Trouble>;
    /// Never more than `room` said.
    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble>;
    fn start(&mut self) -> Result<(), Trouble>;
    /// How many frames were heard since the start or the last `flush`, and when that was.
    fn heard(&mut self) -> Result<(u64, Instant), Trouble>;
    /// Stops and forgets what has not been heard.
    fn flush(&mut self) -> Result<(), Trouble>;
    /// Whether the person has moved on to another device.
    fn is_outdated(&mut self) -> bool;
}

enum End {
    Paused,
    Outdated,
    /// It is over: the sound ended, or nobody wants it any more.
    Over,
}

/// Reports the end however the thread ends.
struct StopNotice(Arc<Shared>);

impl Drop for StopNotice {
    fn drop(&mut self) {
        self.0.lock().stop(Instant::now());
        self.0.changed.notify_all();
    }
}

pub fn run<D: Device>(
    shared: Arc<Shared>,
    loudness: Arc<Loudness>,
    open: impl FnMut() -> Result<D, Trouble>,
) {
    let _notice = StopNotice(Arc::clone(&shared));
    let mut sink = Sink {
        shaper: Shaper::new(loudness.gain()),
        shared,
        loudness,
        open,
        queue: VecDeque::new(),
        next: 0,
        pos: 0,
        ended: false,
        starved: false,
        timeline: Timeline::new(0),
        out: Vec::new(),
        trouble_since: None,
        attempts: 0,
    };
    let Some(mut device) = sink.connect(FIRST_PATIENCE) else {
        return;
    };
    if !sink.fill_up() {
        return;
    }
    while let Some(from) = sink.rest() {
        match sink.play(&mut device, from) {
            Ok(End::Paused) => continue,
            Ok(End::Over) => return,
            Ok(End::Outdated) => {}
            Err(_) => {
                sink.trouble_since.get_or_insert_with(Instant::now);
            }
        }
        sink.shared.lock().hold_here(Instant::now());
        drop(device);
        device = match sink.connect(PATIENCE) {
            Some(device) => device,
            None => return,
        };
    }
}

struct Sink<O> {
    shared: Arc<Shared>,
    loudness: Arc<Loudness>,
    open: O,
    /// Sound from the pipe. The part before `pos` went to the device already.
    queue: VecDeque<Frame>,
    pos: usize,
    /// The number of the frame at `pos`.
    next: u64,
    /// The pipe has nothing more than what is in `queue`.
    ended: bool,
    /// The pipe was too slow, so silence is played until there is a bit of sound again.
    starved: bool,
    shaper: Shaper,
    timeline: Timeline,
    out: Vec<Sample>,
    /// Since when nothing was heard because of the device.
    trouble_since: Option<Instant>,
    /// How often a device was opened since something was last heard.
    attempts: u32,
}

impl<D: Device, O: FnMut() -> Result<D, Trouble>> Sink<O> {
    /// `None` when there is no device, or no need for one any more.
    fn connect(&mut self, patience: Duration) -> Option<D> {
        let since = self.trouble_since.unwrap_or_else(Instant::now);
        loop {
            {
                let mut state = self.shared.lock();
                if state.quit || since.elapsed() >= patience {
                    return None;
                }
                if self.attempts > 0 {
                    state = self
                        .shared
                        .changed
                        .wait_timeout(state, RETRY)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                state.busy = Some(Instant::now());
            }
            self.attempts += 1;
            match (self.open)() {
                Ok(device) => return Some(device),
                // A computer without sound should not make anybody wait.
                Err(Trouble::NoDevice) if patience == FIRST_PATIENCE => return None,
                Err(_) => {}
            }
        }
    }

    /// Waits for the first bit of sound. False when there is none.
    fn fill_up(&mut self) -> bool {
        let mut state = self.shared.lock();
        state.busy = None;
        while !state.quit && !state.ended && state.inbox.len() < PREROLL {
            state = self.shared.wait(state);
        }
        state.ready = true;
        !state.quit && !state.inbox.is_empty()
    }

    /// Waits until there should be sound, and tells from where. `None` to give up.
    fn rest(&self) -> Option<u64> {
        let mut state = self.shared.lock();
        state.busy = None;
        while !state.quit && (!state.started || state.paused) {
            state = self.shared.wait(state);
        }
        state.busy = Some(Instant::now());
        (!state.quit).then(|| state.hold.unwrap_or(state.reported))
    }

    fn play(&mut self, device: &mut D, from: u64) -> Result<End, Trouble> {
        if device.is_outdated() {
            return Ok(End::Outdated);
        }
        self.rewind(from);
        self.fill(device)?;
        device.start()?;
        {
            let mut state = self.shared.lock();
            if !state.paused {
                state.hold = None;
            }
            state.heard = Heard::still(from);
        }
        let mut last = 0;
        let mut moved_at = Instant::now();
        loop {
            let now = Instant::now();
            let (quit, pause) = {
                let mut state = self.shared.lock();
                state.busy = Some(now);
                if !state.paused {
                    state.hold = None;
                }
                (state.quit, state.paused)
            };
            if quit || pause {
                self.fade_out(device)?;
                device.flush()?;
                return Ok(if quit { End::Over } else { End::Paused });
            }
            if device.is_outdated() {
                self.fade_out(device)?;
                return Ok(End::Outdated);
            }

            let (played, at) = device.heard()?;
            if played != last {
                last = played;
                moved_at = now;
                self.trouble_since = None;
                self.attempts = 0;
            } else if now.saturating_duration_since(moved_at) >= STALL_LIMIT {
                return Err(Trouble::Failed);
            }
            let progress = self.timeline.progress(played);
            if self.ended && self.pos == self.queue.len() && progress.sound == self.next {
                let over_for = Duration::from_secs_f64(progress.silence as f64 / f64::from(RATE));
                let mut state = self.shared.lock();
                if state.hold.is_none() {
                    state.reported = self.next;
                    state.stop(at.checked_sub(over_for).unwrap_or(at));
                    return Ok(End::Over);
                }
            } else {
                self.shared.lock().heard = Heard {
                    sound: progress.sound,
                    // Until the first movement there is nothing to count on.
                    ahead: if played == 0 { 0 } else { progress.ahead },
                    at,
                };
            }
            self.fill(device)?;
        }
    }

    /// Goes back to the frame `from`, on a device that is empty.
    fn rewind(&mut self, from: u64) {
        let back = usize::try_from(self.next.saturating_sub(from))
            .unwrap_or(usize::MAX)
            .min(self.pos);
        self.pos -= back;
        self.next -= back as u64;
        self.timeline = Timeline::new(self.next);
        self.begin();
    }

    /// Fades in at the volume of this moment.
    fn begin(&mut self) {
        self.shaper = Shaper::new(self.loudness.gain());
        self.starved = false;
    }

    /// Gets sound from the pipe until `want` frames are waiting, if it has that many.
    fn take(&mut self, want: usize) {
        let missing = want.saturating_sub(self.queue.len() - self.pos);
        if missing == 0 || self.ended {
            return;
        }
        let mut state = self.shared.lock();
        let count = missing.min(state.inbox.len());
        self.queue.extend(state.inbox.drain(..count));
        self.ended = state.ended && state.inbox.is_empty();
        self.shared.space_made(&state);
    }

    /// Gives the device what it has room for: sound, or silence when the pipe is too slow.
    fn fill(&mut self, device: &mut D) -> Result<(), Trouble> {
        let room = device.room()?;
        if room == 0 {
            return Ok(());
        }
        // Some sound is always left over, so that it can fade out when no more comes.
        let mut enough = room + FADE as usize;
        if self.starved {
            enough = enough.max(PREROLL);
        }
        self.take(enough);
        let waiting = self.queue.len() - self.pos;
        let runs_dry = waiting < enough && !self.ended;
        if self.starved && !runs_dry {
            self.begin();
        }
        let sound = if self.starved { 0 } else { waiting.min(room) };
        self.starved = runs_dry;
        self.write(device, sound, room, runs_dry)
    }

    /// Plays a bit of fading sound and then silence, until that was heard.
    fn fade_out(&mut self, device: &mut D) -> Result<(), Trouble> {
        let deadline = Instant::now() + FADE_LIMIT;
        let mut end = None;
        while Instant::now() < deadline {
            let room = device.room()?;
            if room > 0 {
                let sound = if end.is_some() || self.starved {
                    0
                } else {
                    (self.queue.len() - self.pos).min(room).min(FADE as usize)
                };
                let faded = self.timeline.written() + sound as u64;
                end.get_or_insert(faded);
                self.write(device, sound, room, true)?;
            }
            if end.is_some_and(|end| self.timeline.written() > end)
                && device.heard()?.0 >= end.unwrap_or(0)
            {
                break;
            }
        }
        Ok(())
    }

    /// Writes `sound` frames of sound and fills up to `room` with silence.
    fn write(
        &mut self,
        device: &mut D,
        sound: usize,
        room: usize,
        fade_out: bool,
    ) -> Result<(), Trouble> {
        self.shaper.set_volume(self.loudness.gain());
        self.out.clear();
        let fade = if fade_out {
            sound.min(FADE as usize)
        } else {
            0
        };
        for (i, frame) in self.queue.range(self.pos..self.pos + sound).enumerate() {
            if fade > 0 && i == sound - fade {
                self.shaper.fade_out(fade as u32);
            }
            self.out.push(self.shaper.shape(*frame));
        }
        self.out.resize(room, SILENCE);
        device.write(&self.out)?;
        self.timeline.add(sound as u64, (room - sound) as u64);
        self.next += sound as u64;
        self.pos += sound;
        let old = self.pos.saturating_sub(HISTORY);
        self.queue.drain(..old);
        self.pos -= old;
        Ok(())
    }
}
