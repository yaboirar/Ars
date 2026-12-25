//! Tests with a real FFmpeg.
use super::*;
use crate::media::install::discover_ffmpeg;
use crate::media::playback::Line;
use std::process::Command;
use std::sync::atomic::AtomicU32;

struct Bench {
    ffmpeg: PathBuf,
    root: PathBuf,
    repaints: Arc<AtomicU32>,
}

impl Bench {
    fn new(tag: &str) -> Option<Self> {
        // `ARS_TEST_FFMPEG` picks another build than the one on the PATH.
        let ffmpeg = std::env::var_os("ARS_TEST_FFMPEG")
            .map(PathBuf::from)
            .or_else(|| Some(discover_ffmpeg(&crate::engine::data_dir())?.ffmpeg))?;
        let root = std::env::temp_dir().join(format!("ars-subs-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Some(Self {
            ffmpeg,
            root,
            repaints: Arc::default(),
        })
    }

    fn file(&self, name: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn make(&self, args: &str, name: &str) -> PathBuf {
        let path = self.root.join(name);
        let out = Command::new(&self.ffmpeg)
            .current_dir(&self.root)
            .args(["-v", "error", "-y"])
            .args(args.split_whitespace())
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        path
    }

    fn load(&self, video: &Path, source: Source, near: f64) -> SubTrack {
        let repaints = self.repaints.clone();
        let repaint = Arc::new(move || {
            repaints.fetch_add(1, Ordering::Relaxed);
        });
        SubTrack::load(&self.ffmpeg, video, source, near, repaint)
    }

    fn load_file(&self, file: &Path) -> SubTrack {
        let track = self.load(Path::new("missing.mkv"), Source::File(file.to_owned()), 0.0);
        wait(|| track.is_done());
        track
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait(done: impl Fn() -> bool) {
    wait_for(60, done);
}

fn wait_for(secs: u64, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed().as_secs() < secs, "took too long");
        thread::sleep(Duration::from_millis(5));
    }
}

fn text(lines: &[Line]) -> String {
    let line = |l: &Line| l.runs.iter().map(|r| r.text.as_str()).collect::<String>();
    lines.iter().map(line).collect::<Vec<_>>().join(" / ")
}

const NATIVE: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,30,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\nStyle: Sign,Impact,30,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

#[test]
fn every_kind_of_file() {
    let Some(bench) = Bench::new("kinds") else {
        return;
    };
    let ssa = "[Script Info]\nScriptType: v4.00\n\n[V4 Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\nStyle: Default,Arial,20,16777215,255,0,0,-1,0,1,2,2,2,10,10,10,0,1\n\n[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: Marked=0,0:00:01.00,0:00:03.00,Default,,0000,0000,0000,,Hello\\Nthere\nDialogue: Marked=0,0:00:05.00,0:00:07.00,Default,,0000,0000,0000,,Bye\n";
    let ass = format!(
        "{NATIVE}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Hello\\Nthere\nDialogue: 0,0:00:05.00,0:00:07.00,Default,,0,0,0,,Bye\n"
    );
    let kinds = [
        ("a.ass", ass.as_str()),
        ("a.ssa", ssa),
        (
            "a.srt",
            "1\n00:00:01,000 --> 00:00:03,000\nHello\nthere\n\n2\n00:00:05,000 --> 00:00:07,000\nBye\n",
        ),
        (
            "a.vtt",
            "WEBVTT\n\n00:01.000 --> 00:03.000 line:0\nHello\nthere\n\n00:05.000 --> 00:07.000\nBye\n",
        ),
        (
            "fps.sub",
            "{1}{1}25.000\n{25}{75}Hello|there\n{125}{175}Bye\n",
        ),
        ("no fps.sub", "{24}{72}Hello|there\n{120}{168}Bye\n"),
        (
            "viewer.sub",
            "[INFORMATION]\n[TITLE]x\n[END INFORMATION]\n[SUBTITLE]\n[COLF]&HFFFFFF,[STYLE]bd,[SIZE]18,[FONT]Arial\n00:00:01.00,00:00:03.00\nHello[br]there\n\n00:00:05.00,00:00:07.00\nBye\n",
        ),
        (
            "viewer1.sub",
            "[TITLE]\nx\n[BEGIN]\n******** START SCRIPT ********\n[00:00:01]\nHello|there\n[00:00:03]\n\n[00:00:05]\nBye\n[00:00:07]\n\n[end]\n******** END SCRIPT ********\n",
        ),
        (
            "a.smi",
            "<SAMI><BODY>\n<SYNC Start=1000><P Class=ENCC>Hello<br>there\n<SYNC Start=3000><P Class=ENCC>&nbsp;\n<SYNC Start=5000><P Class=ENCC>Bye\n<SYNC Start=7000><P Class=ENCC>&nbsp;\n</BODY></SAMI>\n",
        ),
        ("a.mpl", "[10][30]Hello|there\n[50][70]Bye\n[90][95]End\n"),
        (
            "a.jss",
            "#TIMERES 100\n0:00:01.00 0:00:03.00 D Hello\\nthere\n0:00:05.00 0:00:07.00 D Bye\n",
        ),
        ("a.pjs", " 10, 30,\"Hello|there\"\n 50, 70,\"Bye\"\n"),
        (
            "a.stl",
            "$FontName = Arial\n00:00:01:00 , 00:00:03:00 , Hello|there\n00:00:05:00 , 00:00:07:00 , Bye\n",
        ),
        ("a.txt", "00:00:01:Hello|there\n00:00:03: \n00:00:05:Bye\n"),
        (
            "a.lrc",
            "[00:01.00]Hello there\n[00:03.00]\n[00:05.00]Bye\n",
        ),
        (
            "a.scc",
            "Scenarist_SCC V1.0\n\n00:00:01:00\t9420 9420 94ae 94ae 9470 9470 c8e5 ecec ef20 f468 e5f2 e580 942f 942f\n\n00:00:03:00\t942c 942c\n\n00:00:05:00\t9420 9420 94ae 94ae 9470 9470 c279 e580 942f 942f\n\n00:00:07:00\t942c 942c\n",
        ),
    ];
    for (name, content) in kinds {
        let track = bench.load_file(&bench.file(name, content));
        let show = |at| text(&track.at(at)).replace('\n', " ").trim().to_owned();
        assert_eq!(track.error(), None, "{name}");
        assert_eq!(show(0.5), "", "{name}");
        assert_eq!(show(2.0), "Hello there", "{name}");
        assert_eq!(show(4.0), "", "{name}");
        assert_eq!(show(6.0), "Bye", "{name}");
        assert!(!track.is_styled(), "{name}");
        let file = track.ass_file().expect(name);
        assert!(
            std::fs::read_to_string(&file).unwrap().contains("Bye"),
            "{name}"
        );
        drop(track);
        wait(|| !file.exists());
    }
}

#[test]
fn a_file_that_counts_pictures_follows_the_video() {
    let Some(bench) = Bench::new("fps") else {
        return;
    };
    let video = bench.make("-f lavfi -i color=s=64x64:r=50:d=1 -c:v mpeg4", "v.mkv");
    let file = bench.file("v.sub", "{100}{200}Hello\n{300}{}Open\n{400}{450}Bye\n");
    let track = bench.load(&video, Source::File(file), 0.0);
    wait(|| track.is_done());
    assert_eq!(text(&track.at(1.9)), "");
    assert_eq!(text(&track.at(2.1)), "Hello");
    assert_eq!(text(&track.at(7.9)), "Open");
    assert_eq!(text(&track.at(8.1)), "Bye");
}

#[test]
#[cfg(windows)]
fn old_encodings() {
    let Some(bench) = Bench::new("encodings") else {
        return;
    };
    for (i, (page, line)) in charset::tests::LINES.into_iter().enumerate() {
        let srt = format!(
            "1\r\n00:00:01,000 --> 00:00:03,000\r\n{line}\r\n\r\n2\r\n00:00:05,000 --> 00:00:07,000\r\nBye\r\n"
        );
        let file = bench.file(&format!("{i}.srt"), charset::tests::encode(page, &srt));
        let track = bench.load_file(&file);
        let expected = line.replace('\u{a0}', " ");
        assert_eq!(text(&track.at(2.0)), expected, "{page}");
        assert_eq!(text(&track.at(6.0)), "Bye", "{page}");
    }
    let style = NATIVE.replace("Sign", "标志");
    let ass =
        format!("{style}Dialogue: 0,0:00:01.00,0:00:03.00,标志,,0,0,0,,你在这里吗?我不知道。\n");
    for (name, bytes) in [
        ("gbk.ass", charset::tests::encode(936, &ass)),
        ("utf16.ass", {
            let units = "\u{feff}".encode_utf16().chain(ass.encode_utf16());
            units.flat_map(u16::to_le_bytes).collect()
        }),
    ] {
        let track = bench.load_file(&bench.file(name, bytes));
        let lines = track.at(2.0);
        assert_eq!(text(&lines), "你在这里吗?我不知道。");
        assert_eq!(lines[0].align, 8);
        let file = std::fs::read_to_string(track.ass_file().unwrap()).unwrap();
        assert!(file.contains("Style: 标志,Impact"));
    }
}

#[test]
fn streams_of_videos() {
    let Some(bench) = Bench::new("streams") else {
        return;
    };
    let mut srt = String::new();
    let mut ass = NATIVE.to_owned();
    for i in 0..60 {
        let (m, s) = (i / 6, i * 10 % 60);
        srt += &format!("{i}\n00:{m:02}:{s:02},000 --> 00:{m:02}:{s:02},900\nLine {i}\n\n");
        ass += &format!(
            "Dialogue: 0,0:{m:02}:{s:02}.00,0:{m:02}:{s:02}.90,Default,,0,0,0,,Line {i}\n"
        );
    }
    ass += "Dialogue: 1,0:00:00.00,0:10:00.00,Sign,,0,0,0,,{\\pos(320,180)}Sign\nDialogue: 0,0:05:00.00,0:05:00.00,Default,,0,0,0,,off\n";
    bench.file("a.srt", srt);
    bench.file("a.ass", ass);
    let font = Path::new("C:/Windows/Fonts/impact.ttf");
    let attach = if font.exists() {
        "-attach C:/Windows/Fonts/impact.ttf -metadata:s:t mimetype=x/y -attach a.srt -metadata:s:t:1 mimetype=font/ttf"
    } else {
        ""
    };
    let video = "-f lavfi -i color=s=64x64:r=10:d=600";
    let kinds = [
        ("srt.mkv", "a.srt", "-c:s srt"),
        ("ass.mkv", "a.ass", &format!("-c:s ass {attach}")),
        ("a.mp4", "a.srt", "-c:s mov_text"),
        (
            "a.webm",
            "a.srt",
            "-c:v libvpx -r 1 -b:v 50k -deadline realtime -c:s webvtt",
        ),
    ];
    for (name, from, codec) in kinds {
        let codecs = format!("-c:v mpeg4 -g 20 {codec}");
        let path = bench.make(&format!("{video} -i {from} -map 0 -map 1 {codecs}"), name);
        let track = bench.load(&path, Source::Stream(1), 300.0);
        wait(|| track.is_done());
        assert_eq!(track.error(), None, "{name}");
        let is_native = name == "ass.mkv";
        for i in 0..60 {
            let sign = if is_native { " / Sign" } else { "" };
            assert_eq!(
                text(&track.at(f64::from(i * 10) + 0.5)),
                format!("Line {i}{sign}")
            );
        }
        assert_eq!(track.is_styled(), is_native, "{name}");
        let file = std::fs::read_to_string(track.ass_file().unwrap()).unwrap();
        assert!(file.contains("0:09:50.00,0:09:50.90,Default,"), "{name}");
        if is_native {
            // As it was, with the sign at the end.
            assert!(file.trim_end().ends_with("{\\pos(320,180)}Sign"));
            assert_eq!(track.at(5.0)[0].at, Some([0.5, 0.5]));
            if font.exists() {
                let fonts = track.fonts_dir().unwrap();
                let names: Vec<_> = std::fs::read_dir(&fonts).unwrap().flatten().collect();
                assert_eq!(names.len(), 1);
                let saved = std::fs::read(fonts.join("font1.ttf")).unwrap();
                assert!(saved == std::fs::read(font).unwrap());
                draws_the_file(&bench, &path, &track);
            }
        }
        // The numbers of the streams have to be right.
        let wrong = bench.load(&path, Source::Stream(0), 0.0);
        wait(|| wrong.error().is_some());
        assert!(wrong.at(1.0).is_empty());
    }
}

/// The way the player does it: with the video by name, because FFmpeg also has to open the
/// subtitles, and from their folder, so that no path needs escaping.
fn draws_the_file(bench: &Bench, video: &Path, track: &SubTrack) {
    let file = track.ass_file().unwrap();
    let mut command = Command::new(&bench.ffmpeg);
    command
        .current_dir(file.parent().unwrap())
        .args(["-nostdin", "-v", "verbose", "-i"])
        .arg(crate::media::ffmpeg::ffmpeg_file_arg(video))
        .args(["-vf", "scale=640:360,subtitles=subs.ass:fontsdir=fonts"])
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    let limit = Duration::from_secs(30);
    let never = AtomicBool::new(false);
    let out = crate::media::sandbox::run_reader(&mut command, 1 << 20, limit, &never).unwrap();
    let log = &out.stderr;
    if log.contains("No such filter") {
        return;
    }
    assert_eq!(out.stdout.len(), 640 * 360, "{log}");
    assert!(out.stdout.iter().any(|p| *p > 100), "{log}");
    assert!(log.contains("font1.ttf"), "{log}");
}

#[test]
fn a_video_that_starts_late_and_letters_from_before_utf8() {
    let Some(bench) = Bench::new("odd") else {
        return;
    };
    bench.file(
        "a.srt",
        "1\n00:00:05,000 --> 00:00:07,000\nCAFx\n\n2\n00:00:08,000 --> 00:00:09,000\nBye\n",
    );
    let video = "-f lavfi -i color=s=64x64:r=10:d=20 -i a.srt -map 0 -map 1 -c:v mpeg4 -c:s srt";
    let path = bench.make(&format!("{video} -output_ts_offset 100"), "late.mkv");
    // What some programs do: old letters, although Matroska only has UTF-8.
    let mut bytes = std::fs::read(&path).unwrap();
    let place = bytes.windows(4).position(|w| w == b"CAFx").unwrap();
    bytes[place + 3] = 0xe9;
    let path = bench.file("late.mkv", bytes);
    let track = bench.load(&path, Source::Stream(1), 0.0);
    wait(|| track.is_done());
    assert_eq!(text(&track.at(6.0)), "CAFé");
    assert_eq!(text(&track.at(8.5)), "Bye");
}

#[test]
fn nothing_to_read() {
    let Some(bench) = Bench::new("nothing") else {
        return;
    };
    let noise: Vec<u8> = (0..50_000_u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    for (name, bytes) in [
        ("a.srt", &noise[..]),
        ("b.srt", b"\0\0\0\0"),
        ("c.srt", b""),
    ] {
        let track = bench.load_file(&bench.file(name, bytes));
        assert_eq!(track.error().as_deref(), Some(CANNOT_READ), "{name}");
        assert!(track.at(1.0).is_empty() && track.ass_file().is_none());
    }
    let track = bench.load_file(Path::new("Z:/missing.srt"));
    assert!(track.error().is_some());
    let repaint: Repaint = Arc::new(|| {});
    let track = SubTrack::load(
        Path::new("Z:/no-ffmpeg.exe"),
        Path::new("Z:/v.mkv"),
        Source::Stream(0),
        f64::NAN,
        repaint,
    );
    wait(|| track.error().is_some());
}

#[test]
fn can_be_dropped_at_any_moment() {
    let Some(bench) = Bench::new("drop") else {
        return;
    };
    let mut srt = String::new();
    for i in 0..3000 {
        srt += &format!("{i}\n00:00:01,000 --> 00:59:59,000\nLine {i}\n\n");
    }
    let file = bench.file("a.srt", srt);
    let old = bench.file("b.srt", b"1\n00:00:01,000 --> 00:59:59,000\nCaf\xe9\n");
    for ms in 0..40 {
        let source = if ms % 2 == 0 { &file } else { &old };
        let track = bench.load(&file, Source::File(source.clone()), 0.0);
        let folder = track.ass_file();
        thread::sleep(Duration::from_millis(ms * 5));
        track.at(ms as f64);
        let start = Instant::now();
        drop(track);
        assert!(start.elapsed() < Duration::from_millis(20));
        assert!(folder.is_none());
    }
    let prefix = format!("ars-subs-{}-", std::process::id());
    wait(|| {
        // Other tests of this run have folders of their own, but not for long.
        let entries = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten();
        !entries
            .into_iter()
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    });
}

/// `ARS_BIG_VIDEO` is a video of several GB with subtitles in stream `ARS_BIG_STREAM`.
#[test]
fn big_video() {
    let Some(path) = std::env::var_os("ARS_BIG_VIDEO").map(PathBuf::from) else {
        return;
    };
    let Some(bench) = Bench::new("big") else {
        return;
    };
    let stream = std::env::var("ARS_BIG_STREAM").map_or(1, |s| s.parse().unwrap());
    // Opened like this, Windows forgets what it had in memory.
    let forget = || {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const NO_BUFFERING: u32 = 0x2000_0000;
            let mut options = std::fs::OpenOptions::new();
            let _ = options.read(true).custom_flags(NO_BUFFERING).open(&path);
        }
    };
    forget();
    let start = Instant::now();
    let track = bench.load(&path, Source::Stream(stream), 1800.0);
    let ms = |start: Instant| start.elapsed().as_millis();
    let line = |at: f64| text(&track.at(at));
    wait(|| !line(1802.5).is_empty());
    println!(
        "first line near 1800 s after {} ms: {}",
        ms(start),
        line(1802.5)
    );
    // Places that are far from what is known.
    for at in [3002.5, 602.5, 2402.5] {
        let jump = Instant::now();
        wait(|| !line(at).is_empty());
        println!(
            "line at {at} s after {} ms, done: {}",
            ms(jump),
            track.is_done()
        );
    }
    // As long as the disk takes.
    wait_for(600, || track.is_done());
    println!(
        "everything after {} ms, styled: {}",
        ms(start),
        track.is_styled()
    );
    let file = track.ass_file().unwrap();
    println!("file of {} bytes", std::fs::metadata(&file).unwrap().len());
    let quick = Instant::now();
    for i in 0..100_000 {
        std::hint::black_box(track.at(f64::from(i % 3600)));
    }
    println!("100000 questions took {} ms", ms(quick));
    drop(track);
    wait(|| !file.exists());
}
