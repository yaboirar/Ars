//! What FFmpeg is told to do for the pictures and the sound.
use super::pixels::{Colors, Layout, Light};
use super::probe::{self, Media, Pixels, VideoStream};
use crate::media::audio_out::RATE;
use crate::media::ffmpeg::{FFMPEG_PROTOCOL_WHITELIST, ffmpeg_file_arg};
use crate::media::sandbox::add_input;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex, PoisonError};

/// Bigger videos are not made any bigger. Small ones look better when FFmpeg does it.
const SMALL: f64 = 1920.0 * 1088.0;
/// How often a picture comes by while FFmpeg works its way to the wanted place, in seconds of
/// the video.
const GLIMPSE: f64 = 0.5;

/// Who decodes the pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    Software,
    /// NVIDIA on Linux.
    Cuda,
    /// Newer graphics cards on Windows, which also make the picture smaller.
    D3d12,
    D3d11,
    /// Intel and AMD on Linux.
    Vaapi,
}

/// How much is left out on a computer that is too slow.
pub const MOST_LEFT_OUT: u8 = 4;

/// Subtitles that become part of the picture.
#[derive(Clone, Debug, PartialEq)]
pub enum Burn {
    None,
    Text {
        file: PathBuf,
        fonts: Option<PathBuf>,
        /// In milliseconds.
        delay: i64,
    },
    Pictures {
        stream: u32,
        canvas: Option<[u32; 2]>,
        delay: i64,
    },
}

/// Everything about the pictures that needs another decoder to change.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub size: [u32; 2],
    pub engine: Engine,
    pub burn: Burn,
    /// The smallest step between two pictures, in microseconds of the video.
    pub gap: u32,
    pub left_out: u8,
}

/// Fits `shown` into `room`. Both sides are even.
pub fn fit(shown: [u32; 2], room: [u32; 2]) -> [u32; 2] {
    let [w, h] = shown.map(|side| f64::from(side.max(1)));
    let most = (SMALL / (w * h)).sqrt();
    let scale = (f64::from(room[0]) / w)
        .min(f64::from(room[1]) / h)
        .min(if most > 1.1 { most } else { 1.0 });
    [w, h].map(|side| ((side * scale / 2.0 + 0.001) as u32 * 2).max(2))
}

/// How many processor cores this video keeps busy, roughly.
pub fn load(video: &VideoStream, speed: f64) -> f64 {
    let pixels = f64::from(video.stored[0]) * f64::from(video.stored[1]) * video.fps * speed;
    let nanos = match (video.codec.as_str(), video.is_deep) {
        ("av1", _) => 60.0,
        (_, true) => 8.0,
        ("hevc" | "vp9", _) => 6.0,
        _ => 5.0,
    };
    pixels * nanos / 1e9
}

/// Which graphics engines may be worth a try for this video, the best one first.
pub fn engines(video: &VideoStream, filters: &HashSet<String>) -> Vec<Engine> {
    let is_known = matches!(video.codec.as_str(), "h264" | "hevc" | "vp9" | "av1")
        && !(video.codec == "h264" && video.is_deep);
    if !is_known || video.pixels != Pixels::Yuv420 || video.is_interlaced {
        return Vec::new();
    }
    let mut engines = Vec::new();
    if !filters.contains("hwdownload") {
        return engines;
    }
    if cfg!(windows) {
        let pixels = u64::from(video.stored[0]) * u64::from(video.stored[1]);
        let has_d3d12 = filters.contains("scale_d3d12");
        if pixels <= 1920 * 1088 {
            // D3D11 uses far less memory than D3D12 at 1080p and skips scaling when sizes match.
            engines.push(Engine::D3d11);
            if has_d3d12 {
                engines.push(Engine::D3d12);
            }
        } else {
            if has_d3d12 {
                engines.push(Engine::D3d12);
            }
            engines.push(Engine::D3d11);
        }
    } else {
        if Path::new("/dev/nvidiactl").exists() {
            engines.push(Engine::Cuda);
        }
        if filters.contains("scale_vaapi") && Path::new("/dev/dri/renderD128").exists() {
            engines.push(Engine::Vaapi);
        }
    }
    let useless = USELESS.lock().unwrap_or_else(PoisonError::into_inner);
    engines.retain(|engine| !useless.contains(&(*engine, video.codec.clone(), video.is_deep)));
    engines
}

