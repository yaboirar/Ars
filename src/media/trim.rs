//! Trim (keep range or cut out section) and Join (lossless concat when matching, or re-encode).
use super::compress::{EncoderCaps, TRACKS_DROPPED, VideoEncoder, is_text_subtitle};
use super::ffmpeg::{
    ExpectedOutput, FfmpegBackend, ProgressReader, base_args, decode_ppm, ffmpeg_file_arg,
    job_failed, map_proc_err, push, push_input, run_ffmpeg_thumb_opts,
};
use super::fs_safe::{self, TempFileGuard};
use super::process::run_command_cancelable;
use super::{JobProgress, MediaError, MediaProbe, StreamInfo, StreamKind, ThumbnailImage};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// How far before a cut to look for subtitle lines that are still showing at the cut.
const SUBTITLE_LOOKBACK_SECS: f64 = 30.0;
/// Added to subtitle times while they are read, so lines before the cut never go below zero.
const SUBTITLE_SHIFT_SECS: f64 = 600.0;
/// FFmpeg looks this much earlier than asked in some formats, so Fast asks a little later.
const SEEK_NUDGE_SECS: f64 = 0.15;
const NO_FAST_CUT: &str = "Fast can't cut here. Use Exact.";
/// Where to stop reading a file that is read to its end, in seconds. When ffprobe gets no end, it
/// looks at memory that it never filled in, and now and then it stops right away.
const NO_END: f64 = 1e9;
const SILENCE_ADDED: &str = "Some clips have fewer audio tracks, so silence was added.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutMode {
    Keep,
    CutOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutAccuracy {
    Fast,
    Exact,
}

#[derive(Clone, Debug)]
pub struct TrimRequest {
    pub source: PathBuf,
    pub output_path: PathBuf,
    pub output_ext: &'static str,
    pub start_secs: f64,
    pub end_secs: f64,
    pub total_duration_secs: f64,
    pub has_audio: bool,
    pub mode: CutMode,
    pub accuracy: CutAccuracy,
    pub caps: EncoderCaps,
    pub replace_original: bool,
}

#[derive(Clone, Debug)]
pub struct TrimOutcome {
    pub output_path: PathBuf,
    pub duration_secs: Option<f64>,
    pub original_trashed: bool,
    pub trash_warning: Option<String>,
    /// What came out differently than asked, one sentence per line.
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinCompat {
    pub lossless_ok: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct JoinRequest {
    pub sources: Vec<(PathBuf, MediaProbe)>,
    pub output_path: PathBuf,
    pub output_ext: &'static str,
    pub accuracy: CutAccuracy,
    pub caps: EncoderCaps,
}

#[derive(Clone, Debug)]
pub struct JoinOutcome {
    pub output_path: PathBuf,
    pub duration_secs: Option<f64>,
    /// What came out differently than asked, one sentence per line.
    pub note: Option<String>,
}

/// Parses `"12"`, `"12.5"`, `"1:23"`, `"01:23.4"`, `"1:02:03"`, `"1:02:03.500"`.
pub fn parse_timestamp(raw: &str) -> Result<f64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Enter a time like 0:15 or 1:02:30.".into());
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return Err("Enter a time like 0:15 or 1:02:30.".into());
    }
    let parse_sec = |v: &str, max_excl: Option<f64>| -> Result<f64, String> {
        let num: f64 = v
            .trim()
            .replace(',', ".")
            .parse()
            .map_err(|_| "Enter a time like 0:15 or 1:02:30.".to_owned())?;
        if !num.is_finite() || num < 0.0 || max_excl.is_some_and(|m| num >= m) {
            return Err("Enter a valid time.".into());
        }
        Ok(num)
    };
    let parse_int = |v: &str, max_excl: Option<u64>| -> Result<u64, String> {
        let num: u64 = v
            .trim()
            .parse()
            .map_err(|_| "Enter a time like 0:15 or 1:02:30.".to_owned())?;
        if max_excl.is_some_and(|m| num >= m) {
            return Err("Enter a valid time.".into());
        }
        Ok(num)
    };
    match parts.as_slice() {
        [sec] => parse_sec(sec, None),
        [min, sec] => Ok(parse_int(min, None)? as f64 * 60.0 + parse_sec(sec, Some(60.0))?),
        [hr, min, sec] => Ok(parse_int(hr, None)? as f64 * 3600.0
            + parse_int(min, Some(60))? as f64 * 60.0
            + parse_sec(sec, Some(60.0))?),
        _ => Err("Enter a time like 0:15 or 1:02:30.".into()),
    }
}

/// Always shows the hours, so `0:02:00` cannot be read as two seconds.
pub fn format_timestamp(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00:00".into();
    }
    let tenths = (secs * 10.0).round() as u64;
    let total = tenths / 10;
    let frac = tenths % 10;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if frac == 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{h}:{m:02}:{s:02}.{frac}")
    }
}

pub fn trim_output_ext(source: &Path) -> &'static str {
    super::compress::compress_output_ext(source)
}

