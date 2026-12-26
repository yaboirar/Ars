//! Finds out what is in a file.
use super::pixels::{Colors, Light, Matrix};
use super::{Chapter, Info, Track, VideoInfo};
use crate::media::CANNOT_OPEN;
use crate::media::install::FfmpegPaths;
use crate::media::sandbox::{add_input, spawn_reader};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Everything that holds pictures or sound in one file. Nothing that can point to other files or
/// to the network, and no pictures in numbered files.
pub(super) const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,flv,live_flv,kux,asf,mpeg,mpegts,mpegvideo,vob,ogg,mxf,gxf,rm,ivr,ivf,dv,nut,nuv,nsv,wtv,ty,dhav,smjpeg,yuv4mpegpipe,h261,h263,h264,hevc,vvc,m4v,vc1,obu,av1,dirac,dnxhd,mjpeg,gif,apng,webp_anim,flic,smk,bink,roq,ipmovie,film_cpk,ea,psxstr,vmd,4xm,rl2,thp,xmv,wsvqa,wc3movie,idcin,aac,loas,mp3,flac,opus,wav,w64,aiff,caf,au,ape,wv,tta,tak,mpc,mpc8,shn,dsf,iff,ac3,eac3,ac4,dts,dtshd,truehd,mlp,amr,qcp,voc,oma,aea,xwma,spdif,srt,ass,webvtt,subrip,sup";

const PROBE_LIMIT: Duration = Duration::from_secs(30);
const FILTERS_LIMIT: Duration = Duration::from_secs(10);
const MAX_ANSWER: usize = 48 * 1024 * 1024;
const MAX_TRACKS: usize = 500;
const MAX_CHAPTERS: usize = 5000;
const MAX_TEXT: usize = 300;
const MAX_SIDE: u32 = 16_384;

/// Everything the engine knows about an open file.
#[derive(Clone, Debug, Default)]
pub struct Media {
    pub path: PathBuf,
    pub info: Info,
    pub video: Option<VideoStream>,
    /// A picture that belongs to music: its stream and size.
    pub cover: Option<(u32, [u32; 2])>,
    /// When every sound track of `info` is over, as far as the file tells.
    pub audio_ends: Vec<Option<f64>>,
    /// The size subtitles made of pictures were drawn for, for every track of `info`.
    pub canvases: Vec<Option<[u32; 2]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    /// One color for four pixels, as in nearly every video.
    Yuv420,
    Yuv444,
    /// FFmpeg turns it into red, green and blue itself.
    Other,
}

#[derive(Clone, Debug)]
pub struct VideoStream {
    pub index: u32,
    pub codec: String,
    /// As it is stored.
    pub stored: [u32; 2],
    /// Before turning, with square pixels.
    pub upright: [u32; 2],
    /// The filters that turn it.
    pub turn: Vec<&'static str>,
    pub is_sideways: bool,
    pub fps: f64,
    pub pixels: Pixels,
    pub is_deep: bool,
    pub colors: Colors,
    pub is_interlaced: bool,
    pub end: Option<f64>,
    /// How far before the wanted place to start reading, because the file has no list of the
    /// places where a picture is complete. Endless when it has to be read from the start.
    pub run_up: f64,
}

impl VideoStream {
    pub fn shown(&self) -> [u32; 2] {
        let [w, h] = self.upright;
        if self.is_sideways { [h, w] } else { [w, h] }
    }

    pub fn is_hdr(&self) -> bool {
        self.colors.light != Light::Normal
    }

    /// Seconds from one picture to the next.
    pub fn step(&self) -> f64 {
        1.0 / self.fps
    }
}

/// FFmpeg for an untrusted file.
pub fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .args(["-v", "fatal", "-format_whitelist", FORMATS])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // The C library gives every thread a pool of its own, and each keeps what it does not need.
    if cfg!(target_os = "linux") {
        command.env("MALLOC_ARENA_MAX", "1");
    }
    command
}

pub enum NoAnswer {
    Canceled,
    TooSlow,
    Failed,
}

