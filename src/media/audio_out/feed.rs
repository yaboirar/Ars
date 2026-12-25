//! The arithmetic of sound output: loudness without clicks, and which part of the sound a
//! device has played.
use super::RATE;
use std::collections::VecDeque;

/// Left and right, as they come from the pipe.
pub type Frame = [i16; 2];
/// Left and right, as they go to the device.
pub type Sample = [f32; 2];

pub const SILENCE: Sample = [0.0; 2];
/// A change of the volume takes 10 ms.
const VOLUME_RAMP: u32 = RATE / 100;
/// Starting and stopping take 5 ms.
pub const FADE: u32 = RATE / 200;
/// The limiter waits this long before it lets go again. Longer than half a wave of the lowest
/// bass, so that it does not follow the wave itself.
const HOLD: u32 = RATE / 50;
const RELEASE_SECS: f32 = 0.15;

/// A value that moves to its goal in a straight line.
struct Ramp {
    value: f32,
    goal: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    fn new(value: f32) -> Self {
        Self {
            value,
            goal: value,
            step: 0.0,
            left: 0,
        }
    }

    fn go_to(&mut self, goal: f32, frames: u32) {
        self.goal = goal;
        self.left = frames.max(1);
        self.step = (goal - self.value) / self.left as f32;
    }

    fn next(&mut self) -> f32 {
        match self.left {
            0 => {}
            1 => {
                self.value = self.goal;
                self.left = 0;
            }
            _ => {
                self.value += self.step;
                self.left -= 1;
            }
        }
        self.value
    }
}

/// Applies the volume, fades and a limiter.
pub struct Shaper {
    volume: Ramp,
    fade: Ramp,
    /// The loudest recent sample above 1, slowly forgotten.
    peak: f32,
    hold: u32,
    release: f32,
}

impl Shaper {
    /// Fades in.
    pub fn new(volume: f32) -> Self {
        let mut fade = Ramp::new(0.0);
        fade.go_to(1.0, FADE);
        Self {
            volume: Ramp::new(volume),
            fade,
            peak: 1.0,
            hold: 0,
            release: (-1.0 / (RELEASE_SECS * RATE as f32)).exp(),
        }
    }

    pub fn set_volume(&mut self, volume: f32) {
        if volume != self.volume.goal {
            self.volume.go_to(volume, VOLUME_RAMP);
        }
    }

    /// Silent after exactly this many frames.
    pub fn fade_out(&mut self, frames: u32) {
        self.fade.go_to(0.0, frames);
    }

    pub fn shape(&mut self, frame: Frame) -> Sample {
        let volume = self.volume.next();
        let sound = frame.map(|s| f32::from(s) / 32768.0 * volume);
        let loudest = sound[0].abs().max(sound[1].abs());
        if loudest >= self.peak {
            self.peak = loudest;
            self.hold = HOLD;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            self.peak = (self.peak * self.release).max(1.0);
        }
        // Turns the sound down instead of cutting off its tops. Does nothing up to 100%.
        let gain = self.fade.next() / self.peak;
        sound.map(|s| s * gain)
    }
}

/// What a device has played, in terms of the sound from the pipe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    /// Frames of the sound heard.
    pub sound: u64,
    /// Frames that follow without a gap.
    pub ahead: u64,
    /// Frames of silence heard since.
    pub silence: u64,
}

struct Span {
    device: u64,
    sound: u64,
    frames: u64,
}

/// Remembers which frames given to the device were sound and which were filled in with silence.
pub struct Timeline {
    spans: VecDeque<Span>,
    device: u64,
    sound: u64,
}

impl Timeline {
    /// For a device that has played nothing yet and goes on at frame `sound`.
    pub fn new(sound: u64) -> Self {
        Self {
            spans: VecDeque::from([Span {
                device: 0,
                sound,
                frames: 0,
            }]),
            device: 0,
            sound,
        }
    }

    /// Frames given to the device so far.
    pub fn written(&self) -> u64 {
        self.device
    }

    pub fn add(&mut self, sound: u64, silence: u64) {
        if sound > 0 {
            match self.spans.back_mut() {
                Some(last) if last.device + last.frames == self.device => last.frames += sound,
                _ => self.spans.push_back(Span {
                    device: self.device,
                    sound: self.sound,
                    frames: sound,
                }),
            }
            self.sound += sound;
        }
        self.device += sound + silence;
    }

