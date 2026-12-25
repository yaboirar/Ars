//! Plays every file of a folder with the real engine, damaged ones too, and jumps around in it:
//! `ARS_BAD_FILES=<folder> cargo test bad_files -- --ignored --nocapture`
use crate::media::install::FfmpegPaths;
use crate::media::playback::{Playback, Settings, State};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(20);

/// Returns what became of it. Panics when it hangs.
#[cfg_attr(not(windows), allow(unused_variables))]
fn play(ffmpeg: &FfmpegPaths, file: &PathBuf, is_native: bool) -> String {
    let settings = Settings {
        volume: 0.0,
        muted: true,
        size: [640, 360],
        ..Settings::default()
    };
    let started = Instant::now();
    let repaint = Arc::new(|| {});
    let (tools, path) = (ffmpeg.clone(), file.clone());
    #[cfg(windows)]
    let device = is_native
        .then(crate::media::playback::SharedDevice::create)
        .flatten();
    #[cfg(windows)]
    let mut playback = Playback::open_with_d3d11(tools, path, 0.0, settings, repaint, device);
    #[cfg(not(windows))]
    let mut playback = Playback::open(tools, path, 0.0, settings, repaint);
    let mut frames = 0;
    let mut opened = None;
    let mut step = 0;
    let mut next = Instant::now();
    let end = loop {
        let tick = playback.poll();
        frames += usize::from(tick.frame.is_some());
        match playback.state() {
            State::Failed(text) => break format!("refused: {text}"),
            State::Opening => {}
            _ => {
                opened.get_or_insert_with(|| {
                    next = Instant::now() + Duration::from_millis(400);
                    started.elapsed()
                });
                if Instant::now() >= next {
                    let length = playback.info().and_then(|i| i.duration).unwrap_or(5.0);
                    match step {
                        0..=9 => playback.seek(length * f64::from(step * 37 % 100) / 100.0),
                        10 => playback.set_speed(2.0),
                        11 => playback.set_subtitle(Some(0)),
                        12 => playback.pause(),
                        13 => playback.step(true),
                        14 => playback.play(),
                        15 => playback.seek((length - 0.4).max(0.0)),
                        // Back to the engine that it began with, and once more to the end.
                        16 => playback.set_speed(1.0),
                        17 => playback.seek(length * 0.5),
                        18 => playback.seek((length - 0.4).max(0.0)),
                        _ if matches!(playback.state(), State::Ended) => {
                            break format!("{:?}, {frames} pictures", playback.state());
                        }
                        _ => {}
                    }
                    step += 1;
                    let wait = if step < 10 { 60 } else { 200 };
                    next = Instant::now() + Duration::from_millis(wait);
                }
            }
        }
        assert!(started.elapsed() < LIMIT, "{file:?} hangs at step {step}");
        std::thread::sleep(Duration::from_millis(4));
    };
    let subtitles = playback.subtitle_error();
    let subtitles = subtitles.map_or(String::new(), |text| format!(", {text}"));
    let position = playback.position();
    assert!(position.is_finite() && position >= 0.0, "{file:?}");
    let closing = Instant::now();
    drop(playback);
    let closed = closing.elapsed();
    assert!(closed < Duration::from_millis(500), "{file:?}: {closed:?}");
    let opened = opened.map_or(String::new(), |o| {
        format!(", opened in {} ms", o.as_millis())
    });
    format!("{end}{opened}{subtitles}")
}

#[test]
#[ignore = "needs a folder with files"]
fn bad_files_never_hang_or_crash_the_player() {
    let Some(folder) = std::env::var_os("ARS_BAD_FILES").map(PathBuf::from) else {
        return;
    };
    let tools = PathBuf::from(std::env::var_os("ARS_TEST_FFMPEG").expect("folder with FFmpeg"));
    let ffmpeg = FfmpegPaths {
        ffmpeg: tools.join("ffmpeg.exe"),
        ffprobe: tools.join("ffprobe.exe"),
    };
    crate::media::sandbox::prepare(&ffmpeg.ffmpeg);
    crate::media::sandbox::prepare(&ffmpeg.ffprobe);
    let entries = std::fs::read_dir(folder).unwrap();
    let files: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
    assert!(!files.is_empty());
    let both = files
        .into_iter()
        .flat_map(|file| [true, false].map(|n| (file.clone(), n)));
    let left = Mutex::new(both.collect::<Vec<_>>());
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let file = left.lock().unwrap().pop();
                    let Some((file, is_native)) = file else {
                        return;
                    };
                    let result = play(&ffmpeg, &file, is_native);
                    let name = file.file_name().unwrap().to_string_lossy().into_owned();
                    println!(
                        "{name}, {}: {result}",
                        if is_native { "new" } else { "old" }
                    );
                }
            });
        }
    });
}