/// Runs a program and returns everything it says.
pub fn ask(
    command: &mut Command,
    limit: Duration,
    is_canceled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, NoAnswer> {
    let mut process = spawn_reader(command).map_err(|_| NoAnswer::Failed)?;
    let output = process.child.stdout.take().ok_or(NoAnswer::Failed)?;
    let (tell, answer) = channel();
    let reader = std::thread::Builder::new()
        .name("ars-player-ask".into())
        .spawn(move || {
            let mut text = Vec::new();
            let result = output.take(MAX_ANSWER as u64).read_to_end(&mut text);
            let _ = tell.send(result.map(|_| text));
        });
    reader.map_err(|_| NoAnswer::Failed)?;
    let start = Instant::now();
    loop {
        match answer.recv_timeout(Duration::from_millis(15)) {
            Ok(Ok(text)) if text.len() < MAX_ANSWER => return Ok(text),
            Err(RecvTimeoutError::Timeout) if is_canceled() => return Err(NoAnswer::Canceled),
            Err(RecvTimeoutError::Timeout) if start.elapsed() < limit => {}
            Err(RecvTimeoutError::Timeout) => return Err(NoAnswer::TooSlow),
            Ok(_) | Err(RecvTimeoutError::Disconnected) => return Err(NoAnswer::Failed),
        }
    }
}

/// The names of all filters that this FFmpeg has. Asked only once per program.
pub fn filters(ffmpeg: &Path) -> Arc<HashSet<String>> {
    type Known = Mutex<HashMap<PathBuf, Arc<HashSet<String>>>>;
    static KNOWN: std::sync::LazyLock<Known> = std::sync::LazyLock::new(Known::default);
    let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(filters) = known().get(ffmpeg) {
        return Arc::clone(filters);
    }
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-filters"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(text) = ask(&mut command, FILTERS_LIMIT, &|| false) else {
        return Arc::default();
    };
    let text = String::from_utf8_lossy(&text);
    // Like ` TS scale             V->V       Scale the input video size.`
    let names = text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let name = words.nth(1)?;
        words.next()?.contains("->").then(|| name.to_owned())
    });
    let filters: Arc<HashSet<String>> = Arc::new(names.collect());
    known().insert(ffmpeg.to_owned(), Arc::clone(&filters));
    filters
}

/// The error is in plain words, or empty when it was canceled.
pub fn probe(
    paths: &FfmpegPaths,
    path: &Path,
    is_canceled: &dyn Fn() -> bool,
) -> Result<Media, String> {
    match std::fs::metadata(crate::engine::extended_path(path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("This file was moved or deleted.".into());
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err("Ars isn't allowed to open this file.".into());
        }
        Ok(meta) if meta.len() == 0 || meta.is_dir() => return Err(CANNOT_OPEN.into()),
        _ => {}
    }
    let mut command = command(&paths.ffprobe);
    command
        .args(["-print_format", "json", "-show_format", "-show_streams"])
        .arg("-show_chapters");
    add_input(&mut command, path).map_err(|_| CANNOT_OPEN.to_owned())?;
    let text = ask(&mut command, PROBE_LIMIT, is_canceled).map_err(|e| match e {
        NoAnswer::Canceled => String::new(),
        NoAnswer::TooSlow => "This file took too long to open.".to_owned(),
        NoAnswer::Failed => CANNOT_OPEN.to_owned(),
    })?;
    let answer = serde_json::from_slice(&text).unwrap_or(Value::Null);
    understand(path, &answer).ok_or_else(|| CANNOT_OPEN.to_owned())
}

fn number(value: &Value) -> Option<f64> {
    let number = match value {
        Value::String(text) => text.trim().parse().ok()?,
        value => value.as_f64()?,
    };
    number.is_finite().then_some(number)
}

fn whole(value: &Value) -> Option<u32> {
    let number = number(value)?;
    (0.0..=f64::from(u32::MAX))
        .contains(&number)
        .then_some(number as u32)
}

/// Like `30000/1001` or `16:9`.
fn fraction(value: &Value) -> Option<f64> {
    let (up, down) = value.as_str()?.split_once(['/', ':'])?;
    let value = up.parse::<f64>().ok()? / down.parse::<f64>().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn word<'a>(stream: &'a Value, key: &str) -> &'a str {
    stream[key].as_str().unwrap_or_default()
}

fn tag(of: &Value, key: &str) -> Option<String> {
    let tags = of["tags"].as_object()?;
    let (_, value) = tags.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?;
    let text: String = value.as_str()?.trim().chars().take(MAX_TEXT).collect();
    (!text.is_empty()).then_some(text)
}

