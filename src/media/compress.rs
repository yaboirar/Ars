//! Video compression with High / Medium / Small presets and target-size bitrate calculation.
use super::ffmpeg::{
    ExpectedOutput, FfmpegBackend, ProgressReader, base_args, ffmpeg_file_arg, job_failed,
    map_proc_err, push, push_input,
};
use super::fs_safe::{self, TempFileGuard};
use super::process::{ProcessError, run_command_cancelable, run_command_cancelable_ex};
use super::trim::{check_attachments, even_crop, has_extra_video};
use super::{MediaError, MediaProbe, StreamInfo, StreamKind, format_bytes, format_duration};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Leave 3% headroom for container muxing and rate-control variance so "under 10 MB" stays under.
const TARGET_SAFETY: f64 = 0.97;
/// The note for tracks the new file cannot hold.
pub(super) const TRACKS_DROPPED: &str = "Some tracks couldn't be kept in this format.";
const NOT_SMALLER: &str = "Already well compressed. The original was kept.";
const TARGET_MISSED: &str = "Couldn't reach that size. Try a larger one.";
const MAX_TARGET_BYTES: u64 = 100 * 1024 * 1024 * 1024; // 100 GiB

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEncoder {
    LibX264,
    LibOpenH264,
    Mpeg4,
    LibVpxVp9,
    LibVpx,
}