    /// `played` is what the device says. Must not go back by more than a device buffer.
    pub fn progress(&mut self, played: u64) -> Progress {
        let played = played.min(self.device);
        while self.spans.len() > 1 && self.spans[1].device <= played {
            self.spans.pop_front();
        }
        let Some(span) = self.spans.front() else {
            return Progress {
                sound: self.sound,
                ahead: 0,
                silence: 0,
            };
        };
        let since = played.saturating_sub(span.device);
        let into = since.min(span.frames);
        Progress {
            sound: span.sound + into,
            ahead: span.frames - into,
            silence: since - into,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loud(shaper: &mut Shaper, frames: usize, level: i16) -> Vec<f32> {
        (0..frames)
            .map(|_| shaper.shape([level, level])[0])
            .collect()
    }

    fn biggest_step(sound: &[f32]) -> f32 {
        sound
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn audio_volume_changes_without_clicks() {
        let mut shaper = Shaper::new(1.0);
        let start = loud(&mut shaper, 1000, 16384);
        assert!(start[0] < 0.01 && (start[999] - 0.5).abs() < 1e-6);
        assert!(biggest_step(&start) < 0.003);

        shaper.set_volume(0.0);
        let down = loud(&mut shaper, 1000, 16384);
        assert!(biggest_step(&down) < 0.002);
        assert_eq!(down[VOLUME_RAMP as usize - 1], 0.0);

        // Dragging the slider: a new goal before the last one is reached.
        let mut dragged = Vec::new();
        for step in 1..=20 {
            shaper.set_volume(step as f32 / 20.0);
            dragged.extend(loud(&mut shaper, 100, 16384));
        }
        dragged.extend(loud(&mut shaper, 1000, 16384));
        assert!(biggest_step(&dragged) < 0.002);
        assert!((dragged.last().unwrap() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn audio_fades_out_to_exact_silence() {
        for frames in [1, 7, FADE] {
            let mut shaper = Shaper::new(1.0);
            loud(&mut shaper, 500, 16384);
            shaper.fade_out(frames);
            let out = loud(&mut shaper, frames as usize + 10, 16384);
            assert!(out[frames as usize - 1..].iter().all(|s| *s == 0.0));
            assert!(out[..frames as usize - 1].iter().all(|s| *s > 0.0));
        }
    }

    #[test]
    fn audio_up_to_full_volume_is_left_alone() {
        let mut shaper = Shaper::new(1.0);
        loud(&mut shaper, 500, 0);
        for level in [i16::MIN, i16::MAX, -1, 0, 1, 12345] {
            let [left, right] = shaper.shape([level, 0]);
            assert_eq!(left, f32::from(level) / 32768.0);
            assert_eq!(right, 0.0);
        }
    }

    #[test]
    fn audio_above_full_volume_never_clips() {
        let mut shaper = Shaper::new(2.0);
        loud(&mut shaper, 500, 0);
        let wave = |i: usize, level: f32| {
            let phase = i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32;
            (phase.sin() * level * 32767.0) as i16
        };
        // Loud: the shape survives, only smaller.
        let out: Vec<f32> = (0..RATE as usize)
            .map(|i| shaper.shape([wave(i, 1.0), wave(i, 0.5)]))
            .inspect(|s| assert!(s[0].abs() <= 1.0 && s[1].abs() <= 1.0))
            .map(|s| s[0])
            .collect();
        let late = &out[RATE as usize / 2..];
        let flat = |w: &[f32]| w[0].abs() > 0.99 && w[0] == w[1] && w[1] == w[2];
        assert!(!late.windows(3).any(flat), "cut off tops");
        // Quiet again: back to twice the level.
        for i in 0..RATE as usize {
            shaper.shape([wave(i, 0.1), 0]);
        }
        assert_eq!(shaper.shape([3277, 0])[0], 3277.0 / 16384.0);
    }

    #[test]
    fn audio_timeline_leaves_filled_in_silence_out() {
        let at = |sound, ahead, silence| Progress {
            sound,
            ahead,
            silence,
        };
        let mut timeline = Timeline::new(1000);
        assert_eq!(timeline.progress(0), at(1000, 0, 0));
        timeline.add(100, 0);
        timeline.add(50, 30);
        assert_eq!(timeline.progress(0), at(1000, 150, 0));
        assert_eq!(timeline.progress(120), at(1120, 30, 0));
        assert_eq!(timeline.progress(160), at(1150, 0, 10));
        timeline.add(0, 40);
        timeline.add(200, 0);
        assert_eq!(timeline.progress(219), at(1150, 0, 69));
        assert_eq!(timeline.progress(220), at(1150, 200, 0));
        assert_eq!(timeline.progress(420), at(1350, 0, 0));
        // A device that counts more than it was given.
        assert_eq!(timeline.progress(9999), at(1350, 0, 0));
        assert_eq!(timeline.written(), 420);
        assert_eq!(timeline.spans.len(), 1);
    }

    #[test]
    fn audio_timeline_can_begin_with_silence() {
        let mut timeline = Timeline::new(7);
        timeline.add(0, 480);
        timeline.add(480, 0);
        assert_eq!(timeline.progress(100).sound, 7);
        assert_eq!(timeline.progress(100).ahead, 0);
        assert_eq!(timeline.progress(500).sound, 27);
    }
}