/// Like `01:23:45.678000000`.
fn clock_time(text: &str) -> Option<f64> {
    let mut secs = 0.0;
    for part in text.split(':') {
        secs = secs * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn understand(path: &Path, answer: &Value) -> Option<Media> {
    let format = &answer["format"];
    let name = word(format, "format_name");
    let start = number(&format["start_time"]).unwrap_or(0.0);
    // MKV and WMV count from zero, also when the video itself only starts later.
    let counts_from_zero = name.contains("matroska") || name == "asf";
    let from_start = |end: f64| {
        let end = if counts_from_zero && end > start.max(0.0) {
            end - start.max(0.0)
        } else {
            end
        };
        (end > 0.0).then_some(end)
    };
    let end_of = |stream: &Value| {
        if let Some(end) = tag(stream, "DURATION").as_deref().and_then(clock_time) {
            return from_start(end);
        }
        let own_start = number(&stream["start_time"]).unwrap_or(start);
        let end = number(&stream["duration"])? + (own_start - start).max(0.0);
        (end > 0.0).then_some(end)
    };

    let streams = answer["streams"].as_array()?;
    let mut info = Info::default();
    let mut audio_ends = Vec::new();
    let mut canvases = Vec::new();
    let mut videos = Vec::new();
    let mut cover = None;
    for stream in streams.iter().take(MAX_TRACKS) {
        let Some(index) = whole(&stream["index"]) else {
            continue;
        };
        let codec = word(stream, "codec_name");
        let flag = |name: &str| whole(&stream["disposition"][name]).is_some_and(|v| v != 0);
        let track = || Track {
            stream: Some(index),
            file: None,
            codec: codec.to_owned(),
            language: tag(stream, "language").filter(|l| !l.eq_ignore_ascii_case("und")),
            title: tag(stream, "title"),
            channels: whole(&stream["channels"]).filter(|c| *c > 0),
            is_default: flag("default"),
            is_forced: flag("forced"),
            is_picture: false,
        };
        match word(stream, "codec_type") {
            "video" if flag("attached_pic") || flag("timed_thumbnails") => {
                let size = whole(&stream["width"]).zip(whole(&stream["height"]));
                if let Some((w, h)) = size.filter(|(w, h)| w * h > 0 && w.max(h) <= &MAX_SIDE) {
                    cover.get_or_insert((index, [w, h]));
                }
            }
            "video" => {
                if let Some(video) = understand_video(stream, name, end_of(stream)) {
                    videos.push((flag("default"), video));
                }
            }
            "audio" if !codec.is_empty() && codec != "unknown" => {
                info.audio.push(track());
                audio_ends.push(end_of(stream));
            }
            "subtitle" => {
                let is_picture = matches!(
                    codec,
                    "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
                );
                // These are inside the pictures or need a television.
                let is_unusual = matches!(
                    codec,
                    "" | "unknown"
                        | "dvb_teletext"
                        | "eia_608"
                        | "arib_caption"
                        | "hdmv_text_subtitle"
                );
                if !is_unusual {
                    info.subtitles.push(Track {
                        is_picture,
                        ..track()
                    });
                    let size = whole(&stream["width"]).zip(whole(&stream["height"]));
                    canvases.push(
                        size.filter(|(w, h)| {
                            (1..=MAX_SIDE).contains(w) && (1..=MAX_SIDE).contains(h)
                        })
                        .map(|(w, h)| [w, h]),
                    );
                }
            }
            _ => {}
        }
    }

    // The one marked as default, or else the biggest. A still picture only when that is all.
    let is_still = |v: &VideoStream| matches!(v.codec.as_str(), "mjpeg" | "png" | "bmp" | "webp");
    let best = videos.into_iter().max_by_key(|(is_default, v)| {
        let area = u64::from(v.stored[0]) * u64::from(v.stored[1]);
        (!is_still(v), *is_default, area)
    });
    let mut video = best.map(|(_, video)| video);
    let is_music = !info.audio.is_empty()
        && video.as_ref().is_some_and(|v| {
            is_still(v)
                && v.end.is_none_or(|end| end < 1.0)
                && matches!(name, "mp3" | "flac" | "ogg")
        });
    if is_music {
        cover = cover.or(video.take().map(|v| (v.index, v.stored)));
    }
    if video.is_none() && info.audio.is_empty() {
        // Only a picture, and nothing to play with it.
        return None;
    }

    let longest = |ends: &mut dyn Iterator<Item = Option<f64>>| {
        ends.flatten()
            .fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))))
    };
    let of_streams = || {
        let all = audio_ends
            .iter()
            .copied()
            .chain([video.as_ref().and_then(|v| v.end)]);
        longest(&mut all.into_iter())
    };
    info.duration = number(&format["duration"])
        .and_then(from_start)
        .or_else(of_streams)
        // A thousand hours can only be a mistake.
        .filter(|d| *d < 3_600_000.0);
    info.video = video.as_ref().map(|v| VideoInfo {
        width: v.shown()[0],
        height: v.shown()[1],
        fps: v.fps,
        codec: v.codec.clone(),
        is_hdr: v.is_hdr(),
        is_interlaced: v.is_interlaced,
    });
    let chapters = answer["chapters"].as_array().into_iter().flatten();
    info.chapters = chapters
        .take(MAX_CHAPTERS)
        .filter_map(|chapter| {
            Some(Chapter {
                start: number(&chapter["start_time"])?.max(0.0),
                title: tag(chapter, "title"),
            })
        })
        .collect();
    info.chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    Some(Media {
        path: path.to_owned(),
        info,
        video,
        cover,
        audio_ends,
        canvases,
    })
}