pub fn unique_output_path(
    source: &Path,
    suffix: &str,
    ext: &str,
    replace_original: bool,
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
    if replace_original {
        let cand = parent.join(format!("{stem}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    let first = parent.join(format!("{stem} ({suffix}).{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=9999 {
        let cand = parent.join(format!("{stem} ({suffix} {n}).{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    first
}

fn primary_video(probe: &MediaProbe) -> Option<&StreamInfo> {
    probe
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic)
}

fn audio_streams(probe: &MediaProbe) -> Vec<&StreamInfo> {
    probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .collect()
}

/// Lossless concat is only safe when codec, resolution, frame rate, and audio layout all match.
pub fn check_join_compat(probes: &[&MediaProbe]) -> JoinCompat {
    if probes.len() < 2 {
        return JoinCompat {
            lossless_ok: false,
            reason: Some("Add at least 2 videos to join.".into()),
        };
    }
    let Some(v0) = primary_video(probes[0]) else {
        return JoinCompat {
            lossless_ok: false,
            reason: Some("Clip 1 has no video track.".into()),
        };
    };
    let a0 = audio_streams(probes[0]);
    for (idx, p) in probes.iter().enumerate().skip(1) {
        let clip_num = idx + 1;
        let Some(vi) = primary_video(p) else {
            return JoinCompat {
                lossless_ok: false,
                reason: Some(format!("Clip {clip_num} has no video track.")),
            };
        };
        if !vi.codec.eq_ignore_ascii_case(&v0.codec) {
            return JoinCompat {
                lossless_ok: false,
                reason: Some(format!(
                    "Clip {clip_num} uses a different codec ({} vs {}).",
                    vi.codec.to_uppercase(),
                    v0.codec.to_uppercase()
                )),
            };
        }
        if vi.width != v0.width || vi.height != v0.height {
            let (w0, h0) = (v0.width.unwrap_or(0), v0.height.unwrap_or(0));
            let (wi, hi) = (vi.width.unwrap_or(0), vi.height.unwrap_or(0));
            return JoinCompat {
                lossless_ok: false,
                reason: Some(format!(
                    "Clip {clip_num} has a different resolution ({wi}×{hi} vs {w0}×{h0})."
                )),
            };
        }
        match (v0.fps_f64(), vi.fps_f64()) {
            (Some(f0), Some(fi)) if (f0 - fi).abs() > 0.05 => {
                return JoinCompat {
                    lossless_ok: false,
                    reason: Some(format!(
                        "Clip {clip_num} has a different frame rate ({fi:.2} vs {f0:.2} fps)."
                    )),
                };
            }
            (None, Some(_)) | (Some(_), None) => {
                return JoinCompat {
                    lossless_ok: false,
                    reason: Some(format!(
                        "Clip {clip_num} has a different or unknown frame rate."
                    )),
                };
            }
            _ => {}
        }
        let ai = audio_streams(p);
        if ai.len() != a0.len() {
            return JoinCompat {
                lossless_ok: false,
                reason: Some(format!("Clip {clip_num} has different audio tracks.")),
            };
        }
        for (sa, sb) in a0.iter().zip(ai.iter()) {
            if !sa.codec.eq_ignore_ascii_case(&sb.codec)
                || sa.channels != sb.channels
                || sa.sample_rate != sb.sample_rate
            {
                return JoinCompat {
                    lossless_ok: false,
                    reason: Some(format!("Clip {clip_num} has different audio settings.")),
                };
            }
        }
    }
    JoinCompat {
        lossless_ok: true,
        reason: None,
    }
}

pub fn escape_concat_path(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| "Unsupported filename characters for join list.".to_owned())?;
    if raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err("Unsupported newline character in filename.".into());
    }
    // Single-quote escape safe for FFmpeg's concat demuxer; forward slashes work on Windows & Linux.
    let normalized = raw.replace('\\', "/").replace('\'', "'\\''");
    Ok(format!("file '{normalized}'\n"))
}

fn push_reencode_args(args: &mut Vec<OsString>, encoder: VideoEncoder, ext: &str, has_audio: bool) {
    let enc_threads = super::vram_cache::recommended_encode_threads().to_string();
    args.push(OsString::from("-filter_threads"));
    args.push(OsString::from("2"));
    args.push(OsString::from("-threads"));
    args.push(OsString::from(enc_threads));
    args.push(OsString::from("-c:v"));
    args.push(OsString::from(encoder.ffmpeg_name()));
    match encoder {
        VideoEncoder::LibX264 => {
            args.push(OsString::from("-pix_fmt"));
            args.push(OsString::from("yuv420p"));
            args.push(OsString::from("-preset"));
            args.push(OsString::from("fast"));
            args.push(OsString::from("-crf"));
            args.push(OsString::from("20"));
        }
        VideoEncoder::LibOpenH264 => {
            args.push(OsString::from("-pix_fmt"));
            args.push(OsString::from("yuv420p"));
            args.push(OsString::from("-b:v"));
            args.push(OsString::from("3500k"));
        }
        VideoEncoder::Mpeg4 => {
            args.push(OsString::from("-pix_fmt"));
            args.push(OsString::from("yuv420p"));
            args.push(OsString::from("-q:v"));
            args.push(OsString::from("4"));
        }
        VideoEncoder::LibVpxVp9 => {
            args.push(OsString::from("-crf"));
            args.push(OsString::from("28"));
            args.push(OsString::from("-b:v"));
            args.push(OsString::from("0"));
            args.push(OsString::from("-cpu-used"));
            args.push(OsString::from("4"));
        }
        VideoEncoder::LibVpx => {
            args.push(OsString::from("-crf"));
            args.push(OsString::from("10"));
            args.push(OsString::from("-b:v"));
            args.push(OsString::from("2M"));
        }
        _ => {
            args.push(OsString::from("-pix_fmt"));
            args.push(OsString::from("yuv420p"));
        }
    }
    if has_audio {
        let a_enc = if ext == "webm" { "libopus" } else { "aac" };
        args.push(OsString::from("-c:a"));
        args.push(OsString::from(a_enc));
        args.push(OsString::from("-b:a"));
        args.push(OsString::from("160k"));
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

/// A stretch of one video that ends up in the new file, `offset` seconds from its start.
/// Times count from the start of the video, as shown on the timeline.
struct Part<'a> {
    source: &'a Path,
    probe: &'a MediaProbe,
    start: f64,
    end: f64,
    offset: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Ass,
    Srt,
}

impl TextKind {
    fn name(self) -> &'static str {
        match self {
            Self::Ass => "ass",
            Self::Srt => "srt",
        }
    }
}

/// One line of text subtitles. `before` and `after` are what an ASS line has around its times.
struct SubLine {
    start: f64,
    end: f64,
    before: String,
    after: String,
}

/// A subtitle track that is ready to go into the new file.
struct SubTrack<'a> {
    info: &'a StreamInfo,
    options: Vec<String>,
    file: TempFileGuard,
    codec: &'static str,
}

/// Everything besides picture and sound that goes into the new file.
#[derive(Default)]
struct Extras {
    files: Vec<TempFileGuard>,
    /// Options and `-i` for each extra input.
    inputs: Vec<OsString>,
    /// Track selection for those inputs.
    outputs: Vec<OsString>,
    subtitles: usize,
    attachments: usize,
    dropped: bool,
}

/// What the new file has to contain before it may take its place.
struct Wanted {
    duration_secs: Option<f64>,
    /// How many seconds the length may be off.
    leeway: f64,
    audio: usize,
    subtitles: usize,
    attachments: usize,
}

struct Placed {
    path: PathBuf,
    duration_secs: Option<f64>,
    original_trashed: bool,
    trash_warning: Option<String>,
}

fn push_muxer(args: &mut Vec<OsString>, ext: &str, dest: &Path) {
    if matches!(ext, "mp4" | "m4v" | "mov") {
        push(args, &["-movflags", "+faststart"]);
    }
    push(args, &["-f", muxer_for_ext(ext)]);
    args.push(ffmpeg_file_arg(dest));
}

/// Language, name and default/forced flags. `track` is like `a:0` or `s:1`.
fn push_track_info(args: &mut Vec<OsString>, track: &str, info: &StreamInfo) {
    for (key, value) in [("language", &info.language), ("title", &info.title)] {
        if let Some(value) = value {
            let option = format!("-metadata:s:{track}");
            push(args, &[&option, &format!("{key}={value}")]);
        }
    }
    let flags = match (info.is_default, info.is_forced) {
        (true, true) => "default+forced",
        (true, false) => "default",
        (false, true) => "forced",
        (false, false) => "0",
    };
    push(args, &[&format!("-disposition:{track}"), flags]);
}

fn subtitle_streams(probe: &MediaProbe, text: bool) -> Vec<&StreamInfo> {
    probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Subtitle && is_text_subtitle(&s.codec) == text)
        .collect()
}

fn is_ass(info: &StreamInfo) -> bool {
    matches!(info.codec.to_ascii_lowercase().as_str(), "ass" | "ssa")
}

/// Reads `1:02:03.45` and `01:02:03,450`.
fn parse_line_time(raw: &str) -> Option<f64> {
    let raw = raw.trim().replace(',', ".");
    let mut parts = raw.splitn(3, ':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// Gives everything above the lines (styles and so on), and the lines.
fn parse_text_subtitles(kind: TextKind, text: &str) -> (String, Vec<SubLine>) {
    match kind {
        TextKind::Ass => parse_ass(text),
        TextKind::Srt => (String::new(), parse_srt(text)),
    }
}

fn parse_ass(text: &str) -> (String, Vec<SubLine>) {
    let (mut header, mut lines) = (String::new(), Vec::new());
    for raw in text.lines() {
        let Some(rest) = raw.strip_prefix("Dialogue:") else {
            header.push_str(raw);
            header.push('\n');
            continue;
        };
        let fields: Vec<&str> = rest.splitn(4, ',').collect();
        if let [layer, start, end, after] = fields[..]
            && let (Some(start), Some(end)) = (parse_line_time(start), parse_line_time(end))
        {
            lines.push(SubLine {
                start,
                end,
                before: layer.trim().to_owned(),
                after: after.to_owned(),
            });
        }
    }
    (header, lines)
}

fn parse_srt(text: &str) -> Vec<SubLine> {
    let raw: Vec<&str> = text.lines().collect();
    let times = |line: &str| {
        let (start, end) = line.split_once(" --> ")?;
        let end = end.split_whitespace().next()?;
        Some((parse_line_time(start)?, parse_line_time(end)?))
    };
    let is_number = |line: &str| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit());
    // A line can hold empty rows, so only a number followed by times starts the next one.
    let starts: Vec<usize> = (1..raw.len())
        .filter(|&i| is_number(raw[i - 1].trim()) && times(raw[i]).is_some())
        .collect();
    let mut lines = Vec::new();
    for (n, &at) in starts.iter().enumerate() {
        let until = starts.get(n + 1).map_or(raw.len(), |next| next - 1);
        if let Some((start, end)) = times(raw[at]) {
            lines.push(SubLine {
                start,
                end,
                before: String::new(),
                after: raw[at + 1..until].join("\n").trim_end().to_owned(),
            });
        }
    }
    lines
}

fn write_text_subtitles(kind: TextKind, header: &str, lines: &mut [SubLine]) -> String {
    lines.sort_by(|a, b| a.start.total_cmp(&b.start));
    let time = |secs: f64| {
        let (per_sec, dot, digits) = match kind {
            TextKind::Ass => (100_u32, '.', 2),
            TextKind::Srt => (1000, ',', 3),
        };
        let units = (secs.max(0.0) * f64::from(per_sec)).round() as u64;
        let (total, rest) = (units / u64::from(per_sec), units % u64::from(per_sec));
        let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
        format!("{h:02}:{m:02}:{s:02}{dot}{rest:0digits$}")
    };
    let mut out = header.to_owned();
    for (n, line) in lines.iter().enumerate() {
        let (start, end) = (time(line.start), time(line.end));
        let (before, after) = (&line.before, &line.after);
        out.push_str(&match kind {
            TextKind::Ass => format!("Dialogue: {before},{start},{end},{after}\n"),
            TextKind::Srt => format!("{}\n{start} --> {end}\n{after}\n\n", n + 1),
        });
    }
    out
}

/// Adds the styles of another video's subtitles that this one does not have yet.
fn merge_ass_styles(header: &mut String, other: &str) {
    let name = |line: &str| {
        let rest = line.strip_prefix("Style:")?;
        Some(rest.split(',').next()?.trim().to_owned())
    };
    let known: Vec<String> = header.lines().filter_map(name).collect();
    let missing: String = other
        .lines()
        .filter(|l| name(l).is_some_and(|n| !known.contains(&n)))
        .map(|l| format!("{l}\n"))
        .collect();
    if let Some(last) = header.rfind("\nStyle:") {
        let row = last + 1;
        let at = header[row..]
            .find('\n')
            .map_or(header.len(), |end| row + end + 1);
        header.insert_str(at, &missing);
    }
}

/// Seconds without needless zeros, like `2` or `2.5`.
fn plain_secs(secs: f64) -> String {
    let text = format!("{secs:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_owned()
}

fn join_notes(notes: Vec<String>) -> Option<String> {
    (!notes.is_empty()).then(|| notes.join("\n"))
}

/// One file of FFmpeg's join list, with how long it counts for.
fn concat_entry(
    path: &Path,
    inpoint: Option<f64>,
    secs: Option<f64>,
) -> Result<String, MediaError> {
    let mut entry = escape_concat_path(path).map_err(MediaError::Failed)?;
    if let Some(at) = inpoint {
        entry.push_str(&format!("inpoint {at:.6}\n"));
    }
    if let Some(secs) = secs {
        entry.push_str(&format!("duration {secs:.6}\n"));
    }
    Ok(entry)
}

/// Crops the last row or column of pictures with an odd size, which most formats cannot store.
pub(super) fn even_crop(video: Option<&StreamInfo>) -> Option<&'static str> {
    let odd = |side: Option<u32>| side.is_none_or(|v| v % 2 == 1);
    video
        .is_none_or(|v| odd(v.width) || odd(v.height))
        .then_some("crop=trunc(iw/2)*2:trunc(ih/2)*2:0:0")
}

/// How much after keyframe `n` to ask for it, without reaching the next one.
fn seek_nudge(keys: &[f64], n: usize) -> f64 {
    keys.get(n + 1).map_or(SEEK_NUDGE_SECS, |next| {
        ((next - keys[n]) / 2.0).min(SEEK_NUDGE_SECS)
    })
}

/// Only one picture track is kept. Covers do not count.
pub(super) fn has_extra_video(probe: &MediaProbe) -> bool {
    let videos = probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Video && !s.is_attached_pic);
    videos.count() > 1
}

fn check_length(got: f64, expected: f64, leeway: f64) -> Result<(), String> {
    if (got - expected).abs() <= leeway.min(expected * 0.5 + 0.3) {
        return Ok(());
    }
    Err(format!(
        "Output length is wrong ({} vs expected {}).",
        format_timestamp(got),
        format_timestamp(expected)
    ))
}

/// Copies from the keyframe at `start` up to `end` without encoding again.
fn fast_copy_args(
    req: &TrimRequest,
    (start, end, nudge): (f64, Option<f64>, f64),
    video: &StreamInfo,
    audio: &[&StreamInfo],
    extras: Option<&Extras>,
    dest: &Path,
) -> Vec<OsString> {
    let mut args = base_args();
    if start > 0.0 {
        // The offset puts the keyframe itself at zero, where the subtitles expect it.
        let (offset, seek) = (format!("{nudge:.6}"), format!("{:.6}", start + nudge));
        let options = ["-itsoffset", &offset, "-ss", &seek];
        push_input(&mut args, &options, "", &req.source);
    } else {
        push_input(&mut args, &[], "", &req.source);
    }
    if let Some(extras) = extras {
        args.extend(extras.inputs.iter().cloned());
    }
    push(&mut args, &["-map", &format!("0:{}", video.index)]);
    for track in audio {
        push(&mut args, &["-map", &format!("0:{}", track.index)]);
    }
    push(&mut args, &["-c", "copy"]);
    if start > 0.0 {
        // Pictures stored after the keyframe can belong before it. They would not decode.
        push(&mut args, &["-bsf:v", "noise=drop=lt(pts*tb\\,-0.002)"]);
        push(&mut args, &["-bsf:a", "noise=drop=lt(pts*tb\\,-0.03)"]);
    }
    match extras {
        Some(extras) => args.extend(extras.outputs.iter().cloned()),
        None => push(&mut args, &["-map_chapters", "-1"]),
    }
    if let Some(end) = end {
        push(&mut args, &["-t", &format!("{:.6}", end - start)]);
    }
    push(&mut args, &["-avoid_negative_ts", "make_zero"]);
    push(&mut args, &["-strict", "-2"]);
    push_muxer(&mut args, req.output_ext, dest);
    args
}

/// Encodes the parts again, cut to the frame, in one go.
fn exact_trim_args(
    req: &TrimRequest,
    parts: &[Part],
    video: &StreamInfo,
    audio: &[&StreamInfo],
    total: f64,
    extras: &Extras,
    dest: &Path,
) -> Result<Vec<OsString>, MediaError> {
    // Start reading a little early, then cut to the frame.
    let from = (parts[0].start - 5.0).max(0.0);
    let last_end = parts[parts.len() - 1].end;
    let (seek, length) = (
        format!("{from:.6}"),
        format!("{:.6}", last_end - from + 1.0),
    );
    let mut options = Vec::new();
    if from > 0.0 {
        options.extend(["-ss", seek.as_str()]);
    }
    if last_end < total - 0.05 {
        options.extend(["-t", length.as_str()]);
    }
    let mut args = base_args();
    push_input(&mut args, &options, "", &req.source);
    args.extend(extras.inputs.iter().cloned());

    let crop = even_crop(Some(video)).map_or(String::new(), |c| format!(",{c}"));
    let mut filter = String::new();
    let mut joined = String::new();
    for (n, part) in parts.iter().enumerate() {
        let start = part.start - from;
        let end = if part.end < total - 0.05 {
            format!(":end={:.6}", part.end - from)
        } else {
            String::new()
        };
        // A single part goes straight to the output tracks.
        let label = |track: &str| match parts.len() {
            1 => format!("[{track}]"),
            _ => format!("[{track}_{n}]"),
        };
        let v = label("v");
        filter.push_str(&format!(
            "[0:{}]trim=start={start:.6}{end},setpts=PTS-{start:.6}/TB{crop}{v};",
            video.index
        ));
        joined.push_str(&v);
        for (j, track) in audio.iter().enumerate() {
            let a = label(&format!("a{j}"));
            filter.push_str(&format!(
                "[0:{}]atrim=start={start:.6}{end},asetpts=PTS-{start:.6}/TB{a};",
                track.index
            ));
            joined.push_str(&a);
        }
    }
    if parts.len() > 1 {
        filter.push_str(&concat_filter(&joined, parts.len(), audio.len()));
    }
    push(
        &mut args,
        &["-filter_complex", filter.trim_end_matches(';')],
    );
    push_encoded_outputs(&mut args, &req.caps, req.output_ext, audio, extras, dest)?;
    Ok(args)
}

fn concat_filter(inputs: &str, parts: usize, audio: usize) -> String {
    let outputs: String = (0..audio).map(|j| format!("[a{j}]")).collect();
    format!("{inputs}concat=n={parts}:v=1:a={audio}[v]{outputs}")
}

/// Maps `[v]`, `[a0]`, `[a1]`… and everything else, and picks the encoders.
fn push_encoded_outputs(
    args: &mut Vec<OsString>,
    caps: &EncoderCaps,
    ext: &str,
    audio: &[&StreamInfo],
    extras: &Extras,
    dest: &Path,
) -> Result<(), MediaError> {
    push(args, &["-map", "[v]"]);
    for j in 0..audio.len() {
        push(args, &["-map", &format!("[a{j}]")]);
    }
    push(args, &["-c", "copy"]);
    let encoder = caps.pick_video(ext).map_err(MediaError::Failed)?;
    push_reencode_args(args, encoder, ext, !audio.is_empty());
    for (j, track) in audio.iter().enumerate() {
        push_track_info(args, &format!("a:{j}"), track);
    }
    args.extend(extras.outputs.iter().cloned());
    push_muxer(args, ext, dest);
    Ok(())
}

/// Joins the files of a list without encoding again. `tracks` are the places of the picture and
/// sound tracks, `info_from` is where the title and other file details come from.
fn concat_args(
    list: &Path,
    info_from: Option<&Path>,
    tracks: &[usize],
    audio: &[&StreamInfo],
    extras: &Extras,
    ext: &str,
    dest: &Path,
) -> Vec<OsString> {
    let mut args = base_args();
    let options = ["-fflags", "+genpts", "-f", "concat", "-safe", "0"];
    push_input(&mut args, &options, "concat", list);
    if let Some(source) = info_from {
        push_input(&mut args, &[], "", source);
    }
    args.extend(extras.inputs.iter().cloned());
    for index in tracks {
        push(&mut args, &["-map", &format!("0:{index}")]);
    }
    push(&mut args, &["-c", "copy"]);
    if info_from.is_some() {
        push(&mut args, &["-map_metadata", "1"]);
    }
    for (j, track) in audio.iter().enumerate() {
        push_track_info(&mut args, &format!("a:{j}"), track);
    }
    args.extend(extras.outputs.iter().cloned());
    push(&mut args, &["-strict", "-2"]);
    push_muxer(&mut args, ext, dest);
    args
}

/// One video of a join: its file, its picture track and its sound tracks.
struct Clip<'a> {
    path: &'a Path,
    video: &'a StreamInfo,
    audio: Vec<&'a StreamInfo>,
    length: Option<f64>,
}

impl Clip<'_> {
    /// Where the picture and sound tracks sit in the file.
    fn places(&self) -> Vec<usize> {
        std::iter::once(self.video)
            .chain(self.audio.iter().copied())
            .map(|s| s.index as usize)
            .collect()
    }
}

