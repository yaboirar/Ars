use super::compat;
use super::fs_safe;
use super::install::FfmpegPaths;
use super::process::{ProcessError, run_command_cancelable, run_command_cancelable_ex};
use super::{
    FixOutcome, FixRequest, IssueSeverity, JobProgress, MediaBackend, MediaError, MediaProbe,
    RemuxOutcome, RemuxPlan, RemuxRequest, ScanIssue, ScanMode, ScanReport, StreamAction,
    StreamInfo, StreamKind, TargetContainer, ThumbnailImage, format_duration,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(super) const FFMPEG_PROTOCOL_WHITELIST: &str = "file,pipe";
pub(super) const FFMPEG_INPUT_FORMAT_WHITELIST: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,flv,asf,mpeg,mpegts,mpegvideo,vob,ogg,mxf,rm,ivf,dv,srt,ass,webvtt,subrip,sup,h264,hevc,aac,mp3,flac,opus,wav";

pub(super) fn push_input_whitelists(args: &mut Vec<OsString>) {
    args.push(OsString::from("-protocol_whitelist"));
    args.push(OsString::from(FFMPEG_PROTOCOL_WHITELIST));
    args.push(OsString::from("-format_whitelist"));
    args.push(OsString::from(FFMPEG_INPUT_FORMAT_WHITELIST));
}

pub(super) struct ExpectedOutput {
    pub duration_secs: Option<f64>,
    pub min_video: usize,
    pub min_audio: usize,
    pub min_subtitles: usize,
    /// Uncompressed video is only expected when the original had it. Otherwise it means
    /// FFmpeg wrote a track the format cannot describe, and the file will not play.
    pub raw_video_ok: bool,
    pub min_size_if_no_duration: Option<u64>,
}

/// Puts a packet right after the one before it when its time stands still or jumps back. Every other
/// packet keeps its exact time, so a healthy file keeps its timing.
const EVEN_TIMING: &str = "setts=\
dts='if(eq(DTS,NOPTS)+gt(DTS,PREV_OUTDTS),DTS,PREV_OUTDTS+max(PREV_OUTDURATION,1))':\
pts='if(eq(PTS,NOPTS)+eq(DTS,NOPTS)+gt(DTS,PREV_OUTDTS),PTS,\
if(gt(PTS,PREV_OUTDTS),max(PTS,PREV_OUTDTS+max(PREV_OUTDURATION,1)),\
PTS-DTS+PREV_OUTDTS+max(PREV_OUTDURATION,1)))'";

/// Track selection and codec options shared by Change Format and Fix.
fn push_plan_args(args: &mut Vec<OsString>, plan: &RemuxPlan, even_timing: bool) {
    args.push(OsString::from("-map"));
    args.push(OsString::from("0"));
    for (stream, action) in &plan.stream_actions {
        if *action == StreamAction::Drop {
            args.push(OsString::from("-map"));
            args.push(OsString::from(format!("-0:{}?", stream.index)));
        }
    }
    args.push(OsString::from("-c"));
    args.push(OsString::from("copy"));
    if even_timing {
        for tracks in ["-bsf:v", "-bsf:a"] {
            args.push(OsString::from(tracks));
            args.push(OsString::from(EVEN_TIMING));
        }
    }

    let mut video = 0usize;
    let mut subtitles = 0usize;
    let mut needs_strict = false;
    for (stream, action) in &plan.stream_actions {
        if *action == StreamAction::Drop {
            continue;
        }
        let codec = stream.codec.to_ascii_lowercase();
        match stream.kind {
            StreamKind::Video => {
                // MKV and MP4 store H.264 in a form AVI cannot read back.
                if plan.target == TargetContainer::Avi && codec == "h264" {
                    args.push(OsString::from(format!("-bsf:v:{video}")));
                    // This replaces the option above for this track, so it has to do both.
                    args.push(OsString::from(if even_timing {
                        format!("h264_mp4toannexb,{EVEN_TIMING}")
                    } else {
                        "h264_mp4toannexb".into()
                    }));
                }
                video += 1;
            }
            StreamKind::Audio => {
                needs_strict |= matches!(codec.as_str(), "flac" | "opus" | "truehd");
            }
            StreamKind::Subtitle => {
                if let StreamAction::ConvertSubtitle(to) = action {
                    args.push(OsString::from(format!("-c:s:{subtitles}")));
                    args.push(OsString::from(*to));
                }
                subtitles += 1;
            }
            _ => {}
        }
    }
    if compat::is_mp4_family(plan.target) {
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
        if needs_strict {
            args.push(OsString::from("-strict"));
            args.push(OsString::from("-2"));
        }
    }
    args.push(OsString::from("-f"));
    args.push(OsString::from(plan.target.ffmpeg_muxer()));
}

fn expected_output(plan: &RemuxPlan, duration_secs: Option<f64>) -> ExpectedOutput {
    let mut expected = ExpectedOutput {
        duration_secs,
        min_video: 0,
        min_audio: 0,
        min_subtitles: 0,
        raw_video_ok: false,
        min_size_if_no_duration: None,
    };
    for (stream, action) in &plan.stream_actions {
        if *action == StreamAction::Drop {
            continue;
        }
        match stream.kind {
            StreamKind::Video if !stream.is_attached_pic => {
                expected.min_video += 1;
                expected.raw_video_ok |= stream.codec.eq_ignore_ascii_case("rawvideo");
            }
            StreamKind::Audio => expected.min_audio += 1,
            StreamKind::Subtitle => expected.min_subtitles += 1,
            _ => {}
        }
    }
    expected
}

fn has_fatal_read_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("input/output error")
        || lower.contains("error reading")
        || lower.contains("i/o error")
}

/// Always prefix local media paths with `file:` so FFmpeg never misparses
/// filenames containing `:` (e.g. `Re:Zero - 01.mkv`) as URL protocols.
pub fn ffmpeg_file_arg(path: &Path) -> OsString {
    let ext = crate::engine::extended_path(path);
    let mut arg = OsString::from("file:");
    arg.push(ext.as_os_str());
    arg
}