fn understand_video(stream: &Value, format: &str, end: Option<f64>) -> Option<VideoStream> {
    let index = whole(&stream["index"])?;
    let codec = word(stream, "codec_name");
    let stored = [whole(&stream["width"])?, whole(&stream["height"])?];
    if stored.iter().any(|side| !(1..=MAX_SIDE).contains(side)) || codec.is_empty() {
        return None;
    }
    let stretch = fraction(&stream["sample_aspect_ratio"])
        .filter(|ratio| (0.05..=20.0).contains(ratio))
        .unwrap_or(1.0);
    let upright = if (stretch - 1.0).abs() < 0.001 {
        stored
    } else {
        let width = (f64::from(stored[0]) * stretch).round() as u32;
        [width.clamp(1, MAX_SIDE), stored[1]]
    };
    let (turn, is_sideways) = understand_turn(stream);

    let sane = |fps: &f64| (0.05..=1000.0).contains(fps);
    let fps = fraction(&stream["avg_frame_rate"])
        .filter(sane)
        .or_else(|| fraction(&stream["r_frame_rate"]).filter(|fps| (1.0..=240.0).contains(fps)))
        .unwrap_or(25.0);

    let pix_fmt = word(stream, "pix_fmt");
    let is_yuv = pix_fmt.starts_with("yuv") || matches!(pix_fmt, "nv12" | "nv21" | "p010le");
    let pixels = if !is_yuv || word(stream, "color_space") == "gbr" {
        Pixels::Other
    } else if pix_fmt.starts_with("yuv444") || pix_fmt.starts_with("yuvj444") {
        Pixels::Yuv444
    } else {
        Pixels::Yuv420
    };
    let is_deep = ["p9", "p10", "p12", "p14", "p16", "p010", "p012", "p016"]
        .iter()
        .any(|depth| pix_fmt.contains(depth));
    let light = match word(stream, "color_transfer") {
        "smpte2084" if pixels != Pixels::Other => Light::Pq,
        "arib-std-b67" if pixels != Pixels::Other => Light::Hlg,
        _ => Light::Normal,
    };
    let is_big = stored[0] >= 1280 || stored[1] > 576;
    let matrix = match word(stream, "color_space") {
        "bt709" => Matrix::Bt709,
        "bt2020nc" | "bt2020c" | "ictcp" => Matrix::Bt2020,
        "bt470bg" | "smpte170m" | "smpte240m" | "fcc" => Matrix::Bt601,
        _ if light != Light::Normal => Matrix::Bt2020,
        _ if is_big => Matrix::Bt709,
        _ => Matrix::Bt601,
    };
    let colors = Colors {
        matrix,
        is_full: pix_fmt.starts_with("yuvj") || word(stream, "color_range") == "pc",
        light,
        peak: understand_peak(stream),
    };
    let run_up = match format {
        "mpegts" | "mpeg" | "vob" | "ty" => 1.5,
        // FFmpeg cannot jump in these at all.
        "h264" | "hevc" | "vvc" | "m4v" | "vc1" | "obu" | "av1" | "dirac" | "dnxhd" | "mjpeg"
        | "h261" | "h263" | "mpegvideo" => f64::INFINITY,
        _ => 0.0,
    };
    Some(VideoStream {
        index,
        codec: codec.to_owned(),
        stored,
        upright,
        turn,
        is_sideways,
        fps,
        pixels,
        is_deep,
        colors,
        is_interlaced: matches!(word(stream, "field_order"), "tt" | "bb" | "tb" | "bt"),
        end,
        run_up,
    })
}

