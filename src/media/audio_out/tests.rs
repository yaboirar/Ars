//! Most tests play on a made-up device, so that it can be unplugged or hang. The others play
//! silence on the real one and do nothing on a computer without sound. The limits leave room for
//! a computer that is busy with other tests.
use super::feed::Sample;
use super::sink::{Device, Trouble};
use super::*;
use std::sync::mpsc;

/// Sound that can be recognized at any volume: every frame has its own number, up to 120000.
fn numbered(frames: usize) -> Vec<u8> {
    (0..frames).flat_map(|i| bytes_of(number(i))).collect()
}

fn number(i: usize) -> Frame {
    let sign = |bit: usize| if (i / 30_000) & bit == 0 { 1 } else { -1 };
    [((i % 30_000) as i16 + 1) * sign(1), i16::MAX * sign(2)]
}

fn bytes_of([left, right]: Frame) -> [u8; FRAME_BYTES] {
    let ([a, b], [c, d]) = (left.to_le_bytes(), right.to_le_bytes());
    [a, b, c, d]
}

/// Hands out at most `step` bytes at once.
struct Pieces {
    bytes: Vec<u8>,
    at: usize,
    step: usize,
}

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let rest = &self.bytes[self.at..];
        let count = rest.len().min(self.step).min(buf.len());
        buf[..count].copy_from_slice(&rest[..count]);
        self.at += count;
        Ok(count)
    }
}

fn pieces(bytes: Vec<u8>, step: usize) -> Box<dyn Read + Send> {
    Box::new(Pieces { bytes, at: 0, step })
}

/// Waits for what the test sends, like a pipe. Ends when the test drops the sender.
struct Pipe(mpsc::Receiver<Vec<u8>>, Vec<u8>);

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.1.is_empty() {
            self.1 = self.0.recv().unwrap_or_default();
        }
        let count = self.1.len().min(buf.len());
        buf[..count].copy_from_slice(&self.1[..count]);
        self.1.drain(..count);
        Ok(count)
    }
}

fn pipe() -> (mpsc::Sender<Vec<u8>>, Box<dyn Read + Send>) {
    let (send, receive) = mpsc::channel();
    (send, Box::new(Pipe(receive, Vec::new())))
}

#[derive(Default)]
struct World {
    /// Which device is the default one. `None` without any.
    default: Option<u32>,
    /// Devices that take sound but never play it.
    dead: Vec<u32>,
    /// Every call takes this long.
    hang: Duration,
    /// Everything that was heard, on any device.
    heard: Vec<Sample>,
    opened: usize,
    open_now: usize,
}

#[derive(Clone)]
struct Made(Arc<Mutex<World>>);

impl Made {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(World {
            default: Some(1),
            ..Default::default()
        })))
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, pcm: Box<dyn Read + Send>) -> AudioOut {
        self.open_at(pcm, 1.0)
    }

    fn open_at(&self, pcm: Box<dyn Read + Send>, volume: f32) -> AudioOut {
        let made = self.clone();
        AudioOut::open_on(pcm, Arc::new(Loudness::new(volume, false)), move || {
            let hang = made.world().hang;
            std::thread::sleep(hang);
            let mut world = made.world();
            let id = world.default.ok_or(Trouble::NoDevice)?;
            world.opened += 1;
            world.open_now += 1;
            drop(world);
            Ok(MadeDevice {
                made: made.clone(),
                id,
                waiting: VecDeque::new(),
                played: 0,
                running: None,
            })
        })
    }

    /// The numbers of the frames heard, with the silence left out.
    fn numbers(&self) -> Vec<usize> {
        let world = self.world();
        let sound = world.heard.iter().filter(|s| s[1] != 0.0);
        sound
            .map(|[left, right]| {
                let place = (left / right * f32::from(i16::MAX)).abs().round() as usize - 1;
                let block = usize::from(*left < 0.0) + 2 * usize::from(*right < 0.0);
                block * 30_000 + place
            })
            .collect()
    }
}

struct MadeDevice {
    made: Made,
    id: u32,
    waiting: VecDeque<Sample>,
    played: u64,
    running: Option<Instant>,
}

impl MadeDevice {
    const CAPACITY: usize = 1920;