/// Pure-Rust top-level ISO-BMFF box walk (`ftyp`/`moov`/`mdat`) to detect whether
/// an MP4/MOV file has `moov` placed before `mdat` (faststart / instant seeking).
pub fn check_mp4_faststart(path: &Path) -> Option<bool> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if !matches!(ext.as_str(), "mp4" | "m4v" | "mov") {
        return None;
    }
    let mut file = File::open(crate::engine::extended_path(path)).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut offset = 0u64;
    let mut saw_ftyp = false;
    let mut header = [0u8; 8];
    let mut ext_len = [0u8; 8];

    for _ in 0..1024 {
        if offset.checked_add(8).is_none_or(|e| e > file_len) {
            break;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut header).ok()?;
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = &header[4..8];
        let (box_size, hdr_size) = if size32 == 1 {
            if offset.checked_add(16).is_none_or(|e| e > file_len) {
                return None;
            }
            file.read_exact(&mut ext_len).ok()?;
            (u64::from_be_bytes(ext_len), 16u64)
        } else if size32 == 0 {
            (file_len.saturating_sub(offset), 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        if box_size < hdr_size {
            return None;
        }
        match kind {
            b"ftyp" => saw_ftyp = true,
            b"moov" => return Some(true),
            b"mdat" => return if saw_ftyp { Some(false) } else { None },
            _ => {}
        }
        offset = offset.checked_add(box_size)?;
    }
    None
}

#[derive(Deserialize)]
struct RawProbe {
    #[serde(default)]
    format: Option<RawFormat>,
    #[serde(default)]
    streams: Vec<RawStream>,
}

#[derive(Deserialize)]
struct RawFormat {
    #[serde(default)]
    format_name: String,
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    start_time: Option<String>,
}

#[derive(Deserialize)]
struct RawDisposition {
    #[serde(default)]
    attached_pic: i32,
    #[serde(default)]
    default: i32,
    #[serde(default)]
    forced: i32,
}

#[derive(Deserialize)]
struct RawStream {
    index: u32,
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    codec_tag_string: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    channels: Option<u32>,
    #[serde(default)]
    disposition: Option<RawDisposition>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

fn tag_ci(tags: &HashMap<String, String>, key: &str) -> Option<String> {
    tags.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.clone())
}

pub(super) fn parse_progress_secs(line: &str) -> Option<f64> {
    if let Some(val) = line.strip_prefix("out_time_us=") {
        return val.trim().parse::<f64>().ok().map(|v| v / 1_000_000.0);
    }
    if let Some(val) = line.strip_prefix("out_time_ms=") {
        return val.trim().parse::<f64>().ok().map(|v| v / 1_000_000.0);
    }
    None
}

/// Follows FFmpeg's progress lines and works out how far along a job is.
pub(super) struct ProgressReader {
    doing: &'static str,
    total_secs: Option<f64>,
    /// How big the finished file will be, for videos that do not say how long they are.
    total_bytes: Option<u64>,
    /// How many seconds of video FFmpeg gets through per second.
    speed: Option<f64>,
}

impl ProgressReader {
    pub(super) fn new(doing: &'static str, total_secs: Option<f64>) -> Self {
        Self {
            doing,
            total_secs: total_secs.filter(|d| *d > 0.1),
            total_bytes: None,
            speed: None,
        }
    }

    /// Goes by how much is written when the video does not say how long it is. Nothing is
    /// compressed again, so the new file ends up about as big as the old one.
    pub(super) fn or_by_size(mut self, bytes: u64) -> Self {
        self.total_bytes = Some(bytes).filter(|b| *b > 0 && self.total_secs.is_none());
        self
    }

    /// Gives an update for each line that says how much is finished.
    pub(super) fn read(&mut self, line: &str) -> Option<JobProgress> {
        if let Some(value) = line.strip_prefix("speed=") {
            let speed = value.trim().trim_end_matches('x').trim().parse().ok();
            self.speed = speed
                .filter(|s: &f64| s.is_finite() && *s > 0.)
                .or(self.speed);
            return None;
        }
        if let Some(total) = self.total_bytes {
            let written: u64 = line.strip_prefix("total_size=")?.trim().parse().ok()?;
            return Some(JobProgress {
                fraction: Some((written as f64 / total as f64).clamp(0., 0.99) as f32),
                secs_left: None,
                status: self.doing.to_owned(),
            });
        }
        let done = parse_progress_secs(line)?;
        Some(JobProgress {
            fraction: self.total_secs.map(|d| (done / d).clamp(0.0, 0.99) as f32),
            secs_left: self
                .total_secs
                .zip(self.speed)
                .map(|(total, speed)| (total - done).max(0.) / speed),
            status: format!("{} ({})", self.doing, format_duration(done)),
        })
    }
}

pub(super) fn map_proc_err(err: ProcessError) -> MediaError {
    match err {
        ProcessError::Canceled => MediaError::Canceled,
        ProcessError::Io(m) => MediaError::Failed(m),
    }
}

fn summarize_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("FFmpeg returned an error.")
        .to_owned()
}

/// Why a job stopped, in words that do not need FFmpeg knowledge.
pub(super) fn job_failed(stderr: &str) -> MediaError {
    let lower = stderr.to_ascii_lowercase();
    MediaError::Failed(if lower.contains("no space left") {
        "There is not enough free space on this drive.".into()
    } else if lower.contains("permission denied") {
        "Ars isn't allowed to save in this folder.".into()
    } else {
        format!(
            "This video could not be processed. ({})",
            summarize_stderr(stderr)
        )
    })
}

/// Why a file did not open, in words that do not need FFmpeg knowledge.
fn cannot_open_message(stderr: &str) -> &'static str {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such file") {
        "This file was moved or deleted."
    } else if lower.contains("permission denied") {
        "Ars isn't allowed to open this file."
    } else {
        super::CANNOT_OPEN
    }
}

/// Whether a line of the deep scan is about timing, which Fix puts right.
fn is_timing_error(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    // FFmpeg has written "non monotonically", "non-monotonic" and "non-monotonous" over the years.
    [
        "timestamp",
        "non monoton",
        "non-monoton",
        "pts",
        "moov",
        "seek",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

pub struct FfmpegBackend {
    pub(super) paths: FfmpegPaths,
}

impl FfmpegBackend {
    pub fn new(paths: FfmpegPaths) -> Self {
        Self { paths }
    }

    fn check_probe_against_expected(
        probe: &MediaProbe,
        file_len: u64,
        expected: &ExpectedOutput,
    ) -> Result<(), String> {
        if probe.streams.is_empty() {
            return Err("Output contains no streams.".into());
        }
        // A track FFmpeg cannot name is a track no player can open.
        let named = |s: &StreamInfo| !s.codec.is_empty() && s.codec != "unknown";
        let got_video = probe
            .streams
            .iter()
            .filter(|s| {
                s.kind == StreamKind::Video
                    && !s.is_attached_pic
                    && named(s)
                    && (expected.raw_video_ok || s.codec != "rawvideo")
            })
            .count();
        let got_audio = probe
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio && named(s))
            .count();
        let got_subs = probe
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Subtitle)
            .count();
        if got_video < expected.min_video
            || got_audio < expected.min_audio
            || got_subs < expected.min_subtitles
        {
            return Err(format!(
                "Output is missing tracks (video {got_video}/{}, audio {got_audio}/{}, subtitles {got_subs}/{}).",
                expected.min_video, expected.min_audio, expected.min_subtitles
            ));
        }
        if let Some(exp) = expected.duration_secs
            && exp > 2.0
        {
            let Some(got) = probe.duration_secs else {
                return Err("Output duration could not be verified.".into());
            };
            let allowed_drop = 2.0_f64.max(exp * 0.005);
            if got + allowed_drop < exp {
                return Err(format!(
                    "Output duration looks truncated ({} vs expected {}).",
                    format_duration(got),
                    format_duration(exp)
                ));
            }
        } else if let Some(min_sz) = expected.min_size_if_no_duration {
            if !probe.duration_secs.is_some_and(|d| d > 0.0) {
                return Err("Output duration could not be verified.".into());
            }
            if file_len < min_sz {
                return Err("Output file is much smaller than the original.".into());
            }
        }
        Ok(())
    }

    pub(super) fn verify_output(
        &self,
        temp: &Path,
        expected: &ExpectedOutput,
        cancel: &AtomicBool,
    ) -> Result<MediaProbe, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Canceled.".into());
        }
        let meta = std::fs::symlink_metadata(crate::engine::extended_path(temp))
            .map_err(|e| format!("Output missing: {e}"))?;
        if meta.len() == 0 {
            return Err("Output file is empty.".into());
        }
        let probe = self.probe_with_cancel(temp, cancel).map_err(|e| match e {
            MediaError::Canceled => "Canceled.".to_owned(),
            other => other.message().to_owned(),
        })?;
        Self::check_probe_against_expected(&probe, meta.len(), expected)?;
        Ok(probe)
    }

    pub fn probe_with_cancel(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<MediaProbe, MediaError> {
        let mut args = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-print_format"),
            OsString::from("json"),
            OsString::from("-show_format"),
            OsString::from("-show_streams"),
        ];
        push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(path));
        let out = run_command_cancelable_ex(
            &self.paths.ffprobe,
            &args,
            cancel,
            Some(Duration::from_secs(30)),
            None,
            None,
        )
        .map_err(|e| match e {
            ProcessError::Io(m) if m == super::process::TIMED_OUT => {
                MediaError::Failed("This file took too long to open.".into())
            }
            e => map_proc_err(e),
        })?;
        if !out.success {
            return Err(MediaError::Failed(
                cannot_open_message(&out.stderr).to_owned(),
            ));
        }
        let json = out.stdout_lines.join("\n");
        let raw: RawProbe = serde_json::from_str(&json)
            .map_err(|e| MediaError::Failed(format!("Invalid ffprobe output: {e}")))?;

        let disk_size = std::fs::symlink_metadata(crate::engine::extended_path(path))
            .map(|m| m.len())
            .unwrap_or(0);
        let format = raw.format;
        let streams = raw
            .streams
            .into_iter()
            .map(|s| {
                let kind = match s.codec_type.as_str() {
                    "video" => StreamKind::Video,
                    "audio" => StreamKind::Audio,
                    "subtitle" => StreamKind::Subtitle,
                    "attachment" => StreamKind::Attachment,
                    "data" => StreamKind::Data,
                    _ => StreamKind::Unknown,
                };
                let disp = s.disposition;
                // For data tracks the tag says what they are (`gpmd`, `tmcd`, `text`).
                let has_tag = s.codec_tag_string.len() == 4 && !s.codec_tag_string.contains('[');
                let codec = if kind == StreamKind::Data && has_tag {
                    s.codec_tag_string
                } else {
                    s.codec_name
                };
                StreamInfo {
                    index: s.index,
                    kind,
                    codec,
                    language: tag_ci(&s.tags, "language"),
                    title: tag_ci(&s.tags, "title").or_else(|| tag_ci(&s.tags, "filename")),
                    width: s.width,
                    height: s.height,
                    channels: s.channels,
                    is_attached_pic: disp.as_ref().is_some_and(|d| d.attached_pic != 0),
                    is_default: disp.as_ref().is_some_and(|d| d.default != 0),
                    is_forced: disp.as_ref().is_some_and(|d| d.forced != 0),
                }
            })
            .collect();

        let seconds = |text: Option<&str>| text.and_then(|t| t.parse::<f64>().ok());
        let format_name = format
            .as_ref()
            .map(|f| f.format_name.clone())
            .unwrap_or_default();
        let start_time_secs = seconds(format.as_ref().and_then(|f| f.start_time.as_deref()));
        // MKV and WMV count from zero, also when the video itself only starts later.
        let blank = start_time_secs
            .filter(|_| format_name.contains("matroska") || format_name == "asf")
            .map_or(0., |start| start.max(0.));
        let duration_secs = seconds(format.as_ref().and_then(|f| f.duration.as_deref()))
            .map(|d| if d > blank { d - blank } else { d });

        Ok(MediaProbe {
            path: path.to_path_buf(),
            format_name,
            duration_secs,
            size_bytes: format
                .as_ref()
                .and_then(|f| f.size.as_deref())
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&sz| sz > 0)
                .unwrap_or(disk_size),
            start_time_secs,
            streams,
            mp4_faststart: check_mp4_faststart(path),
        })
    }
}