/// What this computer cannot do, so no other file has to find out again.
static USELESS: LazyLock<Mutex<HashSet<(Engine, String, bool)>>> = LazyLock::new(Mutex::default);

pub fn remember_useless(engine: Engine, video: &VideoStream) {
    let mut useless = USELESS.lock().unwrap_or_else(PoisonError::into_inner);
    useless.insert((engine, video.codec.clone(), video.is_deep));
}

pub fn layout(video: &VideoStream, look: &Look) -> Layout {
    match video.pixels {
        Pixels::Other => Layout::Bgra,
        _ if video.is_hdr() => Layout::P010,
        Pixels::Yuv444 => Layout::Yuv444,
        // The graphics card would leave bands behind.
        Pixels::Yuv420 if video.is_deep && look.engine != Engine::Software => Layout::P010,
        Pixels::Yuv420 => Layout::Nv12,
    }
}

/// Where decoding starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Start {
    /// Every picture from here on is wanted, in seconds.
    pub from: f64,
    /// How much earlier to look for a complete picture.
    pub run_up: f64,
}

fn seconds(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

/// Which pictures come through: a first glimpse, one now and then on the way, and all of them
/// from the wanted place on.
fn selection(start: Start, gap: u32) -> Option<String> {
    let every = |secs: f64| format!("isnan(prev_selected_t)+gte(t-prev_selected_t,{secs:.6})");
    let wanted = (gap > 0).then(|| every(f64::from(gap) / 1e6));
    if start.from <= 0.0 {
        return wanted.map(|wanted| format!("select='isnan(t)+{wanted}'"));
    }
    let wanted = wanted.unwrap_or_else(|| "1".into());
    let glimpse = every(GLIMPSE);
    Some(format!(
        "select='isnan(t)+if(lt(t,{:.6}),{glimpse},{wanted})'",
        start.from
    ))
}

fn filters(video: &VideoStream, look: &Look, start: Start, has: &HashSet<String>) -> Vec<String> {
    let layout = layout(video, look).name();
    let [w, h] = if video.is_sideways {
        [look.size[1], look.size[0]]
    } else {
        look.size
    };
    let mut filters = Vec::new();
    let begin = begin(start);
    if begin > 0.0 {
        // From now on, times are those of the file.
        filters.push(format!("setpts=PTS+{begin:.6}/TB"));
    }
    filters.extend(selection(start, look.gap));
    match look.engine {
        Engine::Software => {
            if video.is_interlaced {
                let both = if look.left_out == 0 { "field" } else { "frame" };
                if let Some(name) = ["bwdif", "yadif"].into_iter().find(|f| has.contains(*f)) {
                    filters.push(format!("{name}=mode=send_{both}:deint=interlaced"));
                }
            }
            filters.push(software_scale(video, [w, h], look.left_out));
        }
        Engine::D3d12 => {
            let format = if layout == "p010le" { "p010" } else { layout };
            filters.push(format!("scale_d3d12={w}:{h}:format={format}"));
            filters.push("hwdownload".into());
        }
        // Scaling with CUDA would take 7 seconds to begin, because its cache is out of reach.
        Engine::Cuda | Engine::D3d11 => {
            filters.push("hwdownload".into());
            filters.push(format!(
                "format={}",
                if video.is_deep { "p010le" } else { "nv12" }
            ));
            if video.stored != [w, h] {
                filters.push(software_scale(video, [w, h], look.left_out));
            }
        }
        Engine::Vaapi => {
            let format = if layout == "p010le" { "p010" } else { layout };
            filters.push(format!("scale_vaapi={w}:{h}:format={format}"));
            filters.push("hwdownload".into());
        }
    }
    filters.push(format!("format={layout}"));
    filters.extend(video.turn.iter().map(|turn| (*turn).to_owned()));
    if let Burn::Text { file, fonts, delay } = &look.burn {
        // FFmpeg runs in the folder of these files, so there is nothing to escape.
        let name = |path: &Path| {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        let mut burn = format!("subtitles={}", name(file));
        if let Some(fonts) = fonts {
            burn += &format!(":fontsdir={}", name(fonts));
        }
        // Times are those of the file here, just like the ones of the subtitles.
        let shift = |sign: char| format!("setpts=PTS{sign}{:.3}/TB", seconds(*delay));
        if *delay == 0 {
            filters.push(burn);
        } else {
            filters.extend([shift('-'), burn, shift('+')]);
        }
    }
    filters
}

fn software_scale(video: &VideoStream, [w, h]: [u32; 2], left_out: u8) -> String {
    let is_smaller = video.stored[0] >= w && video.stored[1] >= h;
    let how = match (is_smaller, left_out) {
        (_, 2..) => "fast_bilinear",
        (true, _) => "bilinear",
        (false, _) => "bicubic",
    };
    let mut scale = format!("scale={w}:{h}:flags={how}");
    if video.pixels != Pixels::Other {
        // Colors stay as they are until they become red, green and blue.
        let range = if video.colors.is_full { "pc" } else { "tv" };
        scale += &format!(":in_range={range}:out_range={range}");
    }
    scale
}

/// The place FFmpeg is sent to.
fn begin(start: Start) -> f64 {
    let begin = start.from - start.run_up;
    if begin > 0.01 { begin } else { 0.0 }
}

/// So little for the processor that one core could do it.
fn is_light(video: &VideoStream) -> bool {
    load(video, 1.0) <= 0.75
}

/// How many threads software decoding should use. Each of them holds pictures of its own, and a
/// fourth one makes a jump in a light video hardly any faster.
fn software_threads(video: &VideoStream) -> Option<&'static str> {
    let cores = load(video, 1.0);
    if is_light(video) {
        Some("3")
    } else if cores <= 1.5 {
        Some("6")
    } else if cores <= 4.0 && video.codec == "av1" {
        // The decoder keeps more pictures the more threads it gets, and these are enough.
        Some("4")
    } else {
        None
    }
}

pub fn video_command(
    ffmpeg: &Path,
    media: &Media,
    video: &VideoStream,
    look: &Look,
    start: Start,
    has: &HashSet<String>,
) -> io::Result<Command> {
    let mut command = probe::command(ffmpeg);
    command.args(["-nostdin", "-noautorotate"]);
    let card = match look.engine {
        Engine::Software => None,
        Engine::Cuda => Some(["cuda", "cuda"]),
        Engine::D3d12 => Some(["d3d12va", "d3d12"]),
        Engine::D3d11 => Some(["d3d11va", "d3d11"]),
        Engine::Vaapi => Some(["vaapi", "vaapi"]),
    };
    if let Some([method, format]) = card {
        command.args(["-threads", "1", "-hwaccel", method]);
        command.args(["-hwaccel_output_format", format]);
    } else if let Some(threads) = software_threads(video) {
        command.args(["-threads", threads]);
    }
    if is_light(video) {
        command.args(["-filter_threads", "1"]);
    }
    if look.left_out >= MOST_LEFT_OUT {
        command.args(["-skip_frame", "nokey"]);
    } else if look.left_out >= 2 {
        command.args(["-skip_loop_filter", "all"]);
        if look.engine == Engine::Software {
            command.args(["-skip_frame", "nonref"]);
        }
    }
    let begin = begin(start);
    if begin > 0.0 {
        command.args(["-noaccurate_seek", "-ss", &format!("{begin:.6}")]);
    }
    if let Burn::Text { file, .. } = &look.burn {
        // It has to open the subtitles by name as well.
        if let Some(folder) = file.parent() {
            command.current_dir(folder);
        }
        command
            .args(["-protocol_whitelist", FFMPEG_PROTOCOL_WHITELIST, "-i"])
            .arg(ffmpeg_file_arg(&media.path))
            .stdin(Stdio::null());
    } else {
        add_input(&mut command, &media.path)?;
    }
    let mut chain = filters(video, look, start, has).join(",");
    if let Burn::Pictures {
        stream,
        canvas,
        delay,
    } = look.burn
    {
        chain = format!("[0:{}]{chain}[v];[0:{stream}]", video.index);
        let shift = begin + seconds(delay);
        if shift != 0.0 {
            chain += &format!("setpts=PTS+{shift:.6}/TB,");
        }
        let [w, h] = look.size.map(f64::from);
        let canvas = canvas.filter(|canvas| *canvas != video.stored);
        let [cw, ch] = canvas.map_or([w, h], |canvas| canvas.map(f64::from));
        let scale = (w / cw).max(h / ch);
        let [sw, sh] = [cw * scale, ch * scale].map(|side| side.round().min(16_384.0) as u32);
        // What would be in the black bar below the picture moves up into it.
        let format = if layout(video, look) == Layout::P010 {
            "yuv420p10"
        } else {
            "auto"
        };
        chain += &format!(
            "scale={sw}:{sh}:flags=bilinear[s];[v][s]overlay=(W-w)/2:H-h:format={format}[out]"
        );
        command.args(["-filter_complex", &chain, "-map", "[out]"]);
    } else {
        let map = format!("0:{}", video.index);
        command.args(["-map", &map, "-vf", &chain]);
    }
    command.args(["-an", "-sn", "-dn"]);
    raw_output(&mut command, layout(video, look));
    Ok(command)
}

/// NUT keeps the time of every picture. Four of them wait there until Ars has room.
fn raw_output(command: &mut Command, layout: Layout) {
    command
        .args(["-thread_queue_size", "4"])
        .args(["-c:v", "rawvideo", "-pix_fmt", layout.name()])
        .args(["-enc_time_base", "1/90000", "-flush_packets", "1"])
        .args(["-avioflags", "direct", "-f", "nut", "pipe:1"]);
}

/// The picture that belongs to music.
pub fn cover_command(
    ffmpeg: &Path,
    media: &Media,
    stream: u32,
    size: [u32; 2],
) -> io::Result<Command> {
    let [w, h] = size;
    let mut command = probe::command(ffmpeg);
    command.arg("-nostdin");
    add_input(&mut command, &media.path)?;
    command
        .args(["-map", &format!("0:{stream}"), "-an", "-sn", "-dn"])
        .args(["-frames:v", "1", "-vf"])
        .arg(format!("scale={w}:{h}:flags=bicubic,format=bgra"));
    raw_output(&mut command, Layout::Bgra);
    Ok(command)
}

/// Colors for pictures that already come in red, green and blue.
pub fn plain_colors() -> Colors {
    Colors {
        matrix: super::pixels::Matrix::Bt601,
        is_full: true,
        light: Light::Normal,
        peak: 0.0,
    }
}

/// Sound from `from` seconds on, at `speed`.
pub fn audio_command(
    ffmpeg: &Path,
    media: &Media,
    stream: u32,
    from: f64,
    speed: f64,
) -> io::Result<Command> {
    let mut command = probe::command(ffmpeg);
    command.args(["-nostdin", "-vn", "-sn", "-dn"]);
    if from > 0.0 {
        command.args(["-ss", &format!("{from:.6}")]);
    }
    let mut filter = format!("aresample={RATE}:async=1:first_pts=0");
    // One step does at most twice or half the speed well.
    let mut left = speed;
    while (left - 1.0).abs() > 0.001 {
        let step = left.clamp(0.5, 2.0);
        filter += &format!(",atempo={step:.6}");
        left /= step;
    }
    add_input(&mut command, &media.path)?;
    command
        .args(["-map", &format!("0:{stream}"), "-af", &filter])
        .args(["-ac", "2", "-ar", &RATE.to_string()])
        .args(["-c:a", "pcm_s16le", "-flush_packets", "1"])
        .args(["-f", "s16le", "pipe:1"]);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_and_have_even_sides() {
        assert_eq!(fit([1920, 1080], [1280, 720]), [1280, 720]);
        assert_eq!(fit([3840, 2160], [1919, 1079]), [1918, 1078]);
        assert_eq!(fit([1920, 800], [1366, 768]), [1366, 568]);
        assert_eq!(fit([1080, 1920], [1920, 1080]), [606, 1080]);
        // A small one grows, a big one does not.
        assert_eq!(fit([640, 480], [1920, 1080]), [1440, 1080]);
        assert_eq!(fit([1920, 1080], [3840, 2160]), [1920, 1080]);
        assert_eq!(fit([2560, 1440], [3840, 2160]), [2560, 1440]);
        assert_eq!(fit([1, 1], [0, 0]), [2, 2]);
        assert_eq!(fit([16_000, 2], [640, 480]), [640, 2]);
    }

    #[test]
    fn only_wanted_pictures_are_selected() {
        let start = |from| Start { from, run_up: 0.0 };
        assert_eq!(selection(start(0.0), 0), None);
        assert_eq!(
            selection(start(0.0), 20_000).unwrap(),
            "select='isnan(t)+isnan(prev_selected_t)+gte(t-prev_selected_t,0.020000)'"
        );
        assert_eq!(
            selection(start(12.5), 0).unwrap(),
            "select='isnan(t)+if(lt(t,12.500000),\
             isnan(prev_selected_t)+gte(t-prev_selected_t,0.500000),1)'"
        );
    }
}