/// Fits every clip to the size and frame rate of the first one and encodes them as one video.
fn exact_join_args(
    req: &JoinRequest,
    clips: &[Clip],
    audio: &[&StreamInfo],
    extras: &Extras,
    dest: &Path,
) -> Result<Vec<OsString>, MediaError> {
    let first = clips[0].video;
    let w = (first.width.unwrap_or(1280) & !1).max(2);
    let h = (first.height.unwrap_or(720) & !1).max(2);
    let (rate, per) = first.fps.unwrap_or((30, 1));
    let mut args = base_args();
    let mut filter = String::new();
    let mut joined = String::new();
    for (i, clip) in clips.iter().enumerate() {
        push_input(&mut args, &[], "", clip.path);
        // Every track of a clip gets the same length, so the next clip starts in sync.
        let end = clip
            .length
            .map_or(String::new(), |d| format!(",trim=end={d:.6}"));
        filter.push_str(&format!(
            "[{i}:{}]scale={w}:{h}:force_original_aspect_ratio=decrease,\
             pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={rate}/{per}:start_time=0,\
             format=yuv420p{end}[v_{i}];",
            clip.video.index
        ));
        joined.push_str(&format!("[v_{i}]"));
        for j in 0..audio.len() {
            let (source, own) = match clip.audio.get(j) {
                Some(track) => (
                    format!(
                        "[{i}:{}]aresample=48000:async=1:first_pts=0,\
                         aformat=channel_layouts=stereo",
                        track.index
                    ),
                    true,
                ),
                None => (
                    "anullsrc=channel_layout=stereo:sample_rate=48000".into(),
                    false,
                ),
            };
            let end = match clip.length {
                Some(d) => format!(",apad,atrim=end={d:.6}"),
                None if own => String::new(),
                None => ",atrim=end=0.5".into(),
            };
            filter.push_str(&format!("{source}{end}[a{j}_{i}];"));
            joined.push_str(&format!("[a{j}_{i}]"));
        }
    }
    filter.push_str(&concat_filter(&joined, clips.len(), audio.len()));
    args.extend(extras.inputs.iter().cloned());
    push(&mut args, &["-filter_complex", &filter]);
    push_encoded_outputs(&mut args, &req.caps, req.output_ext, audio, extras, dest)?;
    Ok(args)
}

impl FfmpegBackend {
    /// Extracts up to `count` evenly spaced frame thumbnails, calling `on_frame` as each finishes.
    pub fn extract_timeline_frames_streaming(
        &self,
        path: &Path,
        duration_secs: f64,
        count: usize,
        cancel: &AtomicBool,
        on_frame: impl Fn(usize, usize, f64, ThumbnailImage) + Sync,
    ) {
        let count = count.clamp(2, 20);
        if !duration_secs.is_finite() || duration_secs <= 0.1 {
            return;
        }
        let hi = (duration_secs - 0.1).max(0.05);
        // For clips up to 2 minutes, a single streaming FFmpeg pass produces all 16 distinct
        // evenly-spaced tiles in ~200-400 ms without spawning 16 separate processes.
        if duration_secs <= 120.0 {
            let got = super::ffmpeg::run_ffmpeg_timeline_pipe(
                &self.paths.ffmpeg,
                path,
                duration_secs,
                count,
                160,
                cancel,
                |idx, img| {
                    let frac = (idx as f64 + 0.5) / count as f64;
                    let ts = (duration_secs * frac).clamp(0.05, hi);
                    on_frame(count, idx, ts, img);
                },
            );
            if got >= count / 2 {
                return;
            }
        }
        // Long videos (> 2 min): parallel fast-seek workers with accurate fallback on sparse GOPs.
        let raw: Vec<(usize, f64)> = (0..count)
            .map(|i| {
                let frac = (i as f64 + 0.5) / count as f64;
                (i, (duration_secs * frac).clamp(0.05, hi))
            })
            .collect();
        let mut ordered = Vec::with_capacity(count);
        for step in (0..count).step_by(4) {
            ordered.push(raw[step]);
        }
        for (i, item) in raw.iter().enumerate() {
            if i % 4 != 0 {
                ordered.push(*item);
            }
        }
        let workers = std::thread::available_parallelism()
            .map_or(3, |n| n.get().clamp(2, 4))
            .min(ordered.len());
        let queue = std::sync::Mutex::new(std::collections::VecDeque::from(ordered));
        let ffmpeg = &self.paths.ffmpeg;
        std::thread::scope(|s| {
            for _ in 0..workers {
                let q = &queue;
                let cb = &on_frame;
                s.spawn(move || {
                    loop {
                        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let next = q.lock().ok().and_then(|mut g| g.pop_front());
                        let Some((idx, ts)) = next else {
                            break;
                        };
                        let img = run_ffmpeg_thumb_opts(ffmpeg, path, ts, 160, true)
                            .and_then(|b| decode_ppm(&b))
                            .or_else(|| {
                                run_ffmpeg_thumb_opts(ffmpeg, path, ts, 160, false)
                                    .and_then(|b| decode_ppm(&b))
                            });
                        if let Some(img) = img {
                            cb(count, idx, ts, img);
                        }
                    }
                });
            }
        });
    }

    /// Extracts one frame-accurate sharp image at `ts_secs` for the Trim preview stage.
    pub fn extract_exact_frame(
        &self,
        path: &Path,
        ts_secs: f64,
        scale_w: u32,
    ) -> Option<ThumbnailImage> {
        let ts = ts_secs.max(0.0);
        run_ffmpeg_thumb_opts(
            &self.paths.ffmpeg,
            path,
            ts,
            scale_w.clamp(160, 1280),
            false,
        )
        .and_then(|b| decode_ppm(&b))
    }

    /// Lists a video's keyframes from the one at or before `from` up to `to`, without reading the
    /// rest of the file.
    fn keyframes(
        &self,
        source: &Path,
        probe: &MediaProbe,
        video: &StreamInfo,
        (from, to): (f64, Option<f64>),
        cancel: &AtomicBool,
    ) -> Result<Vec<f64>, MediaError> {
        let zero = probe.start_time_secs.unwrap_or(0.0);
        let until = to.map_or(NO_END, |t| t + zero);
        let mut args = Vec::new();
        push(&mut args, &["-v", "error", "-select_streams"]);
        push(&mut args, &[&video.index.to_string(), "-read_intervals"]);
        push(&mut args, &[&format!("{:.6}%{until:.6}", from + zero)]);
        push(
            &mut args,
            &["-show_entries", "packet=pts_time,dts_time,flags"],
        );
        push(&mut args, &["-of", "csv=p=0"]);
        push_input(&mut args, &[], "", source);
        let mut found = Vec::new();
        let mut on_line = |line: &str| {
            let mut fields = line.split(',');
            let (pts, dts, flags) = (fields.next(), fields.next(), fields.next());
            if flags.is_some_and(|f| f.contains('K')) {
                // AVI only stores one of the two times.
                let mut times = [pts, dts].into_iter().flatten();
                found.extend(times.find_map(|t| t.parse::<f64>().ok()).map(|t| t - zero));
            }
        };
        let out = run_command_cancelable(&self.paths.ffprobe, &args, cancel, Some(&mut on_line))
            .map_err(map_proc_err)?;
        if !out.success && found.is_empty() {
            return Err(MediaError::Failed(super::CANNOT_OPEN.into()));
        }
        found.sort_by(f64::total_cmp);
        found.dedup();
        Ok(found)
    }

    /// The keyframe at or before `at`, and how much later to ask FFmpeg for it.
    fn keyframe_before(
        &self,
        source: &Path,
        probe: &MediaProbe,
        video: &StreamInfo,
        at: f64,
        cancel: &AtomicBool,
    ) -> Result<(f64, f64), MediaError> {
        // Some formats jump to a spot after the time asked for, so look further back then.
        for back in [0.0, 10.0, 60.0] {
            let range = ((at - back).max(0.0), Some(at + 1.0));
            let keys = self.keyframes(source, probe, video, range, cancel)?;
            if let Some(n) = keys.iter().rposition(|k| *k <= at + 0.02) {
                return Ok((keys[n], seek_nudge(&keys, n)));
            }
        }
        Ok((0.0, 0.0))
    }

    /// The keyframe nearest `end` that comes after `start`, so nothing is shown twice.
    fn keyframe_near(
        &self,
        source: &Path,
        probe: &MediaProbe,
        video: &StreamInfo,
        (start, end, total): (f64, f64, f64),
        cancel: &AtomicBool,
    ) -> Result<(f64, f64), MediaError> {
        // Some formats jump to a spot after the time asked for, so start a little before it.
        let mut from = (end - 10.0).max(0.0);
        let range = (from, Some(end + 1.0));
        let keys = self.keyframes(source, probe, video, range, cancel)?;
        if !keys.iter().any(|k| *k < end) {
            from = (end - 60.0).max(0.0);
        }
        for ahead in [Some(20.0), Some(120.0), None] {
            let until = ahead.map(|a| end + a).filter(|t| *t < total);
            let keys = self.keyframes(source, probe, video, (from, until), cancel)?;
            let usable = |k: f64| k > start + 0.02 && k < total - 0.05;
            let before = keys.iter().rposition(|k| *k < end && usable(*k));
            let after = keys.iter().position(|k| *k >= end && usable(*k));
            let best = match (before, after) {
                (Some(b), Some(a)) if end - keys[b] < keys[a] - end => Some(b),
                (_, Some(a)) => Some(a),
                // None after `end` so far. A later one is only nearer within this reach.
                (Some(b), None) if until.is_none_or(|t| t - end >= end - keys[b]) => Some(b),
                _ => None,
            };
            if let Some(n) = best {
                return Ok((keys[n], seek_nudge(&keys, n)));
            }
            if until.is_none() {
                break;
            }
        }
        Err(MediaError::Failed(NO_FAST_CUT.into()))
    }

    /// Where picture and sound end. A subtitle can run on after them and make the file look longer.
    fn av_end(
        &self,
        source: &Path,
        probe: &MediaProbe,
        cancel: &AtomicBool,
    ) -> Result<Option<f64>, MediaError> {
        if probe.duration_secs.is_some()
            && !probe.streams.iter().any(|s| s.kind == StreamKind::Subtitle)
        {
            return Ok(probe.duration_secs);
        }
        let zero = probe.start_time_secs.unwrap_or(0.0);
        let from = probe.duration_secs.map_or(0.0, |d| (d - 10.0).max(0.0));
        let tracks: Vec<String> = probe
            .streams
            .iter()
            .filter(|s| matches!(s.kind, StreamKind::Video | StreamKind::Audio))
            .filter(|s| !s.is_attached_pic)
            .map(|s| s.index.to_string())
            .collect();
        let mut args = Vec::new();
        push(&mut args, &["-v", "error", "-read_intervals"]);
        push(&mut args, &[&format!("{:.6}%{NO_END:.6}", from + zero)]);
        push(&mut args, &["-show_entries"]);
        push(&mut args, &["packet=stream_index,pts_time,duration_time"]);
        push(&mut args, &["-of", "csv=p=0"]);
        push_input(&mut args, &[], "", source);
        let mut last: Option<f64> = None;
        let mut on_line = |line: &str| {
            let mut fields = line.split(',');
            if !fields.next().is_some_and(|i| tracks.iter().any(|t| t == i)) {
                return;
            }
            let time = fields.next().and_then(|t| t.parse::<f64>().ok());
            let length = fields.next().and_then(|t| t.parse::<f64>().ok());
            if let Some(time) = time {
                let end = time + length.unwrap_or(0.0) - zero;
                last = Some(last.map_or(end, |l| l.max(end)));
            }
        };
        run_command_cancelable(&self.paths.ffprobe, &args, cancel, Some(&mut on_line))
            .map_err(map_proc_err)?;
        Ok(match (last.filter(|l| *l > 0.0), probe.duration_secs) {
            (Some(end), Some(total)) => Some(end.min(total)),
            (end, total) => end.or(total),
        })
    }