impl MediaBackend for FfmpegBackend {
    fn name(&self) -> &'static str {
        "FFmpeg"
    }

    fn probe(&self, path: &Path) -> Result<MediaProbe, MediaError> {
        let cancel = AtomicBool::new(false);
        self.probe_with_cancel(path, &cancel)
    }

    fn remux(
        &self,
        req: &RemuxRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<RemuxOutcome, MediaError> {
        if req.plan.blocked {
            return Err(MediaError::Failed(
                "This video cannot be stored in the chosen format.".into(),
            ));
        }
        let parent = req
            .source
            .parent()
            .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
        let source_size = std::fs::symlink_metadata(crate::engine::extended_path(&req.source))
            .map_err(|e| MediaError::Failed(e.to_string()))?
            .len();
        fs_safe::check_free_space(parent, fs_safe::required_space_for(source_size))
            .map_err(MediaError::Failed)?;

        let temp = fs_safe::create_sibling_temp_path(parent, req.plan.target.ext())
            .map_err(MediaError::Failed)?;

        let mut args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-xerror"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-progress"),
            OsString::from("pipe:1"),
            OsString::from("-stats_period"),
            OsString::from("0.2"),
            // AVI, MPG and VOB leave out some timestamps that MKV insists on.
            OsString::from("-fflags"),
            OsString::from("+genpts"),
        ];
        push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&req.source));
        push_plan_args(&mut args, &req.plan, false);
        args.push(ffmpeg_file_arg(&temp));

        on_progress(JobProgress {
            fraction: Some(0.0),
            secs_left: None,
            status: "Converting…".into(),
        });

        let expected = req.expected_duration_secs;
        let mut reader = ProgressReader::new("Converting", expected).or_by_size(source_size);
        let mut cb = |line: &str| {
            if let Some(step) = reader.read(line) {
                on_progress(step);
            }
        };

        let proc_res = run_command_cancelable(&self.paths.ffmpeg, &args, cancel, Some(&mut cb));
        let out = match proc_res {
            Ok(out) => out,
            Err(e) => {
                let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
                return Err(map_proc_err(e));
            }
        };
        if !out.success {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(job_failed(&out.stderr));
        }

        on_progress(JobProgress {
            fraction: Some(0.99),
            secs_left: None,
            status: "Verifying output…".into(),
        });

        let expected_out = expected_output(&req.plan, expected);
        if cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(MediaError::Canceled);
        }
        let mut out_size = 0u64;
        let (output_path, original_trashed, trash_warning) =
            fs_safe::finalize_media_output_cancelable(
                &temp,
                &req.source,
                &req.plan.output_path,
                req.replace_original,
                cancel,
                |p| {
                    let probed = self.verify_output(p, &expected_out, cancel)?;
                    out_size = probed.size_bytes;
                    Ok(())
                },
            )
            .map_err(|e| {
                if e == "Canceled." {
                    MediaError::Canceled
                } else {
                    MediaError::Failed(e)
                }
            })?;

        Ok(RemuxOutcome {
            output_path,
            output_size_bytes: out_size,
            original_trashed,
            trash_warning,
        })
    }

    fn scan(
        &self,
        path: &Path,
        mode: ScanMode,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<ScanReport, MediaError> {
        on_progress(JobProgress {
            fraction: None,
            secs_left: None,
            status: "Reading file info…".into(),
        });
        let probe = self.probe_with_cancel(path, cancel)?;
        let mut issues = Vec::new();

        if probe.streams.is_empty() {
            issues.push(ScanIssue {
                severity: IssueSeverity::Error,
                message: "No video or sound was found inside this file. It is empty or too broken to play.".into(),
                fixable: false,
                timestamp_secs: None,
            });
        }
        if probe.duration_secs.is_none_or(|d| d <= 0.0) {
            issues.push(ScanIssue {
                severity: IssueSeverity::Warning,
                message: "This video doesn't show its total time. Fix brings the time bar back."
                    .into(),
                fixable: true,
                timestamp_secs: None,
            });
        }
        if probe.mp4_faststart == Some(false) {
            // Phones and cameras save every video like this. It plays fine from a drive and only
            // makes a website wait for the whole file, so it is not a problem to report.
            issues.push(ScanIssue {
                severity: IssueSeverity::Info,
                message:
                    "This video starts slowly when watched online. Fix makes it start right away."
                        .into(),
                fixable: true,
                timestamp_secs: None,
            });
        }
        // TS and MPG count from any time they like, also in healthy files.
        if let Some(st) = probe.start_time_secs
            && st > 1.0
            && !probe.format_name.contains("mpeg")
        {
            issues.push(ScanIssue {
                severity: IssueSeverity::Warning,
                message: "This video starts with a blank moment. Fix removes it.".into(),
                fixable: true,
                timestamp_secs: Some(st),
            });
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            if probe.has_wrong_extension() {
                issues.push(ScanIssue {
                    severity: IssueSeverity::Warning,
                    message: format!("This file ends in .{ext_l}, but the video inside is a different type. Fix saves it properly."),
                    fixable: true,
                    timestamp_secs: None,
                });
            }
        }
        if probe
            .streams
            .iter()
            .any(|s| s.kind == StreamKind::Audio && s.codec.eq_ignore_ascii_case("flac"))
            && path.extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("mp4")
                    || e.eq_ignore_ascii_case("mov")
                    || e.eq_ignore_ascii_case("m4v")
            })
        {
            issues.push(ScanIssue {
                severity: IssueSeverity::Info,
                message: "Some older TVs or built-in players may play this video with no sound."
                    .into(),
                fixable: false,
                timestamp_secs: None,
            });
        }

        let mut decode_error_count = 0usize;

        if mode == ScanMode::Deep {
            let mut args = vec![
                OsString::from("-nostdin"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-progress"),
                OsString::from("pipe:1"),
                OsString::from("-stats_period"),
                OsString::from("0.25"),
            ];
            push_input_whitelists(&mut args);
            args.push(OsString::from("-i"));
            args.push(ffmpeg_file_arg(path));
            // FFmpeg counts in whole frames otherwise, and then reports every healthy video whose
            // frames are not evenly spaced, such as one from a phone. Sound has no such problem,
            // and its shortest frames do not fit the times MKV can store.
            args.push(OsString::from("-enc_time_base:v"));
            args.push(OsString::from("demux"));
            args.push(OsString::from("-f"));
            args.push(OsString::from("null"));
            args.push(OsString::from("-"));
            let expected = probe.duration_secs;
            let mut reader = ProgressReader::new("Deep scanning", expected);
            let mut cb = |line: &str| {
                if let Some(step) = reader.read(line) {
                    on_progress(step);
                }
            };
            let mut timing_errors = false;
            let mut broken_spots = false;
            let mut err_cb = |line: &str| {
                let line = line.trim();
                // The second one only counts the line before it.
                if line.is_empty() || line.starts_with("Last message repeated") {
                    return;
                }
                decode_error_count += 1;
                if is_timing_error(line) {
                    timing_errors = true;
                } else {
                    broken_spots = true;
                }
            };
            let out = run_command_cancelable_ex(
                &self.paths.ffmpeg,
                &args,
                cancel,
                None,
                Some(&mut cb),
                Some(&mut err_cb),
            )
            .map_err(map_proc_err)?;
            // FFmpeg often says several things about one place, so the number of lines is not the
            // number of places.
            if timing_errors {
                issues.push(ScanIssue {
                    severity: IssueSeverity::Warning,
                    message: "Found playback glitches that make the video freeze or jump. Fix can clean them up."
                        .into(),
                    fixable: true,
                    timestamp_secs: None,
                });
            }
            if broken_spots {
                issues.push(ScanIssue {
                    severity: IssueSeverity::Error,
                    message:
                        "Found broken spots that cannot be saved. Those moments may look glitchy."
                            .into(),
                    fixable: false,
                    timestamp_secs: None,
                });
            }
            if !out.success && decode_error_count == 0 {
                issues.push(ScanIssue {
                    severity: IssueSeverity::Error,
                    message: "The deep scan could not read the whole video.".into(),
                    fixable: false,
                    timestamp_secs: None,
                });
            }
        }

        Ok(ScanReport {
            mode,
            probe,
            issues,
            decode_error_count,
        })
    }

    fn fix(
        &self,
        req: &FixRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<FixOutcome, MediaError> {
        let probe = self.probe_with_cancel(&req.source, cancel)?;
        let known = req
            .source
            .extension()
            .and_then(|e| e.to_str())
            .and_then(compat::container_for_ext);
        let mut target = known.unwrap_or(TargetContainer::Mkv);
        let mut plan = compat::plan_remux(&probe, target, &req.source, req.replace_original);
        // A file that is not what its name says can hold what that format cannot. MKV can.
        if plan.blocked && target != TargetContainer::Mkv {
            target = TargetContainer::Mkv;
            plan = compat::plan_remux(&probe, target, &req.source, req.replace_original);
        }
        if plan.blocked {
            return Err(MediaError::Failed("This video cannot be fixed.".into()));
        }
        let parent = req
            .source
            .parent()
            .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
        let source_size = std::fs::symlink_metadata(crate::engine::extended_path(&req.source))
            .map_err(|e| MediaError::Failed(e.to_string()))?
            .len();
        fs_safe::check_free_space(parent, fs_safe::required_space_for(source_size))
            .map_err(MediaError::Failed)?;

        // Keep the old name only when the new file really is that type. Otherwise MKV content
        // would end up in a file that still says .vob or .rmvb.
        let final_target = if req.replace_original && known == Some(target) {
            req.source.clone()
        } else {
            fs_safe::non_colliding_output_path(&req.source, target.ext(), "fixed")
                .map_err(MediaError::Failed)?
        };
        let temp =
            fs_safe::create_sibling_temp_path(parent, target.ext()).map_err(MediaError::Failed)?;

        let mut args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-progress"),
            OsString::from("pipe:1"),
            OsString::from("-stats_period"),
            OsString::from("0.2"),
            OsString::from("-fflags"),
            OsString::from("+genpts"),
            OsString::from("-err_detect"),
            OsString::from("ignore_err"),
        ];
        push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&req.source));
        push_plan_args(&mut args, &plan, true);
        args.push(ffmpeg_file_arg(&temp));

        let expected = req.expected_duration_secs.or(probe.duration_secs);
        let mut reader = ProgressReader::new("Fixing", expected).or_by_size(source_size);
        let mut cb = |line: &str| {
            if let Some(step) = reader.read(line) {
                on_progress(step);
            }
        };

        let out = match run_command_cancelable(&self.paths.ffmpeg, &args, cancel, Some(&mut cb)) {
            Ok(out) => out,
            Err(e) => {
                let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
                return Err(map_proc_err(e));
            }
        };
        if !out.success || has_fatal_read_error(&out.stderr) {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(job_failed(&out.stderr));
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(MediaError::Canceled);
        }

        let expected_out = ExpectedOutput {
            min_size_if_no_duration: if req.replace_original
                && expected.is_none()
                && source_size > 128 * 1024
            {
                Some(source_size / 2)
            } else {
                None
            },
            ..expected_output(&plan, expected)
        };

        let mut out_size = 0u64;
        let (output_path, original_trashed, trash_warning) =
            fs_safe::finalize_media_output_cancelable(
                &temp,
                &req.source,
                &final_target,
                req.replace_original,
                cancel,
                |p| {
                    let probed = self.verify_output(p, &expected_out, cancel)?;
                    out_size = probed.size_bytes;
                    Ok(())
                },
            )
            .map_err(|e| {
                if e == "Canceled." {
                    MediaError::Canceled
                } else {
                    MediaError::Failed(e)
                }
            })?;

        Ok(FixOutcome {
            output_path,
            output_size_bytes: out_size,
            original_trashed,
            trash_warning,
        })
    }
}

