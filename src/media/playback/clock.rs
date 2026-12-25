//! Where playback is.
use crate::media::audio_out::Position;
use std::time::Instant;

/// Further apart than this, the clock no longer eases towards the sound.
const APART: f64 = 0.08;
/// Standing still for this long counts as waiting.
const HELD: f64 = 0.4;

/// What the sound says: it began at `base` seconds into the file.
#[derive(Clone, Copy, Debug)]
pub struct Heard {
    pub base: f64,
    pub speed: f64,
    pub position: Position,
}

/// Follows the sound while there is any and wall time otherwise. Never goes backwards while it
/// runs.
#[derive(Debug)]
pub struct Clock {
    at: f64,
    /// While running, the moment `at` was last brought up to date.
    updated: Option<Instant>,
    /// Since when `at` has not moved although it should.
    held: Option<Instant>,
    /// The sound has begun to move.
    is_heard: bool,
}

impl Clock {
    pub fn new(at: f64) -> Self {
        Self {
            at,
            updated: None,
            held: None,
            is_heard: false,
        }
    }

    pub fn at(&self) -> f64 {
        self.at
    }

    pub fn is_running(&self) -> bool {
        self.updated.is_some()
    }

    /// Stops and goes to `at`.
    pub fn set(&mut self, at: f64) {
        *self = Self::new(at);
    }

    pub fn run(&mut self, now: Instant) {
        self.updated.get_or_insert(now);
    }

    pub fn pause(&mut self) {
        self.updated = None;
        self.held = None;
    }

    /// Another sound takes over, which needs a moment before it moves.
    pub fn expect_sound(&mut self) {
        self.is_heard = false;
    }

    /// Whether the sound has kept it waiting for a while.
    pub fn is_held(&self, now: Instant) -> bool {
        self.held
            .is_some_and(|since| now.saturating_duration_since(since).as_secs_f64() > HELD)
    }

    pub fn advance(&mut self, now: Instant, heard: Option<Heard>, speed: f64) -> f64 {
        let Some(updated) = self.updated else {
            return self.at;
        };
        let passed = now.saturating_duration_since(updated).as_secs_f64();
        let on_its_own = self.at + passed * speed;
        let next = match heard {
            Some(Heard {
                base,
                speed,
                position: Position::Playing(secs),
            }) => {
                let sound = base + secs * speed;
                self.is_heard |= secs > 0.0;
                let ahead = sound - on_its_own;
                if !self.is_heard || ahead < -APART * speed.max(1.0) {
                    // The device is not that far yet.
                    self.at.max(sound.min(on_its_own))
                } else if ahead > APART * speed.max(1.0) {
                    sound
                } else {
                    on_its_own + ahead * (passed * 4.0).min(1.0)
                }
            }
            _ => on_its_own,
        };
        if next > self.at {
            self.at = next;
            self.held = None;
        } else if passed > 0.0 {
            self.held.get_or_insert(updated);
        }
        self.updated = Some(now.max(updated));
        self.at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn after(base: Instant, secs: f64) -> Instant {
        base + Duration::from_secs_f64(secs)
    }

    fn playing(base: f64, secs: f64) -> Option<Heard> {
        Some(Heard {
            base,
            speed: 1.0,
            position: Position::Playing(secs),
        })
    }

    #[test]
    fn playback_clock_runs_on_wall_time_without_sound() {
        let t = Instant::now();
        let mut clock = Clock::new(10.0);
        assert_eq!(clock.advance(after(t, 5.0), None, 1.0), 10.0);
        clock.run(t);
        assert!((clock.advance(after(t, 1.0), None, 1.0) - 11.0).abs() < 1e-9);
        assert!((clock.advance(after(t, 2.0), None, 2.0) - 13.0).abs() < 1e-9);
        clock.pause();
        assert!((clock.advance(after(t, 9.0), None, 2.0) - 13.0).abs() < 1e-9);
    }

    #[test]
    fn playback_clock_waits_for_the_device_and_then_follows_it_without_going_back() {
        let t = Instant::now();
        let mut clock = Clock::new(5.0);
        clock.run(t);
        // A Bluetooth headset wakes up.
        assert_eq!(clock.advance(after(t, 0.3), playing(5.0, 0.0), 1.0), 5.0);
        assert_eq!(clock.advance(after(t, 0.9), playing(5.0, 0.0), 1.0), 5.0);
        assert!(clock.is_held(after(t, 0.9)));
        let mut last = 5.0;
        // The device moves in steps, and the clock does not.
        for i in 1..300 {
            let secs = f64::from(i) * 0.005;
            let stepped = (secs / 0.01).floor() * 0.01;
            let at = clock.advance(after(t, 0.9 + secs), playing(5.0, stepped), 1.0);
            assert!(at >= last, "{at} after {last}");
            assert!((at - 5.0 - secs).abs() < 0.03, "{at} at {secs}");
            last = at;
        }
        assert!(!clock.is_held(after(t, 2.4)));
    }

    #[test]
    fn playback_clock_goes_on_where_the_sound_ends() {
        let t = Instant::now();
        let mut clock = Clock::new(0.0);
        clock.run(t);
        for i in 1..=10 {
            let secs = f64::from(i) * 0.1;
            clock.advance(after(t, secs), playing(0.0, secs), 1.0);
        }
        let over = Some(Heard {
            base: 0.0,
            speed: 1.0,
            position: Position::Stopped {
                secs: 1.0,
                at: after(t, 1.0),
            },
        });
        assert!((clock.advance(after(t, 1.5), over, 1.0) - 1.5).abs() < 0.01);
        assert!((clock.advance(after(t, 4.0), over, 1.0) - 4.0).abs() < 0.01);
    }

    #[test]
    fn playback_clock_holds_when_the_sound_runs_dry() {
        let t = Instant::now();
        let mut clock = Clock::new(0.0);
        clock.run(t);
        for i in 1..=10 {
            let secs = f64::from(i) * 0.1;
            clock.advance(after(t, secs), playing(0.0, secs), 1.0);
        }
        for i in 11..=30 {
            clock.advance(after(t, f64::from(i) * 0.1), playing(0.0, 1.0), 1.0);
        }
        assert!(clock.at() < 1.2, "{}", clock.at());
        assert!(clock.is_held(after(t, 3.0)));
    }
}