fn side_data<'a>(stream: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> {
    let list = stream["side_data_list"].as_array().into_iter().flatten();
    list.filter(move |data| word(data, "side_data_type").eq_ignore_ascii_case(kind))
}

/// How a phone was held. The same rules as FFmpeg uses.
fn understand_turn(stream: &Value) -> (Vec<&'static str>, bool) {
    let Some(data) = side_data(stream, "Display Matrix").next() else {
        return (Vec::new(), false);
    };
    let rows = word(data, "displaymatrix").lines();
    let matrix: Vec<f64> = rows
        .filter_map(|line| line.split_once(':'))
        .flat_map(|(_, row)| row.split_whitespace())
        .filter_map(|value| value.parse().ok())
        .collect();
    if matrix.len() < 9 {
        return (Vec::new(), false);
    }
    let (across, down) = (matrix[0].hypot(matrix[3]), matrix[1].hypot(matrix[4]));
    if across == 0.0 || down == 0.0 {
        return (Vec::new(), false);
    }
    let angle = (matrix[1] / down).atan2(matrix[0] / across).to_degrees();
    match angle.round().rem_euclid(360.0) as i32 {
        89..=91 if matrix[3] > 0.0 => (vec!["transpose=cclock_flip"], true),
        89..=91 => (vec!["transpose=clock"], true),
        179..=181 => {
            let flips = [(matrix[0], "hflip"), (matrix[4], "vflip")];
            let turn = flips.into_iter().filter(|(v, _)| *v < 0.0);
            (turn.map(|(_, flip)| flip).collect(), false)
        }
        269..=271 if matrix[3] < 0.0 => (vec!["transpose=clock_flip"], true),
        269..=271 => (vec!["transpose=cclock"], true),
        0 | 359 | 1 if matrix[4] < 0.0 => (vec!["vflip"], false),
        _ => (Vec::new(), false),
    }
}