impl VideoEncoder {
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::LibX264 => "libx264",
            Self::LibOpenH264 => "libopenh264",
            Self::Mpeg4 => "mpeg4",
            Self::LibVpxVp9 => "libvpx-vp9",
            Self::LibVpx => "libvpx",
        }
    }

    pub fn supports_two_pass(self) -> bool {
        matches!(self, Self::LibX264 | Self::LibVpxVp9)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEncoder {
    Aac,
    LibOpus,
    LibVorbis,
}

impl AudioEncoder {
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::LibOpus => "libopus",
            Self::LibVorbis => "libvorbis",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncoderCaps {
    pub libx264: bool,
    pub libopenh264: bool,
    pub mpeg4: bool,
    pub libvpx_vp9: bool,
    pub libvpx: bool,
    pub aac: bool,
    pub libopus: bool,
    pub libvorbis: bool,
}

impl EncoderCaps {
    pub fn parse(stdout_lines: &[String]) -> Self {
        let mut caps = Self::default();
        for line in stdout_lines {
            let mut parts = line.split_whitespace();
            let Some(flags) = parts.next() else {
                continue;
            };
            if flags.len() != 6 || !(flags.starts_with('V') || flags.starts_with('A')) {
                continue;
            }
            let Some(name) = parts.next() else {
                continue;
            };
            match name {
                "libx264" => caps.libx264 = true,
                "libopenh264" => caps.libopenh264 = true,
                "mpeg4" => caps.mpeg4 = true,
                "libvpx-vp9" => caps.libvpx_vp9 = true,
                "libvpx" => caps.libvpx = true,
                "aac" => caps.aac = true,
                "libopus" => caps.libopus = true,
                "libvorbis" => caps.libvorbis = true,
                _ => {}
            }
        }
        caps
    }

    pub fn pick_video(&self, ext: &str) -> Result<VideoEncoder, String> {
        if ext.eq_ignore_ascii_case("webm") {
            if self.libvpx_vp9 {
                return Ok(VideoEncoder::LibVpxVp9);
            }
            if self.libvpx {
                return Ok(VideoEncoder::LibVpx);
            }
            return Err("No WebM video encoder is available in this FFmpeg build.".into());
        }
        if self.libx264 {
            Ok(VideoEncoder::LibX264)
        } else if self.libopenh264 {
            Ok(VideoEncoder::LibOpenH264)
        } else if self.mpeg4 {
            Ok(VideoEncoder::Mpeg4)
        } else if self.libvpx_vp9 {
            Ok(VideoEncoder::LibVpxVp9)
        } else {
            Err("No compatible video encoder is available in this FFmpeg build.".into())
        }
    }

    pub fn pick_audio(&self, ext: &str) -> Result<AudioEncoder, String> {
        if ext.eq_ignore_ascii_case("webm") {
            if self.libopus {
                return Ok(AudioEncoder::LibOpus);
            }
            if self.libvorbis {
                return Ok(AudioEncoder::LibVorbis);
            }
            return Err("No WebM audio encoder is available in this FFmpeg build.".into());
        }
        if self.aac {
            Ok(AudioEncoder::Aac)
        } else if self.libopus {
            Ok(AudioEncoder::LibOpus)
        } else {
            Err("No compatible audio encoder is available in this FFmpeg build.".into())
        }
    }
}

pub fn probe_encoders(ffmpeg: &Path) -> Result<EncoderCaps, String> {
    let cancel = AtomicBool::new(false);
    let args = [OsString::from("-hide_banner"), OsString::from("-encoders")];
    let out = run_command_cancelable_ex(
        ffmpeg,
        &args,
        &cancel,
        Some(Duration::from_secs(10)),
        None,
        None,
    )
    .map_err(|e| match e {
        ProcessError::Canceled => "Canceled.".to_owned(),
        ProcessError::Io(m) => m,
    })?;
    if !out.success {
        return Err("Could not inspect available FFmpeg encoders.".into());
    }
    Ok(EncoderCaps::parse(&out.stdout_lines))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressPreset {
    High,
    Medium,
    Small,
    TargetSize,
}

#[derive(Clone, Debug)]
pub struct CompressPlan {
    pub preset: CompressPreset,
    pub output_path: PathBuf,
    pub output_ext: &'static str,
    pub target_bytes: Option<u64>,
    pub estimated_bytes: Option<u64>,
    pub min_recommended_bytes: Option<u64>,
    pub video_bitrate_bps: Option<u64>,
    /// What the preset comes to, for encoders that only know a bitrate and no quality.
    pub usual_video_bps: Option<u64>,
    pub audio_bitrate_bps: u64,
    pub audio_stream_count: usize,
    pub drops_picture_subs: bool,
    pub out_width: Option<u32>,
    pub out_height: Option<u32>,
    pub downscaled: bool,
    pub blocked: bool,
    pub warning: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CompressRequest {
    pub source: PathBuf,
    pub plan: CompressPlan,
    pub caps: EncoderCaps,
    pub replace_original: bool,
    pub expected_duration_secs: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct CompressOutcome {
    pub output_path: PathBuf,
    pub output_size_bytes: u64,
    pub original_trashed: bool,
    pub trash_warning: Option<String>,
    /// What came out differently than asked, one sentence per line.
    pub note: Option<String>,
}

/// Parses human-friendly target sizes like `"10 MB"`, `"under 10mb"`, `"1.5 GB"`, `"500 KB"`, `"25"`.
pub fn parse_target_size_bytes(raw: &str) -> Result<u64, String> {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in [
        "less than",
        "no more than",
        "under",
        "below",
        "max",
        "target",
        "about",
        "<=",
        "<",
        "~",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_owned();
            break;
        }
    }
    if s.is_empty() {
        return Err("Enter a target size like 10 MB or 1.5 GB.".into());
    }
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(s.len());
    let num_part = s[..split].trim().replace(',', ".");
    let unit_part = s[split..].trim();
    if num_part.is_empty() {
        return Err("Enter a target size like 10 MB or 1.5 GB.".into());
    }
    let value: f64 = num_part
        .parse()
        .map_err(|_| "Enter a target size like 10 MB or 1.5 GB.".to_owned())?;
    if !value.is_finite() || value <= 0.0 {
        return Err("Target size must be greater than zero.".into());
    }
    let mult: f64 = match unit_part {
        "" | "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "k" | "kb" | "kib" => 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "b" | "byte" | "bytes" => 1.0,
        _ => return Err("Enter a target size like 10 MB or 1.5 GB.".into()),
    };
    let bytes = value * mult;
    if !bytes.is_finite() || bytes < 1.0 {
        return Err("Target size must be greater than zero.".into());
    }
    if bytes > MAX_TARGET_BYTES as f64 {
        return Err("Target size is too large.".into());
    }
    Ok(bytes.floor() as u64)
}

pub fn compress_output_ext(source: &Path) -> &'static str {
    match source
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mkv") => "mkv",
        Some("webm") => "webm",
        Some("mov") => "mov",
        Some("m4v") => "m4v",
        _ => "mp4",
    }
}

pub fn compress_output_path(
    source: &Path,
    ext: &str,
    replace_original: bool,
    taken: Option<&std::collections::HashSet<String>>,
) -> PathBuf {
    let parent = source.parent().unwrap_or_else(|| Path::new(""));
    let stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let src_ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if replace_original && src_ext.eq_ignore_ascii_case(ext) {
        return source.to_path_buf();
    }
    let is_free = |cand: &Path| {
        if let Some(set) = taken {
            !set.contains(&crate::engine::key(cand))
        } else {
            !cand.exists()
        }
    };
    if replace_original {
        let primary = parent.join(format!("{stem}.{ext}"));
        if is_free(&primary) {
            return primary;
        }
    }
    let first = parent.join(format!("{stem} (compressed).{ext}"));
    if is_free(&first) {
        return first;
    }
    for n in 2..=9999 {
        let cand = parent.join(format!("{stem} (compressed {n}).{ext}"));
        if is_free(&cand) {
            return cand;
        }
    }
    first
}

fn even_dim(v: u32) -> u32 {
    (v & !1).max(2)
}

fn capped_dimensions(w: u32, h: u32, max_h: Option<u32>) -> (u32, u32, bool) {
    let Some(cap) = max_h else {
        return (even_dim(w), even_dim(h), false);
    };
    if h <= cap {
        return (even_dim(w), even_dim(h), false);
    }
    let scale = cap as f64 / h as f64;
    let new_w = ((w as f64 * scale).round() as u32).max(2);
    (even_dim(new_w), even_dim(cap), true)
}

/// Realistic minimum watchable video bitrate (bps) for H.264/VP9 at the given frame size.
pub fn min_watchable_video_bps(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= 280_000 {
        150_000 // ~360p and smaller
    } else if pixels <= 500_000 {
        250_000 // ~480p
    } else if pixels <= 1_100_000 {
        450_000 // ~720p
    } else if pixels <= 2_500_000 {
        800_000 // ~1080p
    } else {
        1_800_000 // 1440p / 4K
    }
}

fn round_up_suggested_bytes(raw_bytes: f64) -> u64 {
    const MIB: f64 = 1024.0 * 1024.0;
    let mib = raw_bytes / MIB;
    if mib >= 5.0 {
        (mib.ceil() * MIB) as u64
    } else {
        let step = 100.0 * 1024.0;
        ((raw_bytes / step).ceil() * step).max(step) as u64
    }
}

fn audio_bps_for_stream(s: &StreamInfo, budget_tier: u64) -> u64 {
    let ch = s.channels.unwrap_or(2);
    let desired = if ch <= 1 {
        budget_tier.min(64_000)
    } else if ch > 2 && budget_tier >= 128_000 {
        192_000
    } else {
        budget_tier
    };
    if let Some(src) = s.bit_rate
        && src > 0
    {
        return desired.min(src.max(48_000));
    }
    desired
}

pub(super) fn is_text_subtitle(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text"
    )
}

pub fn plan_compress(
    probe: &MediaProbe,
    preset: CompressPreset,
    target_bytes: Option<u64>,
    replace_original: bool,
    taken: Option<&std::collections::HashSet<String>>,
) -> CompressPlan {
    let out_ext = compress_output_ext(&probe.path);
    let output_path = compress_output_path(&probe.path, out_ext, replace_original, taken);
    let video = probe
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic);
    let audio_streams: Vec<&StreamInfo> = probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .collect();
    let drops_picture_subs = subtitle_plan(probe, out_ext).1;

    let mut plan = CompressPlan {
        preset,
        output_path,
        output_ext: out_ext,
        target_bytes,
        estimated_bytes: None,
        min_recommended_bytes: None,
        video_bitrate_bps: None,
        usual_video_bps: None,
        audio_bitrate_bps: 0,
        audio_stream_count: audio_streams.len(),
        drops_picture_subs,
        out_width: None,
        out_height: None,
        downscaled: false,
        blocked: false,
        warning: None,
        error: None,
    };

    let Some(v) = video else {
        plan.blocked = true;
        plan.error = Some("No video stream found in this file.".into());
        return plan;
    };

    let (src_w, src_h) = (v.width.unwrap_or(1280), v.height.unwrap_or(720));
    let cap_h = match preset {
        CompressPreset::High | CompressPreset::TargetSize => None,
        CompressPreset::Medium => Some(1080),
        CompressPreset::Small => Some(720),
    };
    let (out_w, out_h, downscaled) = capped_dimensions(src_w, src_h, cap_h);
    plan.out_width = Some(out_w);
    plan.out_height = Some(out_h);
    plan.downscaled = downscaled;

    let fps = v.fps_f64().unwrap_or(30.0).clamp(1.0, 120.0);
    let duration = probe.duration_secs.filter(|d| d.is_finite() && *d > 0.1);

    match preset {
        CompressPreset::TargetSize => {
            let Some(dur) = duration else {
                plan.blocked = true;
                plan.error = Some("Duration is unknown. Pick High, Medium, or Small.".into());
                return plan;
            };
            let Some(target) = target_bytes else {
                plan.blocked = true;
                plan.error = Some("Enter a target size like 10 MB or 1.5 GB.".into());
                return plan;
            };
            if probe.size_bytes > 0 && target >= probe.size_bytes {
                plan.blocked = true;
                plan.error = Some(format!(
                    "Already smaller than {} ({}).",
                    format_bytes(target),
                    format_bytes(probe.size_bytes)
                ));
                return plan;
            }
            let total_bps = (target as f64 * TARGET_SAFETY * 8.0) / dur;
            let audio_tier = if total_bps >= 500_000.0 {
                128_000
            } else if total_bps >= 220_000.0 {
                96_000
            } else {
                64_000
            };
            let total_audio_bps: u64 = audio_streams
                .iter()
                .map(|s| audio_bps_for_stream(s, audio_tier))
                .sum();
            let per_audio = if audio_streams.is_empty() {
                0
            } else {
                total_audio_bps / audio_streams.len() as u64
            };
            plan.audio_bitrate_bps = per_audio;

            let min_video = min_watchable_video_bps(out_w, out_h);
            let min_audio_tier = if min_video < 450_000 { 64_000 } else { 96_000 };
            let min_total_audio: u64 = audio_streams
                .iter()
                .map(|s| audio_bps_for_stream(s, min_audio_tier))
                .sum();
            let min_bytes = round_up_suggested_bytes(
                ((min_video + min_total_audio) as f64 * dur) / 8.0 / TARGET_SAFETY,
            );
            plan.min_recommended_bytes = Some(min_bytes);

            let video_bps = total_bps - total_audio_bps as f64;
            if video_bps < min_video as f64 {
                plan.blocked = true;
                let shown_kbps = if video_bps <= 0.0 {
                    (total_bps / 1000.0).round().max(1.0) as u64
                } else {
                    (video_bps / 1000.0).round().max(1.0) as u64
                };
                plan.error = Some(if video_bps <= 0.0 {
                    format!(
                        "Too small ({shown_kbps} kbps total for {}). Try at least {}.",
                        format_duration(dur),
                        format_bytes(min_bytes)
                    )
                } else {
                    format!(
                        "Too small ({shown_kbps} kbps video for {}). Try at least {}.",
                        format_duration(dur),
                        format_bytes(min_bytes)
                    )
                });
                return plan;
            }
            let v_bps = video_bps.floor() as u64;
            plan.video_bitrate_bps = Some(v_bps);
            let est =
                (((v_bps + total_audio_bps) as f64 * dur) / 8.0 / TARGET_SAFETY).round() as u64;
            plan.estimated_bytes = Some(est.min(target));
        }
        CompressPreset::High | CompressPreset::Medium | CompressPreset::Small => {
            let (bppf, audio_tier) = match preset {
                CompressPreset::High => (0.095, 160_000),
                CompressPreset::Medium => (0.055, 128_000),
                CompressPreset::Small => (0.035, 96_000),
                CompressPreset::TargetSize => unreachable!(),
            };
            let total_audio_bps: u64 = audio_streams
                .iter()
                .map(|s| audio_bps_for_stream(s, audio_tier))
                .sum();
            plan.audio_bitrate_bps = if audio_streams.is_empty() {
                0
            } else {
                total_audio_bps / audio_streams.len() as u64
            };
            if let Some(dur) = duration {
                let mut est_video_bps = (f64::from(out_w) * f64::from(out_h) * fps * bppf)
                    .clamp(min_watchable_video_bps(out_w, out_h) as f64, 18_000_000.0);
                if let Some(src_v_bps) = v.bit_rate {
                    est_video_bps = est_video_bps.min(src_v_bps as f64 * 0.92);
                } else if probe.size_bytes > 0 {
                    let src_total = (probe.size_bytes as f64 * 8.0) / dur;
                    let src_v_guess = (src_total - total_audio_bps as f64).max(100_000.0);
                    est_video_bps = est_video_bps.min(src_v_guess * 0.95);
                }
                plan.usual_video_bps = Some(est_video_bps as u64);
                let est_bytes = (((est_video_bps + total_audio_bps as f64) * dur)
                    / 8.0
                    / TARGET_SAFETY)
                    .round() as u64;
                plan.estimated_bytes = Some(est_bytes);
                if probe.size_bytes > 0 && est_bytes >= (probe.size_bytes as f64 * 0.95) as u64 {
                    plan.warning =
                        Some("Already well compressed. The new file may not be smaller.".into());
                }
            }
        }
    }

    if plan.drops_picture_subs && plan.warning.is_none() {
        plan.warning = Some("Picture subtitles won't be kept in this format.".into());
    }

    plan
}

