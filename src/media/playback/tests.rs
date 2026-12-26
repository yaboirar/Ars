//! Plays real files with the real FFmpeg.
use super::core::Counts;
use super::*;
use crate::media::audio_out::Position;
use crate::media::install::discover_ffmpeg;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

const W: u32 = 320;
const H: u32 = 176;

/// Set `ARS_TEST_FFMPEG` to a folder to test another FFmpeg.
fn ffmpeg() -> Option<FfmpegPaths> {
    let folder = std::env::var_os("ARS_TEST_FFMPEG").map(PathBuf::from);
    let name = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
    match folder {
        Some(folder) => Some(FfmpegPaths {
            ffmpeg: folder.join(name("ffmpeg")),
            ffprobe: folder.join(name("ffprobe")),
        }),
        None => discover_ffmpeg(&crate::engine::data_dir()),
    }
}

/// A folder that is gone when all tests are done with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ars-playback-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn make(&self, ffmpeg: &FfmpegPaths, name: &str, args: &[&str]) -> PathBuf {
        let path = self.0.join(name);
        let out = Command::new(&ffmpeg.ffmpeg)
            .args(["-nostdin", "-y", "-v", "error"])
            .args(args)
            .arg(&path)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{name}: {error}");
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Pictures that show their number as 12 black or white bars.
fn numbered(rate: &str, secs: f64) -> String {
    format!(
        "color=black:s={W}x{H}:r={rate}:d={secs},format=yuv420p,\
         geq=lum='16+219*mod(floor(N/pow(2,floor(X*12/W))),2)':cb=128:cr=128"
    )
}

fn number(frame: &VideoFrame) -> u32 {
    let (w, h) = (frame.width as usize, frame.height as usize);
    (0..12)
        .map(|bit| {
            let at = (h / 2 * w + (bit * 2 + 1) * w / 24) * 4;
            u32::from(frame.pixels[at + 1] > 128) << bit
        })
        .sum()
}

fn center(frame: &VideoFrame) -> [u8; 3] {
    let at = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
    let p = &frame.pixels[at..at + 4];
    assert_eq!(p[3], 255);
    [p[2], p[1], p[0]]
}

/// Plays the part of the interface.
struct Viewer {
    player: Playback,
    frame: Option<VideoFrame>,
    redraw: Arc<AtomicBool>,
    due: Instant,
    last: f64,
    name: String,
}

fn quiet() -> Settings {
    Settings {
        size: [W, H],
        volume: 0.0,
        ..Default::default()
    }
}

impl Viewer {
    fn open(ffmpeg: &FfmpegPaths, path: &Path, start: f64, settings: Settings) -> Self {
        let redraw = Arc::new(AtomicBool::new(true));
        let repaint = {
            let redraw = Arc::clone(&redraw);
            Arc::new(move || redraw.store(true, Ordering::Release))
        };
        let begun = Instant::now();
        let player = Playback::open(ffmpeg.clone(), path.into(), start, settings, repaint);
        assert!(begun.elapsed() < Duration::from_millis(100));
        Self {
            player,
            frame: None,
            redraw,
            due: Instant::now(),
            last: start,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
        }
    }

    /// One round of the interface: draws only when it was asked to.
    fn round(&mut self) {
        let asked = self.redraw.swap(false, Ordering::AcqRel);
        if asked || Instant::now() >= self.due {
            let begun = Instant::now();
            let tick = self.player.poll();
            let took = begun.elapsed();
            assert!(took < Duration::from_millis(150), "{}: {took:?}", self.name);
            if tick.frame.is_some() {
                self.frame = tick.frame;
            }
            self.due = Instant::now() + tick.next.unwrap_or(Duration::from_secs(3600));
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    fn wait(&mut self, what: &str, secs: f64, mut is_done: impl FnMut(&mut Self) -> bool) {
        let begun = Instant::now();
        loop {
            self.round();
            let at = self.player.position();
            if self.player.state() == State::Playing {
                assert!(at >= self.last, "{}: from {} to {at}", self.name, self.last);
            }
            self.last = at;
            if is_done(self) {
                return;
            }
            assert!(
                begun.elapsed().as_secs_f64() < secs,
                "{}: no {what} after {secs} s, {:?} at {at}, {}, number {:?}",
                self.name,
                self.player.state(),
                self.player.shared().lock().describe(),
                self.frame.as_ref().map(number),
            );
        }
    }

    fn wait_ended(&mut self, secs: f64) {
        self.wait("end", secs, |v| v.player.state() == State::Ended);
    }

    fn seek(&mut self, to: f64) {
        self.player.seek(to);
        self.last = to;
        assert!((self.player.position() - to).abs() < 0.01);
    }

    /// The sound and the position tell the same.
    fn sound_gap(&self) -> Option<f64> {
        let mut core = self.player.shared().lock();
        let at = core.tick(Instant::now());
        let heard = core.sound.as_ref()?.heard()?;
        match heard.position {
            Position::Playing(secs) if secs > 0.0 => Some(heard.base + secs * heard.speed - at),
            _ => None,
        }
    }

    /// Waits until the right picture is there.
    fn settle(&mut self) -> Duration {
        let begun = Instant::now();
        self.wait("picture", 20.0, |v| {
            let core = v.player.shared().lock();
            let shown = core.shown.as_ref().map(|p| p.frame.id);
            let is_seen = shown == v.frame.as_ref().map(|frame| frame.id);
            core.is_exact && is_seen || !matches!(core.stage, Stage::Open | Stage::Opening)
        });
        begun.elapsed()
    }

    fn counts(&self) -> Counts {
        self.player.shared().lock().counts
    }

    fn number(&self) -> u32 {
        number(self.frame.as_ref().unwrap())
    }

    fn info(&self) -> &Info {
        self.player.info().unwrap()
    }
}

/// How many FFmpegs this process has started that still run.
#[cfg(windows)]
fn children() -> usize {
    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        id: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        name: [u16; 260],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, id: u32) -> isize;
        fn Process32FirstW(snapshot: isize, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: isize, entry: *mut Entry) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(2, 0);
        let mut entry: Entry = std::mem::zeroed();
        entry.size = size_of::<Entry>() as u32;
        let mut count = 0;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            let name = String::from_utf16_lossy(&entry.name).to_lowercase();
            if entry.parent == std::process::id() && name.starts_with("ff") {
                count += 1;
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        count
    }
}

#[cfg(not(windows))]
fn children() -> usize {
    let id = std::process::id().to_string();
    let folders = std::fs::read_dir("/proc").unwrap().flatten();
    let stats = folders.filter_map(|f| std::fs::read_to_string(f.path().join("stat")).ok());
    stats
        .filter(|stat| {
            let is_ffmpeg = stat.contains("(ff");
            is_ffmpeg && stat.rsplit(')').next().unwrap().split(' ').nth(2) == Some(&id)
        })
        .count()
}

/// Tests that count threads or need steady time run alone.
fn alone() -> std::sync::RwLockWriteGuard<'static, ()> {
    GATE.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn together() -> std::sync::RwLockReadGuard<'static, ()> {
    GATE.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

static GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[test]
fn playback_plays_to_the_end_with_the_right_pictures() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("plain");
    let clip = folder.make(
        &ffmpeg,
        "clip.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            &numbered("25", 4.0),
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono:d=4",
            "-c:v",
            "libx264",
            "-g",
            "50",
            "-c:a",
            "aac",
        ],
    );
    let mut v = Viewer::open(&ffmpeg, &clip, 0.0, quiet());
    v.wait("start", 10.0, |v| v.player.state() == State::Playing);
    let begun = Instant::now();
    assert_eq!(v.info().video.as_ref().unwrap().width, W);
    let mut seen = Vec::new();
    v.wait("end", 10.0, |v| {
        let at = v.player.position();
        let shown = v.number();
        if seen.last() != Some(&shown) {
            seen.push(shown);
        }
        if v.player.state() == State::Playing && shown < 99 {
            let behind = at - f64::from(shown) / 25.0;
            assert!((-0.01..0.12).contains(&behind), "picture {shown} at {at}");
        }
        v.player.state() == State::Ended
    });
    let took = begun.elapsed().as_secs_f64();
    println!("{} pictures in {took:.2} s, {:?}", seen.len(), v.counts());
    assert!((3.8..4.6).contains(&took), "{took}");
    assert!(
        seen.is_sorted() && seen.len() > 90 && *seen.last().unwrap() == 99,
        "{seen:?}"
    );
    assert!((v.player.position() - 4.0).abs() < 0.2);
    // Again from the start.
    v.player.play();
    v.last = 0.0;
    v.wait("second time", 5.0, |v| {
        v.player.state() == State::Playing && v.player.position() > 0.3
    });
    assert!(v.number() < 40);
}