    fn update(&mut self) -> Result<(), Trouble> {
        let hang = self.made.world().hang;
        std::thread::sleep(hang);
        let mut world = self.made.world();
        if world.default.is_none() {
            return Err(Trouble::Failed);
        }
        if let Some(since) = self.running
            && !world.dead.contains(&self.id)
        {
            let due = since.elapsed().as_secs_f64() * f64::from(RATE);
            let count = (due as u64).saturating_sub(self.played) as usize;
            let count = count.min(self.waiting.len());
            world.heard.extend(self.waiting.drain(..count));
            self.played += count as u64;
        }
        Ok(())
    }
}

impl Device for MadeDevice {
    fn room(&mut self) -> Result<usize, Trouble> {
        if self.running.is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.update()?;
        Ok(Self::CAPACITY - self.waiting.len())
    }

    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble> {
        self.waiting.extend(sound);
        assert!(self.waiting.len() <= Self::CAPACITY);
        Ok(())
    }

    fn start(&mut self) -> Result<(), Trouble> {
        self.update()?;
        self.running = Some(Instant::now());
        Ok(())
    }

    fn heard(&mut self) -> Result<(u64, Instant), Trouble> {
        self.update()?;
        Ok((self.played, Instant::now()))
    }

    fn flush(&mut self) -> Result<(), Trouble> {
        self.update()?;
        self.waiting.clear();
        self.running = None;
        self.played = 0;
        Ok(())
    }

    fn is_outdated(&mut self) -> bool {
        self.made.world().default.is_some_and(|id| id != self.id)
    }
}

impl Drop for MadeDevice {
    fn drop(&mut self) {
        self.made.world().open_now -= 1;
    }
}

fn wait_for(what: &str, limit: f64, mut done: impl FnMut() -> bool) -> f64 {
    let since = Instant::now();
    while !done() {
        assert!(since.elapsed().as_secs_f64() < limit, "{what} never came");
        std::thread::sleep(Duration::from_millis(2));
    }
    since.elapsed().as_secs_f64()
}

fn secs(out: &AudioOut) -> f64 {
    match out.position() {
        Position::Playing(secs) | Position::Stopped { secs, .. } => secs,
    }
}

fn is_over(out: &AudioOut) -> bool {
    matches!(out.position(), Position::Stopped { .. })
}

fn start_when_ready(out: &AudioOut) {
    wait_for("ready", 3.0, || out.is_ready());
    out.start();
}