fn null_sink() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

struct PasslogGuard(PathBuf);

impl Drop for PasslogGuard {
    fn drop(&mut self) {
        let base = self.0.to_string_lossy().into_owned();
        for suffix in ["", "-0.log", "-0.log.mbtree", ".log", ".log.mbtree"] {
            let p = PathBuf::from(format!("{base}{suffix}"));
            let _ = std::fs::remove_file(crate::engine::extended_path(&p));
        }
    }
}

/// Makes the picture smaller when the plan says so, and always gives it even sides.
fn push_scale_filter(args: &mut Vec<OsString>, plan: &CompressPlan, video: Option<&StreamInfo>) {
    let filter = match (plan.out_width, plan.out_height) {
        // Phone videos are turned while they are decoded, so width and height may swap places.
        (Some(w), Some(h)) if plan.downscaled => Some(format!(
            "scale=w='if(eq(gt(iw,ih),gt({w},{h})),{w},{h})':\
             h='if(eq(gt(iw,ih),gt({w},{h})),{h},{w})':flags=lanczos"
        )),
        _ => even_crop(video).map(str::to_owned),
    };
    if let Some(filter) = filter {
        push(args, &["-vf", &filter]);
    }
}

/// The subtitle tracks that fit in the new file, each with the codec to store it as, and whether
/// any had to be left out.
fn subtitle_plan(probe: &MediaProbe, ext: &str) -> (Vec<(u32, &'static str)>, bool) {
    let mut kept = Vec::new();
    let mut dropped = false;
    for s in &probe.streams {
        if s.kind != StreamKind::Subtitle {
            continue;
        }
        let text = is_text_subtitle(&s.codec);
        match ext {
            "mkv" if s.codec.eq_ignore_ascii_case("mov_text") => kept.push((s.index, "srt")),
            "mkv" => kept.push((s.index, "copy")),
            "webm" if text => kept.push((s.index, "webvtt")),
            _ if text && ext != "webm" => kept.push((s.index, "mov_text")),
            _ => dropped = true,
        }
    }
    (kept, dropped)
}

/// The fonts that go along, and whether any had to be left out. Only MKV can hold them.
fn fonts_plan(probe: &MediaProbe, ext: &str) -> (Vec<u32>, bool) {
    let fonts = probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Attachment);
    let (kept, lost): (Vec<_>, Vec<_>) = fonts.partition(|s| ext == "mkv" && s.title.is_some());
    (kept.iter().map(|s| s.index).collect(), !lost.is_empty())
}