/// A jump that takes long shows a glimpse of where it comes from. When a part starts again, that
/// would flash up every time.
#[test]
fn playback_repeats_a_part_without_other_pictures_in_between() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("repeat");
    let source = numbered("30", 20.0);
    let args = "-f lavfi -i SOURCE -c:v libx264 -preset ultrafast -g 900";
    let args: Vec<&str> = args
        .split(' ')
        .map(|arg| if arg == "SOURCE" { &source } else { arg })
        .collect();
    let clip = folder.make(&ffmpeg, "clip.mkv", &args);
    let mut v = Viewer::open(&ffmpeg, &clip, 18.0, quiet());
    v.wait("start", 20.0, |v| v.player.position() > 18.3);
    for _ in 0..3 {
        v.player.repeat_from(18.0);
        v.last = 18.0;
        v.wait("part", 20.0, |v| {
            let number = v.number();
            assert!((538..=600).contains(&number), "{number} came in between");
            v.player.state() == State::Playing && v.player.position() > 18.3
        });
    }
}

#[test]
fn playback_jumps_to_the_exact_picture() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("jump");
    let clip = folder.make(
        &ffmpeg,
        "clip.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            &numbered("30000/1001", 20.0),
            "-c:v",
            "libx264",
            "-g",
            "300",
            "-bf",
            "3",
        ],
    );
    let settings = Settings {
        paused: true,
        ..quiet()
    };
    let mut v = Viewer::open(&ffmpeg, &clip, 2.01, settings);
    v.settle();
    assert_eq!(v.player.state(), State::Paused);
    let step = 1001.0 / 30000.0;
    let picture = |at: f64| ((at + 0.002) / step) as u32;
    assert_eq!(v.number(), picture(2.01));
    for at in [
        0.0,
        0.5,
        19.0,
        7.77,
        7.78,
        3.0 * step,
        100.0 * step,
        12.0,
        19.99,
    ] {
        v.seek(at);
        v.settle();
        assert_eq!(v.number(), picture(at), "at {at}");
        assert!((v.player.position() - at).abs() < 0.001);
    }
    // Steps, also across the pictures that are already there.
    v.seek(100.5 * step);
    v.settle();
    let mut now = 100;
    for forward in [true, true, true, false, false, false, false, false, true] {
        v.player.step(forward);
        now = if forward { now + 1 } else { now - 1 };
        v.wait("step", 5.0, |v| v.number() == now);
        assert!((v.player.position() - f64::from(now) * step).abs() < 0.03);
    }
    for _ in 0..25 {
        v.player.step(false);
        now -= 1;
        v.wait("step", 5.0, |v| v.number() == now);
    }
    v.player.play();
    v.last = 0.0;
    v.wait("play", 5.0, |v| {
        v.player.state() == State::Playing && v.number() > now + 10
    });
}

const SILENCE: &str = "anullsrc=r=48000:cl=stereo";

fn h264(folder: &Folder, ffmpeg: &FfmpegPaths, name: &str, secs: f64, sound: f64) -> PathBuf {
    let pictures = numbered("25", secs);
    let mut args = vec!["-f", "lavfi", "-i", &pictures];
    let silence = format!("{SILENCE}:d={sound}");
    if sound > 0.0 {
        args.extend(["-f", "lavfi", "-i", &silence, "-c:a", "aac"]);
    }
    args.extend(["-c:v", "libx264", "-preset", "veryfast", "-g", "100"]);
    folder.make(ffmpeg, name, &args)
}

#[test]
fn playback_keeps_pictures_and_sound_together() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("together");
    let clip = h264(&folder, &ffmpeg, "clip.mkv", 30.0, 30.0);
    let mut v = Viewer::open(&ffmpeg, &clip, 3.0, quiet());
    let mut worst: f64 = 0.0;
    let mut heard = 0;
    for (speed, from) in [
        (1.0, 3.0),
        (2.0, 10.0),
        (0.5, 20.0),
        (4.0, 1.0),
        (1.0, 25.0),
    ] {
        v.player.set_speed(speed);
        v.seek(from);
        v.wait("start", 10.0, |v| v.player.state() == State::Playing);
        let begun = Instant::now();
        v.wait("playing", 5.0, |v| {
            if let Some(gap) = v.sound_gap().filter(|_| begun.elapsed().as_millis() > 200) {
                worst = worst.max(gap.abs() / speed);
                heard += 1;
                let behind = v.player.position() - f64::from(v.number()) / 25.0;
                assert!(
                    (-0.02..0.05 + 0.03 * speed.max(1.0)).contains(&behind),
                    "{behind} at {speed}"
                );
            }
            begun.elapsed() > Duration::from_millis(1500)
        });
        let passed = v.player.position() - from;
        assert!(
            (passed / speed - 1.5).abs() < 0.2,
            "{passed} at speed {speed}"
        );
    }
    v.player.set_volume(9.0, true);
    assert_eq!(
        (v.player.settings().volume, v.player.settings().muted),
        (2.0, true)
    );
    assert_eq!(v.player.shared().loudness.gain(), 0.0);
    // Pausing stops both, and they go on together.
    v.player.pause();
    let at = v.player.position();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(v.player.position(), at);
    v.player.play();
    v.wait("going on", 3.0, |v| v.player.position() > at + 0.3);
    println!(
        "apart by at most {:.1} ms, asked {heard} times",
        worst * 1000.0
    );
    assert!(worst < 0.04, "{worst}");
    // Without a jump, the sound of the new speed takes over.
    v.seek(5.0);
    v.wait("start", 10.0, |v| v.player.state() == State::Playing);
    v.player.set_speed(1.5);
    let mut last = (Instant::now(), v.player.position());
    v.wait("another speed", 5.0, |v| {
        let now = (Instant::now(), v.player.position());
        let passed = (now.0 - last.0).as_secs_f64();
        assert!(
            now.1 - last.1 < passed * 1.5 + 0.2,
            "{} to {}",
            last.1,
            now.1
        );
        last = now;
        let core = v.player.shared().lock();
        core.sound
            .as_ref()
            .is_some_and(|sound| sound.tune.speed == 1.5)
            && now.1 > 7.0
    });
    assert!(v.sound_gap().unwrap().abs() < 0.06);
}