/// Follows the position to the end. It may only go forward, and not faster than time.
fn follow(out: &AudioOut) -> f64 {
    let mut last = (Instant::now(), secs(out));
    let begin = last.0;
    loop {
        assert!(begin.elapsed() < Duration::from_secs(30), "never ended");
        let over = is_over(out);
        let (now, at) = (Instant::now(), secs(out));
        let (step, time) = (at - last.1, (now - last.0).as_secs_f64());
        assert!(step >= 0.0, "went back from {} to {at}", last.1);
        assert!(step <= time + 0.1, "jumped from {} to {at}", last.1);
        last = (now, at);
        if over {
            return at;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// The order must be right. A pause or a new device may repeat a little, and a fade ends with
/// one frame of silence. `lost` frames may go missing. Returns how many were heard twice.
fn check_order(numbers: &[usize], total: usize, lost: usize) -> usize {
    let mut next = 0;
    for &n in numbers {
        assert!(n <= next + 1 + lost, "{n} after {next}");
        next = next.max(n + 1);
    }
    assert_eq!(next, total);
    numbers
        .windows(2)
        .map(|w| (w[0] + 1).saturating_sub(w[1]))
        .sum()
}

#[test]
fn audio_plays_everything_once_and_ends_at_the_right_place() {
    let total = 33_333;
    for step in [3, 997, 1 << 20] {
        let made = Made::new();
        let mut bytes = numbered(total);
        // Half a frame at the end.
        bytes.extend([1, 2]);
        let out = made.open(pieces(bytes, step));
        assert_eq!(out.position(), Position::Playing(0.0));
        start_when_ready(&out);
        let started = Instant::now();
        assert_eq!(follow(&out), total as f64 / f64::from(RATE));
        let Position::Stopped { secs, at } = out.position() else {
            panic!("still playing");
        };
        let took = (at - started).as_secs_f64();
        assert!(
            (secs - 0.04..secs + 8.0).contains(&took),
            "{took} for {secs}"
        );
        // It stays that way.
        out.set_paused(true);
        out.set_paused(false);
        assert_eq!(out.position(), Position::Stopped { secs, at });

        assert!(made.numbers().into_iter().eq(0..total));
        wait_for("closing", 1.0, || made.world().open_now == 0);
    }
}

#[test]
fn audio_pause_holds_the_position_at_once_and_goes_on_from_there() {
    let total = 60_000;
    let made = Made::new();
    let out = made.open(pieces(numbered(total), 4096));
    start_when_ready(&out);
    wait_for("sound", 2.0, || secs(&out) > 0.3);
    out.set_paused(true);
    let held = secs(&out);
    wait_for("silence", 2.0, || {
        let heard = made.world().heard.len();
        std::thread::sleep(Duration::from_millis(100));
        made.world().heard.len() == heard
    });
    assert_eq!(secs(&out), held);
    out.set_paused(false);
    let resumed = wait_for("sound", 1.0, || secs(&out) > held);
    assert!(resumed < 0.5, "took {resumed}");

    // Many clicks in a row.
    for i in 0..200 {
        let before = secs(&out);
        out.set_paused(i % 2 == 0);
        assert!(secs(&out) >= before);
        std::thread::sleep(Duration::from_millis(i % 7));
    }
    assert_eq!(follow(&out), total as f64 / f64::from(RATE));
    check_order(&made.numbers(), total, 0);
    assert_eq!(made.world().opened, 1);
}

#[test]
fn audio_moves_to_another_device_without_losing_its_place() {
    let total = 72_000;
    let made = Made::new();
    let out = made.open(pieces(numbered(total), 4096));
    start_when_ready(&out);
    // Another one becomes the default.
    wait_for("sound", 2.0, || secs(&out) > 0.3);
    made.world().default = Some(2);
    wait_for("the new device", 1.0, || made.world().opened == 2);
    // Unplugged, and for a moment there is none at all.
    wait_for("sound", 2.0, || secs(&out) > 0.7);
    made.world().default = None;
    std::thread::sleep(Duration::from_millis(400));
    let held = secs(&out);
    assert!((0.7..1.1).contains(&held), "{held}");
    made.world().default = Some(3);
    assert_eq!(follow(&out), total as f64 / f64::from(RATE));
    assert_eq!(made.world().opened, 3);
    assert!(check_order(&made.numbers(), total, 4800) < 2 * 4800);
}

#[test]
fn audio_gives_up_when_the_device_is_gone_for_good() {
    let made = Made::new();
    let out = made.open(pieces(numbered(200_000), 4096));
    start_when_ready(&out);
    wait_for("sound", 2.0, || secs(&out) > 0.2);
    made.world().default = None;
    let took = wait_for("the end", 5.0, || is_over(&out));
    assert!((1.5..4.0).contains(&took), "{took}");
    assert!((0.2..0.6).contains(&secs(&out)));
}

#[test]
fn audio_without_a_device_is_over_at_once() {
    let made = Made::new();
    made.world().default = None;
    // Not even a pipe that never says anything holds it up.
    let (_send, pcm) = pipe();
    let out = made.open(pcm);
    wait_for("ready", 1.0, || out.is_ready());
    assert!(is_over(&out) && secs(&out) == 0.0);
}

#[test]
fn audio_does_not_wait_forever_for_a_dead_device() {
    let made = Made::new();
    made.world().dead = vec![1];
    let out = made.open(pieces(numbered(100_000), 4096));
    start_when_ready(&out);
    let took = wait_for("the end", 7.0, || is_over(&out));
    assert!(took > 2.0, "{took}");
    assert_eq!(secs(&out), 0.0);
    assert_eq!(made.world().opened, 2);
}

#[test]
fn audio_does_not_wait_forever_for_a_driver_that_hangs() {
    let made = Made::new();
    let out = made.open(pieces(numbered(100_000), 4096));
    start_when_ready(&out);
    wait_for("sound", 2.0, || secs(&out) > 0.1);
    made.world().hang = Duration::from_secs(8);
    let took = wait_for("the end", 7.0, || is_over(&out));
    assert!((4.0..6.0).contains(&took), "{took}");
    let since = Instant::now();
    drop(out);
    assert!(since.elapsed() < Duration::from_millis(5));
}

#[test]
fn audio_fills_gaps_of_the_pipe_with_silence() {
    let made = Made::new();
    let (send, pcm) = pipe();
    let out = made.open(pcm);
    let bytes = numbered(48_000);
    let (first, second) = bytes.split_at(20_000 * FRAME_BYTES + 3);
    send.send(first.to_vec()).unwrap();
    start_when_ready(&out);
    // The last 5 ms wait for what follows, or up to 100 ms after an earlier gap.
    let gap = 20_000.0 / f64::from(RATE);
    wait_for("the gap", 4.0, || {
        let held = secs(&out);
        std::thread::sleep(Duration::from_millis(300));
        secs(&out) == held && held >= gap - 0.1
    });
    assert!(secs(&out) <= gap);
    send.send(second.to_vec()).unwrap();
    drop(send);
    assert_eq!(follow(&out), 1.0);

    let heard = made.world().heard.clone();
    let silence = heard.split(|s| s[1] != 0.0).map(<[_]>::len).max();
    assert!(silence > Some(2_000), "{silence:?}");
    assert_eq!(check_order(&made.numbers(), 48_000, 0), 0);
}

#[test]
fn audio_with_nothing_in_it_ends_at_once() {
    let made = Made::new();
    for bytes in [vec![], vec![1, 2, 3]] {
        let out = made.open(pieces(bytes, 1));
        wait_for("the end", 1.0, || is_over(&out));
        assert!(out.is_ready() && secs(&out) == 0.0);
    }
}

#[test]
fn audio_starts_paused_and_survives_a_change_of_volume() {
    let made = Made::new();
    let out = made.open_at(pieces(numbered(9_600), 4096), 0.0);
    out.set_paused(true);
    start_when_ready(&out);
    std::thread::sleep(Duration::from_millis(100));
    assert!(made.world().heard.is_empty() && secs(&out) == 0.0);
    out.set_paused(false);
    // Muted sound takes its time as well.
    assert_eq!(follow(&out), 0.2);
    assert!(made.numbers().is_empty());
}

#[test]
fn audio_leaves_nothing_behind_when_dropped() {
    let made = Made::new();
    for started in [false, true] {
        let (send, pcm) = pipe();
        let out = made.open(pcm);
        send.send(numbered(10_000)).unwrap();
        wait_for("ready", 1.0, || out.is_ready());
        if started {
            out.start();
            wait_for("sound", 1.0, || secs(&out) > 0.05);
        }
        let shared = Arc::downgrade(&out.shared);
        let since = Instant::now();
        drop(out);
        assert!(since.elapsed() < Duration::from_millis(5));
        let took = wait_for("closing", 1.0, || made.world().open_now == 0);
        assert!(took < 0.5, "{took}");
        // Only the reader is left, until its pipe ends.
        wait_for("the thread", 0.5, || shared.strong_count() <= 1);
        drop(send);
        wait_for("the last thread", 1.0, || shared.strong_count() == 0);
    }
}

#[test]
fn audio_keeps_a_bounded_part_of_an_endless_pipe() {
    let made = Made::new();
    let out = made.open(Box::new(std::io::repeat(0)));
    std::thread::sleep(Duration::from_millis(200));
    assert!(out.shared.lock().inbox.len() < INBOX_FULL + 16 * 1024 / FRAME_BYTES);
    let shared = Arc::downgrade(&out.shared);
    drop(out);
    wait_for("the last thread", 1.0, || shared.strong_count() == 0);
}

#[test]
fn audio_loudness_takes_any_number() {
    let loudness = Loudness::new(9.0, false);
    assert_eq!(loudness.gain(), 2.0);
    for (volume, want) in [
        (f32::NAN, 0.0),
        (-1.0, 0.0),
        (f32::INFINITY, 2.0),
        (0.5, 0.5),
    ] {
        loudness.set(volume, false);
        assert_eq!(loudness.gain(), want);
        loudness.set(volume, true);
        assert_eq!(loudness.gain(), 0.0);
    }
}

fn silence(seconds: f64) -> Box<dyn Read + Send> {
    let bytes = (seconds * f64::from(RATE)) as u64 * FRAME_BYTES as u64;
    Box::new(std::io::repeat(0).take(bytes))
}

/// `None` on a computer without sound.
fn open_real(pcm: Box<dyn Read + Send>) -> Option<AudioOut> {
    let out = AudioOut::open(pcm, Arc::new(Loudness::new(0.0, true)));
    wait_for("ready", 6.0, || out.is_ready());
    (!is_over(&out)).then_some(out)
}

#[test]
fn real_audio_device_plays_in_step_with_time() {
    let Some(out) = open_real(silence(2.0)) else {
        return;
    };
    out.start();
    wait_for("sound", 4.0, || secs(&out) > 0.0);
    let begin = (Instant::now(), secs(&out));
    let end = follow(&out);
    let Position::Stopped { at, .. } = out.position() else {
        panic!("still playing");
    };
    let drift = (at - begin.0).as_secs_f64() - (end - begin.1);
    println!("2 s of sound, {:.1} ms off", drift * 1000.0);
    assert_eq!(end, 2.0);
    // A device that runs dry on a busy computer falls behind, but it never runs ahead.
    assert!((-0.05..1.5).contains(&drift), "{drift}");
}

#[test]
fn real_audio_device_survives_a_storm_of_clicks() {
    let Some(out) = open_real(silence(3.0)) else {
        return;
    };
    out.start();
    for i in 0..300_u64 {
        let before = secs(&out);
        out.set_paused(i % 2 == 0);
        assert!(secs(&out) >= before);
        std::thread::sleep(Duration::from_millis(i * 7 % 13));
    }
    out.set_paused(true);
    let held = secs(&out);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(secs(&out), held);
    out.set_paused(false);
    assert_eq!(follow(&out), 3.0);
}

#[cfg(windows)]
#[test]
fn real_audio_device_is_given_back_every_time() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let handles = || {
        let mut count = 0;
        // SAFETY: a valid pointer and the handle of this process.
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        count
    };
    let round = |rounds: u64| {
        let mut left = Vec::new();
        let mut slowest = Duration::ZERO;
        for i in 0..rounds {
            let out = AudioOut::open(silence(60.0), Arc::new(Loudness::new(0.0, true)));
            left.push(Arc::downgrade(&out.shared));
            std::thread::sleep(Duration::from_millis(i * 11 % 60));
            out.start();
            std::thread::sleep(Duration::from_millis(i * 5 % 40));
            let since = Instant::now();
            drop(out);
            slowest = slowest.max(since.elapsed());
        }
        // Waking up a device that nobody uses can take a second on a busy computer.
        let took = wait_for("the last thread", 10.0, || {
            left.iter().all(|shared| shared.strong_count() == 0)
        });
        (slowest, took)
    };
    round(5);
    // Other tests open and close things in between, so only what stays every time counts.
    let stays = (0..4).map(|_| {
        let before = handles();
        let (slowest, took) = round(50);
        let after = handles();
        println!("handles {before} -> {after}, drop {slowest:?}, all gone after {took:.3} s");
        assert!(took < 2.0, "{took}");
        after.saturating_sub(before)
    });
    let stays = stays.min().unwrap();
    assert!(stays < 15, "{stays} handles stay after 50 times");
}

/// Prints how far the position is from the time of the computer.
#[test]
#[ignore = "takes minutes: set ARS_SOUND_SECS"]
fn real_audio_device_long_run() {
    let length = std::env::var("ARS_SOUND_SECS").map_or(180.0, |s| s.parse().unwrap());
    let Some(out) = open_real(silence(length)) else {
        return;
    };
    out.start();
    wait_for("sound", 4.0, || secs(&out) > 0.5);
    let begin = (Instant::now(), secs(&out));
    let (mut low, mut high) = (0.0_f64, 0.0_f64);
    let mut shown = Instant::now();
    while !is_over(&out) {
        let time = begin.0.elapsed().as_secs_f64();
        let off = (secs(&out) - begin.1 - time) * 1000.0;
        if is_over(&out) {
            break;
        }
        (low, high) = (low.min(off), high.max(off));
        if shown.elapsed().as_secs() >= 10 {
            shown = Instant::now();
            println!("{time:.0} s: {off:+.2} ms, between {low:+.2} and {high:+.2}");
        }
        std::thread::sleep(Duration::from_millis(7));
    }
    println!(
        "ended at {}, between {low:+.2} and {high:+.2} ms",
        secs(&out)
    );
}