/// A lower bitrate after a try that came out `over` bytes too big. None when the video would
/// look too bad to be worth it.
fn lower_bitrate(video_bps: u64, over: u64, secs: f64, lowest: u64) -> Option<u64> {
    // The same settings can come out a few percent bigger or smaller, and there is no third try.
    let next = (video_bps as f64 - over as f64 * 8.0 / secs) * 0.94;
    (next >= lowest as f64).then_some(next as u64)
}

fn push_video_codec_args(
    args: &mut Vec<OsString>,
    encoder: VideoEncoder,
    plan: &CompressPlan,
    pass: Option<(u8, &Path)>,
) {
    push(args, &["-c:v"]);
    args.push(OsString::from(encoder.ffmpeg_name()));
    match encoder {
        VideoEncoder::LibX264 | VideoEncoder::LibVpxVp9 => {
            if encoder == VideoEncoder::LibX264 {
                push(args, &["-pix_fmt", "yuv420p", "-preset", "medium"]);
            } else {
                push(args, &["-cpu-used", "4"]);
            }
            if let Some(bps) = plan.video_bitrate_bps {
                let kbps = (bps / 1000).max(50);
                push(
                    args,
                    &[
                        "-b:v",
                        &format!("{kbps}k"),
                        "-maxrate",
                        &format!("{}k", (kbps * 125) / 100),
                        "-bufsize",
                        &format!("{}k", kbps * 2),
                    ],
                );
                if let Some((num, log)) = pass {
                    push(args, &["-pass"]);
                    args.push(OsString::from(num.to_string()));
                    push(args, &["-passlogfile"]);
                    args.push(log.as_os_str().to_owned());
                }
            } else {
                if encoder == VideoEncoder::LibVpxVp9 {
                    push(args, &["-b:v", "0"]);
                }
                let crf = match (encoder, plan.preset) {
                    (VideoEncoder::LibX264, CompressPreset::High) => "21",
                    (VideoEncoder::LibX264, CompressPreset::Medium) => "25",
                    (VideoEncoder::LibX264, _) => "29",
                    (_, CompressPreset::High) => "28",
                    (_, CompressPreset::Medium) => "33",
                    (_, _) => "38",
                };
                push(args, &["-crf", crf]);
            }
        }
        VideoEncoder::LibOpenH264 => {
            let bps = plan.video_bitrate_bps.or(plan.usual_video_bps);
            let bps = bps.unwrap_or(match plan.preset {
                CompressPreset::High => 3_000_000,
                CompressPreset::Medium => 1_600_000,
                _ => 900_000,
            });
            let bps = format!("{}k", (bps / 1000).max(50));
            push(args, &["-pix_fmt", "yuv420p", "-b:v", &bps]);
        }
        VideoEncoder::Mpeg4 => {
            push(args, &["-pix_fmt", "yuv420p"]);
            if let Some(bps) = plan.video_bitrate_bps {
                push(args, &["-b:v", &format!("{}k", (bps / 1000).max(50))]);
            } else {
                let q = match plan.preset {
                    CompressPreset::High => "3",
                    CompressPreset::Medium => "6",
                    _ => "9",
                };
                push(args, &["-q:v", q]);
            }
        }
        VideoEncoder::LibVpx => {
            if let Some(bps) = plan.video_bitrate_bps {
                push(args, &["-b:v", &format!("{}k", (bps / 1000).max(50))]);
            } else {
                let crf = match plan.preset {
                    CompressPreset::High => "10",
                    CompressPreset::Medium => "18",
                    _ => "26",
                };
                push(args, &["-crf", crf, "-b:v", "2M"]);
            }
        }
    }
}