#[test]
fn playback_leaves_nothing_behind() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("drop");
    let clip = h264(&folder, &ffmpeg, "clip.mkv", 20.0, 20.0);
    let ass = folder.0.join("a.srt");
    std::fs::write(&ass, "1\n00:00:00,000 --> 00:00:19,000\nHello\n").unwrap();
    let is_quiet = || {
        let begun = Instant::now();
        while ALIVE.load(Ordering::Relaxed) > 0 || children() > 0 {
            assert!(
                begun.elapsed() < Duration::from_secs(2),
                "{} threads and {} processes",
                ALIVE.load(Ordering::Relaxed),
                children()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        begun.elapsed()
    };
    let mut slowest = Duration::ZERO;
    for wait in [
        0, 5, 20, 40, 60, 80, 100, 130, 160, 200, 250, 300, 400, 600, 900,
    ] {
        let mut v = Viewer::open(&ffmpeg, &clip, 1.0, quiet());
        let begun = Instant::now();
        let mut is_moved = false;
        while begun.elapsed() < Duration::from_millis(wait) {
            v.round();
            if wait > 200 && !is_moved && begun.elapsed().as_millis() as u64 > wait - 100 {
                is_moved = true;
                let file = v.player.add_subtitle_file(ass.clone());
                v.player.set_subtitle(Some(file));
                v.player.seek(10.0);
                v.player.set_size([W / 2, H / 2]);
            }
        }
        let begun = Instant::now();
        drop(v);
        assert!(
            begun.elapsed() < Duration::from_millis(50),
            "{:?}",
            begun.elapsed()
        );
        slowest = slowest.max(is_quiet());
    }
    println!("everything gone after at most {slowest:?}");
}

/// Opens, jumps, plays and ends a clip of 3 seconds with 25 numbered pictures each.
fn try_out(ffmpeg: &FfmpegPaths, clip: &Path, has_sound: bool, slack: u32) {
    let name = clip.file_name().unwrap().to_string_lossy().into_owned();
    let settings = Settings {
        paused: true,
        ..quiet()
    };
    let mut v = Viewer::open(ffmpeg, clip, 0.0, settings);
    let opening = v.settle();
    assert_eq!(v.player.state(), State::Paused, "{name}");
    let info = v.info().clone();
    assert!(info.video.is_some(), "{name}");
    assert_eq!(!info.audio.is_empty(), has_sound, "{name}");
    assert!(v.number() <= slack, "{name}: {}", v.number());
    v.seek(1.61);
    let jumping = v.settle();
    assert!(v.number().abs_diff(40) <= slack, "{name}: {}", v.number());
    v.player.play();
    v.wait("playing", 6.0, |v| v.player.position() > 2.2);
    assert!(
        v.number().abs_diff(55) <= slack + 3,
        "{name}: {}",
        v.number()
    );
    v.wait_ended(8.0);
    assert!(v.number() >= 73 - slack, "{name}: {}", v.number());
    println!(
        "{name}: {opening:?} to open, {jumping:?} to jump, {:?}, {:.2} s",
        info.video.unwrap(),
        info.duration.unwrap_or_default()
    );
}

fn formats(name: &str, list: &[(&str, &str, u32)]) {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new(name);
    let encoders = Command::new(&ffmpeg.ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output()
        .unwrap();
    let encoders = String::from_utf8_lossy(&encoders.stdout).into_owned();
    let pictures = numbered("25", 3.0);
    let silence = format!("{SILENCE}:d=3");
    for (name, options, slack) in list {
        let options: Vec<_> = options.split(' ').collect();
        let has = |option: &str| {
            let at = options
                .iter()
                .position(|o| *o == option)
                .map(|i| options[i + 1]);
            at.is_none_or(|encoder| encoders.contains(&format!(" {encoder} ")))
        };
        if !has("-c:v") || !has("-c:a") {
            println!("{name}: this FFmpeg cannot make it");
            continue;
        }
        let has_sound = !options.contains(&"-an");
        let mut args = vec![
            "-f", "lavfi", "-i", &pictures, "-f", "lavfi", "-i", &silence,
        ];
        args.extend(["-map", "0:v"]);
        if has_sound {
            args.extend(["-map", "1:a"]);
        }
        args.extend(&options);
        let clip = folder.make(&ffmpeg, name, &args);
        try_out(&ffmpeg, &clip, has_sound, *slack);
    }
}

#[test]
fn playback_plays_modern_formats() {
    formats(
        "modern",
        &[
            (
                "h264.mp4",
                "-c:v libx264 -preset veryfast -bf 2 -c:a aac",
                0,
            ),
            (
                "h264-10.mkv",
                "-c:v libx264 -preset veryfast -pix_fmt yuv420p10le -c:a flac",
                0,
            ),
            (
                "hevc-10.mkv",
                "-c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -c:a ac3",
                0,
            ),
            (
                "vp9.webm",
                "-c:v libvpx-vp9 -deadline realtime -cpu-used 8 -c:a libopus",
                0,
            ),
            ("av1.mkv", "-c:v libsvtav1 -preset 12 -c:a libvorbis", 0),
            (
                "av1-aom.mkv",
                "-c:v libaom-av1 -cpu-used 8 -usage realtime -an",
                0,
            ),
            ("h264.ts", "-c:v libx264 -preset veryfast -g 25 -c:a aac", 0),
            (
                "h264-444.mkv",
                "-c:v libx264 -preset veryfast -pix_fmt yuv444p -an",
                0,
            ),
        ],
    );
}

#[test]
fn playback_plays_old_formats() {
    formats(
        "old",
        &[
            ("mpeg2.mpg", "-c:v mpeg2video -q:v 3 -c:a mp2", 1),
            ("mpeg2.ts", "-c:v mpeg2video -q:v 3 -c:a mp2 -ac 1", 1),
            ("mpeg4.avi", "-c:v mpeg4 -q:v 3 -c:a libmp3lame", 1),
            ("wmv2.wmv", "-c:v wmv2 -q:v 3 -c:a wmav2", 1),
            ("flv1.flv", "-c:v flv -q:v 3 -c:a libmp3lame -ar 44100", 1),
            ("mjpeg.avi", "-c:v mjpeg -q:v 3 -c:a pcm_s16le", 1),
            ("theora.ogv", "-c:v libtheora -q:v 8 -c:a libvorbis", 1),
        ],
    );
}

#[test]
fn playback_plays_unusual_formats() {
    formats(
        "unusual",
        &[
            ("prores.mov", "-c:v prores_ks -c:a pcm_s24le", 0),
            (
                "dnxhr.mxf",
                "-c:v dnxhd -profile:v dnxhr_lb -pix_fmt yuv422p -s 960x540 -c:a pcm_s16le",
                1,
            ),
            ("six.mkv", "-c:v libx264 -preset veryfast -c:a ac3 -ac 6", 0),
            ("rgb.mkv", "-c:v ffv1 -pix_fmt bgr0 -an", 0),
            ("moving.gif", "-c:v gif -an", 1),
            (
                "raw.h264",
                "-c:v libx264 -preset veryfast -bsf:v h264_mp4toannexb -f h264 -an",
                1,
            ),
            (
                "wrong-name.avi",
                "-c:v libx264 -preset veryfast -c:a aac -f matroska",
                1,
            ),
            (
                "live.mkv",
                "-c:v libx264 -preset veryfast -c:a aac -f matroska -live 1",
                1,
            ),
            (
                "fragments.mp4",
                "-c:v libx264 -preset veryfast -c:a aac -movflags empty_moov+frag_keyframe",
                2,
            ),
        ],
    );
}

/// The color in the middle of a clip that has only one.
fn color_of(ffmpeg: &FfmpegPaths, clip: &Path) -> ([u8; 3], [u32; 2]) {
    let settings = Settings {
        paused: true,
        size: [1280, 720],
        ..quiet()
    };
    let mut v = Viewer::open(ffmpeg, clip, 0.0, settings);
    v.settle();
    let frame = v.frame.as_ref().unwrap();
    (center(frame), [frame.width, frame.height])
}

#[test]
fn playback_shows_the_right_colors_and_shapes() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("colors");
    let near = |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 5);
    let mut count = 0;
    for (color, want) in [
        ("red", [255, 0, 0]),
        ("lime", [0, 255, 0]),
        ("blue", [0, 0, 255]),
    ] {
        for matrix in ["bt601:smpte170m", "bt709:bt709"] {
            let (out, tag) = matrix.split_once(':').unwrap();
            for range in ["tv", "pc"] {
                let source = format!(
                    "color={color}:s=320x240:r=25:d=0.4,format=rgb24,\
                     scale=out_color_matrix={out}:out_range={range},format=yuv420p"
                );
                let name = format!("{color}-{out}-{range}.mkv");
                let args = [
                    "-f",
                    "lavfi",
                    "-i",
                    &source,
                    "-c:v",
                    "libx264",
                    "-qp",
                    "1",
                    "-colorspace",
                    tag,
                    "-color_range",
                    range,
                ];
                let clip = folder.make(&ffmpeg, &name, &args);
                let (got, size) = color_of(&ffmpeg, &clip);
                assert!(near(got, want), "{name}: {got:?}");
                assert_eq!(size, [960, 720]);
                count += 1;
            }
        }
    }
    // What nobody has labeled: television below 720 lines, HD above.
    for (size, out, shown) in [
        ("640x480", "bt601", [960, 720]),
        ("1280x720", "bt709", [1280, 720]),
    ] {
        let source = format!(
            "color=red:s={size}:r=25:d=0.4,format=rgb24,scale=out_color_matrix={out}:out_range=tv,\
             format=yuv420p,setparams=colorspace=unknown:range=unknown"
        );
        let args = ["-f", "lavfi", "-i", &source, "-c:v", "libx264", "-qp", "1"];
        let clip = folder.make(&ffmpeg, &format!("unlabeled-{size}.mkv"), &args);
        let (got, size) = color_of(&ffmpeg, &clip);
        assert!(near(got, [255, 0, 0]) && size == shown, "{got:?} {size:?}");
    }
    // Shapes.
    let source = "color=red:s=720x576:r=25:d=0.4,setsar=64/45";
    let args = ["-f", "lavfi", "-i", source, "-c:v", "libx264"];
    let clip = folder.make(&ffmpeg, "wide.mkv", &args);
    assert_eq!(color_of(&ffmpeg, &clip).1, [1280, 720]);
    let source = "color=red:s=321x241:r=25:d=0.4,format=yuv444p";
    let args = ["-f", "lavfi", "-i", source, "-c:v", "libx264"];
    let clip = folder.make(&ffmpeg, "odd.mkv", &args);
    let (got, size) = color_of(&ffmpeg, &clip);
    assert!(
        near(got, [255, 0, 0]) && size == [958, 720],
        "{got:?} {size:?}"
    );
    println!("{count} colors are right");
}