    /// Prepares subtitles, fonts and chapters of the parts as extra inputs, numbered from
    /// `first_input`.
    fn build_extras(
        &self,
        parts: &[Part],
        ext: &str,
        dir: &Path,
        first_input: usize,
        cancel: &AtomicBool,
    ) -> Result<Extras, MediaError> {
        let mut extras = Extras::default();
        let mut next_input = first_input;
        let mut tracks = self.text_tracks(parts, ext, dir, &mut extras.dropped, cancel)?;
        if ext == "mkv" {
            tracks.extend(self.picture_tracks(parts, dir, &mut extras.dropped, cancel)?);
        } else {
            let lost = |p: &Part| !subtitle_streams(p.probe, false).is_empty();
            extras.dropped |= parts.iter().any(lost);
        }
        tracks.sort_by_key(|t| t.info.index);
        for (n, track) in tracks.into_iter().enumerate() {
            let options: Vec<&str> = track.options.iter().map(String::as_str).collect();
            push_input(&mut extras.inputs, &options, "", &track.file.0);
            let out = &mut extras.outputs;
            push(out, &["-map", &format!("{next_input}:0")]);
            push(out, &[&format!("-c:s:{n}"), track.codec]);
            push_track_info(out, &format!("s:{n}"), track.info);
            extras.files.push(track.file);
            extras.subtitles += 1;
            next_input += 1;
        }

        // Clips of one series carry the same fonts, so each name goes in once.
        let mut fonts: Vec<String> = Vec::new();
        for part in parts {
            let mut added = false;
            for info in &part.probe.streams {
                if info.kind != StreamKind::Attachment {
                    continue;
                }
                let Some(name) = info.title.as_ref().filter(|_| ext == "mkv") else {
                    extras.dropped = true;
                    continue;
                };
                if fonts.contains(&name.to_lowercase()) {
                    continue;
                }
                fonts.push(name.to_lowercase());
                if !added {
                    push_input(&mut extras.inputs, &[], "", part.source);
                    added = true;
                }
                let place = format!("{next_input}:{}", info.index);
                push(&mut extras.outputs, &["-map", &place]);
                extras.attachments += 1;
            }
            next_input += usize::from(added);
        }

        if let Some(chapters) = self.moved_chapters(parts, cancel)? {
            let file = TempFileGuard::with_text(dir, "txt", &chapters)?;
            let options = ["-f", "ffmetadata"];
            push_input(&mut extras.inputs, &options, "ffmetadata", &file.0);
            let input = next_input.to_string();
            push(&mut extras.outputs, &["-map_chapters", &input]);
            extras.files.push(file);
        } else {
            push(&mut extras.outputs, &["-map_chapters", "-1"]);
        }
        Ok(extras)
    }

    /// Copies subtitle tracks of one part into files of their own, and tells which ones worked.
    /// `outputs` gets the time at which the part starts in those files.
    fn read_subtitles(
        &self,
        part: &Part,
        dir: &Path,
        outputs: impl Fn(f64) -> Vec<Vec<OsString>>,
        cancel: &AtomicBool,
    ) -> Result<(f64, Vec<bool>), MediaError> {
        let zero = part.probe.start_time_secs.unwrap_or(0.0);
        let from = part.start - SUBTITLE_LOOKBACK_SECS;
        let mut list = concat_entry(part.source, (from > 0.0).then_some(from + zero), None)?;
        // Without an end, FFmpeg reads a whole film to find the next line.
        list.push_str(&format!("outpoint {:.6}\n", part.end + zero + 2.0));
        let list = TempFileGuard::with_text(dir, "txt", &list)?;
        // Times in these files count from there, or from the start of the video.
        let part_at = SUBTITLE_SHIFT_SECS + part.start - from.max(0.0);

        let run = |outputs: &[Vec<OsString>]| {
            let mut args = Vec::new();
            push(&mut args, &["-nostdin", "-y", "-v", "error", "-copyts"]);
            let shift = SUBTITLE_SHIFT_SECS.to_string();
            let options = ["-itsoffset", &shift, "-f", "concat", "-safe", "0"];
            push_input(&mut args, &options, "concat", &list.0);
            args.extend(outputs.iter().flatten().cloned());
            run_command_cancelable(&self.paths.ffmpeg, &args, cancel, None)
                .map(|out| out.success)
                .map_err(map_proc_err)
        };
        let outputs = outputs(part_at);
        if run(&outputs)? {
            return Ok((part_at, vec![true; outputs.len()]));
        }
        // One bad track must not take the others with it.
        let mut worked = Vec::new();
        for output in outputs.chunks(1) {
            worked.push(run(output)?);
        }
        Ok((part_at, worked))
    }

    /// Text subtitles of all parts, cut to their part and moved to where it lands. A line that is
    /// showing at a cut keeps the bit on the side that stays.
    fn text_tracks<'a>(
        &self,
        parts: &[Part<'a>],
        ext: &str,
        dir: &Path,
        dropped: &mut bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<SubTrack<'a>>, MediaError> {
        struct Track<'a> {
            info: &'a StreamInfo,
            kind: TextKind,
            all_webvtt: bool,
            /// Whether the styles are real ones, not the plain ones FFmpeg makes up.
            styled: bool,
            header: String,
            lines: Vec<SubLine>,
            read: bool,
        }
        let streams: Vec<Vec<&'a StreamInfo>> = parts
            .iter()
            .map(|p| subtitle_streams(p.probe, true))
            .collect();
        let count = streams.iter().map(Vec::len).max().unwrap_or(0);
        let mut tracks: Vec<Track<'a>> = Vec::new();
        for k in 0..count {
            let same: Vec<&'a StreamInfo> =
                streams.iter().filter_map(|s| s.get(k).copied()).collect();
            tracks.push(Track {
                info: same[0],
                kind: if same.iter().any(|s| is_ass(s)) {
                    TextKind::Ass
                } else {
                    TextKind::Srt
                },
                all_webvtt: same.iter().all(|s| s.codec.eq_ignore_ascii_case("webvtt")),
                styled: false,
                header: String::new(),
                lines: Vec::new(),
                read: false,
            });
        }

        for (part, infos) in parts.iter().zip(&streams) {
            if infos.is_empty() {
                continue;
            }
            let mut files = Vec::new();
            for track in &tracks[..infos.len()] {
                files.push(TempFileGuard::new(dir, track.kind.name())?);
            }
            let outputs = |_: f64| {
                let each = infos.iter().zip(&tracks).zip(&files);
                each.map(|((info, track), file)| {
                    let same = match track.kind {
                        TextKind::Ass => is_ass(info),
                        TextKind::Srt => info.codec.eq_ignore_ascii_case("subrip"),
                    };
                    let name = track.kind.name();
                    let mut out = Vec::new();
                    push(&mut out, &["-map", &format!("0:{}", info.index)]);
                    push(&mut out, &["-c:s", if same { "copy" } else { name }]);
                    push(&mut out, &["-f", name]);
                    out.push(ffmpeg_file_arg(&file.0));
                    out
                })
                .collect()
            };
            let (part_at, worked) = self.read_subtitles(part, dir, outputs, cancel)?;
            let length = part.end - part.start;
            for (k, file) in files.iter().enumerate() {
                let raw = std::fs::read(crate::engine::extended_path(&file.0));
                let (true, Ok(raw)) = (worked[k], raw) else {
                    *dropped = true;
                    continue;
                };
                let track = &mut tracks[k];
                let text = String::from_utf8_lossy(&raw);
                let (mut header, lines) = parse_text_subtitles(track.kind, &text);
                let styled = is_ass(infos[k]);
                if !track.read || (styled && !track.styled) {
                    std::mem::swap(&mut track.header, &mut header);
                    track.styled = styled;
                }
                merge_ass_styles(&mut track.header, &header);
                track.read = true;
                for mut line in lines {
                    line.start = (line.start - part_at).max(0.0);
                    line.end = (line.end - part_at).min(length);
                    if line.end - line.start > 0.02 {
                        line.start += part.offset;
                        line.end += part.offset;
                        track.lines.push(line);
                    }
                }
            }
        }