fn muxer_for_ext(ext: &str) -> &'static str {
    match ext {
        "mkv" => "matroska",
        "webm" => "webm",
        "mov" => "mov",
        _ => "mp4",
    }
}

impl FfmpegBackend {
    pub fn compress(
        &self,
        req: &CompressRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(super::JobProgress),
    ) -> Result<CompressOutcome, MediaError> {
        if req.plan.blocked {
            return Err(MediaError::Failed(req.plan.error.clone().unwrap_or_else(
                || "This video cannot be compressed with these settings.".into(),
            )));
        }
        let (parent, source_size) = fs_safe::folder_and_size(&req.source)?;
        let need_space = req
            .plan
            .target_bytes
            .or(req.plan.estimated_bytes)
            .unwrap_or(source_size)
            .min(source_size);
        fs_safe::check_free_space(parent, need_space.saturating_add(64 * 1024 * 1024))
            .map_err(MediaError::Failed)?;
        let probe = self.probe_with_cancel(&req.source, cancel)?;

        let temp = TempFileGuard::new(parent, req.plan.output_ext)?;
        let written = |temp: &Path| {
            std::fs::symlink_metadata(crate::engine::extended_path(temp))
                .map(|m| m.len())
                .map_err(|e| MediaError::Failed(e.to_string()))
        };
        self.encode_smaller(req, &req.plan, &probe, &temp.0, cancel, on_progress)?;
        let mut size = written(&temp.0)?;
        if let (Some(target), Some(video_bps)) = (req.plan.target_bytes, req.plan.video_bitrate_bps)
            && size > target
        {
            let missed = || MediaError::Failed(TARGET_MISSED.into());
            let secs = req
                .expected_duration_secs
                .or(probe.duration_secs)
                .filter(|d| *d > 0.1)
                .ok_or_else(missed)?;
            let (w, h) = (req.plan.out_width, req.plan.out_height);
            let lowest = min_watchable_video_bps(w.unwrap_or(1280), h.unwrap_or(720)) / 2;
            let mut plan = req.plan.clone();
            let next = lower_bitrate(video_bps, size - target, secs, lowest);
            plan.video_bitrate_bps = Some(next.ok_or_else(missed)?);
            self.encode_smaller(req, &plan, &probe, &temp.0, cancel, on_progress)?;
            size = written(&temp.0)?;
            if size > target {
                return Err(missed());
            }
        }
        // Checked before the original can be touched.
        if size >= source_size {
            return Err(MediaError::Failed(NOT_SMALLER.into()));
        }

        on_progress(super::JobProgress {
            fraction: Some(0.99),
            secs_left: None,
            status: "Verifying output…".into(),
        });
        let (subtitles, subtitles_dropped) = subtitle_plan(&probe, req.plan.output_ext);
        let (fonts, fonts_dropped) = fonts_plan(&probe, req.plan.output_ext);
        let expected_out = ExpectedOutput {
            duration_secs: req.expected_duration_secs,
            min_video: 1,
            min_audio: req.plan.audio_stream_count,
            min_subtitles: subtitles.len(),
            raw_video_ok: false,
            min_size_if_no_duration: None,
        };
        let mut out_size = 0u64;
        let saved = fs_safe::place(
            &temp.0,
            &req.source,
            &req.plan.output_path,
            req.replace_original,
            cancel,
            |p| {
                let probed = self.verify_output(p, &expected_out, cancel)?;
                out_size = probed.size_bytes;
                check_attachments(&probed, fonts.len())
            },
        )?;
        let dropped = subtitles_dropped || fonts_dropped || has_extra_video(&probe);
        Ok(CompressOutcome {
            output_path: saved.output_path,
            output_size_bytes: out_size,
            original_trashed: saved.original_trashed,
            trash_warning: saved.trash_warning,
            note: dropped.then(|| TRACKS_DROPPED.to_owned()),
        })
    }

    /// Writes the compressed video to `temp`, in two passes when aiming for a size.
    fn encode_smaller(
        &self,
        req: &CompressRequest,
        plan: &CompressPlan,
        probe: &MediaProbe,
        temp: &Path,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(super::JobProgress),
    ) -> Result<(), MediaError> {
        let parent = req
            .source
            .parent()
            .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
        let video = probe
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic);
        let video_map = video.map_or("0:v:0".to_owned(), |v| format!("0:{}", v.index));
        let v_enc = req
            .caps
            .pick_video(plan.output_ext)
            .map_err(MediaError::Failed)?;
        let a_enc = if plan.audio_stream_count > 0 {
            Some(
                req.caps
                    .pick_audio(plan.output_ext)
                    .map_err(MediaError::Failed)?,
            )
        } else {
            None
        };
        let passlog = if plan.video_bitrate_bps.is_some() && v_enc.supports_two_pass() {
            let p =
                fs_safe::create_sibling_temp_path(parent, "passlog").map_err(MediaError::Failed)?;
            Some(PasslogGuard(p))
        } else {
            None
        };
        let expected = req.expected_duration_secs;
        let start = || {
            let mut args = base_args();
            push_input(&mut args, &[], "", &req.source);
            push(&mut args, &["-map", &video_map]);
            args
        };