#[test]
fn playback_turns_videos_of_phones() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("turned");
    // Red on the left, blue on the right.
    let source = "color=red:s=160x180:r=25:d=0.4[a];color=blue:s=160x180:r=25:d=0.4[b];\
                  [a][b]hstack,format=yuv444p";
    let args = ["-f", "lavfi", "-i", source, "-c:v", "libx264"];
    let plain = folder.make(&ffmpeg, "plain.mp4", &args);
    let plain = plain.to_str().unwrap();
    for (angle, size, top_is_red, left_is_red) in [
        ("90", [404, 720], Some(false), None),
        ("270", [404, 720], Some(true), None),
        ("180", [1280, 720], None, Some(false)),
    ] {
        let args = ["-display_rotation:v:0", angle, "-i", plain, "-c", "copy"];
        let clip = folder.make(&ffmpeg, &format!("{angle}.mp4"), &args);
        let settings = Settings {
            paused: true,
            size: [1280, 720],
            ..quiet()
        };
        let mut v = Viewer::open(&ffmpeg, &clip, 0.0, settings);
        v.settle();
        let frame = v.frame.as_ref().unwrap();
        assert_eq!([frame.width, frame.height], size, "{angle}");
        let is_red = |x: u32, y: u32| frame.pixels[((y * frame.width + x) * 4 + 2) as usize] > 128;
        let (middle, center) = (frame.width / 2, frame.height / 2);
        if let Some(red) = top_is_red {
            assert_eq!(
                [is_red(middle, 20), is_red(middle, 700)],
                [red, !red],
                "{angle}"
            );
        }
        if let Some(red) = left_is_red {
            assert_eq!(
                [is_red(20, center), is_red(1200, center)],
                [red, !red],
                "{angle}"
            );
        }
        let info = v.info().video.clone().unwrap();
        assert_eq!(info.width < info.height, size[0] < size[1]);
    }
}

#[test]
fn playback_shows_hdr_and_interlaced_videos() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("hdr");
    // 58% is about the white of paper in HDR10.
    let source = "color=gray:s=640x360:r=25:d=0.6,format=yuv420p10le,\
                  geq=lum='64+876*0.58':cb=512:cr=512,\
                  setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";
    let args = [
        "-f",
        "lavfi",
        "-i",
        source,
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-color_primaries",
        "bt2020",
        "-color_trc",
        "smpte2084",
        "-colorspace",
        "bt2020nc",
        "-color_range",
        "tv",
    ];
    let clip = folder.make(&ffmpeg, "hdr.mkv", &args);
    let mut v = Viewer::open(&ffmpeg, &clip, 0.0, quiet());
    v.settle();
    assert!(v.info().video.as_ref().unwrap().is_hdr);
    let [r, g, b] = center(v.frame.as_ref().unwrap());
    assert!(
        (195..=235).contains(&r) && r.abs_diff(g) < 4 && g.abs_diff(b) < 4,
        "{r} {g} {b}"
    );

    let source = "testsrc2=s=320x240:r=50:d=2,interlace";
    let args = [
        "-f",
        "lavfi",
        "-i",
        source,
        "-c:v",
        "libx264",
        "-flags",
        "+ildct+ilme",
        "-x264opts",
        "tff=1",
    ];
    let clip = folder.make(&ffmpeg, "interlaced.mkv", &args);
    let mut v = Viewer::open(&ffmpeg, &clip, 0.0, quiet());
    v.settle();
    let info = v.info().video.clone().unwrap();
    assert!(info.is_interlaced && info.fps == 25.0, "{info:?}");
    v.wait_ended(8.0);
    // Both halves of every picture were shown.
    assert!(v.counts().shown > 80, "{:?}", v.counts());
}