/// The brightest spot of an HDR video.
fn understand_peak(stream: &Value) -> f32 {
    let content = side_data(stream, "Content light level metadata")
        .find_map(|data| number(&data["max_content"]));
    let screen = side_data(stream, "Mastering display metadata")
        .find_map(|data| fraction(&data["max_luminance"]));
    let is_sane = |light: &f64| (250.0..=10_000.0).contains(light);
    let peak = content.filter(is_sane).or(screen.filter(is_sane));
    peak.unwrap_or(1000.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn video(extra: Value) -> Value {
        let mut stream = json!({
            "index": 0, "codec_type": "video", "codec_name": "h264", "width": 1920,
            "height": 1080, "pix_fmt": "yuv420p", "avg_frame_rate": "24000/1001",
        });
        for (key, value) in extra.as_object().unwrap() {
            stream[key] = value.clone();
        }
        stream
    }

    fn media(streams: Value, format: Value) -> Option<Media> {
        understand(
            Path::new("a.mkv"),
            &json!({"streams": streams, "format": format}),
        )
    }

    fn one(extra: Value) -> VideoStream {
        media(json!([video(extra)]), json!({}))
            .unwrap()
            .video
            .unwrap()
    }

    #[test]
    fn playback_probe_reads_sizes_and_colors() {
        let v = one(json!({}));
        assert_eq!(
            (v.shown(), v.pixels, v.is_deep),
            ([1920, 1080], Pixels::Yuv420, false)
        );
        assert!((v.fps - 23.976).abs() < 0.001);
        assert_eq!(v.colors.matrix, Matrix::Bt709);
        // PAL television with stretched pixels.
        let v = one(json!({"width": 720, "height": 576, "sample_aspect_ratio": "64:45"}));
        assert_eq!((v.shown(), v.colors.matrix), ([1024, 576], Matrix::Bt601));
        let v = one(json!({"pix_fmt": "yuv420p10le", "color_transfer": "smpte2084"}));
        assert!(v.is_deep && v.is_hdr() && v.colors.matrix == Matrix::Bt2020);
        assert_eq!(v.colors.peak, 1000.0);
        let light = json!([
            {"side_data_type": "Mastering display metadata", "max_luminance": "40000000/10000"},
            {"side_data_type": "Content light level metadata", "max_content": 1200},
        ]);
        let v = one(json!({"side_data_list": light}));
        assert_eq!(v.colors.peak, 1200.0);
        assert!(one(json!({"pix_fmt": "yuvj420p"})).colors.is_full);
        assert_eq!(one(json!({"pix_fmt": "gbrp"})).pixels, Pixels::Other);
        assert_eq!(
            one(json!({"pix_fmt": "yuv444p10le"})).pixels,
            Pixels::Yuv444
        );
        assert!(one(json!({"pix_fmt": "p010le"})).is_deep);
        assert!(!one(json!({"pix_fmt": "yuv410p"})).is_deep);
    }

    #[test]
    fn playback_probe_turns_like_ffmpeg() {
        let turned = |matrix: [i64; 9]| {
            let rows = matrix.chunks(3).enumerate();
            let text: String = rows
                .map(|(i, r)| format!("\n{i:08}: {:12} {:12} {:12}", r[0], r[1], r[2]))
                .collect();
            let data = json!([{"side_data_type": "Display Matrix", "displaymatrix": text}]);
            let v = one(json!({"side_data_list": data}));
            (v.turn.join(","), v.shown()[0])
        };
        let one = 65536;
        assert_eq!(
            turned([one, 0, 0, 0, one, 0, 0, 0, 1]),
            (String::new(), 1920)
        );
        assert_eq!(
            turned([0, one, 0, -one, 0, 0, 0, 0, 1]),
            ("transpose=clock".into(), 1080)
        );
        assert_eq!(
            turned([0, -one, 0, one, 0, 0, 0, 0, 1]),
            ("transpose=cclock".into(), 1080)
        );
        assert_eq!(
            turned([-one, 0, 0, 0, -one, 0, 0, 0, 1]),
            ("hflip,vflip".into(), 1920)
        );
        assert_eq!(turned([0; 9]), (String::new(), 1920));
    }

    #[test]
    fn playback_probe_picks_the_streams_to_play() {
        let cover = json!({"index": 1, "codec_type": "video", "codec_name": "mjpeg",
            "width": 500, "height": 500, "disposition": {"attached_pic": 1}});
        let sound = json!({"index": 2, "codec_type": "audio", "codec_name": "aac",
            "channels": 6, "tags": {"LANGUAGE": "jpn", "title": " "}});
        let m = media(json!([cover, sound]), json!({"duration": "12.5"})).unwrap();
        assert!(m.video.is_none() && m.info.video.is_none());
        assert_eq!(
            (m.cover, m.info.duration),
            (Some((1, [500, 500])), Some(12.5))
        );
        let track = &m.info.audio[0];
        assert_eq!((track.stream, track.channels), (Some(2), Some(6)));
        assert_eq!(
            (track.language.as_deref(), &track.title),
            (Some("jpn"), &None)
        );
        let m = media(json!([cover, video(json!({"index": 5})), sound]), json!({})).unwrap();
        assert_eq!(m.video.unwrap().index, 5);
        assert_eq!(m.info.duration, None);
        // Nothing to play.
        assert!(media(json!([]), json!({})).is_none());
        assert!(media(json!([cover]), json!({})).is_none());
        assert!(media(json!([{"index": 0, "codec_type": "subtitle"}]), json!({})).is_none());
        assert!(understand(Path::new("a"), &Value::Null).is_none());
        assert!(media(json!([video(json!({"width": 0}))]), json!({})).is_none());
    }

    #[test]
    fn playback_probe_counts_from_the_start_of_the_file() {
        let stream = |tags: Value| video(json!({"start_time": "2.0", "tags": tags}));
        let format = json!({"format_name": "matroska,webm", "start_time": "2.0", "duration": "12"});
        let m = media(
            json!([stream(json!({"DURATION": "00:00:11.500000000"}))]),
            format,
        )
        .unwrap();
        assert_eq!(m.info.duration, Some(10.0));
        assert_eq!(m.video.unwrap().end, Some(9.5));
        let format = json!({"format_name": "mov,mp4", "start_time": "0", "duration": "12"});
        let stream = video(json!({"start_time": "1.0", "duration": "4.0"}));
        let m = media(json!([stream]), format).unwrap();
        assert_eq!(
            (m.info.duration, m.video.unwrap().end),
            (Some(12.0), Some(5.0))
        );
        let long = json!({"duration": "99999999999"});
        assert_eq!(
            media(json!([video(json!({}))]), long)
                .unwrap()
                .info
                .duration,
            None
        );
    }
}