        if let Some(guard) = &passlog {
            let mut args = start();
            push_scale_filter(&mut args, plan, video);
            push_video_codec_args(&mut args, v_enc, plan, Some((1, &guard.0)));
            push(&mut args, &["-an", "-sn", "-f", "null", null_sink()]);

            on_progress(super::JobProgress {
                fraction: Some(0.0),
                secs_left: None,
                status: "Analyzing…".into(),
            });
            let mut reader = ProgressReader::new("Analyzing", expected);
            let mut cb = |line: &str| {
                if let Some(mut step) = reader.read(line) {
                    step.fraction = step.fraction.map(|f| f * 0.42);
                    on_progress(step);
                }
            };
            let out = run_command_cancelable(&self.paths.ffmpeg, &args, cancel, Some(&mut cb))
                .map_err(map_proc_err)?;
            if !out.success {
                return Err(job_failed(&out.stderr));
            }
        }

        let mut args = start();
        if plan.audio_stream_count > 0 {
            push(&mut args, &["-map", "0:a?"]);
        }
        for (n, (index, codec)) in subtitle_plan(probe, plan.output_ext).0.iter().enumerate() {
            push(
                &mut args,
                &["-map", &format!("0:{index}"), &format!("-c:s:{n}"), codec],
            );
        }
        for index in fonts_plan(probe, plan.output_ext).0 {
            push(&mut args, &["-map", &format!("0:{index}")]);
        }
        push(&mut args, &["-c:t", "copy"]);
        push_scale_filter(&mut args, plan, video);
        push_video_codec_args(
            &mut args,
            v_enc,
            plan,
            passlog.as_ref().map(|g| (2, g.0.as_path())),
        );
        if let Some(audio) = a_enc {
            let kbps = (plan.audio_bitrate_bps / 1000).clamp(48, 256);
            push(&mut args, &["-c:a", audio.ffmpeg_name()]);
            push(&mut args, &["-b:a", &format!("{kbps}k")]);
        }
        if matches!(plan.output_ext, "mp4" | "m4v" | "mov") {
            push(&mut args, &["-movflags", "+faststart"]);
        }
        push(&mut args, &["-f"]);
        args.push(OsString::from(muxer_for_ext(plan.output_ext)));
        args.push(ffmpeg_file_arg(temp));