#[test]
fn playback_copes_with_uneven_sound_and_music() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("sound");
    for (name, pictures, sound) in [
        ("short.mkv", 3.0, 1.0),
        ("long.mp4", 1.0, 3.0),
        ("none.mkv", 2.0, 0.0),
    ] {
        let clip = h264(&folder, &ffmpeg, name, pictures, sound);
        let mut v = Viewer::open(&ffmpeg, &clip, 0.0, quiet());
        v.wait("start", 10.0, |v| v.player.state() == State::Playing);
        let begun = Instant::now();
        v.wait_ended(8.0);
        let took = begun.elapsed().as_secs_f64();
        let secs: f64 = f64::max(pictures, sound);
        assert!((secs - 0.2..secs + 0.6).contains(&took), "{name}: {took}");
        assert_eq!(v.number(), (pictures * 25.0) as u32 - 1, "{name}");
        assert!((v.player.position() - secs).abs() < 0.2, "{name}");
    }
    // Music with a picture.
    let cover = [
        "-f",
        "lavfi",
        "-i",
        "color=red:s=300x300:r=1:d=1",
        "-frames:v",
        "1",
    ];
    let cover = folder.make(&ffmpeg, "cover.png", &cover);
    let silence = format!("{SILENCE}:d=3");
    let args = [
        "-f",
        "lavfi",
        "-i",
        &silence,
        "-i",
        cover.to_str().unwrap(),
        "-map",
        "0",
        "-map",
        "1",
        "-c:a",
        "flac",
        "-disposition:v",
        "attached_pic",
    ];
    let song = folder.make(&ffmpeg, "song.flac", &args);
    let mut v = Viewer::open(&ffmpeg, &song, 0.0, quiet());
    v.wait("cover", 10.0, |v| v.frame.is_some());
    let frame = v.frame.as_ref().unwrap();
    assert_eq!((frame.width, frame.height), (H, H));
    let red = center(frame);
    assert!(red[0] > 240 && red[1] < 15, "{red:?}");
    assert!(v.info().video.is_none() && v.info().audio.len() == 1);
    v.wait("music", 5.0, |v| v.player.position() > 0.5);
    v.seek(2.0);
    v.wait("music", 5.0, |v| v.player.position() > 2.3);
    v.wait_ended(5.0);
    // Music without one.
    let args = ["-f", "lavfi", "-i", &silence, "-c:a", "libmp3lame"];
    let song = folder.make(&ffmpeg, "song.mp3", &args);
    let mut v = Viewer::open(&ffmpeg, &song, 2.0, quiet());
    v.wait_ended(8.0);
    assert!(v.frame.is_none());
}

#[test]
fn playback_never_gets_stuck_on_broken_files() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("broken");
    let fails = |path: &Path, text: &str| {
        let mut v = Viewer::open(&ffmpeg, path, 0.0, quiet());
        v.wait("failure", 10.0, |v| {
            matches!(v.player.state(), State::Failed(_))
        });
        assert_eq!(
            v.player.state(),
            State::Failed(text.into()),
            "{}",
            path.display()
        );
        // Nothing of this may panic or bring it back.
        v.player.play();
        v.player.seek(3.0);
        v.player.step(false);
        v.player.step(true);
        v.round();
        assert!(matches!(v.player.state(), State::Failed(_)));
    };
    fails(
        &folder.0.join("missing.mkv"),
        "This file was moved or deleted.",
    );
    let write = |name: &str, bytes: &[u8]| {
        let path = folder.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    fails(&write("empty.mkv", b""), crate::media::CANNOT_OPEN);
    let text = "This is not a video. ".repeat(500);
    fails(
        &write("text.mkv", text.as_bytes()),
        crate::media::CANNOT_OPEN,
    );
    fails(
        &write("noise.mp4", &noise(1, 100_000)),
        crate::media::CANNOT_OPEN,
    );

    let args = |kind| -> Vec<&'static str> {
        match kind {
            0 => vec![
                "-c:v",
                "libx264",
                "-g",
                "25",
                "-movflags",
                "faststart",
                "-c:a",
                "aac",
            ],
            1 => vec!["-c:v", "mpeg2video", "-c:a", "mp2"],
            _ => vec!["-c:v", "libx264", "-g", "25", "-c:a", "ac3"],
        }
    };
    let picture = "testsrc2=s=320x176:r=25:d=6,noise=alls=20:allf=t";
    let silence = format!("{SILENCE}:d=6");
    for (kind, name) in [(0, "cut.mp4"), (1, "cut.ts"), (2, "cut.mkv")] {
        let mut all = vec!["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", &silence];
        all.extend(args(kind));
        let bytes = std::fs::read(folder.make(&ffmpeg, name, &all)).unwrap();
        let half = write(&format!("half-{name}"), &bytes[..bytes.len() / 2]);
        let mut v = Viewer::open(&ffmpeg, &half, 0.0, quiet());
        let begun = Instant::now();
        v.wait("end", 25.0, |v| {
            matches!(v.player.state(), State::Ended | State::Failed(_))
        });
        let at = v.player.position();
        println!(
            "{name}, half: {:?} at {at:.2} after {:?}",
            v.player.state(),
            begun.elapsed()
        );
        assert!(v.counts().shown > 30, "{:?}", v.counts());
        // The good part still works.
        v.seek(1.0);
        v.player.play();
        v.wait("good part", 8.0, |v| {
            v.player.state() == State::Playing && v.player.position() > 1.3
        });
        for seed in 0..4 {
            let mut bad = bytes.clone();
            let marks = noise(seed + 7, 120);
            for mark in marks.as_chunks::<4>().0 {
                let at = u32::from_le_bytes(*mark) as usize % (bad.len() - 3000);
                // The start tells what is in the file, and most of it is damaged in the middle.
                if at > 3000 {
                    let len = usize::from(mark[0]) * 4;
                    bad[at..at + len].copy_from_slice(&noise(seed, len));
                }
            }
            let bad = write(&format!("bad-{seed}-{name}"), &bad);
            let settings = Settings {
                speed: 2.0,
                ..quiet()
            };
            let mut v = Viewer::open(&ffmpeg, &bad, 0.0, settings);
            v.wait("end", 25.0, |v| {
                matches!(v.player.state(), State::Ended | State::Failed(_))
            });
            println!(
                "{name}, damage {seed}: {:?} at {:.2}, {} shown",
                v.player.state(),
                v.player.position(),
                v.counts().shown
            );
        }
    }
}

fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    std::iter::repeat_with(next).take(len).collect()
}

