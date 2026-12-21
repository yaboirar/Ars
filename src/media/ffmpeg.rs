use super::compat;
use super::fs_safe;
use super::install::FfmpegPaths;
use super::process::{ProcessError, run_command_cancelable, run_command_cancelable_ex};
use super::{
    FixOutcome, FixRequest, IssueSeverity, JobProgress, MediaBackend, MediaError, MediaProbe,
    RemuxOutcome, RemuxRequest, ScanIssue, ScanMode, ScanReport, StreamAction, StreamInfo,
    StreamKind, TargetContainer, ThumbnailImage, format_duration,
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
    pub min_size_if_no_duration: Option<u64>,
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

pub(super) fn map_proc_err(err: ProcessError) -> MediaError {
    match err {
        ProcessError::Canceled => MediaError::Canceled,
        ProcessError::Io(m) => MediaError::Failed(m),
    }
}

pub(super) fn summarize_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("FFmpeg returned an error.")
        .to_owned()
}

fn classify_decode_error(line: &str) -> (bool, String) {
    let lower = line.to_ascii_lowercase();
    if lower.contains("timestamp")
        || lower.contains("non-monotonous dts")
        || lower.contains("pts")
        || lower.contains("moov")
        || lower.contains("seek")
    {
        (true, line.trim().to_owned())
    } else {
        (false, line.trim().to_owned())
    }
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
        let got_video = probe
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Video && !s.is_attached_pic)
            .count();
        let got_audio = probe
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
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
        .map_err(map_proc_err)?;
        if !out.success {
            return Err(MediaError::Failed(format!(
                "Could not read media info: {}",
                summarize_stderr(&out.stderr)
            )));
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
                StreamInfo {
                    index: s.index,
                    kind,
                    codec: s.codec_name,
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

        Ok(MediaProbe {
            path: path.to_path_buf(),
            format_name: format
                .as_ref()
                .map(|f| f.format_name.clone())
                .unwrap_or_default(),
            duration_secs: format
                .as_ref()
                .and_then(|f| f.duration.as_deref())
                .and_then(|d| d.parse::<f64>().ok()),
            size_bytes: format
                .as_ref()
                .and_then(|f| f.size.as_deref())
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&sz| sz > 0)
                .unwrap_or(disk_size),
            start_time_secs: format
                .as_ref()
                .and_then(|f| f.start_time.as_deref())
                .and_then(|s| s.parse::<f64>().ok()),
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
                "This file cannot be remuxed to the selected container without re-encoding.".into(),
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
        ];
        push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&req.source));
        args.push(OsString::from("-map"));
        args.push(OsString::from("0"));

        let mut has_convert_sub: Option<&'static str> = None;
        let mut has_experimental_mp4_audio = false;
        let mut drop_attachments = false;
        let mut drop_data = false;

        for (stream, action) in &req.plan.stream_actions {
            match action {
                StreamAction::Drop => {
                    if stream.kind == StreamKind::Attachment {
                        drop_attachments = true;
                    } else if stream.kind == StreamKind::Data {
                        drop_data = true;
                    } else {
                        args.push(OsString::from("-map"));
                        args.push(OsString::from(format!("-0:{}", stream.index)));
                    }
                }
                StreamAction::ConvertSubtitle(codec) => {
                    has_convert_sub = Some(*codec);
                }
                StreamAction::Copy => {
                    let lc = stream.codec.to_ascii_lowercase();
                    if stream.kind == StreamKind::Audio
                        && matches!(
                            req.plan.target,
                            TargetContainer::Mp4
                                | TargetContainer::Mov
                                | TargetContainer::M4v
                                | TargetContainer::ThreeGp
                        )
                        && matches!(lc.as_str(), "flac" | "opus")
                    {
                        has_experimental_mp4_audio = true;
                    }
                }
            }
        }
        if drop_attachments {
            args.push(OsString::from("-map"));
            args.push(OsString::from("-0:t?"));
        }
        if drop_data {
            args.push(OsString::from("-map"));
            args.push(OsString::from("-0:d?"));
        }

        args.push(OsString::from("-c"));
        args.push(OsString::from("copy"));
        if let Some(sub_codec) = has_convert_sub {
            args.push(OsString::from("-c:s"));
            args.push(OsString::from(sub_codec));
        }
        if matches!(
            req.plan.target,
            TargetContainer::Mp4
                | TargetContainer::Mov
                | TargetContainer::M4v
                | TargetContainer::ThreeGp
        ) {
            args.push(OsString::from("-movflags"));
            args.push(OsString::from("+faststart"));
            if has_experimental_mp4_audio {
                args.push(OsString::from("-strict"));
                args.push(OsString::from("-2"));
            }
        }
        args.push(OsString::from("-f"));
        args.push(OsString::from(req.plan.target.ffmpeg_muxer()));
        args.push(ffmpeg_file_arg(&temp));

        on_progress(JobProgress {
            fraction: Some(0.0),
            speed: None,
            status: "Remuxing…".into(),
        });

        let expected = req.expected_duration_secs;
        let mut last_speed: Option<String> = None;
        let mut cb = |line: &str| {
            if let Some(spd) = line.strip_prefix("speed=") {
                let s = spd.trim();
                if !s.is_empty() && s != "N/A" {
                    last_speed = Some(s.to_owned());
                }
            } else if let Some(t) = parse_progress_secs(line) {
                let frac = expected
                    .filter(|d| *d > 0.1)
                    .map(|d| (t / d).clamp(0.0, 0.99) as f32);
                on_progress(JobProgress {
                    fraction: frac,
                    speed: last_speed.clone(),
                    status: format!("Remuxing ({})", format_duration(t)),
                });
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
            return Err(MediaError::Failed(summarize_stderr(&out.stderr)));
        }

        on_progress(JobProgress {
            fraction: Some(0.99),
            speed: last_speed,
            status: "Verifying output…".into(),
        });

        let mut exp_video = 0usize;
        let mut exp_audio = 0usize;
        let mut exp_subs = 0usize;
        for (stream, action) in &req.plan.stream_actions {
            if *action != StreamAction::Drop {
                match stream.kind {
                    StreamKind::Video if !stream.is_attached_pic => exp_video += 1,
                    StreamKind::Audio => exp_audio += 1,
                    StreamKind::Subtitle => exp_subs += 1,
                    _ => {}
                }
            }
        }
        let expected_out = ExpectedOutput {
            duration_secs: expected,
            min_video: exp_video,
            min_audio: exp_audio,
            min_subtitles: exp_subs,
            min_size_if_no_duration: None,
        };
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
            speed: None,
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
            issues.push(ScanIssue {
                severity: IssueSeverity::Warning,
                message:
                    "Jumping ahead in this video may lag or pause. Fix makes it skip smoothly."
                        .into(),
                fixable: true,
                timestamp_secs: None,
            });
        }
        if let Some(st) = probe.start_time_secs
            && (st < -0.5 || st > 1.0)
        {
            issues.push(ScanIssue {
                severity: IssueSeverity::Warning,
                message: "The picture and sound are out of sync. Fix lines them back up.".into(),
                fixable: true,
                timestamp_secs: Some(st),
            });
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            let fmt_l = probe.format_name.to_ascii_lowercase();
            let mismatch = (ext_l == "mp4" && fmt_l.contains("matroska"))
                || (ext_l == "mkv" && fmt_l.contains("mov,mp4"))
                || (ext_l == "avi" && (fmt_l.contains("matroska") || fmt_l.contains("mov,mp4")));
            if mismatch {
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
        let mut sample_errors = Vec::new();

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
            args.push(OsString::from("-f"));
            args.push(OsString::from("null"));
            args.push(OsString::from("-"));
            let expected = probe.duration_secs;
            let mut last_speed: Option<String> = None;
            let mut cb = |line: &str| {
                if let Some(spd) = line.strip_prefix("speed=") {
                    let s = spd.trim();
                    if !s.is_empty() && s != "N/A" {
                        last_speed = Some(s.to_owned());
                    }
                } else if let Some(t) = parse_progress_secs(line) {
                    let frac = expected
                        .filter(|d| *d > 0.1)
                        .map(|d| (t / d).clamp(0.0, 0.99) as f32);
                    on_progress(JobProgress {
                        fraction: frac,
                        speed: last_speed.clone(),
                        status: format!("Deep scanning ({})", format_duration(t)),
                    });
                }
            };
            let mut fixable_ts = 0usize;
            let mut corrupt_frames = 0usize;
            let mut err_cb = |line: &str| {
                if line.trim().is_empty() {
                    return;
                }
                decode_error_count += 1;
                let (is_fixable, text) = classify_decode_error(line);
                if is_fixable {
                    fixable_ts += 1;
                } else {
                    corrupt_frames += 1;
                }
                if sample_errors.len() < 8 {
                    sample_errors.push(text);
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
            if fixable_ts > 0 {
                let message = if fixable_ts == 1 {
                    "Found 1 playback glitch that makes the video freeze or jump. Fix can clean it up.".into()
                } else {
                    format!(
                        "Found {fixable_ts} playback glitches that make the video freeze or jump. Fix can clean them up."
                    )
                };
                issues.push(ScanIssue {
                    severity: IssueSeverity::Warning,
                    message,
                    fixable: true,
                    timestamp_secs: None,
                });
            }
            if corrupt_frames > 0 {
                let message = if corrupt_frames == 1 {
                    "Found 1 broken spot in the video that cannot be saved. That moment may look glitchy.".into()
                } else {
                    format!(
                        "Found {corrupt_frames} broken spots in the video that cannot be saved. Those moments may look glitchy."
                    )
                };
                issues.push(ScanIssue {
                    severity: IssueSeverity::Error,
                    message,
                    fixable: false,
                    timestamp_secs: None,
                });
            }
            if !out.success && decode_error_count == 0 {
                issues.push(ScanIssue {
                    severity: IssueSeverity::Error,
                    message: format!(
                        "Deep scan stopped with an error: {}",
                        summarize_stderr(&out.stderr)
                    ),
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
            sample_errors,
        })
    }

    fn fix(
        &self,
        req: &FixRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(JobProgress),
    ) -> Result<FixOutcome, MediaError> {
        let probe = self.probe_with_cancel(&req.source, cancel)?;
        let ext = req
            .source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| "mkv".into());
        let target = match ext.as_str() {
            "mp4" => TargetContainer::Mp4,
            "m4v" => TargetContainer::M4v,
            "mov" => TargetContainer::Mov,
            "webm" => TargetContainer::WebM,
            "avi" => TargetContainer::Avi,
            "flv" => TargetContainer::Flv,
            "wmv" => TargetContainer::Wmv,
            "ts" | "mts" => TargetContainer::Ts,
            "m2ts" => TargetContainer::M2ts,
            "mpg" | "mpeg" => TargetContainer::Mpg,
            "ogv" => TargetContainer::Ogv,
            "3gp" => TargetContainer::ThreeGp,
            "mxf" => TargetContainer::Mxf,
            _ => TargetContainer::Mkv,
        };
        let parent = req
            .source
            .parent()
            .ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
        let source_size = std::fs::symlink_metadata(crate::engine::extended_path(&req.source))
            .map_err(|e| MediaError::Failed(e.to_string()))?
            .len();
        fs_safe::check_free_space(parent, fs_safe::required_space_for(source_size))
            .map_err(MediaError::Failed)?;

        let final_target = if req.replace_original {
            req.source.clone()
        } else {
            fs_safe::non_colliding_output_path(&req.source, target.ext(), "fixed")
                .map_err(MediaError::Failed)?
        };
        let temp =
            fs_safe::create_sibling_temp_path(parent, target.ext()).map_err(MediaError::Failed)?;

        let plan = compat::plan_remux(&probe, target, &req.source, req.replace_original);
        if plan.blocked {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(MediaError::Failed(
                "This file cannot be fixed without re-encoding.".into(),
            ));
        }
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
            OsString::from("+genpts+igndts"),
            OsString::from("-err_detect"),
            OsString::from("ignore_err"),
        ];
        push_input_whitelists(&mut args);
        args.push(OsString::from("-i"));
        args.push(ffmpeg_file_arg(&req.source));
        args.push(OsString::from("-map"));
        args.push(OsString::from("0"));
        let mut has_convert_sub: Option<&'static str> = None;
        let mut drop_attachments = false;
        let mut drop_data = false;
        for (s, a) in &plan.stream_actions {
            match a {
                StreamAction::Drop => {
                    if s.kind == StreamKind::Attachment {
                        drop_attachments = true;
                    } else if s.kind == StreamKind::Data {
                        drop_data = true;
                    } else {
                        args.push(OsString::from("-map"));
                        args.push(OsString::from(format!("-0:{}", s.index)));
                    }
                }
                StreamAction::ConvertSubtitle(codec) => {
                    has_convert_sub = Some(*codec);
                }
                StreamAction::Copy => {}
            }
        }
        if drop_attachments {
            args.push(OsString::from("-map"));
            args.push(OsString::from("-0:t?"));
        }
        if drop_data {
            args.push(OsString::from("-map"));
            args.push(OsString::from("-0:d?"));
        }
        args.push(OsString::from("-c"));
        args.push(OsString::from("copy"));
        if let Some(sub_codec) = has_convert_sub {
            args.push(OsString::from("-c:s"));
            args.push(OsString::from(sub_codec));
        }
        if matches!(
            target,
            TargetContainer::Mp4
                | TargetContainer::Mov
                | TargetContainer::M4v
                | TargetContainer::ThreeGp
        ) {
            args.push(OsString::from("-movflags"));
            args.push(OsString::from("+faststart"));
            if probe.streams.iter().any(|s| {
                s.kind == StreamKind::Audio
                    && matches!(s.codec.to_ascii_lowercase().as_str(), "flac" | "opus")
            }) {
                args.push(OsString::from("-strict"));
                args.push(OsString::from("-2"));
            }
        }
        args.push(OsString::from("-f"));
        args.push(OsString::from(target.ffmpeg_muxer()));
        args.push(ffmpeg_file_arg(&temp));

        let expected = req.expected_duration_secs.or(probe.duration_secs);
        let mut last_speed: Option<String> = None;
        let mut cb = |line: &str| {
            if let Some(spd) = line.strip_prefix("speed=") {
                let s = spd.trim();
                if !s.is_empty() && s != "N/A" {
                    last_speed = Some(s.to_owned());
                }
            } else if let Some(t) = parse_progress_secs(line) {
                let frac = expected
                    .filter(|d| *d > 0.1)
                    .map(|d| (t / d).clamp(0.0, 0.99) as f32);
                on_progress(JobProgress {
                    fraction: frac,
                    speed: last_speed.clone(),
                    status: format!("Fixing container ({})", format_duration(t)),
                });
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
            return Err(MediaError::Failed(summarize_stderr(&out.stderr)));
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(crate::engine::extended_path(&temp));
            return Err(MediaError::Canceled);
        }

        let mut exp_video = 0usize;
        let mut exp_audio = 0usize;
        let mut exp_subs = 0usize;
        for (stream, action) in &plan.stream_actions {
            if *action != StreamAction::Drop {
                match stream.kind {
                    StreamKind::Video if !stream.is_attached_pic => exp_video += 1,
                    StreamKind::Audio => exp_audio += 1,
                    StreamKind::Subtitle => exp_subs += 1,
                    _ => {}
                }
            }
        }
        let expected_out = ExpectedOutput {
            duration_secs: expected,
            min_video: exp_video,
            min_audio: exp_audio,
            min_subtitles: exp_subs,
            min_size_if_no_duration: if req.replace_original
                && expected.is_none()
                && source_size > 128 * 1024
            {
                Some(source_size / 2)
            } else {
                None
            },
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
        assert!(bad_scan.has_fixable_issues());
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
}