        let base = if passlog.is_some() { 0.42 } else { 0.0 };
        let span = 0.98 - base;
        on_progress(super::JobProgress {
            fraction: Some(base),
            secs_left: None,
            status: "Compressing…".into(),
        });
        let mut reader = ProgressReader::new("Compressing", expected);
        let mut cb = |line: &str| {
            if let Some(mut step) = reader.read(line) {
                step.fraction = step.fraction.map(|f| base + f * span);
                on_progress(step);
            }
        };
        let out = run_command_cancelable(&self.paths.ffmpeg, &args, cancel, Some(&mut cb))
            .map_err(map_proc_err)?;
        if !out.success {
            return Err(job_failed(&out.stderr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_probe(dur: f64, size: u64, w: u32, h: u32, audio_ch: Option<u32>) -> MediaProbe {
        let mut streams = vec![StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: "h264".into(),
            language: None,
            title: None,
            width: Some(w),
            height: Some(h),
            channels: None,
            fps: Some((24, 1)),
            pix_fmt: Some("yuv420p".into()),
            sample_rate: None,
            bit_rate: None,
            is_attached_pic: false,
            is_default: true,
            is_forced: false,
        }];
        if let Some(ch) = audio_ch {
            streams.push(StreamInfo {
                index: 1,
                kind: StreamKind::Audio,
                codec: "aac".into(),
                language: Some("eng".into()),
                title: None,
                width: None,
                height: None,
                channels: Some(ch),
                fps: None,
                pix_fmt: None,
                sample_rate: Some(48_000),
                bit_rate: Some(128_000),
                is_attached_pic: false,
                is_default: true,
                is_forced: false,
            });
        }
        MediaProbe {
            path: PathBuf::from(r"C:\Videos\Episode 01.mkv"),
            format_name: "matroska,webm".into(),
            duration_secs: Some(dur),
            size_bytes: size,
            start_time_secs: Some(0.0),
            streams,
            mp4_faststart: None,
        }
    }

    #[test]
    fn parses_natural_target_sizes() {
        assert_eq!(parse_target_size_bytes("10 MB").unwrap(), 10 * 1024 * 1024);
        assert_eq!(
            parse_target_size_bytes("under 10mb").unwrap(),
            10 * 1024 * 1024
        );
        assert_eq!(parse_target_size_bytes("25").unwrap(), 25 * 1024 * 1024);
        assert_eq!(
            parse_target_size_bytes("< 1.5 GB").unwrap(),
            (1.5 * 1024.0 * 1024.0 * 1024.0) as u64
        );
        assert_eq!(parse_target_size_bytes("500 KB").unwrap(), 500 * 1024);
        assert!(parse_target_size_bytes("0 MB").is_err());
        assert!(parse_target_size_bytes("-5 MB").is_err());
        assert!(parse_target_size_bytes("abc").is_err());
        assert!(parse_target_size_bytes("500 GB").is_err());
    }

    #[test]
    fn refuses_unwatchable_24min_episode_at_10mb_and_suggests_minimum() {
        let ep = sample_probe(24.0 * 60.0, 500 * 1024 * 1024, 1920, 1080, Some(2));
        let plan = plan_compress(
            &ep,
            CompressPreset::TargetSize,
            Some(10 * 1024 * 1024),
            false,
            None,
        );
        assert!(plan.blocked);
        let err = plan.error.unwrap();
        assert!(err.contains("kbps"), "expected kbps explanation: {err}");
        assert!(
            err.contains("Try at least"),
            "expected minimum suggestion: {err}"
        );
        let min = plan.min_recommended_bytes.unwrap();
        assert!(min > 100 * 1024 * 1024 && min < 220 * 1024 * 1024);
    }

    #[test]
    fn refuses_target_larger_than_source() {
        let clip = sample_probe(30.0, 15 * 1024 * 1024, 1280, 720, Some(2));
        let plan = plan_compress(
            &clip,
            CompressPreset::TargetSize,
            Some(25 * 1024 * 1024),
            false,
            None,
        );
        assert!(plan.blocked);
        assert!(plan.error.unwrap().contains("Already smaller"));
    }

    /// It once got as little for 4K as for 720p.
    #[test]
    fn an_encoder_without_a_quality_gets_what_the_estimate_says() {
        for (w, h, preset, right) in [
            (3840, 2160, CompressPreset::High, 18_000),
            (1920, 1080, CompressPreset::High, 4_727),
            (1920, 1080, CompressPreset::Medium, 2_737),
        ] {
            let video = sample_probe(60.0, 2000 * 1024 * 1024, w, h, Some(2));
            let plan = plan_compress(&video, preset, None, false, None);
            let mut args = Vec::new();
            push_video_codec_args(&mut args, VideoEncoder::LibOpenH264, &plan, None);
            let place = args.iter().position(|a| a == "-b:v").unwrap();
            assert_eq!(args[place + 1], format!("{right}k").as_str());
        }
    }

    #[test]
    fn accepts_realistic_target_and_downscales_small_preset() {
        let clip = sample_probe(30.0, 40 * 1024 * 1024, 1920, 1080, Some(2));
        let target = plan_compress(
            &clip,
            CompressPreset::TargetSize,
            Some(8 * 1024 * 1024),
            false,
            None,
        );
        assert!(!target.blocked, "{:?}", target.error);
        assert!(target.video_bitrate_bps.unwrap() > 800_000);
        assert!(target.estimated_bytes.unwrap() <= 8 * 1024 * 1024);

        let small = plan_compress(&clip, CompressPreset::Small, None, false, None);
        assert!(!small.blocked);
        assert_eq!(small.out_height, Some(720));
        assert!(small.downscaled);
    }

    #[test]
    fn parses_encoder_caps_and_falls_back_to_lgpl() {
        let lines = vec![
            " V....D libopenh264          OpenH264".into(),
            " V.S..D mpeg4                MPEG-4".into(),
            " A....D aac                  AAC".into(),
        ];
        let caps = EncoderCaps::parse(&lines);
        assert_eq!(caps.pick_video("mp4").unwrap(), VideoEncoder::LibOpenH264);
        assert_eq!(caps.pick_audio("mp4").unwrap(), AudioEncoder::Aac);
        assert!(caps.pick_video("webm").is_err());
    }

    #[test]
    fn real_ffmpeg_compress_hits_target_size() {
        use crate::media::MediaBackend;
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths);
        let Ok(caps) = probe_encoders(&backend.paths.ffmpeg) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("ars-compress-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sample.mp4");
        let made = std::process::Command::new(&backend.paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=24:duration=6,noise=alls=18:allf=t",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "16",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
            ])
            .arg(&src)
            .output()
            .unwrap();
        assert!(made.status.success());
        let probe = backend.probe(&src).unwrap();
        assert!(
            probe.size_bytes > 800 * 1024,
            "synthetic source too small: {}",
            probe.size_bytes
        );
        let target = probe.size_bytes / 2;
        let plan = plan_compress(
            &probe,
            CompressPreset::TargetSize,
            Some(target),
            false,
            None,
        );
        assert!(!plan.blocked, "{:?}", plan.error);
        let req = CompressRequest {
            source: src.clone(),
            plan,
            caps,
            replace_original: false,
            expected_duration_secs: probe.duration_secs,
        };
        let cancel = AtomicBool::new(false);
        let out = backend.compress(&req, &cancel, &mut |_| {}).unwrap();
        assert!(out.output_path.is_file());
        assert!(
            out.output_size_bytes <= (target as f64 * 1.15) as u64,
            "got {} vs target {}",
            out.output_size_bytes,
            target
        );
        assert!(src.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use crate::media::trim::test_media::Lab;

    fn compress(lab: &Lab, source: &Path, plan: CompressPlan) -> Result<CompressOutcome, String> {
        let req = CompressRequest {
            source: source.into(),
            plan,
            caps: lab.caps.clone(),
            replace_original: false,
            expected_duration_secs: lab.probe(source).duration_secs,
        };
        let result = lab
            .backend
            .compress(&req, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(lab.leftovers(), Vec::<String>::new());
        assert!(source.is_file());
        result.map_err(|e| e.message().to_owned())
    }

    fn plan(lab: &Lab, source: &Path, preset: CompressPreset, target: Option<u64>) -> CompressPlan {
        let plan = plan_compress(&lab.probe(source), preset, target, false, None);
        assert!(!plan.blocked, "{:?}", plan.error);
        plan
    }

    const NOISY: &str = "-f lavfi -i testsrc2=size=640x360:rate=24:duration=6,noise=alls=18:allf=t \
                         -c:v libx264 -preset ultrafast -pix_fmt yuv420p";

    #[test]
    fn real_ffmpeg_compress_refuses_a_bigger_file() {
        let Some(lab) = Lab::new("not-smaller") else {
            return;
        };
        let source = lab.make(&format!("{NOISY} -crf 40"), "small.mp4");
        let before = std::fs::read(&source).unwrap();
        let plan = plan(&lab, &source, CompressPreset::High, None);
        let output = plan.output_path.clone();
        assert_eq!(compress(&lab, &source, plan).unwrap_err(), NOT_SMALLER);
        assert!(!output.exists());
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn real_ffmpeg_compress_tries_a_lower_bitrate_once() {
        let Some(lab) = Lab::new("target-retry") else {
            return;
        };
        // The plan does not know about the font, so the first try comes out too big.
        std::fs::write(lab.dir.join("big.ttf"), vec![5u8; 300 * 1024]).unwrap();
        let attach = "-crf 14 -attach big.ttf -metadata:s:t mimetype=font/ttf";
        let source = lab.make(&format!("{NOISY} {attach}"), "font.mkv");
        let target = 1200 * 1024;
        let wanted = plan(&lab, &source, CompressPreset::TargetSize, Some(target));
        let done = compress(&lab, &source, wanted).unwrap();
        println!("retry: {} of {target}", done.output_size_bytes);
        assert!(done.output_size_bytes <= target);
        assert_eq!(done.note, None);
        assert_eq!(
            lab.probe(&done.output_path).count(StreamKind::Attachment),
            1
        );
        // Here the font takes up all of it.
        let hopeless = plan(&lab, &source, CompressPreset::TargetSize, Some(290 * 1024));
        let output = hopeless.output_path.clone();
        assert_eq!(
            compress(&lab, &source, hopeless).unwrap_err(),
            TARGET_MISSED
        );
        assert!(!output.exists());
    }

    #[test]
    fn lower_bitrate_stops_before_the_video_looks_bad() {
        assert_eq!(lower_bitrate(1_000_000, 0, 10.0, 100_000), Some(940_000));
        // 100 KB too much over 10 seconds is 80 kbps.
        assert_eq!(
            lower_bitrate(1_000_000, 100_000, 10.0, 100_000),
            Some(864_800)
        );
        assert_eq!(lower_bitrate(1_000_000, 1_200_000, 10.0, 100_000), None);
        assert_eq!(lower_bitrate(1_000_000, 9_000_000, 10.0, 100_000), None);
    }

    #[test]
    fn real_ffmpeg_compress_takes_odd_sizes() {
        let Some(lab) = Lab::new("odd-compress") else {
            return;
        };
        let odd = NOISY.replace("640x360", "641x361");
        let source = lab.make(&format!("{odd} -pix_fmt yuv444p -crf 8"), "odd.mkv");
        for (preset, target) in [
            (CompressPreset::High, None),
            (CompressPreset::TargetSize, Some(900 * 1024)),
        ] {
            let done = compress(&lab, &source, plan(&lab, &source, preset, target)).unwrap();
            let probe = lab.probe(&done.output_path);
            let size = (probe.streams[0].width, probe.streams[0].height);
            assert_eq!(size, (Some(640), Some(360)));
        }
    }

    #[test]
    fn real_ffmpeg_compress_keeps_turned_videos_in_shape() {
        let Some(lab) = Lab::new("turned") else {
            return;
        };
        lab.make(
            "-f lavfi -i testsrc2=size=1920x1080:rate=24:duration=1 -c:v libx264 \
             -preset ultrafast -crf 8 -pix_fmt yuv420p",
            "flat.mp4",
        );
        let source = lab.make("-display_rotation 90 -i flat.mp4 -c copy", "phone.mp4");
        let small = plan(&lab, &source, CompressPreset::Small, None);
        let done = compress(&lab, &source, small).unwrap();
        let probe = lab.probe(&done.output_path);
        let size = (probe.streams[0].width, probe.streams[0].height);
        assert_eq!(size, (Some(720), Some(1280)));
    }

    #[test]
    fn real_ffmpeg_compress_keeps_every_track_that_fits() {
        let Some(lab) = Lab::new("compress-tracks") else {
            return;
        };
        let count = |path: &Path| {
            use StreamKind::{Attachment, Audio, Subtitle, Video};
            let probe = lab.probe(path);
            [Video, Audio, Subtitle, Attachment].map(|k| probe.count(k))
        };
        // Bigger than needed, so there is something to compress.
        lab.full_mkv("full.mkv");
        let source = lab.make(
            "-i full.mkv -map 0 -c copy -c:v libx264 -preset ultrafast -crf 0",
            "large.mkv",
        );
        let small = plan(&lab, &source, CompressPreset::Small, None);
        let done = compress(&lab, &source, small).unwrap();
        assert_eq!(count(&done.output_path), [1, 2, 2, 1]);
        assert_eq!(done.note, None);
        let lines = lab.times(&done.output_path, "s:0");
        assert!((lines[1] - 12.0).abs() < 0.1, "{lines:?}");

        // MP4 with text and picture subtitles: only the text ones can go along.
        let mixed = lab.make(
            "-fix_sub_duration -i large.mkv -map 0:v -map 0:a -map 0:s:1 -map 0:s:0 -c copy -c:a aac \
             -c:s:0 dvdsub -c:s:1 mov_text",
            "mixed.mp4",
        );
        assert_eq!(count(&mixed), [1, 2, 2, 0]);
        let small = plan(&lab, &mixed, CompressPreset::Small, None);
        assert!(small.drops_picture_subs);
        let done = compress(&lab, &mixed, small).unwrap();
        assert_eq!(count(&done.output_path), [1, 2, 1, 0]);
        assert_eq!(done.note.as_deref(), Some(TRACKS_DROPPED));
    }
}