#[test]
fn playback_changes_everything_without_a_break() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("change");
    let pictures = numbered("25", 40.0);
    let silence = format!("{SILENCE}:d=40");
    let ass = "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 176\n\n[V4+ Styles]\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
        BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
        BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
        Style: Default,Arial,20,&H00FFFFFF,&H0000FFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,\
        1,0,0,5,0,0,0,1\n\n[Events]\n\
        Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
        Dialogue: 0,0:00:10.00,0:00:39.00,Default,,0,0,0,,{\\pos(0,0)\\an7\\p1\\c&H0000FF&}\
        m 0 0 l 320 0 320 40 0 40{\\p0}\n";
    let ass_file = folder.0.join("signs.ass");
    std::fs::write(&ass_file, ass).unwrap();
    let srt = "1\n00:00:00,000 --> 00:00:39,000\nHello\n";
    let srt_file = folder.0.join("text.srt");
    std::fs::write(&srt_file, srt).unwrap();
    let args = [
        "-f",
        "lavfi",
        "-i",
        &pictures,
        "-f",
        "lavfi",
        "-i",
        &silence,
        "-i",
        srt_file.to_str().unwrap(),
        "-map",
        "0",
        "-map",
        "1",
        "-map",
        "1",
        "-map",
        "2",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "100",
        "-c:a",
        "aac",
        "-metadata:s:a:1",
        "language=jpn",
    ];
    let clip = folder.make(&ffmpeg, "clip.mkv", &args);
    let mut v = Viewer::open(&ffmpeg, &clip, 9.0, quiet());
    v.wait("start", 10.0, |v| v.player.state() == State::Playing);
    let info = v.info().clone();
    assert_eq!((info.audio.len(), info.subtitles.len()), (2, 1));
    assert_eq!(info.audio[1].language.as_deref(), Some("jpn"));

    // The next picture comes in time, whatever is changed.
    let steady = |v: &mut Viewer, what: &str, is_done: &dyn Fn(&Viewer) -> bool| {
        let mut worst: f64 = 0.0;
        v.wait(what, 10.0, |v| {
            let behind = v.player.position() - f64::from(v.number()) / 25.0;
            worst = worst.max(behind);
            is_done(v)
        });
        println!("{what}: pictures at most {:.0} ms old", worst * 1000.0);
        assert!(worst < 0.2, "{what}: {worst}");
    };
    v.player.set_size([640, 352]);
    let width = |v: &Viewer| v.frame.as_ref().unwrap().width;
    steady(&mut v, "bigger", &|v| width(v) == 640);
    for i in 0..60 {
        v.player.set_size([640 - i * 4, 352]);
        v.round();
    }
    steady(&mut v, "being resized", &|v| width(v) == 404);
    v.player.set_audio(Some(1));
    let track = |v: &Viewer| {
        v.player
            .shared()
            .lock()
            .sound
            .as_ref()
            .map(|s| s.tune.track)
    };
    steady(&mut v, "other sound", &|v| track(v) == Some(1));
    v.player.set_delays(0.5, 0.0);
    let delay = |v: &Viewer| {
        v.player
            .shared()
            .lock()
            .sound
            .as_ref()
            .map(|s| s.tune.delay)
    };
    steady(&mut v, "delayed sound", &|v| delay(v) == Some(0.5));
    v.player.set_subtitle(Some(0));
    steady(&mut v, "subtitles", &|v| {
        let lines = v.player.subtitles();
        lines
            .first()
            .is_some_and(|line| line.runs[0].text == "Hello")
    });
    let signs = v.player.add_subtitle_file(ass_file);
    assert_eq!((signs, v.info().subtitles.len()), (1, 2));
    v.player.set_subtitle(Some(signs));
    // The top of the picture turns red.
    let top = |v: &Viewer| {
        let frame = v.frame.as_ref().unwrap();
        let at = ((frame.width * 10 + frame.width / 2) * 4) as usize;
        let p = &frame.pixels[at..at + 3];
        p[2] > 180 && p[1] < 60 && p[0] < 60
    };
    v.wait("signs", 15.0, |v| top(v));
    assert!(v.player.subtitles().is_empty() && v.player.position() < 38.0);
    v.player.set_subtitle(None);
    steady(&mut v, "no subtitles", &|v| !top(v));
    let missing = v.player.add_subtitle_file(folder.0.join("missing.srt"));
    v.player.set_subtitle(Some(missing));
    steady(&mut v, "missing subtitles", &|v| {
        v.player.subtitle_error().is_some()
    });
    v.player.set_subtitle(None);
    v.player.set_speed(2.0);
    v.player.set_hardware(false);
    let at = v.player.position();
    v.wait("faster", 5.0, |v| v.player.position() > at + 2.0);
    // Everything again while nothing moves.
    v.player.pause();
    v.seek(20.01);
    v.settle();
    let number = v.number();
    assert!(number.abs_diff(500) <= 1);
    v.player.set_size([320, 176]);
    v.wait("small while paused", 5.0, |v| width(v) == 320);
    assert_eq!(v.number(), number);
    v.player.set_subtitle(Some(signs));
    v.wait("signs while paused", 15.0, |v| top(v));
    assert_eq!((v.number(), v.player.state()), (number, State::Paused));
    assert!((v.player.position() - 20.01).abs() < 1e-6);
    // They come and go at the right moment, also with a delay.
    let shown_at = |v: &mut Viewer, at: f64| {
        v.seek(at);
        let took = v.settle();
        assert!(took < Duration::from_secs(1), "{took:?}");
        v.wait("signs in the picture", 15.0, |v| {
            let core = v.player.shared().lock();
            core.is_exact && core.has_burned_subtitles()
        });
        v.settle();
        top(v)
    };
    assert_eq!(
        [9.9, 10.1, 38.9, 39.1].map(|at| shown_at(&mut v, at)),
        [false, true, true, false]
    );
    v.player.set_delays(0.0, 2.0);
    v.wait("delayed signs", 15.0, |v| top(v));
    assert_eq!([11.9, 12.1].map(|at| shown_at(&mut v, at)), [false, true]);
}

#[test]
fn playback_survives_hundreds_of_quick_jumps() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("quick");
    let clip = h264(&folder, &ffmpeg, "clip.mp4", 30.0, 30.0);
    let mut v = Viewer::open(&ffmpeg, &clip, 0.0, quiet());
    v.settle();
    let mut random = noise(3, 5000).into_iter().map(f64::from);
    let mut next = |most: f64| random.next().unwrap() / 256.0 * most;
    // Dragging the seek bar for 4 seconds.
    let before = v.counts().shown;
    for i in 0..250 {
        v.seek(f64::from(i) * 0.1 + next(1.0));
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(14) {
            v.round();
        }
    }
    let shown = v.counts().shown - before;
    println!("{shown} pictures while dragging for 4 s");
    assert!(shown > 10, "{shown}");
    assert!(children() <= 6, "{}", children());
    let settled = v.settle();
    println!("the right one {settled:?} after letting go");
    // Everything at once.
    for i in 0..400 {
        match next(9.0) as u32 {
            0 => v.player.play(),
            1 => v.player.pause(),
            2 => v.player.step(i % 2 == 0),
            3 => v.player.set_speed(0.25 + next(3.75)),
            4 => v
                .player
                .set_size([64 + next(600.0) as u32, 64 + next(400.0) as u32]),
            _ => v.player.seek(next(31.0)),
        }
        let begun = Instant::now();
        let rest = next(60.0) as u64;
        while begun.elapsed() < Duration::from_millis(rest) {
            v.round();
        }
    }
    v.player.set_speed(1.0);
    v.player.set_size([W, H]);
    for at in [10.01, 29.0] {
        v.seek(at);
        v.settle();
        v.player.play();
        v.wait("play", 5.0, |v| {
            v.player.state() == State::Playing && v.player.position() > at + 0.3
        });
        let behind = v.player.position() - f64::from(v.number()) / 25.0;
        assert!((-0.01..0.12).contains(&behind), "{behind}");
    }
    v.wait_ended(5.0);
}

/// A Blu-ray subtitle: a red bar near the bottom of a picture of 1920x1080 from `from` to `to`.
fn red_bar(from: f64, to: f64) -> Vec<u8> {
    let mut file = Vec::new();
    let mut part = |at: f64, kind: u8, data: &[u8]| {
        file.extend(b"PG");
        file.extend(((at * 90_000.0) as u32).to_be_bytes());
        file.extend([0; 4]);
        file.push(kind);
        file.extend((data.len() as u16).to_be_bytes());
        file.extend(data);
    };
    let words = |words: &[u16]| -> Vec<u8> { words.iter().flat_map(|w| w.to_be_bytes()).collect() };
    let (x, y, w, h) = (480u16, 900u16, 960u16, 100u16);
    let screen = |number: u16, state: u8, objects: &[u8]| {
        [
            &words(&[1920, 1080])[..],
            &[0x10],
            &number.to_be_bytes(),
            &[state, 0, 0],
            objects,
        ]
        .concat()
    };
    let object = [&[1, 0, 0, 0, 0][..], &words(&[x, y])].concat();
    let window = [&[1, 0][..], &words(&[x, y, w, h])].concat();
    part(from, 0x16, &screen(1, 0x80, &object));
    part(from, 0x17, &window);
    part(from, 0x14, &[0, 0, 1, 81, 240, 90, 255]);
    // Every line is one run of color 1.
    let line = [0, 0xc0 | (w >> 8) as u8, w as u8, 1, 0, 0];
    let lines = line.repeat(usize::from(h));
    let len = (lines.len() as u32 + 4).to_be_bytes();
    part(
        from,
        0x15,
        &[&[0, 0, 0, 0xc0][..], &len[1..], &words(&[w, h]), &lines].concat(),
    );
    part(from, 0x80, &[]);
    part(to, 0x16, &screen(2, 0, &[0]));
    part(to, 0x17, &window);
    part(to, 0x80, &[]);
    file
}