        let mut ready = Vec::new();
        for mut track in tracks.into_iter().filter(|t| t.read) {
            let name = track.kind.name();
            let body = write_text_subtitles(track.kind, &track.header, &mut track.lines);
            ready.push(SubTrack {
                info: track.info,
                options: vec!["-f".into(), name.into()],
                file: TempFileGuard::with_text(dir, name, &body)?,
                codec: match ext {
                    "webm" => "webvtt",
                    "mkv" if track.all_webvtt => "webvtt",
                    "mkv" => "copy",
                    _ => "mov_text",
                },
            });
        }
        Ok(ready)
    }

    /// Picture subtitles of all parts, cut and moved the same way.
    fn picture_tracks<'a>(
        &self,
        parts: &[Part<'a>],
        dir: &Path,
        dropped: &mut bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<SubTrack<'a>>, MediaError> {
        // For each track: what it is, its pieces and where each one starts.
        let mut tracks: Vec<(&'a StreamInfo, Vec<(TempFileGuard, f64)>)> = Vec::new();
        for part in parts {
            let infos = subtitle_streams(part.probe, false);
            if infos.is_empty() {
                continue;
            }
            let mut files = Vec::new();
            for _ in &infos {
                files.push(TempFileGuard::new(dir, "mks")?);
            }
            let outputs = |at: f64| {
                let until = at + part.end - part.start;
                let each = infos.iter().zip(&files);
                each.map(|(info, file)| {
                    // A Blu-ray picture stays until the next one, so those before the part move
                    // to its start and the last one wins. The others know their own length.
                    let filter = if info.codec.eq_ignore_ascii_case("hdmv_pgs_subtitle") {
                        format!(
                            "noise=drop=gte(pts*tb\\,{until:.6}),setts=ts=max(TS-{at:.6}/TB\\,0)"
                        )
                    } else {
                        format!(
                            "noise=drop=lt(pts*tb\\,{at:.6})+gte(pts*tb\\,{until:.6}),\
                             setts=ts=TS-{at:.6}/TB"
                        )
                    };
                    let mut out = Vec::new();
                    push(&mut out, &["-map", &format!("0:{}", info.index)]);
                    push(&mut out, &["-c", "copy", "-bsf:s", &filter]);
                    push(&mut out, &["-f", "matroska"]);
                    out.push(ffmpeg_file_arg(&file.0));
                    out
                })
                .collect()
            };
            let (_, worked) = self.read_subtitles(part, dir, outputs, cancel)?;
            for (k, (info, file)) in infos.into_iter().zip(files).enumerate() {
                if tracks.len() <= k {
                    tracks.push((info, Vec::new()));
                }
                // One track can only hold one kind of picture.
                if worked[k] && tracks[k].0.codec.eq_ignore_ascii_case(&info.codec) {
                    tracks[k].1.push((file, part.offset));
                } else {
                    *dropped = true;
                }
            }
        }
        let mut ready = Vec::new();
        for (info, pieces) in tracks {
            if let Some((file, starts_at)) = self.join_picture_pieces(pieces, dir, cancel)? {
                ready.push(SubTrack {
                    info,
                    options: vec!["-itsoffset".into(), format!("{starts_at:.6}")],
                    file,
                    codec: "copy",
                });
            }
        }
        Ok(ready)
    }

    /// Puts the pieces of one picture subtitle track into one file, and gives the time of its
    /// first picture. Nothing when none of the pieces has a picture.
    fn join_picture_pieces(
        &self,
        pieces: Vec<(TempFileGuard, f64)>,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<(TempFileGuard, f64)>, MediaError> {
        let mut filled = Vec::new();
        for (file, offset) in pieces {
            // FFmpeg cannot open a piece without a single picture.
            match self.probe_with_cancel(&file.0, cancel) {
                Ok(probe) if !probe.streams.is_empty() => {
                    filled.push((file, offset, probe.start_time_secs.unwrap_or(0.0)));
                }
                Err(MediaError::Canceled) => return Err(MediaError::Canceled),
                _ => {}
            }
        }
        if filled.len() < 2 {
            return Ok(filled.pop().map(|(file, offset, at)| (file, offset + at)));
        }
        let mut list = String::new();
        for (n, (file, offset, _)) in filled.iter().enumerate() {
            let secs = filled.get(n + 1).map(|next| next.1 - offset);
            list.push_str(&concat_entry(&file.0, Some(0.0), secs)?);
        }
        let list = TempFileGuard::with_text(dir, "txt", &list)?;
        let joined = TempFileGuard::new(dir, "mks")?;
        let mut args = Vec::new();
        push(&mut args, &["-nostdin", "-y", "-v", "error", "-copyts"]);
        let options = ["-f", "concat", "-safe", "0"];
        push_input(&mut args, &options, "concat", &list.0);
        push(&mut args, &["-map", "0:0", "-c", "copy", "-f", "matroska"]);
        args.push(ffmpeg_file_arg(&joined.0));
        let out = run_command_cancelable(&self.paths.ffmpeg, &args, cancel, None)
            .map_err(map_proc_err)?;
        if !out.success {
            return Err(job_failed(&out.stderr));
        }
        Ok(Some((joined, filled[0].1 + filled[0].2)))
    }

    /// The chapters of the parts at their new times, in FFmpeg's own text form.
    fn moved_chapters(
        &self,
        parts: &[Part],
        cancel: &AtomicBool,
    ) -> Result<Option<String>, MediaError> {
        #[derive(serde::Deserialize)]
        struct Raw {
            #[serde(default)]
            chapters: Vec<RawChapter>,
        }
        #[derive(serde::Deserialize)]
        struct RawChapter {
            start_time: String,
            end_time: String,
            #[serde(default)]
            tags: std::collections::HashMap<String, String>,
        }
        let mut moved: Vec<(f64, f64, String)> = Vec::new();
        for part in parts {
            let mut args = Vec::new();
            push(&mut args, &["-v", "error", "-show_chapters"]);
            push(&mut args, &["-print_format", "json"]);
            push_input(&mut args, &[], "", part.source);
            let out = run_command_cancelable(&self.paths.ffprobe, &args, cancel, None)
                .map_err(map_proc_err)?;
            let Ok(raw) = serde_json::from_str::<Raw>(&out.stdout_lines.join("\n")) else {
                continue;
            };
            let zero = part.probe.start_time_secs.unwrap_or(0.0);
            for chapter in raw.chapters {
                let times = (
                    chapter.start_time.parse::<f64>(),
                    chapter.end_time.parse::<f64>(),
                );
                let (Ok(start), Ok(end)) = times else {
                    continue;
                };
                let start = (start - zero).max(part.start) - part.start + part.offset;
                let end = (end - zero).min(part.end) - part.start + part.offset;
                if end - start < 0.1 {
                    continue;
                }
                let title = chapter.tags.get("title").cloned().unwrap_or_default();
                match moved.last_mut() {
                    // The two halves of a chapter with its middle cut out.
                    Some(last) if last.2 == title && (last.1 - start).abs() < 0.5 => last.1 = end,
                    _ => moved.push((start, end, title)),
                }
            }
        }
        if moved.is_empty() {
            return Ok(None);
        }
        let mut text = String::from(";FFMETADATA1\n");
        for (start, end, title) in moved {
            let mut safe = String::new();
            for c in title.chars() {
                if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
                    safe.push('\\');
                }
                safe.push(c);
            }
            text.push_str(&format!(
                "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={safe}\n",
                (start * 1000.0).round() as u64,
                (end * 1000.0).round() as u64
            ));
        }
        Ok(Some(text))
    }

    /// Runs FFmpeg with progress.
    fn run_job(
        &self,
        args: &[OsString],
        doing: &'static str,
        secs: Option<f64>,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<(), MediaError> {
        on_progress(JobProgress {
            fraction: Some(0.0),
            secs_left: None,
            status: format!("{doing}…"),
        });
        let mut reader = ProgressReader::new(doing, secs);
        let mut cb = |line: &str| {
            if let Some(step) = reader.read(line) {
                on_progress(step);
            }
        };
        let out = run_command_cancelable(&self.paths.ffmpeg, args, cancel, Some(&mut cb))
            .map_err(map_proc_err)?;
        if out.success {
            Ok(())
        } else {
            Err(job_failed(&out.stderr))
        }
    }

    pub fn trim(
        &self,
        req: &TrimRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<TrimOutcome, MediaError> {
        const TRIM: &str = "Trimming";
        let failed = |text: &str| MediaError::Failed(text.to_owned());
        let total = req.total_duration_secs;
        if !total.is_finite()
            || total <= 0.2
            || req.start_secs.clamp(0.0, total) >= req.end_secs.clamp(0.0, total) - 0.1
        {
            return Err(failed("Pick a valid start and end time."));
        }
        if req.start_secs <= 0.05 && req.end_secs >= total - 0.05 {
            return Err(failed(match req.mode {
                CutMode::Keep => "Move Start or End to trim part of the video.",
                CutMode::CutOut => "Can't cut out the entire video.",
            }));
        }
        let (parent, source_size) = fs_safe::folder_and_size(&req.source)?;
        let probe = self.probe_with_cancel(&req.source, cancel)?;
        let video =
            primary_video(&probe).ok_or_else(|| failed("No video stream found in this file."))?;
        let audio = if req.has_audio {
            audio_streams(&probe)
        } else {
            Vec::new()
        };
        let total = self
            .av_end(&req.source, &probe, cancel)?
            .map_or(total, |end| end.min(total));
        let (start, end) = (req.start_secs.max(0.0), req.end_secs.min(total));
        if start >= end - 0.05 {
            return Err(failed("Pick a valid start and end time."));
        }

        // The parts that stay, as (start, end, how much later to ask FFmpeg for the start).
        let fast = req.accuracy == CutAccuracy::Fast;
        let mut kept: Vec<(f64, f64, f64)> = Vec::new();
        let mut moved = 0.0;
        match req.mode {
            CutMode::Keep if fast && start > 0.05 => {
                let (at, nudge) =
                    self.keyframe_before(&req.source, &probe, video, start, cancel)?;
                // The first keyframe can sit a few milliseconds in. Nothing comes before it.
                let at = if at < 0.1 { 0.0 } else { at };
                moved = start - at;
                kept.push((at, end, nudge));
            }
            CutMode::Keep => kept.push((start, end, 0.0)),
            CutMode::CutOut => {
                if start >= 0.05 {
                    kept.push((0.0, start, 0.0));
                }
                if total - end >= 0.05 {
                    let range = (start, end, total);
                    let (at, nudge) = if fast {
                        self.keyframe_near(&req.source, &probe, video, range, cancel)?
                    } else {
                        (end, 0.0)
                    };
                    moved = (at - end).abs();
                    kept.push((at, total, nudge));
                }
            }
        }
        if kept.is_empty() {
            return Err(failed("Can't cut out the entire video."));
        }
        let expected: f64 = kept.iter().map(|(a, b, _)| b - a).sum();

        // Fast writes both halves to disk before joining them.
        let copies = if fast && kept.len() > 1 { 2 } else { 1 };
        let need_space = source_size
            .saturating_mul(copies)
            .saturating_add(64 * 1024 * 1024);
        fs_safe::check_free_space(parent, need_space).map_err(MediaError::Failed)?;

        let temp = TempFileGuard::new(parent, req.output_ext)?;
        let mut parts: Vec<Part> = Vec::new();
        for (start, end, _) in &kept {
            parts.push(Part {
                source: &req.source,
                probe: &probe,
                start: *start,
                end: *end,
                offset: parts.last().map_or(0.0, |p| p.offset + p.end - p.start),
            });
        }
        let range = |(start, end, nudge): (f64, f64, f64)| {
            (start, (end < total - 0.05).then_some(end), nudge)
        };
        let extras;
        if !fast {
            extras = self.build_extras(&parts, req.output_ext, parent, 1, cancel)?;
            let args = exact_trim_args(req, &parts, video, &audio, total, &extras, &temp.0)?;
            self.run_job(&args, TRIM, Some(expected), cancel, on_progress)?;
        } else if let [only] = kept[..] {
            extras = self.build_extras(&parts, req.output_ext, parent, 1, cancel)?;
            let args = fast_copy_args(req, range(only), video, &audio, Some(&extras), &temp.0);
            self.run_job(&args, TRIM, Some(expected), cancel, on_progress)?;
        } else {
            let mut halves = Vec::new();
            for half in &kept {
                let file = TempFileGuard::new(parent, req.output_ext)?;
                let args = fast_copy_args(req, range(*half), video, &audio, None, &file.0);
                self.run_job(&args, TRIM, Some(half.1 - half.0), cancel, on_progress)?;
                halves.push(file);
            }
            // The first half can end a few frames late. The second one starts right after it.
            let first_secs = self
                .probe_with_cancel(&halves[0].0, cancel)?
                .duration_secs
                .unwrap_or(kept[0].1);
            parts[1].offset = first_secs;
            extras = self.build_extras(&parts, req.output_ext, parent, 2, cancel)?;
            let mut list = concat_entry(&halves[0].0, None, Some(first_secs))?;
            list.push_str(&concat_entry(&halves[1].0, None, None)?);
            let list = TempFileGuard::with_text(parent, "txt", &list)?;
            let tracks: Vec<usize> = (0..=audio.len()).collect();
            let args = concat_args(
                &list.0,
                Some(&req.source),
                &tracks,
                &audio,
                &extras,
                req.output_ext,
                &temp.0,
            );
            self.run_job(&args, TRIM, Some(expected), cancel, on_progress)?;
        }

        let wanted = Wanted {
            duration_secs: Some(expected),
            // Fast knows its real cut points, so a missing or repeated piece has to stand out.
            leeway: if fast {
                1.0 + expected * 0.001
            } else {
                2.0_f64.max(expected * 0.005)
            },
            audio: audio.len(),
            subtitles: extras.subtitles,
            attachments: extras.attachments,
        };
        on_progress(verifying());
        let placed = self.place_output(
            &temp.0,
            (&req.source, &req.output_path),
            req.replace_original,
            &wanted,
            cancel,
        )?;

        let mut notes = Vec::new();
        if moved > 1.0 {
            notes.push(format!(
                "Fast moved the cut by {} s. Use Exact for an exact cut.",
                plain_secs(moved)
            ));
        }
        if extras.dropped || has_extra_video(&probe) {
            notes.push(TRACKS_DROPPED.to_owned());
        }
        Ok(TrimOutcome {
            output_path: placed.path,
            duration_secs: placed.duration_secs,
            original_trashed: placed.original_trashed,
            trash_warning: placed.trash_warning,
            note: join_notes(notes),
        })
    }

    /// Checks the new file and only then puts it in place.
    fn place_output(
        &self,
        temp: &Path,
        (source, target): (&Path, &Path),
        replace_original: bool,
        wanted: &Wanted,
        cancel: &AtomicBool,
    ) -> Result<Placed, MediaError> {
        let expected = ExpectedOutput {
            duration_secs: wanted.duration_secs,
            min_video: 1,
            min_audio: wanted.audio,
            min_subtitles: wanted.subtitles,
            raw_video_ok: false,
            min_size_if_no_duration: None,
        };
        let mut length = None;
        let verify = |p: &Path| {
            let probed = self.verify_output(p, &expected, cancel)?;
            length = probed.duration_secs;
            check_attachments(&probed, wanted.attachments)?;
            match (wanted.duration_secs, length) {
                (Some(expected), Some(got)) => check_length(got, expected, wanted.leeway),
                _ => Ok(()),
            }
        };
        let saved = fs_safe::place(temp, source, target, replace_original, cancel, verify)?;
        Ok(Placed {
            path: saved.output_path,
            duration_secs: length,
            original_trashed: saved.original_trashed,
            trash_warning: saved.trash_warning,
        })
    }

    pub fn join(
        &self,
        req: &JoinRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<JoinOutcome, MediaError> {
        const JOIN: &str = "Joining";
        if req.sources.len() < 2 {
            return Err(MediaError::Failed("Add at least 2 videos to join.".into()));
        }
        let probes: Vec<&MediaProbe> = req.sources.iter().map(|(_, p)| p).collect();
        let compat = check_join_compat(&probes);
        let fast = req.accuracy == CutAccuracy::Fast;
        if fast && !compat.lossless_ok {
            return Err(MediaError::Failed(compat.reason.unwrap_or_else(|| {
                "These videos don't match for Fast join. Use Exact.".into()
            })));
        }
        let first_path = &req.sources[0].0;
        let parent = first_path
            .parent()
            .ok_or_else(|| MediaError::Failed("Invalid output folder.".into()))?;
        let mut clips: Vec<Clip> = Vec::new();
        let mut parts: Vec<Part> = Vec::new();
        for (n, (path, probe)) in req.sources.iter().enumerate() {
            let video = primary_video(probe)
                .ok_or_else(|| MediaError::Failed(format!("Clip {} has no video track.", n + 1)))?;
            let length = self.av_end(path, probe, cancel)?;
            parts.push(Part {
                source: path,
                probe,
                start: 0.0,
                end: length.unwrap_or(0.0),
                offset: parts.last().map_or(0.0, |p| p.offset + p.end),
            });
            clips.push(Clip {
                path,
                video,
                audio: audio_streams(probe),
                length,
            });
        }
        let total: Option<f64> = clips.iter().map(|c| c.length).sum();
        let audio_count = clips.iter().map(|c| c.audio.len()).max().unwrap_or(0);
        let audio: Vec<&StreamInfo> = (0..audio_count)
            .filter_map(|j| clips.iter().find_map(|c| c.audio.get(j).copied()))
            .collect();

        // FFmpeg joins tracks by their place in the file, so clips where the places differ are
        // first copied to files where they agree.
        let mut tracks = clips[0].places();
        let reorder = fast && clips.iter().any(|c| c.places() != tracks);
        let copies = if reorder { 2 } else { 1 };
        let need_space = probes
            .iter()
            .map(|p| p.size_bytes.saturating_mul(copies))
            .fold(64 * 1024 * 1024, u64::saturating_add);
        fs_safe::check_free_space(parent, need_space).map_err(MediaError::Failed)?;

        let temp = TempFileGuard::new(parent, req.output_ext)?;
        let first_extra = if fast { 1 } else { clips.len() };
        let extras = self.build_extras(&parts, req.output_ext, parent, first_extra, cancel)?;
        if fast {
            let mut copies = Vec::new();
            let mut list = String::new();
            for clip in &clips {
                if !reorder {
                    list.push_str(&concat_entry(clip.path, None, clip.length)?);
                    continue;
                }
                let file = TempFileGuard::new(parent, req.output_ext)?;
                let mut args = base_args();
                push_input(&mut args, &["-fflags", "+genpts"], "", clip.path);
                for index in clip.places() {
                    push(&mut args, &["-map", &format!("0:{index}")]);
                }
                push(&mut args, &["-c", "copy", "-map_chapters", "-1"]);
                push(&mut args, &["-strict", "-2"]);
                push_muxer(&mut args, req.output_ext, &file.0);
                self.run_job(&args, JOIN, clip.length, cancel, on_progress)?;
                list.push_str(&concat_entry(&file.0, None, clip.length)?);
                copies.push(file);
            }
            if reorder {
                tracks = (0..=audio.len()).collect();
            }
            let list = TempFileGuard::with_text(parent, "txt", &list)?;
            let ext = req.output_ext;
            let args = concat_args(&list.0, None, &tracks, &audio, &extras, ext, &temp.0);
            self.run_job(&args, JOIN, total, cancel, on_progress)?;
        } else {
            let args = exact_join_args(req, &clips, &audio, &extras, &temp.0)?;
            self.run_job(&args, JOIN, total, cancel, on_progress)?;
        }

        let wanted = Wanted {
            duration_secs: total,
            leeway: 2.0_f64.max(total.unwrap_or(0.0) * 0.005),
            audio: audio_count,
            subtitles: extras.subtitles,
            attachments: extras.attachments,
        };
        on_progress(verifying());
        let paths = (first_path.as_path(), req.output_path.as_path());
        let placed = self.place_output(&temp.0, paths, false, &wanted, cancel)?;
        let mut notes = Vec::new();
        if clips.iter().any(|c| c.audio.len() < audio_count) {
            notes.push(SILENCE_ADDED.to_owned());
        }
        if extras.dropped || probes.iter().any(|p| has_extra_video(p)) {
            notes.push(TRACKS_DROPPED.to_owned());
        }
        Ok(JoinOutcome {
            output_path: placed.path,
            duration_secs: placed.duration_secs,
            note: join_notes(notes),
        })
    }
}

fn verifying() -> JobProgress {
    JobProgress {
        fraction: Some(0.99),
        secs_left: None,
        status: "Verifying output…".into(),
    }
}

pub(super) fn check_attachments(probe: &MediaProbe, wanted: usize) -> Result<(), String> {
    let attached = probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Attachment);
    let got = attached.count();
    if got < wanted {
        return Err(format!("Output is missing fonts ({got}/{wanted})."));
    }
    Ok(())
}

/// Real videos for the tests of Trim, Join and Compress.
#[cfg(test)]
pub(super) mod test_media {
    use super::*;
    use crate::media::MediaBackend;

    pub struct Lab {
        pub backend: FfmpegBackend,
        pub caps: EncoderCaps,
        pub dir: PathBuf,
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Lab {
        /// None when this computer has no FFmpeg.
        pub fn new(tag: &str) -> Option<Self> {
            let data = crate::engine::data_dir();
            let backend = FfmpegBackend::new(super::super::install::discover_ffmpeg(&data)?);
            let caps = super::super::compress::probe_encoders(&backend.paths.ffmpeg).ok()?;
            let dir = std::env::temp_dir().join(format!("ars-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Some(Self { backend, caps, dir })
        }

        /// Runs FFmpeg with the words of `args`, inside the test folder.
        pub fn make(&self, args: &str, name: &str) -> PathBuf {
            let out = std::process::Command::new(&self.backend.paths.ffmpeg)
                .current_dir(&self.dir)
                .args(["-nostdin", "-y", "-v", "error"])
                .args(args.split_whitespace())
                .arg(name)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{name}: {error}");
            self.dir.join(name)
        }

        pub fn probe(&self, path: &Path) -> MediaProbe {
            self.backend.probe(path).unwrap()
        }

        pub fn ffprobe(&self, path: &Path, args: &[&str]) -> Vec<String> {
            let out = std::process::Command::new(&self.backend.paths.ffprobe)
                .args(["-v", "error", "-of", "csv=p=0"])
                .args(args)
                .arg(path)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .map(|l| l.trim_matches(',').to_owned())
                .collect()
        }

        /// When each picture of the first video track, or each line of a subtitle track, shows,
        /// counted from the first picture of the video.
        pub fn times(&self, path: &Path, track: &str) -> Vec<f64> {
            let read = |track: &str| -> Vec<f64> {
                let entries = ["-show_entries", "packet=pts_time", "-select_streams", track];
                let lines = self.ffprobe(path, &entries);
                let mut times: Vec<f64> = lines.iter().filter_map(|l| l.parse().ok()).collect();
                times.sort_by(f64::total_cmp);
                times
            };
            let first = read("v:0")[0];
            read(track).into_iter().map(|t| t - first).collect()
        }

        pub fn lengths(&self, path: &Path, track: &str) -> Vec<f64> {
            let entries = [
                "-show_entries",
                "packet=duration_time",
                "-select_streams",
                track,
            ];
            let lines = self.ffprobe(path, &entries);
            lines.iter().filter_map(|l| l.parse().ok()).collect()
        }

        /// A fingerprint of every picture, in order.
        pub fn pictures(&self, path: &Path) -> Vec<String> {
            let out = std::process::Command::new(&self.backend.paths.ffmpeg)
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(path)
                .args([
                    "-map",
                    "0:v:0",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "framemd5",
                    "-",
                ])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .filter(|l| !l.starts_with('#'))
                .filter_map(|l| Some(l.rsplit(',').next()?.trim().to_owned()))
                .collect()
        }

        /// Files a job should have cleaned up.
        pub fn leftovers(&self) -> Vec<String> {
            std::fs::read_dir(&self.dir)
                .unwrap()
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| n.starts_with(".ars-"))
                .collect()
        }

        /// 30 seconds with two sound tracks, ASS and Blu-ray subtitles, a font and chapters.
        /// Lines show at 1-8, 12-14 and 19.5-22 seconds. There is a keyframe every second.
        pub fn full_mkv(&self, name: &str) -> PathBuf {
            let srt = "1\n00:00:01,000 --> 00:00:08,000\nOne\n\n\
                       2\n00:00:12,000 --> 00:00:14,000\nTwo\n\n\
                       3\n00:00:19,500 --> 00:00:22,000\nThree\n";
            std::fs::write(self.dir.join("lines.srt"), srt).unwrap();
            let shown = [(1.0, 8.0), (12.0, 14.0), (19.5, 22.0)];
            std::fs::write(self.dir.join("lines.sup"), blu_ray_subtitles(&shown)).unwrap();
            std::fs::write(self.dir.join("font.ttf"), vec![7u8; 4096]).unwrap();
            let chapters = ";FFMETADATA1\n\
                [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=10000\ntitle=Intro\n\
                [CHAPTER]\nTIMEBASE=1/1000\nSTART=10000\nEND=30000\ntitle=Story\n";
            std::fs::write(self.dir.join("chapters.txt"), chapters).unwrap();
            self.make(
                "-f lavfi -i testsrc=size=160x120:rate=24:duration=30 \
                 -f lavfi -i sine=frequency=440:duration=30 \
                 -f lavfi -i sine=frequency=880:duration=30 \
                 -i lines.srt -itsoffset 1 -i lines.sup -i chapters.txt \
                 -map 0:v -map 1:a -map 2:a -map 3:s -map 4:s -map_chapters 5 \
                 -c:v libx264 -g 24 -sc_threshold 0 -pix_fmt yuv420p \
                 -c:a libopus -c:s:0 ass -c:s:1 copy \
                 -metadata:s:a:0 language=jpn -metadata:s:a:1 language=eng \
                 -metadata:s:a:1 title=Dub -metadata:s:s:0 language=ger \
                 -metadata:s:s:1 language=fre \
                 -disposition:a:0 0 -disposition:a:1 default -disposition:s:0 forced \
                 -attach font.ttf -metadata:s:t mimetype=font/ttf",
                name,
            )
        }
    }

    /// A Blu-ray subtitle file with a small box on screen during each of `shown`.
    fn blu_ray_subtitles(shown: &[(f64, f64)]) -> Vec<u8> {
        fn piece(out: &mut Vec<u8>, at: f64, kind: u8, body: &[u8]) {
            out.extend(b"PG");
            out.extend(((at * 90_000.0) as u32).to_be_bytes());
            out.extend([0; 4]);
            out.push(kind);
            out.extend((body.len() as u16).to_be_bytes());
            out.extend(body);
        }
        let window = [1, 0, 0, 10, 0, 10, 0, 8, 0, 2];
        let mut out = Vec::new();
        for (n, (start, end)) in shown.iter().enumerate() {
            let n = n as u8 * 2;
            let screen = [1, 64, 0, 240, 0x10, 0];
            let show = [&screen[..], &[n, 0x80, 0, 0, 1, 0, 0, 0, 0, 0, 10, 0, 10]].concat();
            piece(&mut out, *start, 0x16, &show);
            piece(&mut out, *start, 0x17, &window);
            piece(&mut out, *start, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
            let row = [1, 1, 1, 1, 1, 1, 1, 1, 0, 0];
            let picture = [&[0, 0, 0, 0xC0, 0, 0, 24, 0, 8, 0, 2][..], &row, &row].concat();
            piece(&mut out, *start, 0x15, &picture);
            piece(&mut out, *start, 0x80, &[]);
            let clear = [&screen[..], &[n + 1, 0, 0, 0, 0]].concat();
            piece(&mut out, *end, 0x16, &clear);
            piece(&mut out, *end, 0x17, &window);
            piece(&mut out, *end, 0x80, &[]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn clip_probe(
        name: &str,
        codec: &str,
        w: u32,
        h: u32,
        fps: (u32, u32),
        audio: Option<(&str, u32, u32)>,
    ) -> MediaProbe {
        let mut streams = vec![StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: codec.into(),
            language: None,
            title: None,
            width: Some(w),
            height: Some(h),
            channels: None,
            fps: Some(fps),
            pix_fmt: Some("yuv420p".into()),
            sample_rate: None,
            bit_rate: None,
            is_attached_pic: false,
            is_default: true,
            is_forced: false,
        }];
        if let Some((ac, ch, sr)) = audio {
            streams.push(StreamInfo {
                index: 1,
                kind: StreamKind::Audio,
                codec: ac.into(),
                language: Some("eng".into()),
                title: None,
                width: None,
                height: None,
                channels: Some(ch),
                fps: None,
                pix_fmt: None,
                sample_rate: Some(sr),
                bit_rate: None,
                is_attached_pic: false,
                is_default: true,
                is_forced: false,
            });
        }
        MediaProbe {
            path: PathBuf::from(name),
            format_name: "mov,mp4".into(),
            duration_secs: Some(4.0),
            size_bytes: 100_000,
            start_time_secs: Some(0.0),
            streams,
            mp4_faststart: None,
        }
    }

    #[test]
    fn parses_and_formats_timestamps() {
        assert!((parse_timestamp("12.5").unwrap() - 12.5).abs() < 1e-6);
        assert!((parse_timestamp("1:23").unwrap() - 83.0).abs() < 1e-6);
        assert!((parse_timestamp("01:02:03.5").unwrap() - 3723.5).abs() < 1e-6);
        assert!(parse_timestamp("1:75").is_err());
        assert!(parse_timestamp("-3").is_err());
        assert!(parse_timestamp("").is_err());
        assert_eq!(format_timestamp(83.0), "0:01:23");
        assert_eq!(format_timestamp(0.0), "0:00:00");
        assert_eq!(format_timestamp(120.0), "0:02:00");
        assert_eq!(format_timestamp(12.5), "0:00:12.5");
        assert_eq!(format_timestamp(59.96), "0:01:00");
        assert_eq!(format_timestamp(f64::NAN), "0:00:00");
        for secs in [0.0, 12.5, 120.0, 3723.0, 7325.5] {
            assert_eq!(parse_timestamp(&format_timestamp(secs)), Ok(secs));
        }
        assert_eq!(format_timestamp(3723.0), "1:02:03");
    }

    #[test]
    fn join_compat_checks_codec_resolution_fps_and_audio() {
        let a = clip_probe(
            "a.mp4",
            "h264",
            1920,
            1080,
            (24000, 1001),
            Some(("aac", 2, 48000)),
        );
        let b_match = clip_probe(
            "b.mp4",
            "h264",
            1920,
            1080,
            (24000, 1001),
            Some(("aac", 2, 48000)),
        );
        assert!(check_join_compat(&[&a, &b_match]).lossless_ok);

        let b_codec = clip_probe(
            "b.mp4",
            "hevc",
            1920,
            1080,
            (24000, 1001),
            Some(("aac", 2, 48000)),
        );
        assert!(!check_join_compat(&[&a, &b_codec]).lossless_ok);

        let b_res = clip_probe(
            "b.mp4",
            "h264",
            1280,
            720,
            (24000, 1001),
            Some(("aac", 2, 48000)),
        );
        assert!(!check_join_compat(&[&a, &b_res]).lossless_ok);

        let b_fps = clip_probe(
            "b.mp4",
            "h264",
            1920,
            1080,
            (60, 1),
            Some(("aac", 2, 48000)),
        );
        assert!(!check_join_compat(&[&a, &b_fps]).lossless_ok);

        let b_no_audio = clip_probe("b.mp4", "h264", 1920, 1080, (24000, 1001), None);
        assert!(!check_join_compat(&[&a, &b_no_audio]).lossless_ok);
    }

    #[test]
    fn escape_concat_path_blocks_newlines_and_escapes_quotes() {
        let ok = escape_concat_path(Path::new(r"C:\My Videos\it's ok.mp4")).unwrap();
        assert_eq!(ok, "file 'C:/My Videos/it'\\''s ok.mp4'\n");
        assert!(escape_concat_path(Path::new("bad\nfile.mp4")).is_err());
    }

    #[test]
    fn real_ffmpeg_trim_keep_cutout_and_join() {
        use crate::media::MediaBackend;
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths);
        let Ok(caps) = super::super::compress::probe_encoders(&backend.paths.ffmpeg) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("ars-trim-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, size: &str, dur: &str| {
            let p = dir.join(name);
            let ok = std::process::Command::new(&backend.paths.ffmpeg)
                .args([
                    "-nostdin",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("testsrc=size={size}:rate=24:duration={dur}"),
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("sine=frequency=440:duration={dur}"),
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                ])
                .arg(&p)
                .output()
                .unwrap();
            assert!(ok.status.success());
            p
        };
        let a = make("clip'a.mp4", "320x240", "4");
        let b = make("clip b.mp4", "320x240", "3");
        let c = make("clip_diff.mp4", "480x270", "2");
        let pa = backend.probe(&a).unwrap();
        let pb = backend.probe(&b).unwrap();
        let pc = backend.probe(&c).unwrap();
        let cancel = AtomicBool::new(false);

        // Trim Keep Exact
        let trimmed = backend
            .trim(
                &TrimRequest {
                    source: a.clone(),
                    output_path: dir.join("kept.mp4"),
                    output_ext: "mp4",
                    start_secs: 1.0,
                    end_secs: 3.0,
                    total_duration_secs: pa.duration_secs.unwrap(),
                    has_audio: true,
                    mode: CutMode::Keep,
                    accuracy: CutAccuracy::Exact,
                    caps: caps.clone(),
                    replace_original: false,
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!((trimmed.duration_secs.unwrap() - 2.0).abs() < 0.6);

        // Trim CutOut Exact
        let cutout = backend
            .trim(
                &TrimRequest {
                    source: a.clone(),
                    output_path: dir.join("cutout.mp4"),
                    output_ext: "mp4",
                    start_secs: 1.0,
                    end_secs: 2.5,
                    total_duration_secs: pa.duration_secs.unwrap(),
                    has_audio: true,
                    mode: CutMode::CutOut,
                    accuracy: CutAccuracy::Exact,
                    caps: caps.clone(),
                    replace_original: false,
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!((cutout.duration_secs.unwrap() - 2.5).abs() < 0.6);

        // Join Fast (matching clips, incl. apostrophe & space in filenames!)
        let joined_fast = backend
            .join(
                &JoinRequest {
                    sources: vec![(a.clone(), pa.clone()), (b, pb)],
                    output_path: dir.join("joined_fast.mp4"),
                    output_ext: "mp4",
                    accuracy: CutAccuracy::Fast,
                    caps: caps.clone(),
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!((joined_fast.duration_secs.unwrap() - 7.0).abs() < 0.8);

        // Join Fast refused on resolution mismatch; Join Exact succeeds!
        let bad = backend.join(
            &JoinRequest {
                sources: vec![(a.clone(), pa.clone()), (c.clone(), pc.clone())],
                output_path: dir.join("bad.mp4"),
                output_ext: "mp4",
                accuracy: CutAccuracy::Fast,
                caps: caps.clone(),
            },
            &cancel,
            &mut |_| {},
        );
        assert!(bad.is_err());

        let joined_exact = backend
            .join(
                &JoinRequest {
                    sources: vec![(a, pa), (c, pc)],
                    output_path: dir.join("joined_exact.mp4"),
                    output_ext: "mp4",
                    accuracy: CutAccuracy::Exact,
                    caps,
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!((joined_exact.duration_secs.unwrap() - 6.0).abs() < 0.8);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_exact_frame_does_not_snap_to_black_keyframe() {
        let Some(paths) = super::super::install::discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths);
        let dir = std::env::temp_dir().join(format!("ars-trim-seek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("long_gop.mp4");
        // Single keyframe at 0.0s (solid black for first 1s), then solid white from 1.0s..4.0s.
        let ok = std::process::Command::new(&backend.paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=320x180:r=24:d=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=white:s=320x180:r=24:d=3",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0[v]",
                "-map",
                "[v]",
                "-c:v",
                "libx264",
                "-g",
                "240",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src)
            .output()
            .unwrap();
        assert!(ok.status.success());

        let img = backend
            .extract_exact_frame(&src, 2.5, 320)
            .expect("expected accurate decoded frame");
        let avg_luma: u64 = img
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| (u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2])) / 3)
            .sum::<u64>()
            / (u64::from(img.width) * u64::from(img.height)).max(1);
        assert!(
            avg_luma > 200,
            "accurate seek at 2.5s snapped back to black keyframe (avg_luma={avg_luma})"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::test_media::Lab;

    fn trim_request(
        lab: &Lab,
        source: &Path,
        mode: CutMode,
        accuracy: CutAccuracy,
        (start_secs, end_secs): (f64, f64),
    ) -> TrimRequest {
        let ext = trim_output_ext(source);
        TrimRequest {
            source: source.into(),
            output_path: lab
                .dir
                .join(format!("out {mode:?} {accuracy:?} {start_secs}.{ext}")),
            output_ext: ext,
            start_secs,
            end_secs,
            total_duration_secs: lab.probe(source).duration_secs.unwrap(),
            has_audio: true,
            mode,
            accuracy,
            caps: lab.caps.clone(),
            replace_original: false,
        }
    }

    fn trim(lab: &Lab, req: &TrimRequest) -> Result<TrimOutcome, MediaError> {
        let result = lab.backend.trim(req, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(lab.leftovers(), Vec::<String>::new());
        result
    }

    fn join(
        lab: &Lab,
        sources: &[&Path],
        accuracy: CutAccuracy,
        name: &str,
    ) -> Result<JoinOutcome, MediaError> {
        let req = JoinRequest {
            sources: sources
                .iter()
                .map(|p| (p.to_path_buf(), lab.probe(p)))
                .collect(),
            output_path: lab.dir.join(name),
            output_ext: trim_output_ext(sources[0]),
            accuracy,
            caps: lab.caps.clone(),
        };
        let result = lab.backend.join(&req, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(lab.leftovers(), Vec::<String>::new());
        result
    }

    #[track_caller]
    fn assert_times(got: &[f64], wanted: &[f64]) {
        let near =
            got.len() == wanted.len() && got.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 0.12);
        assert!(near, "got {got:?}, wanted {wanted:?}");
    }

    #[track_caller]
    fn assert_near(got: Option<f64>, wanted: f64) {
        let near = got.is_some_and(|g| (g - wanted).abs() < 0.35);
        assert!(near, "got {got:?}, wanted {wanted}");
    }

    fn count(probe: &MediaProbe) -> [usize; 4] {
        use StreamKind::{Attachment, Audio, Subtitle, Video};
        [Video, Audio, Subtitle, Attachment].map(|k| probe.count(k))
    }

    #[test]
    fn real_ffmpeg_fast_cuts_start_at_real_keyframes_and_never_repeat() {
        use CutMode::{CutOut, Keep};
        use std::collections::HashMap;
        let Some(lab) = Lab::new("fast-cuts") else {
            return;
        };
        for (gop, ext, open) in [
            (48, "mp4", 0),
            (48, "mkv", 0),
            (240, "mp4", 0),
            (240, "mkv", 0),
            (48, "mp4", 1),
            (48, "mkv", 1),
        ] {
            let source = lab.make(
                &format!(
                    "-f lavfi -i testsrc2=size=160x120:rate=24:duration=30 \
                     -f lavfi -i sine=frequency=440:duration=30 -c:v libx264 -g {gop} \
                     -x264-params open-gop={open} -sc_threshold 0 -pix_fmt yuv420p -c:a aac"
                ),
                &format!("gop{gop} {open}.{ext}"),
            );
            let pictures = lab.pictures(&source).into_iter().enumerate();
            let original: HashMap<String, usize> = pictures.map(|(n, p)| (p, n)).collect();
            // What to cut, then the length and the note, with a keyframe every 2 s and 10 s.
            let cases = [
                (Keep, (15.0, 18.0), (4.0, None), (8.0, Some("5"))),
                (CutOut, (15.0, 18.0), (27.0, None), (25.0, Some("2"))),
                (CutOut, (12.0, 28.0), (14.0, None), (22.0, Some("8"))),
                (CutOut, (0.0, 11.5), (18.0, None), (20.0, Some("1.5"))),
                (CutOut, (25.0, 30.0), (25.0, None), (25.0, None)),
            ];
            for (mode, range, short, long) in cases {
                let (secs, note) = if gop == 48 { short } else { long };
                let what = format!("{ext} every {gop} frames, open {open}, {mode:?} {range:?}");
                let req = trim_request(&lab, &source, mode, CutAccuracy::Fast, range);
                let done = trim(&lab, &req).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
                let got = done.duration_secs.unwrap();
                assert!((got - secs).abs() < 0.35, "{what}: {got} s, wanted {secs}");
                assert_eq!(
                    done.note,
                    note.map(|n| format!(
                        "Fast moved the cut by {n} s. Use Exact for an exact cut."
                    )),
                    "{what}"
                );
                // Every picture comes from the original, in order and only once.
                let mut places: Vec<usize> = lab
                    .pictures(&done.output_path)
                    .iter()
                    .map(|p| original[p])
                    .collect();
                if open == 1 {
                    // Decoders may show a picture at the cut late when keyframes are open.
                    places.sort_unstable();
                }
                let once = places.windows(2).all(|p| p[0] < p[1]);
                assert!(once, "{what}: {places:?}");
            }
        }
    }

    #[test]
    fn real_ffmpeg_fast_refuses_a_cut_without_a_keyframe() {
        let Some(lab) = Lab::new("no-keyframe") else {
            return;
        };
        let source = lab.make(
            "-f lavfi -i testsrc=size=320x240:rate=24:duration=12 -c:v libx264 -g 9999 \
             -sc_threshold 0 -pix_fmt yuv420p",
            "one.mp4",
        );
        for range in [(3.0, 6.0), (0.0, 6.0)] {
            let req = trim_request(&lab, &source, CutMode::CutOut, CutAccuracy::Fast, range);
            assert_eq!(trim(&lab, &req).unwrap_err().message(), NO_FAST_CUT);
            assert!(!req.output_path.exists());
        }
        // Keeping a part still works: it starts at the only keyframe there is.
        let req = trim_request(&lab, &source, CutMode::Keep, CutAccuracy::Fast, (3.0, 6.0));
        let done = trim(&lab, &req).unwrap();
        assert!((done.duration_secs.unwrap() - 6.0).abs() < 0.3);
        assert!(done.note.unwrap().contains("moved the cut by 3 s"));
    }

    #[test]
    fn real_ffmpeg_trim_keeps_every_track_in_sync() {
        use CutAccuracy::{Exact, Fast};
        use CutMode::{CutOut, Keep};
        let Some(lab) = Lab::new("trim-tracks") else {
            return;
        };
        let source = lab.full_mkv("full.mkv");
        assert_eq!(count(&lab.probe(&source)), [1, 2, 2, 1]);
        for accuracy in [Fast, Exact] {
            // "One" is on screen at both cuts, so its first and last bit stay.
            let cases = [
                (Keep, (5.0, 21.0), 16.0, [0.0, 7.0, 14.5], [3.0, 2.0, 1.5]),
                (CutOut, (3.0, 13.0), 20.0, [1.0, 3.0, 9.5], [2.0, 1.0, 2.5]),
            ];
            for (mode, range, secs, starts, lengths) in cases {
                let what = format!("{accuracy:?} {mode:?}");
                let req = trim_request(&lab, &source, mode, accuracy, range);
                let done = trim(&lab, &req).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
                assert_eq!(done.note, None, "{what}");
                let got = done.duration_secs.unwrap();
                assert!((got - secs).abs() < 0.35, "{what}: {got}");
                // The first half of a fast cut can run a few frames long. What follows moves along.
                let late = if (mode, accuracy) == (CutOut, Fast) {
                    got - secs
                } else {
                    0.0
                };
                let starts = [starts[0], starts[1] + late, starts[2] + late];
                if mode == CutOut {
                    // The 17 seconds after the cut start where the subtitles expect them.
                    let pictures = lab.times(&done.output_path, "v:0");
                    let seam = pictures[pictures.len() - 17 * 24];
                    assert!(
                        (seam - starts[1]).abs() < 0.06,
                        "{what}: {seam}, {starts:?}"
                    );
                }
                let probe = lab.probe(&done.output_path);
                assert_eq!(count(&probe), [1, 2, 2, 1], "{what}");
                let info: Vec<_> = probe
                    .streams
                    .iter()
                    .filter(|s| matches!(s.kind, StreamKind::Audio | StreamKind::Subtitle))
                    .map(|s| {
                        let language = s.language.as_deref().unwrap_or("");
                        let title = s.title.as_deref().unwrap_or("");
                        (language, title, s.is_default, s.is_forced)
                    })
                    .collect();
                let wanted = [
                    ("jpn", "", false, false),
                    ("eng", "Dub", true, false),
                    ("ger", "", false, true),
                    ("fre", "", false, false),
                ];
                assert_eq!(info, wanted, "{what}");
                println!("{what}: text {:?}", lab.times(&done.output_path, "s:0"));
                assert_times(&lab.times(&done.output_path, "s:0"), &starts);
                assert_times(&lab.lengths(&done.output_path, "s:0"), &lengths);
                // The pictures of the same lines, each followed by an empty one at its end.
                let pictures = lab.times(&done.output_path, "s:1");
                println!("{what}: pictures {pictures:?}");
                let shows = |at: f64| pictures.iter().any(|p| (p - at).abs() < 0.12);
                assert!(starts.iter().all(|s| shows(*s)), "{what}: {pictures:?}");
                assert!(shows(starts[1] + lengths[1]), "{what}: {pictures:?}");
            }
        }
    }

    #[test]
    fn real_ffmpeg_chapters_move_with_the_cut() {
        let Some(lab) = Lab::new("chapters") else {
            return;
        };
        let source = lab.full_mkv("full.mkv");
        for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
            let req = trim_request(&lab, &source, CutMode::CutOut, accuracy, (3.0, 6.0));
            let done = trim(&lab, &req).unwrap();
            let probe = lab.probe(&done.output_path);
            let part = Part {
                source: &done.output_path,
                probe: &probe,
                start: 0.0,
                end: 100.0,
                offset: 0.0,
            };
            let text = lab
                .backend
                .moved_chapters(&[part], &AtomicBool::new(false))
                .unwrap()
                .unwrap();
            assert_eq!(text.matches("[CHAPTER]").count(), 2, "{text}");
            let story = text.split("START=").nth(2).unwrap();
            let start: f64 = story.lines().next().unwrap().parse().unwrap();
            assert!((start - 7000.0).abs() < 250.0, "{text}");
        }
    }

    #[test]
    fn real_ffmpeg_trims_subtitles_in_mp4_and_webm() {
        let Some(lab) = Lab::new("trim-mp4") else {
            return;
        };
        lab.full_mkv("full.mkv");
        let maps = "-i full.mkv -map 0:v -map 0:a -map 0:s:0";
        let mp4 = lab.make(
            &format!("{maps} -c:v copy -c:a aac -c:s mov_text"),
            "full.mp4",
        );
        let webm = lab.make(
            &format!(
                "{maps} -c:v libvpx -g 24 -deadline realtime -cpu-used 8 -c:a copy -c:s webvtt"
            ),
            "full.webm",
        );
        for source in [&mp4, &webm] {
            for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
                let what = format!("{accuracy:?} {}", source.display());
                let req = trim_request(&lab, source, CutMode::Keep, accuracy, (10.0, 24.0));
                let done = trim(&lab, &req).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
                assert_eq!(count(&lab.probe(&done.output_path)), [1, 2, 1, 0], "{what}");
                let got = done.duration_secs.unwrap();
                assert!((got - 14.0).abs() < 0.3, "{what}: {got}");
                // MP4 fills the time between lines with empty ones.
                let times = lab.times(&done.output_path, "s:0");
                for wanted in [2.0, 9.5] {
                    let found = times.iter().any(|t| (t - wanted).abs() < 0.15);
                    assert!(found, "{what}: {wanted} not in {times:?}");
                }
            }
        }
    }

    #[test]
    fn real_ffmpeg_join_keeps_every_track_in_sync() {
        let Some(lab) = Lab::new("join-tracks") else {
            return;
        };
        let source = lab.full_mkv("full.mkv");
        // The same tracks in another order, and one more font.
        std::fs::write(lab.dir.join("other.ttf"), vec![9u8; 2048]).unwrap();
        let swapped = lab.make(
            "-i full.mkv -map 0:v -map 0:s:0 -map 0:a -map 0:s:1 -map 0:t -c copy \
             -attach other.ttf -metadata:s:t:1 mimetype=font/ttf",
            "swapped.mkv",
        );
        let single = lab.probe(&source).duration_secs.unwrap();
        for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
            for (second, fonts) in [(&source, 1), (&swapped, 2)] {
                let what = format!("{accuracy:?} {}", second.display());
                let name = format!("{accuracy:?}{fonts}.mkv");
                let done = join(&lab, &[&source, second], accuracy, &name)
                    .unwrap_or_else(|e| panic!("{what}: {}", e.message()));
                assert_eq!(done.note, None, "{what}");
                let got = done.duration_secs.unwrap();
                assert!((got - 2.0 * single).abs() < 0.3, "{what}: {got}");
                assert_eq!(
                    count(&lab.probe(&done.output_path)),
                    [1, 2, 2, fonts],
                    "{what}"
                );
                let lines = lab.times(&done.output_path, "s:0");
                println!("{what}: {got} s, {lines:?}");
                let again = [1.0, 12.0, 19.5].map(|t| t + single);
                assert_times(&lines, &[&[1.0, 12.0, 19.5], &again[..]].concat());
                let pictures = lab.times(&done.output_path, "s:1");
                assert_eq!(pictures.len(), 12, "{what}: {pictures:?}");
                assert!(
                    (pictures[6] - again[0]).abs() < 0.12,
                    "{what}: {pictures:?}"
                );
            }
        }
    }

    #[test]
    fn real_ffmpeg_join_fills_missing_sound_with_silence_and_says_so() {
        let Some(lab) = Lab::new("join-silence") else {
            return;
        };
        let full = lab.full_mkv("full.mkv");
        let one = lab.make(
            "-f lavfi -i testsrc=size=480x270:rate=30:duration=4 \
             -f lavfi -i sine=duration=4 -c:v libx264 -pix_fmt yuv420p -c:a aac",
            "one.mp4",
        );
        let silent = lab.make(
            "-f lavfi -i testsrc=size=321x241:rate=24:duration=3 -c:v mpeg4",
            "silent.avi",
        );
        assert!(join(&lab, &[&full, &one], CutAccuracy::Fast, "no.mkv").is_err());
        let order: [&Path; 3] = [&silent, &one, &full];
        let done = join(&lab, &order, CutAccuracy::Exact, "all.mp4").unwrap();
        // Blu-ray subtitles and fonts do not fit in MP4.
        let note = format!("{SILENCE_ADDED}\n{TRACKS_DROPPED}");
        assert_eq!(done.note.as_deref(), Some(note.as_str()));
        assert!((done.duration_secs.unwrap() - 37.0).abs() < 0.4);
        assert_eq!(count(&lab.probe(&done.output_path)), [1, 2, 1, 0]);
        let lines = lab.times(&done.output_path, "s:0");
        assert!(lines.iter().any(|t| (t - 19.0).abs() < 0.15), "{lines:?}");
    }

    #[test]
    fn real_ffmpeg_exact_trim_takes_odd_sizes() {
        let Some(lab) = Lab::new("odd-trim") else {
            return;
        };
        let source = lab.make(
            "-f lavfi -i testsrc=size=321x241:rate=24:duration=6 -c:v libx264 -pix_fmt yuv444p",
            "odd.mkv",
        );
        for mode in [CutMode::Keep, CutMode::CutOut] {
            let req = trim_request(&lab, &source, mode, CutAccuracy::Exact, (1.0, 4.0));
            let done = trim(&lab, &req).unwrap();
            assert!((done.duration_secs.unwrap() - 3.0).abs() < 0.1);
            let probe = lab.probe(&done.output_path);
            let video = primary_video(&probe).unwrap();
            assert_eq!((video.width, video.height), (Some(320), Some(240)));
        }
    }

    #[test]
    fn real_ffmpeg_a_late_subtitle_does_not_stretch_the_video() {
        let Some(lab) = Lab::new("late-line") else {
            return;
        };
        std::fs::write(
            lab.dir.join("late.srt"),
            "1\n00:00:02,000 --> 00:00:20,000\nLong\n",
        )
        .unwrap();
        let source = lab.make(
            "-f lavfi -i testsrc=size=320x240:rate=24:duration=8 \
             -f lavfi -i sine=duration=8 -i late.srt -c:v libx264 -g 24 -pix_fmt yuv420p \
             -c:a aac -c:s srt",
            "late.mkv",
        );
        assert!(lab.probe(&source).duration_secs.unwrap() > 19.0);
        for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
            let req = trim_request(&lab, &source, CutMode::CutOut, accuracy, (3.0, 5.0));
            let done = trim(&lab, &req).unwrap_or_else(|e| panic!("{}", e.message()));
            assert_near(done.duration_secs, 6.0);
            let late = done.duration_secs.unwrap() - 6.0;
            let lines = lab.times(&done.output_path, "s:0");
            assert_eq!(lines.len(), 2);
            assert!(
                lines[1] > 2.95 && lines[1] < 3.05 + late,
                "{lines:?}, {late}"
            );
            let done = join(&lab, &[&source, &source], accuracy, "late join.mkv").unwrap();
            assert_near(done.duration_secs, 16.0);
            assert_times(&lab.times(&done.output_path, "s:0"), &[2.0, 10.0]);
        }
    }

    #[test]
    fn real_ffmpeg_trim_handles_videos_that_do_not_start_at_zero() {
        let Some(lab) = Lab::new("late-start") else {
            return;
        };
        for (name, video) in [
            ("offset.ts", "libx264 -output_ts_offset 100"),
            ("old.avi", "mpeg4"),
        ] {
            let source = lab.make(
                &format!(
                    "-f lavfi -i testsrc2=size=320x240:rate=24:duration=20 \
                     -f lavfi -i sine=duration=20 -c:v {video} -g 48 -pix_fmt yuv420p \
                     -c:a mp2"
                ),
                name,
            );
            for (mode, secs) in [(CutMode::Keep, 5.0), (CutMode::CutOut, 16.0)] {
                for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
                    let what = format!("{name} {mode:?} {accuracy:?}");
                    let range = if mode == CutMode::Keep {
                        (8.0, 13.0)
                    } else {
                        (8.0, 12.0)
                    };
                    let req = trim_request(&lab, &source, mode, accuracy, range);
                    let done =
                        trim(&lab, &req).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
                    let got = done.duration_secs.unwrap();
                    println!("{what}: {got}");
                    assert!((got - secs).abs() < 0.4, "{what}: {got}, wanted {secs}");
                }
            }
        }
    }

    #[test]
    fn real_ffmpeg_canceled_and_failed_trims_leave_nothing_behind() {
        let Some(lab) = Lab::new("trim-cancel") else {
            return;
        };
        let source = lab.full_mkv("full.mkv");
        for accuracy in [CutAccuracy::Fast, CutAccuracy::Exact] {
            let req = trim_request(&lab, &source, CutMode::CutOut, accuracy, (3.0, 13.0));
            let cancel = AtomicBool::new(false);
            let result = lab.backend.trim(&req, &cancel, &mut |_| {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            });
            assert!(matches!(result, Err(MediaError::Canceled)), "{result:?}");
            assert_eq!(lab.leftovers(), Vec::<String>::new());
            assert!(source.is_file() && !req.output_path.exists());
        }
        let mut req = trim_request(
            &lab,
            &source,
            CutMode::CutOut,
            CutAccuracy::Exact,
            (3.0, 13.0),
        );
        req.caps = EncoderCaps::default();
        assert!(trim(&lab, &req).is_err());
    }

    #[test]
    fn a_wrong_length_does_not_pass() {
        assert!(check_length(27.2, 27.0, 1.03).is_ok());
        // What Fast used to give back for a 27 second cut.
        assert!(check_length(35.2, 27.0, 1.03).is_err());
        assert!(check_length(25.0, 27.0, 1.03).is_err());
        assert!(check_length(1.9, 1.0, 2.0).is_err());
    }

    #[test]
    fn text_subtitles_survive_reading_and_writing() {
        let srt = "1\n00:00:01,500 --> 00:00:03,000\nFirst\n\nstill first\n\n\
                   2\n01:00:00,000 --> 01:00:02,250\n5\n\n";
        let mut lines = parse_srt(srt);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].after, "First\n\nstill first");
        assert_eq!((lines[1].start, lines[1].end), (3600.0, 3602.25));
        assert_eq!(write_text_subtitles(TextKind::Srt, "", &mut lines), srt);

        let ass = "[Script Info]\n[V4+ Styles]\nStyle: Default,Arial,20\n\n[Events]\n\
                   Dialogue: 0,00:00:01.50,00:00:03.00,Default,,0,0,0,,Hi, there\n";
        let (mut header, mut lines) = parse_ass(ass);
        assert_eq!(lines[0].after, "Default,,0,0,0,,Hi, there");
        assert_eq!(
            write_text_subtitles(TextKind::Ass, &header, &mut lines),
            ass
        );
        merge_ass_styles(
            &mut header,
            "Style: Default,Other,9\nStyle: Sign,Arial,30\n",
        );
        assert!(header.contains("Style: Default,Arial,20\nStyle: Sign,Arial,30\n\n[Events]"));
        assert!(!header.contains("Other"));
    }
}