pub fn mean_luma(img: &ThumbnailImage) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for px in img.rgba.as_chunks::<4>().0.iter().step_by(16) {
        sum += 0.299 * px[0] as f64 + 0.587 * px[1] as f64 + 0.114 * px[2] as f64;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

fn decode_ppm(bytes: &[u8]) -> Option<ThumbnailImage> {
    if !bytes.starts_with(b"P6") || !bytes.get(2).is_some_and(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let mut pos = 2usize;
    let next_int = |pos: &mut usize| -> Option<usize> {
        loop {
            let b = *bytes.get(*pos)?;
            if b.is_ascii_whitespace() {
                *pos += 1;
            } else if b == b'#' {
                *pos += 1;
                while let Some(&c) = bytes.get(*pos) {
                    *pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
        let start = *pos;
        while let Some(&c) = bytes.get(*pos) {
            if c.is_ascii_digit() {
                *pos += 1;
            } else {
                break;
            }
        }
        if *pos == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*pos])
            .ok()?
            .parse::<usize>()
            .ok()
    };
    let width = next_int(&mut pos)?;
    let height = next_int(&mut pos)?;
    let maxval = next_int(&mut pos)?;
    if !matches!(maxval, 255 | 65535) || width == 0 || height == 0 || width > 4096 || height > 4096
    {
        return None;
    }
    if !bytes.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
        return None;
    }
    pos += 1;
    let bpp = if maxval == 255 { 3usize } else { 6usize };
    let rgb_len = width.checked_mul(height)?.checked_mul(bpp)?;
    let rem = bytes.get(pos..)?;
    if rem.len() < rgb_len {
        return None;
    }
    let mut rgba = Vec::with_capacity(width.checked_mul(height)?.checked_mul(4)?);
    if maxval == 255 {
        for px in rem[..rgb_len].as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    } else {
        for px in rem[..rgb_len].as_chunks::<6>().0 {
            rgba.extend_from_slice(&[px[0], px[2], px[4], 255]);
        }
    }
    Some(ThumbnailImage {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

fn is_cloud_placeholder(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        std::fs::symlink_metadata(crate::engine::extended_path(path)).is_ok_and(|m| {
            (m.file_attributes()
                & (FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
                != 0
        })
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

impl FfmpegBackend {
    pub fn extract_thumbnail(
        &self,
        path: &Path,
        duration_secs: Option<f64>,
    ) -> Option<ThumbnailImage> {
        if is_cloud_placeholder(path) {
            return None;
        }
        let duration = duration_secs.filter(|d| d.is_finite() && *d > 0.0);
        let seek = duration
            .filter(|d| *d > 2.0)
            .map(|d| (d * 0.1).clamp(1.0, 180.0))
            .unwrap_or(5.0);
        let first = run_ffmpeg_thumb(&self.paths.ffmpeg, path, seek, 160)
            .and_then(|b| decode_ppm(&b))
            .or_else(|| {
                (seek > 0.0)
                    .then(|| {
                        run_ffmpeg_thumb(&self.paths.ffmpeg, path, 0.0, 160)
                            .and_then(|b| decode_ppm(&b))
                    })
                    .flatten()
            })?;

        let mut best = first;
        let best_luma = mean_luma(&best);
        if best_luma < 20.0 {
            let retry_ts = duration
                .filter(|d| *d > 1.0)
                .map(|d| (d * 0.35).clamp(1.0, (d - 0.1).max(1.0)))
                .unwrap_or(20.0);
            if (retry_ts - seek).abs() > 0.25
                && let Some(img) = run_ffmpeg_thumb(&self.paths.ffmpeg, path, retry_ts, 160)
                    .and_then(|b| decode_ppm(&b))
                && mean_luma(&img) > best_luma
            {
                best = img;
            }
        }
        Some(best)
    }

    pub fn extract_preview_frames(
        &self,
        path: &Path,
        duration_secs: Option<f64>,
    ) -> (Vec<ThumbnailImage>, usize) {
        if is_cloud_placeholder(path) {
            return (Vec::new(), 0);
        }
        let duration = duration_secs
            .filter(|d| d.is_finite() && *d > 0.0)
            .or_else(|| self.probe(path).ok().and_then(|p| p.duration_secs));
        let timestamps: [f64; 5] = if let Some(d) = duration.filter(|d| d.is_finite() && *d > 1.0) {
            let hi = (d - 0.1).max(0.15);
            [
                (d * 0.10).clamp(0.15, hi),
                (d * 0.30).clamp(0.15, hi),
                (d * 0.50).clamp(0.15, hi),
                (d * 0.70).clamp(0.15, hi),
                (d * 0.90).clamp(0.15, hi),
            ]
        } else {
            [1.0, 5.0, 15.0, 45.0, 90.0]
        };

        let ffmpeg = &self.paths.ffmpeg;
        let mut slots: Vec<Option<ThumbnailImage>> = std::thread::scope(|s| {
            let handles: Vec<_> = timestamps
                .into_iter()
                .map(|ts| {
                    s.spawn(move || {
                        run_ffmpeg_thumb(ffmpeg, path, ts, 420).and_then(|b| decode_ppm(&b))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().ok().flatten())
                .collect()
        });
        let mut frames: Vec<ThumbnailImage> = slots.drain(..).flatten().collect();
        if frames.is_empty()
            && let Some(img) =
                run_ffmpeg_thumb(&self.paths.ffmpeg, path, 0.0, 420).and_then(|b| decode_ppm(&b))
        {
            frames.push(img);
        }
        if frames.is_empty() {
            return (frames, 0);
        }
        let best_idx = frames
            .iter()
            .position(|img| mean_luma(img) >= 12.0)
            .unwrap_or_else(|| {
                frames
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| {
                        mean_luma(a)
                            .partial_cmp(&mean_luma(b))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            });
        (frames, best_idx)
    }
}

fn run_ffmpeg_thumb(ffmpeg: &Path, path: &Path, seek_secs: f64, scale_w: u32) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-nostdin")
        .arg("-v")
        .arg("error")
        .arg("-protocol_whitelist")
        .arg(FFMPEG_PROTOCOL_WHITELIST)
        .arg("-format_whitelist")
        .arg(FFMPEG_INPUT_FORMAT_WHITELIST)
        .arg("-noaccurate_seek")
        .arg("-ss")
        .arg(format!("{seek_secs:.2}"))
        .arg("-i")
        .arg(ffmpeg_file_arg(path))
        .arg("-map")
        .arg("0:v:0")
        .arg("-an")
        .arg("-sn")
        .arg("-dn")
        .arg("-threads")
        .arg("1")
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(format!(
            "scale={scale_w}:-1:flags=fast_bilinear:force_original_aspect_ratio=decrease"
        ))
        .arg("-pix_fmt")
        .arg("rgb24")
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("ppm")
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn().ok()?;
    #[cfg(windows)]
    let job = super::process::JobGuard::create();
    #[cfg(windows)]
    if let Some(j) = &job {
        j.assign(&child);
    }
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;

    let out_handle = std::thread::spawn(move || {
        let mut r = stdout;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut overflow = false;
        const MAX_STDOUT: usize = 2 * 1024 * 1024;
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if !overflow {
                        if buf.len() + n <= MAX_STDOUT {
                            buf.extend_from_slice(&chunk[..n]);
                        } else {
                            overflow = true;
                        }
                    }
                }
            }
        }
        if overflow { None } else { Some(buf) }
    });
    let err_handle = std::thread::spawn(move || {
        let mut r = stderr;
        let mut chunk = [0u8; 4096];
        let mut kept = 0usize;
        const MAX_STDERR: usize = 64 * 1024;
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => kept = (kept + n).min(MAX_STDERR),
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(8);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(windows)]
                    if let Some(j) = &job {
                        j.terminate();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = out_handle.join().ok().flatten();
    let _ = err_handle.join();
    if ok {
        bytes.filter(|b| !b.is_empty())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_files_get_plain_words_without_the_path() {
        let damaged = "file:C:\\Videos\\a.mp4: Invalid data found when processing input";
        assert_eq!(cannot_open_message(damaged), super::super::CANNOT_OPEN);
        let gone = "file:C:\\Videos\\a.mp4: No such file or directory";
        assert_eq!(cannot_open_message(gone), "This file was moved or deleted.");
    }
    use crate::media::install::discover_ffmpeg;
    use std::path::PathBuf;

    #[test]
    fn file_arg_handles_japanese_colon_and_long_paths() {
        let jp = Path::new(r"C:\Videos\葬送のフリーレン 第01話.mkv");
        assert_eq!(
            ffmpeg_file_arg(jp).to_string_lossy(),
            r"file:C:\Videos\葬送のフリーレン 第01話.mkv"
        );
        let colon = Path::new(r"C:\Videos\Re:Zero - 01.mkv");
        assert!(
            ffmpeg_file_arg(colon)
                .to_string_lossy()
                .starts_with("file:")
        );

        #[cfg(windows)]
        {
            let long_dir = format!(r"C:\Videos\{}", "a".repeat(250));
            let long_path = PathBuf::from(long_dir).join("episode.mkv");
            let arg = ffmpeg_file_arg(&long_path).to_string_lossy().into_owned();
            assert!(arg.starts_with(r"file:\\?\"), "got: {arg}");
        }
    }

    fn make_synthetic_mkv(ffmpeg: &Path, dest: &Path, with_flac: bool) {
        let audio_codec = if with_flac { "flac" } else { "aac" };
        let args = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from("color=c=black:s=160x90:r=10:d=1.5"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from("sine=frequency=440:duration=1.5"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from("sine=frequency=880:duration=1.5"),
            OsString::from("-f"),
            OsString::from("srt"),
            OsString::from("-i"),
            ffmpeg_file_arg(&dest.with_extension("srt")),
            OsString::from("-map"),
            OsString::from("0:v"),
            OsString::from("-map"),
            OsString::from("1:a"),
            OsString::from("-map"),
            OsString::from("2:a"),
            OsString::from("-map"),
            OsString::from("3:s"),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-c:a"),
            OsString::from(audio_codec),
            OsString::from("-c:s"),
            OsString::from("ass"),
            OsString::from("-metadata:s:a:0"),
            OsString::from("language=jpn"),
            OsString::from("-metadata:s:a:1"),
            OsString::from("language=eng"),
            OsString::from("-f"),
            OsString::from("matroska"),
            ffmpeg_file_arg(dest),
        ];
        std::fs::write(
            crate::engine::extended_path(&dest.with_extension("srt")),
            "1\n00:00:00,000 --> 00:00:01,000\nHello world\n",
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let out = run_command_cancelable(ffmpeg, &args, &cancel, None).unwrap();
        assert!(out.success, "synthetic mkv failed: {}", out.stderr);
    }

    #[test]
    fn real_ffmpeg_japanese_dual_audio_flac_and_long_path() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-ff-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Japanese filename + dual audio (FLAC) + ASS subtitle -> MP4.
        let jp_src = root.join("葬送のフリーレン 第01話.mkv");
        make_synthetic_mkv(&paths.ffmpeg, &jp_src, true);
        let probe = backend.probe(&jp_src).unwrap();
        assert_eq!(probe.count(StreamKind::Audio), 2);
        assert_eq!(probe.count(StreamKind::Subtitle), 1);

        let plan = compat::plan_remux(&probe, TargetContainer::Mp4, &jp_src, false);
        assert!(!plan.blocked);
        assert!(
            plan.advisories
                .iter()
                .any(|a| a.message.contains("Lossless audio") && a.message.contains("players"))
        );

        let cancel = AtomicBool::new(false);
        let outcome = backend
            .remux(
                &RemuxRequest {
                    source: jp_src.clone(),
                    plan,
                    replace_original: false,
                    expected_duration_secs: probe.duration_secs,
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert!(jp_src.exists(), "original must be kept by default");
        assert!(outcome.output_path.exists());
        let out_probe = backend.probe(&outcome.output_path).unwrap();
        assert_eq!(
            out_probe.count(StreamKind::Audio),
            2,
            "both audio tracks kept"
        );
        assert_eq!(out_probe.mp4_faststart, Some(true));
        assert!(
            out_probe
                .streams
                .iter()
                .any(|s| s.kind == StreamKind::Subtitle && s.codec == "mov_text")
        );

        // 2. Quick & Deep scan on the output MP4.
        let quick = backend
            .scan(&outcome.output_path, ScanMode::Quick, &cancel, &mut |_| {})
            .unwrap();
        assert!(!quick.has_errors());
        let deep = backend
            .scan(&outcome.output_path, ScanMode::Deep, &cancel, &mut |_| {})
            .unwrap();
        assert_eq!(deep.decode_error_count, 0);

        // 3. Long path (>260 chars on Windows) probe + remux.
        #[cfg(windows)]
        {
            let seg = "long_folder_segment_1234567890";
            let mut deep_dir = root.clone();
            while deep_dir.as_os_str().to_string_lossy().len() < 265 {
                deep_dir = deep_dir.join(seg);
            }
            std::fs::create_dir_all(crate::engine::extended_path(&deep_dir)).unwrap();
            let long_src = deep_dir.join("ep01.mkv");
            make_synthetic_mkv(&paths.ffmpeg, &long_src, false);
            let long_probe = backend.probe(&long_src).unwrap();
            let long_plan = compat::plan_remux(&long_probe, TargetContainer::Mp4, &long_src, false);
            let long_out = backend
                .remux(
                    &RemuxRequest {
                        source: long_src,
                        plan: long_plan,
                        replace_original: false,
                        expected_duration_secs: long_probe.duration_secs,
                    },
                    &cancel,
                    &mut |_| {},
                )
                .unwrap();
            assert!(crate::engine::extended_path(&long_out.output_path).exists());
        }

        // 4. MP4 faststart detection & Fix (create non-faststart MP4 without +faststart).
        let bad_mp4 = root.join("end_moov.mp4");
        let gen_bad = vec![
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-i"),
            ffmpeg_file_arg(&outcome.output_path),
            OsString::from("-map"),
            OsString::from("0"),
            OsString::from("-c"),
            OsString::from("copy"),
            OsString::from("-strict"),
            OsString::from("-2"),
            ffmpeg_file_arg(&bad_mp4),
        ];
        assert!(
            run_command_cancelable(&paths.ffmpeg, &gen_bad, &cancel, None)
                .unwrap()
                .success
        );
        assert_eq!(check_mp4_faststart(&bad_mp4), Some(false));
        let bad_scan = backend
            .scan(&bad_mp4, ScanMode::Quick, &cancel, &mut |_| {})
            .unwrap();
        assert!(bad_scan.can_be_fixed());
        assert!(
            !bad_scan.has_fixable_issues(),
            "every phone saves videos like this"
        );
        let fixed = backend
            .fix(
                &FixRequest {
                    source: bad_mp4.clone(),
                    replace_original: false,
                    expected_duration_secs: bad_scan.probe.duration_secs,
                },
                &cancel,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(check_mp4_faststart(&fixed.output_path), Some(true));
        assert!(bad_mp4.exists());

        let _ = std::fs::remove_dir_all(crate::engine::extended_path(&root));
    }

    #[test]
    fn real_ffmpeg_cancel_leaves_no_temp_files() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-cancel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("sample.mkv");
        make_synthetic_mkv(&paths.ffmpeg, &src, false);
        let probe = backend.probe(&src).unwrap();
        let plan = compat::plan_remux(&probe, TargetContainer::Mp4, &src, false);

        let cancel = AtomicBool::new(true);
        let res = backend.remux(
            &RemuxRequest {
                source: src.clone(),
                plan,
                replace_original: false,
                expected_duration_secs: probe.duration_secs,
            },
            &cancel,
            &mut |_| {},
        );
        assert!(matches!(res, Err(MediaError::Canceled)));
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".ars-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp file leaked on cancel");
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn faststart_box_walk_handles_u64_max_without_panicking() {
        let root = std::env::temp_dir().join(format!("ars-box-ovf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let bad = root.join("overflow.mp4");
        let mut bytes = Vec::new();
        // ftyp box (size=12), then box with size32=1 and extended 64-bit size=u64::MAX.
        bytes.extend_from_slice(&12u32.to_be_bytes());
        bytes.extend_from_slice(b"ftyp");
        bytes.extend_from_slice(b"isom");
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"free");
        bytes.extend_from_slice(&u64::MAX.to_be_bytes());
        std::fs::write(&bad, bytes).unwrap();
        assert_eq!(check_mp4_faststart(&bad), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_output_rejects_missing_tracks_and_truncation() {
        let base = MediaProbe {
            path: PathBuf::from("out.mp4"),
            format_name: "mov,mp4".into(),
            duration_secs: Some(600.0),
            size_bytes: 1_000_000,
            start_time_secs: Some(0.0),
            mp4_faststart: Some(true),
            streams: vec![
                StreamInfo {
                    index: 0,
                    kind: StreamKind::Video,
                    codec: "h264".into(),
                    language: None,
                    title: None,
                    width: Some(1920),
                    height: Some(1080),
                    channels: None,
                    is_attached_pic: false,
                    is_default: true,
                    is_forced: false,
                },
                StreamInfo {
                    index: 1,
                    kind: StreamKind::Audio,
                    codec: "aac".into(),
                    language: Some("eng".into()),
                    title: None,
                    width: None,
                    height: None,
                    channels: Some(2),
                    is_attached_pic: false,
                    is_default: true,
                    is_forced: false,
                },
            ],
        };
        let ok_exp = ExpectedOutput {
            duration_secs: Some(600.0),
            min_video: 1,
            min_audio: 1,
            min_subtitles: 0,
            raw_video_ok: false,
            min_size_if_no_duration: None,
        };
        assert!(FfmpegBackend::check_probe_against_expected(&base, 1_000_000, &ok_exp).is_ok());

        let missing_sub = ExpectedOutput {
            min_subtitles: 1,
            ..ok_exp
        };
        assert!(
            FfmpegBackend::check_probe_against_expected(&base, 1_000_000, &missing_sub).is_err()
        );

        let mut truncated = MediaProbe {
            duration_secs: Some(590.0), // 1.67% short > 0.5% allowed
            path: base.path.clone(),
            format_name: base.format_name.clone(),
            size_bytes: base.size_bytes,
            start_time_secs: base.start_time_secs,
            mp4_faststart: base.mp4_faststart,
            streams: base.streams.clone(),
        };
        assert!(
            FfmpegBackend::check_probe_against_expected(&truncated, 1_000_000, &ok_exp).is_err()
        );

        truncated.duration_secs = None;
        assert!(
            FfmpegBackend::check_probe_against_expected(&truncated, 1_000_000, &ok_exp).is_err()
        );
    }

    #[test]
    fn decode_ppm_parses_binary_p6_and_rejects_malformed() {
        let mut ppm = b"P6\n# generated\n2 1\n255\n".to_vec();
        ppm.extend_from_slice(&[255, 0, 0, 0, 128, 255]);
        let img = decode_ppm(&ppm).expect("valid P6 PPM should decode");
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.rgba, vec![255, 0, 0, 255, 0, 128, 255, 255]);

        let mut ppm16 = b"P6\n1 1\n65535\n".to_vec();
        ppm16.extend_from_slice(&[0xAB, 0x11, 0xCD, 0x22, 0xEF, 0x33]);
        let img16 = decode_ppm(&ppm16).expect("valid 16-bit P6 PPM should decode");
        assert_eq!((img16.width, img16.height), (1, 1));
        assert_eq!(img16.rgba, vec![0xAB, 0xCD, 0xEF, 255]);

        assert!(decode_ppm(b"P5\n1 1\n255\n\x00").is_none());
        assert!(decode_ppm(b"P6\n2 1\n255\n\x01\x02\x03").is_none());
        assert!(decode_ppm(b"P6\n1 1\n65535\n\x00\x00\x00").is_none());
        assert!(decode_ppm(b"P6\n1 1\n100\n\x00\x00\x00").is_none());
        assert!(decode_ppm(b"P6\n1 1\n0\n\x00\x00\x00").is_none());
        assert!(decode_ppm(b"P6\n0 1\n255\n").is_none());
    }

    #[test]
    fn extract_thumbnail_handles_10bit_mkv() {
        let Some(paths) = discover_ffmpeg(Path::new(".")) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-10bit-thumb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mkv = root.join("tenbit.mkv");
        let status = std::process::Command::new(&paths.ffmpeg)
            .args([
                "-nostdin",
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x180:rate=24",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p10le",
            ])
            .arg(&mkv)
            .status()
            .expect("ffmpeg should run");
        assert!(status.success(), "failed to create 10-bit MKV fixture");

        let backend = FfmpegBackend::new(paths);
        let thumb = backend
            .extract_thumbnail(&mkv, Some(1.0))
            .expect("10-bit MKV thumbnail should decode");
        assert!(thumb.width > 0 && thumb.height > 0);
        let (frames, _) = backend.extract_preview_frames(&mkv, Some(1.0));
        assert!(
            !frames.is_empty(),
            "10-bit MKV preview frames should decode"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn run_ff(paths: &FfmpegPaths, dir: &Path, args: &[&str]) {
        let status = std::process::Command::new(&paths.ffmpeg)
            .current_dir(dir)
            .args(["-nostdin", "-y", "-v", "error"])
            .args(args)
            .status()
            .expect("ffmpeg should run");
        assert!(status.success(), "ffmpeg failed: {args:?}");
    }

    const PICTURE: [&str; 4] = ["-f", "lavfi", "-i", "testsrc2=s=160x120:r=25:d=4"];
    const SOUND: [&str; 4] = ["-f", "lavfi", "-i", "sine=d=4:sample_rate=48000"];

    fn convert(
        backend: &FfmpegBackend,
        source: &Path,
        target: TargetContainer,
    ) -> Result<MediaProbe, String> {
        let probe = backend.probe(source).unwrap();
        let plan = compat::plan_remux(&probe, target, source, false);
        assert!(!plan.blocked, "{:?}", plan.advisories);
        let out = backend
            .remux(
                &RemuxRequest {
                    source: source.to_path_buf(),
                    plan,
                    replace_original: false,
                    expected_duration_secs: probe.duration_secs,
                },
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .map_err(|e| e.message().to_owned())?;
        Ok(backend.probe(&out.output_path).unwrap())
    }

    #[test]
    fn real_ffmpeg_converts_everyday_files_that_used_to_fail() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-everyday-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ff = |args: &[&str]| run_ff(&paths, &root, args);
        let av = |rest: &[&str]| {
            let mut args = Vec::new();
            args.extend(PICTURE);
            args.extend(SOUND);
            args.extend(rest);
            ff(&args);
        };

        // MP4 with subtitles and a timecode track, as phones and cameras write it, to MKV.
        std::fs::write(
            root.join("s.srt"),
            "1\n00:00:00,500 --> 00:00:02,000\nHello\n",
        )
        .unwrap();
        av(&["-c:v", "mpeg4", "-c:a", "aac", "base.mp4"]);
        ff(&[
            "-i",
            "base.mp4",
            "-i",
            "s.srt",
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "-c:s",
            "mov_text",
            "-timecode",
            "01:00:00:00",
            "phone.mp4",
        ]);
        let phone = backend.probe(&root.join("phone.mp4")).unwrap();
        assert!(phone.streams.iter().any(|s| s.codec == "tmcd"));
        let mkv = convert(&backend, &phone.path, TargetContainer::Mkv).unwrap();
        assert_eq!(mkv.count(StreamKind::Subtitle), 1);

        // AVI and MPG with B-frames leave out timestamps that MKV needs.
        av(&["-c:v", "mpeg4", "-bf", "2", "-c:a", "libmp3lame", "old.avi"]);
        convert(&backend, &root.join("old.avi"), TargetContainer::Mkv).unwrap();
        av(&["-c:v", "mpeg2video", "-bf", "2", "-c:a", "mp2", "dvd.mpg"]);
        convert(&backend, &root.join("dvd.mpg"), TargetContainer::Mkv).unwrap();

        // H.264 out of MKV needs rewriting before AVI can hold it.
        av(&[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "web.mkv",
        ]);
        let avi = convert(&backend, &root.join("web.mkv"), TargetContainer::Avi).unwrap();
        assert_eq!(avi.streams[0].codec, "h264");

        // A format Ars does not write keeps its content honest: MKV inside, .mkv outside.
        av(&["-c:v", "mpeg2video", "-c:a", "ac3", "-f", "vob", "disc.vob"]);
        let fixed = backend
            .fix(
                &FixRequest {
                    source: root.join("disc.vob"),
                    replace_original: false,
                    expected_duration_secs: None,
                },
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(fixed.output_path, root.join("disc.mkv"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn real_ffmpeg_unplayable_output_never_passes_the_check() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-unplayable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut args = Vec::new();
        args.extend(PICTURE);
        args.extend([
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=none",
            "in.mkv",
        ]);
        run_ff(&paths, &root, &args);
        // FFmpeg reports success here, and the length and track count both look right.
        run_ff(&paths, &root, &["-i", "in.mkv", "-c", "copy", "out.avi"]);
        let source = backend.probe(&root.join("in.mkv")).unwrap();
        let plan = compat::plan_remux(&source, TargetContainer::Mkv, &source.path, false);
        let expected = expected_output(&plan, source.duration_secs);
        let checked =
            backend.verify_output(&root.join("out.avi"), &expected, &AtomicBool::new(false));
        assert!(checked.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn progress_gives_the_time_left() {
        let mut reader = ProgressReader::new("Converting", Some(600.));
        assert!(reader.read("speed=N/A").is_none());
        let first = reader.read("out_time_us=60000000").unwrap();
        assert_eq!(first.secs_left, None);
        assert_eq!(first.fraction, Some(0.1));
        // FFmpeg writes high speeds in this form.
        assert!(reader.read("speed=1.5e+01x").is_none());
        let next = reader.read("out_time_us=300000000").unwrap();
        assert_eq!(next.secs_left, Some(20.));
        assert!(next.status.starts_with("Converting ("));
        assert!(reader.read("speed=0x").is_none());
        assert!(reader.read("out_time_us=300000000").unwrap().secs_left == Some(20.));
        let mut unknown = ProgressReader::new("Converting", None);
        unknown.read("speed=2x");
        assert_eq!(unknown.read("out_time_us=1000000").unwrap().secs_left, None);
        // Without a length, how much is written says how far it is.
        let mut by_size = ProgressReader::new("Converting", None).or_by_size(1000);
        assert_eq!(by_size.read("total_size=250").unwrap().fraction, Some(0.25));
        assert!(by_size.read("total_size=N/A").is_none());
        assert!(by_size.read("out_time_us=1000000").is_none());
        let mut both = ProgressReader::new("Converting", Some(10.)).or_by_size(1000);
        assert!(both.read("total_size=250").is_none());
        assert_eq!(
            both.read("out_time_us=1000000").unwrap().fraction,
            Some(0.1)
        );
    }

    #[test]
    fn real_ffmpeg_healthy_files_are_never_reported_and_fixed_ones_stay_fixed() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-healthy-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        let make = |name: &str, options: &[&str]| {
            let source = [
                "-nostdin",
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=3:size=320x180:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=3:sample_rate=48000",
            ];
            let mut args: Vec<OsString> =
                source.iter().chain(options).map(OsString::from).collect();
            let file = root.join(name);
            args.push(ffmpeg_file_arg(&file));
            let out = run_command_cancelable(&paths.ffmpeg, &args, &cancel, None).unwrap();
            assert!(out.success, "{name}: {}", out.stderr);
            file
        };
        let scan = |file: &Path| {
            backend
                .scan(file, ScanMode::Quick, &cancel, &mut |_| {})
                .unwrap()
        };
        let h264 = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"];
        let mpeg2 = ["-c:v", "mpeg2video", "-c:a", "mp2"];
        for (name, options) in [
            ("a.mkv", &h264[..]),
            ("a.mp4", &h264[..]),
            ("a.mov", &h264[..]),
            ("a.flv", &h264[..]),
            ("a.ts", &h264[..]),
            ("a.m2ts", &h264[..]),
            ("a.mpg", &mpeg2[..]),
            ("a.avi", &["-c:v", "mpeg4", "-c:a", "mp3"][..]),
            ("a.wmv", &["-c:v", "wmv2", "-c:a", "wmav2"][..]),
        ] {
            let report = scan(&make(name, options));
            assert!(!report.has_fixable_issues(), "{name}: {:?}", report.issues);
        }

        let fix = |file: &Path| {
            let request = FixRequest {
                source: file.to_path_buf(),
                replace_original: false,
                expected_duration_secs: None,
            };
            backend
                .fix(&request, &cancel, &mut |_| {})
                .unwrap()
                .output_path
        };
        let copied = |from: &str, to: &str, options: &[&str]| {
            let mut args: Vec<OsString> = ["-nostdin", "-y", "-v", "error", "-i"]
                .map(OsString::from)
                .into();
            args.push(ffmpeg_file_arg(&root.join(from)));
            args.extend(["-c", "copy"].iter().chain(options).map(OsString::from));
            args.push(ffmpeg_file_arg(&root.join(to)));
            let out = run_command_cancelable(&paths.ffmpeg, &args, &cancel, None).unwrap();
            assert!(out.success, "{to}: {}", out.stderr);
            root.join(to)
        };
        let late = copied("a.mkv", "late.mkv", &["-output_ts_offset", "5"]);
        let report = scan(&late);
        assert!(report.has_fixable_issues(), "{:?}", report.issues);
        assert!(!scan(&fix(&late)).has_fixable_issues());

        // A download that only calls itself an MP4.
        let named = copied("a.ts", "named.mp4", &["-f", "mpegts"]);
        assert!(scan(&named).has_fixable_issues());
        assert!(!scan(&fix(&named)).has_fixable_issues());

        // AVI cannot hold what is really inside, so it is saved as what it is.
        make(
            "vp9.webm",
            &["-c:v", "libvpx-vp9", "-cpu-used", "8", "-c:a", "libopus"],
        );
        let wrong = copied("vp9.webm", "wrong.avi", &["-f", "matroska"]);
        let fixed = fix(&wrong);
        assert_eq!(fixed.extension().unwrap(), "mkv");
        assert!(!scan(&fixed).has_fixable_issues());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn timing_lines_are_known_in_every_ffmpeg_version() {
        for line in [
            "[null @ 0x1] Application provided invalid, non monotonically increasing dts to muxer in stream 0: 50 >= 50",
            "[null @ 0x1] Non-monotonic DTS; previous: 50, current: 40; changing to 51.",
            "[null @ 0x1] Non-monotonous DTS in output stream 0:0; previous: 50, current: 40",
        ] {
            assert!(is_timing_error(line), "{line}");
        }
        assert!(!is_timing_error(
            "[h264 @ 0x1] error while decoding MB 12 7, bytestream -5"
        ));
    }

    #[test]
    fn real_ffmpeg_deep_scan_finds_uneven_timing_and_fix_removes_it() {
        let Some(paths) = discover_ffmpeg(&crate::engine::data_dir()) else {
            return;
        };
        let backend = FfmpegBackend::new(paths.clone());
        let root = std::env::temp_dir().join(format!("ars-timing-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        let make = |options: &[&str], name: &str| {
            let args: Vec<&str> = PICTURE
                .iter()
                .chain(&SOUND)
                .chain(&["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                .chain(options)
                .chain(&[name])
                .copied()
                .collect();
            run_ff(&paths, &root, &args);
        };
        let scan = |name: &str| {
            backend
                .scan(&root.join(name), ScanMode::Deep, &cancel, &mut |_| {})
                .unwrap()
        };
        let fix = |name: &str| {
            let request = FixRequest {
                source: root.join(name),
                replace_original: false,
                expected_duration_secs: None,
            };
            let out = backend.fix(&request, &cancel, &mut |_| {}).unwrap();
            let file = out.output_path.file_name().unwrap();
            file.to_str().unwrap().to_owned()
        };
        let times = |name: &str| {
            let mut args: Vec<OsString> = [
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "packet=pts_time",
                "-of",
                "csv=p=0",
            ]
            .map(OsString::from)
            .into();
            args.push(ffmpeg_file_arg(&root.join(name)));
            run_command_cancelable(&paths.ffprobe, &args, &cancel, None)
                .unwrap()
                .stdout_lines
        };

        // Healthy, but the frames are not evenly spaced, like a video from a phone. The sound in
        // the second one has frames shorter than MKV can tell apart.
        make(
            &[
                "-vf",
                "settb=1/90000,setpts='PTS+(0.012*sin(N*1.7)+0.010*sin(N*0.9))/TB'",
                "-fps_mode",
                "passthrough",
                "-enc_time_base:v",
                "1/90000",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ],
            "phone.mp4",
        );
        make(&["-c:a", "truehd", "-strict", "-2"], "short.mkv");
        for name in ["phone.mp4", "short.mkv"] {
            let report = scan(name);
            assert!(report.issues.is_empty(), "{name}: {:?}", report.issues);
        }

        // One second in, the picture's times jump back for a while.
        make(&["-bf", "0", "-c:a", "aac"], "good.mkv");
        run_ff(
            &paths,
            &root,
            &[
                "-i",
                "good.mkv",
                "-c",
                "copy",
                "-bsf:v",
                "setts=ts='if(between(N,25,50),PTS-400,PTS)'",
                "jump.mkv",
            ],
        );
        // Two recordings in one file.
        make(&["-c:a", "aac"], "part.ts");
        let part = std::fs::read(root.join("part.ts")).unwrap();
        std::fs::write(root.join("joined.ts"), [&part[..], &part[..]].concat()).unwrap();
        for name in ["jump.mkv", "joined.ts"] {
            let report = scan(name);
            assert!(report.has_fixable_issues(), "{name}: {:?}", report.issues);
            assert!(
                report.issues.iter().all(|issue| issue.fixable),
                "{name}: {:?}",
                report.issues
            );
            let after = scan(&fix(name));
            assert!(after.issues.is_empty(), "{name}: {:?}", after.issues);
        }
        // Every frame is back where it was, and a healthy file keeps its timing.
        run_ff(
            &paths,
            &root,
            &["-i", "good.mkv", "-c", "copy", "plain.mkv"],
        );
        let plain = times("plain.mkv");
        assert_eq!(plain.len(), 100);
        assert_ne!(times("jump.mkv"), times("good.mkv"));
        assert_eq!(times("jump (fixed).mkv"), plain);
        assert_eq!(times(&fix("good.mkv")), plain);
        let _ = std::fs::remove_dir_all(&root);
    }
}