#[test]
fn playback_shows_subtitles_made_of_pictures() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = together();
    let folder = Folder::new("bluray");
    let bar = folder.0.join("bar.sup");
    std::fs::write(&bar, red_bar(0.0, 4.0)).unwrap();
    let pictures = numbered("25", 14.0);
    let bar = bar.to_str().unwrap();
    let args = [
        "-f",
        "lavfi",
        "-i",
        &pictures,
        "-itsoffset",
        "5",
        "-i",
        bar,
        "-map",
        "0",
        "-map",
        "1",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "50",
        "-c:s",
        "copy",
    ];
    let clip = folder.make(&ffmpeg, "clip.mkv", &args);
    let settings = Settings {
        paused: true,
        subtitle: Some(0),
        ..quiet()
    };
    let mut v = Viewer::open(&ffmpeg, &clip, 1.0, settings);
    v.settle();
    let track = v.info().subtitles[0].clone();
    assert!(track.is_picture, "{track:?}");
    let has_bar = |v: &Viewer| {
        let frame = v.frame.as_ref().unwrap();
        let at = ((154 * frame.width + frame.width / 2) * 4) as usize;
        let p = &frame.pixels[at..at + 3];
        p[2] > 180 && p[1] < 80 && p[0] < 80
    };
    let has_at = |v: &mut Viewer, at: f64| {
        v.seek(at);
        v.settle();
        assert!(v.player.subtitles().is_empty());
        assert!(
            v.number().abs_diff((at * 25.0) as u32) <= 1,
            "{} at {at}",
            v.number()
        );
        has_bar(v)
    };
    let seen = [1.01, 4.8, 5.2, 7.01, 8.8, 9.2].map(|at| has_at(&mut v, at));
    assert_eq!(seen, [false, false, true, true, true, false]);
    // They go when nobody wants them.
    assert!(has_at(&mut v, 7.01));
    v.player.set_subtitle(None);
    v.wait("no bar", 5.0, |v| !has_bar(v));
}

/// Big videos go to the graphics card, and come back when it cannot do them.
#[test]
fn playback_uses_the_graphics_card_and_does_without() {
    let Some(ffmpeg) = ffmpeg() else { return };
    let _gate = alone();
    let folder = Folder::new("card");
    let source = "color=red:s=3840x2160:r=60:d=1,format=rgb24,\
                  scale=out_color_matrix=bt709:out_range=tv";
    let hevc = "-c:v libx265 -preset ultrafast -x265-params log-level=none -pix_fmt";
    for (name, options, can_fail) in [
        (
            "h264.mkv",
            "-c:v libx264 -preset ultrafast -pix_fmt yuv420p".to_owned(),
            false,
        ),
        ("hevc.mkv", format!("{hevc} yuv420p10le"), false),
        // Hardly any graphics card knows this kind.
        ("rare.mkv", format!("{hevc} yuv422p10le"), true),
    ] {
        let mut args = vec!["-f", "lavfi", "-i", source, "-colorspace", "bt709"];
        args.extend(options.split(' '));
        let clip = folder.make(&ffmpeg, name, &args);
        let turned = folder.make(
            &ffmpeg,
            &format!("turned-{name}"),
            &[
                "-display_rotation:v:0",
                "90",
                "-i",
                clip.to_str().unwrap(),
                "-c",
                "copy",
            ],
        );
        for (clip, size) in [(clip, [1280, 720]), (turned, [404, 720])] {
            let settings = Settings {
                size: [1280, 720],
                paused: true,
                ..quiet()
            };
            let begun = Instant::now();
            let mut v = Viewer::open(&ffmpeg, &clip, 0.3, settings);
            v.settle();
            let took = begun.elapsed();
            let frame = v.frame.as_ref().unwrap();
            let color = center(frame);
            let engine = v.player.shared().lock().video.as_ref().unwrap().look.engine;
            println!("{name}: {engine:?} {color:?} after {took:?}");
            assert!(color[0] > 247 && color[1] < 8 && color[2] < 8, "{color:?}");
            assert_eq!([frame.width, frame.height], size);
            if can_fail {
                assert_eq!(engine, super::decode::Engine::Software);
            }
            v.player.play();
            v.wait_ended(20.0);
        }
    }
}

/// Give it files with `ARS_MEASURE=a.mp4;b.mkv`, `ARS_SIZE=1920x1080` and a release build.
#[cfg(windows)]
#[test]
#[ignore = "a measurement"]
fn measure_playback() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ffmpeg = ffmpeg().unwrap();
    let files = std::env::var("ARS_MEASURE").unwrap();
    let size = std::env::var("ARS_SIZE").unwrap_or("1920x1080".into());
    let (w, h) = size.split_once('x').unwrap();
    let own = || {
        let mut times = [unsafe { std::mem::zeroed() }; 4];
        let [a, b, c, d] = &mut times;
        unsafe { GetProcessTimes(GetCurrentProcess(), a, b, c, d) };
        let secs = |t: windows_sys::Win32::Foundation::FILETIME| {
            (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) as f64 / 1e7
        };
        secs(times[2]) + secs(times[3])
    };
    let memory = |handle| {
        let mut info: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        unsafe { GetProcessMemoryInfo(handle, &mut info, size) };
        info.WorkingSetSize / 1024 / 1024
    };
    for file in files.split(';') {
        let settings = Settings {
            size: [w.parse().unwrap(), h.parse().unwrap()],
            volume: 0.0,
            hardware: std::env::var_os("ARS_SOFTWARE").is_none(),
            speed: std::env::var("ARS_SPEED").map_or(1.0, |s| s.parse().unwrap()),
            ..Default::default()
        };
        let mut v = Viewer::open(&ffmpeg, Path::new(file), 0.0, settings);
        let begun = Instant::now();
        v.wait("picture", 30.0, |v| v.frame.is_some());
        let opening = begun.elapsed();
        v.wait("playing", 30.0, |v| v.player.position() > 0.5);
        let decoder = |v: &Viewer| {
            let core = v.player.shared().lock();
            let process = core.video.as_ref().and_then(|f| f.process.as_ref());
            process.map_or((0.0, 0), |p| {
                let used = super::control::worked(&p.0.child).unwrap_or_default();
                (used.as_secs_f64(), memory(p.0.child.as_raw_handle()))
            })
        };
        let (before, cpu, child, at) = (v.counts(), own(), decoder(&v), v.player.position());
        let begun = Instant::now();
        let mut late = 0;
        let mut last = 0;
        v.wait("20 seconds", 40.0, |v| {
            let mut core = v.player.shared().lock();
            let at = core.tick(Instant::now());
            let step = core.step;
            if let Some(shown) = &core.shown
                && core.counts.shown != last
            {
                last = core.counts.shown;
                late += u32::from(at - shown.time > step.max(0.012));
            }
            drop(core);
            begun.elapsed() > Duration::from_secs(20) || v.player.state() == State::Ended
        });
        let secs = begun.elapsed().as_secs_f64();
        let (after, used) = (v.counts(), decoder(&v));
        let look = v
            .player
            .shared()
            .lock()
            .video
            .as_ref()
            .map(|f| f.look.clone());
        let look = look.expect("a file of more than 21 seconds");
        println!(
            "{file}\n  {:?} {:?} left out {}, {opening:?} to open\n  {:.1} s in {secs:.1} s: \
             {} shown, {} missed, {late} late, {:.0}% of a core in Ars, {:.0}% in FFmpeg, \
             {} MB in Ars, {} MB in FFmpeg",
            look.engine,
            look.size,
            look.left_out,
            v.player.position() - at,
            after.shown - before.shown,
            after.missed - before.missed,
            (own() - cpu) / secs * 100.0,
            (used.0 - child.0) / secs * 100.0,
            memory(unsafe { GetCurrentProcess() }),
            used.1,
        );
        let end = v.info().duration.unwrap();
        let mut first = Vec::new();
        let mut exact = Vec::new();
        for i in 0..11 {
            v.seek(end * f64::from((i * 37 + 11) % 100) / 103.0);
            let begun = Instant::now();
            v.wait("jump", 30.0, |v| v.counts().exact_at.is_some());
            let counts = v.counts();
            let since = |t: Option<Instant>| (t.unwrap() - begun).as_millis();
            first.push(since(counts.first_at));
            exact.push(since(counts.exact_at));
            v.wait("play", 30.0, |v| v.player.state() == State::Playing);
        }
        first.sort_unstable();
        exact.sort_unstable();
        println!(
            "  jump: a picture after {} ms ({} to {}), the right one after {} ms ({} to {})",
            first[5], first[0], first[10], exact[5], exact[0], exact[10]
        );
        v.player.pause();
        std::thread::sleep(Duration::from_millis(1500));
        let (cpu, child) = (own(), decoder(&v));
        std::thread::sleep(Duration::from_secs(3));
        println!(
            "  paused: {:.2}% of a core in Ars, {:.2}% in FFmpeg",
            (own() - cpu) / 3.0 * 100.0,
            (decoder(&v).0 - child.0) / 3.0 * 100.0
        );
        if std::env::var_os("ARS_DESCRIBE").is_some() {
            println!("{}", v.player.shared().lock().describe());
        }
    }
}

/// How long an FFmpeg takes to its first picture, inside and outside of the sandbox.
#[test]
#[ignore = "a measurement"]
fn measure_starts() {
    use crate::media::sandbox::{add_input, spawn_reader};
    use std::io::Read;
    use std::process::Stdio;
    let ffmpeg = ffmpeg().unwrap();
    let file = std::env::var("ARS_MEASURE").unwrap();
    crate::media::sandbox::prepare(&ffmpeg.ffmpeg);
    let cards: [(&[&str], &str); 4] = [
        (&[], "null"),
        (
            &["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"],
            "scale_cuda=1280:720:format=nv12,hwdownload,format=nv12",
        ),
        (
            &["-hwaccel", "d3d12va", "-hwaccel_output_format", "d3d12"],
            "scale_d3d12=1280:720:format=nv12,hwdownload,format=nv12",
        ),
        (&["-hwaccel", "d3d11va"], "null"),
    ];
    for (card, filter) in cards {
        for is_sealed in [false, true] {
            let mut times = Vec::new();
            for _ in 0..7 {
                let begun = Instant::now();
                let mut command = Command::new(&ffmpeg.ffmpeg);
                command.args(["-v", "fatal", "-nostdin"]).args(card);
                command.stdout(Stdio::piped()).stderr(Stdio::inherit());
                if is_sealed {
                    add_input(&mut command, Path::new(&file)).unwrap();
                } else {
                    command.args(["-i", &file]).stdin(Stdio::null());
                }
                command.args(["-map", "0:v:0", "-vf", filter]);
                command.args(["-pix_fmt", "nv12", "-f", "rawvideo", "pipe:1"]);
                let mut bytes = vec![0; 1000];
                if is_sealed {
                    let mut child = spawn_reader(&mut command).unwrap();
                    let _ = child.child.stdout.as_mut().unwrap().read_exact(&mut bytes);
                } else {
                    let mut child = command.spawn().unwrap();
                    let _ = child.stdout.as_mut().unwrap().read_exact(&mut bytes);
                    let _ = child.kill();
                    let _ = child.wait();
                }
                times.push(begun.elapsed().as_millis());
            }
            println!("{card:?} sealed {is_sealed}: {times:?} ms");
        }
    }
}

/// Whether ending one decoder on the graphics card holds up the next one.
#[test]
#[ignore = "a measurement"]
fn measure_handover() {
    use crate::media::sandbox::{Guarded, add_input, spawn_reader};
    use std::io::Read;
    let ffmpeg = ffmpeg().unwrap();
    let file = std::env::var("ARS_MEASURE").unwrap();
    crate::media::sandbox::prepare(&ffmpeg.ffmpeg);
    let start = |at: f64| -> (Guarded, u128) {
        let begun = Instant::now();
        let mut command = super::probe::command(&ffmpeg.ffmpeg);
        command.args([
            "-nostdin",
            "-hwaccel",
            "d3d12va",
            "-hwaccel_output_format",
            "d3d12",
        ]);
        command.args(["-ss", &at.to_string()]);
        add_input(&mut command, Path::new(&file)).unwrap();
        command.args(["-map", "0:v:0", "-vf"]);
        command.arg("scale_d3d12=1920:1080:format=nv12,hwdownload,format=nv12");
        command.args(["-f", "rawvideo", "pipe:1"]);
        let mut child = spawn_reader(&mut command).unwrap();
        let mut bytes = vec![0; 1000];
        let _ = child.child.stdout.as_mut().unwrap().read_exact(&mut bytes);
        (child, begun.elapsed().as_millis())
    };
    for way in ["alone", "killed first", "killed later"] {
        let mut times = Vec::new();
        for i in 0..6 {
            let mut old = (way != "alone").then(|| start(10.0 + f64::from(i) / 10.0).0);
            std::thread::sleep(Duration::from_millis(400));
            if way == "killed first"
                && let Some(old) = &mut old
            {
                old.kill();
            }
            times.push(start(20.0 + f64::from(i) / 10.0).1);
        }
        println!("{way}: {times:?} ms");
    }
}

#[test]
#[ignore = "a measurement"]
fn measure_burning() {
    use crate::media::ffmpeg::ffmpeg_file_arg;
    use crate::media::sandbox::spawn_reader;
    use std::io::Read;
    use std::process::Stdio;
    let ffmpeg = ffmpeg().unwrap();
    let folder = PathBuf::from(std::env::var("ARS_FOLDER").unwrap());
    crate::media::sandbox::prepare(&ffmpeg.ffmpeg);
    for is_guarded in [false, true] {
        for filter in ["null", "subtitles=s.ass"] {
            let mut times = Vec::new();
            for _ in 0..4 {
                let begun = Instant::now();
                let mut command = Command::new(&ffmpeg.ffmpeg);
                command.current_dir(&folder).stdin(Stdio::null());
                command.stdout(Stdio::piped()).stderr(Stdio::inherit());
                command.args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-i",
                ]);
                command.arg(ffmpeg_file_arg(&folder.join("base.mp4")));
                command.args(["-map", "0:v:0", "-vf", filter, "-f", "rawvideo", "pipe:1"]);
                let mut bytes = vec![0; 1000];
                if is_guarded {
                    let mut child = spawn_reader(&mut command).unwrap();
                    let _ = child.child.stdout.as_mut().unwrap().read_exact(&mut bytes);
                } else {
                    let mut child = command.spawn().unwrap();
                    let _ = child.stdout.as_mut().unwrap().read_exact(&mut bytes);
                    let _ = child.kill();
                    let _ = child.wait();
                }
                times.push(begun.elapsed().as_millis());
            }
            println!("guarded {is_guarded} {filter}: {times:?} ms");
        }
    }
}
