//! CLI subcommands for media inspection, remuxing, compression, trimming, joining,
//! diagnosing/fixing, recovery, audio & subtitle track editing, and FFmpeg management.

use super::{
    CliError, ProgressLine, abs_path, cancel_flag, has_help_flag, print_json, relocate_output,
    split_flag, take_path, take_value, validate_output_target,
};
use crate::engine;
use crate::media::{
    self, AdvisorySeverity, FixRequest, IssueSeverity, MediaBackend, MediaProbe, RemuxRequest,
    ScanMode, StreamAction, StreamInfo, StreamKind, TargetContainer,
    compat::plan_remux,
    compress::{
        CompressPreset, CompressRequest, EncoderCaps, parse_target_size_bytes, plan_compress,
        probe_encoders,
    },
    ffmpeg::FfmpegBackend,
    install::{FfmpegPaths, discover_ffmpeg, download_ffmpeg},
    recover::{RecoveryMode, find_reference, inspect_broken, recover_video},
    tracks::{
        BatchTrackRules, ExternalSub, TrackEditPlan, TrackEntry, TrackFilter,
        apply_batch_rules_with_nearby, apply_tracks, extract_subtitles,
        find_matching_external_subs_in_list, is_subtitle_file, normalize_lang, track_label,
        tracks_from_probe,
    },
    trim::{
        CutAccuracy, CutMode, JoinRequest, TrimRequest, check_join_compat, format_timestamp,
        parse_timestamp, trim_output_ext, unique_output_path,
    },
};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn require_ffmpeg() -> Result<FfmpegPaths, CliError> {
    discover_ffmpeg(&engine::data_dir()).ok_or_else(|| {
        CliError::Failed(
            "FFmpeg was not found. Install ffmpeg on PATH or run 'ars ffmpeg install'.".into(),
        )
    })
}

fn parse_target_container(raw: &str) -> Option<TargetContainer> {
    match raw
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "mkv" | "matroska" => Some(TargetContainer::Mkv),
        "mp4" => Some(TargetContainer::Mp4),
        "mov" => Some(TargetContainer::Mov),
        "m4v" => Some(TargetContainer::M4v),
        "webm" => Some(TargetContainer::WebM),
        "avi" | "divx" => Some(TargetContainer::Avi),
        "flv" => Some(TargetContainer::Flv),
        "wmv" | "asf" => Some(TargetContainer::Wmv),
        "ts" | "mpegts" => Some(TargetContainer::Ts),
        "m2ts" | "mts" => Some(TargetContainer::M2ts),
        "mpg" | "mpeg" | "mpe" => Some(TargetContainer::Mpg),
        "ogv" | "ogg" => Some(TargetContainer::Ogv),
        "3gp" | "3gpp" => Some(TargetContainer::ThreeGp),
        "mxf" => Some(TargetContainer::Mxf),
        _ => None,
    }
}

fn stream_kind_name(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Video => "video",
        StreamKind::Audio => "audio",
        StreamKind::Subtitle => "subtitle",
        StreamKind::Attachment => "attachment",
        StreamKind::Data => "data",
        StreamKind::Unknown => "unknown",
    }
}

fn short_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn ensure_file(path: &Path) -> Result<(), CliError> {
    if !path.is_file() {
        return Err(CliError::Failed(format!(
            "file not found: {}",
            path.display()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// info / probe
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct StreamJson {
    index: u32,
    kind: &'static str,
    codec: String,
    language: Option<String>,
    title: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    pix_fmt: Option<String>,
    channels: Option<u32>,
    sample_rate: Option<u32>,
    bit_rate: Option<u64>,
    default: bool,
    forced: bool,
    attached_pic: bool,
}

#[derive(Serialize)]
struct ProbeJson {
    path: String,
    container: String,
    format_name: String,
    size_bytes: u64,
    duration_secs: Option<f64>,
    mp4_faststart: Option<bool>,
    streams: Vec<StreamJson>,
}

fn stream_to_json(s: &StreamInfo) -> StreamJson {
    StreamJson {
        index: s.index,
        kind: stream_kind_name(s.kind),
        codec: s.codec.clone(),
        language: s.language.clone(),
        title: s.title.clone(),
        width: s.width,
        height: s.height,
        fps: s.fps_f64(),
        pix_fmt: s.pix_fmt.clone(),
        channels: s.channels,
        sample_rate: s.sample_rate,
        bit_rate: s.bit_rate,
        default: s.is_default,
        forced: s.is_forced,
        attached_pic: s.is_attached_pic,
    }
}

fn probe_to_json(p: &MediaProbe) -> ProbeJson {
    ProbeJson {
        path: p.path.display().to_string(),
        container: p.container_label(),
        format_name: p.format_name.clone(),
        size_bytes: p.size_bytes,
        duration_secs: p.duration_secs,
        mp4_faststart: p.mp4_faststart,
        streams: p.streams.iter().map(stream_to_json).collect(),
    }
}

pub(super) fn run_info(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_info_help();
        return Ok(0);
    }

    let mut json = false;
    let mut files = Vec::new();
    let mut literal = false;
    for arg in args {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            match s {
                "--json" => json = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{s}' for 'info' (run 'ars help info')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }
    if files.is_empty() {
        return Err(CliError::Usage("pass at least one video file".into()));
    }

    let backend = FfmpegBackend::new(require_ffmpeg()?);
    let cancel = cancel_flag();
    let mut results = Vec::with_capacity(files.len());

    for (i, path) in files.iter().enumerate() {
        ensure_file(path)?;
        let probe = backend.probe_with_cancel(path, cancel)?;
        if json {
            results.push(probe_to_json(&probe));
        } else {
            if i > 0 {
                println!();
            }
            print_probe_human(&probe);
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(0)
}

fn print_probe_human(probe: &MediaProbe) {
    println!("File:       {}", probe.path.display());
    println!(
        "Container:  {} ({})",
        probe.container_label(),
        probe.format_name
    );
    println!("Size:       {}", media::format_bytes(probe.size_bytes));
    println!(
        "Duration:   {}",
        probe
            .duration_secs
            .map(media::format_duration)
            .unwrap_or_else(|| "unknown".into())
    );
    if let Some(fs) = probe.mp4_faststart {
        println!("Faststart:  {}", if fs { "yes" } else { "no" });
    }
    if probe.has_wrong_extension() {
        println!("Warning:    extension does not match container contents");
    }
    println!("Streams ({}):", probe.streams.len());
    for s in &probe.streams {
        let mut parts = vec![format!(
            "#{} {:<10} {}",
            s.index,
            stream_kind_name(s.kind),
            s.codec
        )];
        if let (Some(w), Some(h)) = (s.width, s.height) {
            parts.push(format!("{w}x{h}"));
        }
        if let Some(fps) = s.fps_f64() {
            parts.push(format!("{fps:.2} fps"));
        }
        if let Some(ch) = s.channels {
            parts.push(format!("{ch}ch"));
        }
        if let Some(sr) = s.sample_rate {
            parts.push(format!("{sr} Hz"));
        }
        if let Some(lang) = &s.language {
            parts.push(format!("lang={lang} ({})", media::language_display(lang)));
        }
        if let Some(title) = &s.title {
            parts.push(format!("title=\"{title}\""));
        }
        if s.is_default {
            parts.push("[default]".into());
        }
        if s.is_forced {
            parts.push("[forced]".into());
        }
        if s.is_attached_pic {
            parts.push("[cover]".into());
        }
        println!("  {}", parts.join("  "));
    }
}

pub(super) fn print_info_help() {
    println!(
        "USAGE:\n  \
           ars info [options] <file...>\n  \
           ars probe [options] <file...>\n\n\
         Inspect container format, duration, size, faststart, and streams.\n\n\
         OPTIONS:\n  \
           --json    Output structured JSON"
    );
}

// ---------------------------------------------------------------------------
// remux / convert
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct RemuxOutputJson {
    source: String,
    output: String,
    target_format: String,
    dry_run: bool,
    blocked: bool,
    original_trashed: bool,
    advisories: Vec<String>,
    warning: Option<String>,
}

pub(super) fn run_remux(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_remux_help();
        return Ok(0);
    }

    let mut target: Option<TargetContainer> = None;
    let mut output: Option<PathBuf> = None;
    let mut replace = false;
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "-t" | "--to" | "--format" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    target = Some(parse_target_container(&v).ok_or_else(|| {
                        CliError::Usage(format!(
                            "unsupported target format '{v}' (supported: mkv, mp4, mov, m4v, webm, avi, flv, wmv, ts, m2ts, mpg, ogv, 3gp, mxf)"
                        ))
                    })?);
                }
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "--replace" => replace = true,
                "-n" | "--dry-run" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'remux' (run 'ars help remux')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    let target = target.ok_or_else(|| {
        CliError::Usage("missing required --to <format> (e.g. --to mp4 or --to mkv)".into())
    })?;
    if files.is_empty() {
        return Err(CliError::Usage(
            "pass at least one video file to remux".into(),
        ));
    }
    if replace && output.is_some() {
        return Err(CliError::Usage(
            "cannot combine --replace with --output".into(),
        ));
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, files.len() > 1)?),
        None => None,
    };

    let backend = FfmpegBackend::new(require_ffmpeg()?);
    let cancel = cancel_flag();
    let mut results = Vec::with_capacity(files.len());

    for source in &files {
        ensure_file(source)?;
        let probe = backend.probe_with_cancel(source, cancel)?;
        let plan = plan_remux(&probe, target, source, replace);
        let advisories: Vec<String> = plan
            .advisories
            .iter()
            .map(|a| {
                let sev = match a.severity {
                    AdvisorySeverity::Info => "info",
                    AdvisorySeverity::Warning => "warning",
                    AdvisorySeverity::Loss => "loss",
                };
                format!("[{sev}] {}", a.message)
            })
            .collect();

        if dry_run {
            let planned_out = validated_output
                .as_deref()
                .map(|d| {
                    if d.is_dir() {
                        plan.output_path
                            .file_name()
                            .map(|n| d.join(n))
                            .unwrap_or_else(|| plan.output_path.clone())
                    } else {
                        d.to_path_buf()
                    }
                })
                .unwrap_or_else(|| plan.output_path.clone());

            if json {
                results.push(RemuxOutputJson {
                    source: source.display().to_string(),
                    output: planned_out.display().to_string(),
                    target_format: target.label().to_owned(),
                    dry_run: true,
                    blocked: plan.blocked,
                    original_trashed: false,
                    advisories,
                    warning: None,
                });
            } else if !quiet {
                println!(
                    "[DRY RUN] {} -> {} ({})",
                    short_name(source),
                    planned_out.display(),
                    if plan.blocked { "BLOCKED" } else { "OK" }
                );
                for (stream, action) in &plan.stream_actions {
                    let act = match action {
                        StreamAction::Copy => "copy".to_owned(),
                        StreamAction::ConvertSubtitle(c) => format!("convert subtitle -> {c}"),
                        StreamAction::Drop => "drop".to_owned(),
                    };
                    println!(
                        "  #{} {} ({}): {}",
                        stream.index,
                        stream_kind_name(stream.kind),
                        stream.codec,
                        act
                    );
                }
                for a in &advisories {
                    println!("  {a}");
                }
            }
            continue;
        }

        if plan.blocked {
            let detail = advisories.join("; ");
            return Err(CliError::Failed(if detail.is_empty() {
                format!(
                    "{} cannot be remuxed to {}",
                    short_name(source),
                    target.label()
                )
            } else {
                format!(
                    "{} cannot be remuxed to {}: {detail}",
                    short_name(source),
                    target.label()
                )
            }));
        }

        let mut progress = ProgressLine::new(short_name(source), quiet, json);
        let req = RemuxRequest {
            source: source.clone(),
            plan,
            replace_original: replace,
            expected_duration_secs: probe.duration_secs,
        };
        let saved = backend.remux(&req, cancel, &mut |p| progress.update(p))?;
        progress.finish();

        let final_path = match validated_output.as_deref() {
            Some(dest) => relocate_output(&saved.output_path, dest)?,
            None => saved.output_path,
        };

        if json {
            results.push(RemuxOutputJson {
                source: source.display().to_string(),
                output: final_path.display().to_string(),
                target_format: target.label().to_owned(),
                dry_run: false,
                blocked: false,
                original_trashed: saved.original_trashed,
                advisories,
                warning: saved.trash_warning,
            });
        } else if !quiet {
            println!("Saved: {}", final_path.display());
            for a in &advisories {
                println!("  {a}");
            }
            if let Some(w) = &saved.trash_warning {
                eprintln!("warning: {w}");
            }
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(0)
}

pub(super) fn print_remux_help() {
    println!(
        "USAGE:\n  \
           ars remux --to <format> [options] <file...>\n  \
           ars convert --to <format> [options] <file...>\n\n\
         Losslessly converts videos between container formats (mkv, mp4, mov, m4v, webm,\n\
         avi, flv, wmv, ts, m2ts, mpg, ogv, 3gp, mxf).\n\n\
         OPTIONS:\n  \
           -t, --to <format>    Target container format (required)\n  \
           -o, --output <path>  Output file path (or directory for multiple inputs)\n  \
           --replace            Replace original file (moves original to Trash)\n  \
           -n, --dry-run        Inspect compatibility and planned stream actions only\n  \
           --json               Output structured JSON\n  \
           -q, --quiet          Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// compress
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct CompressOutputJson {
    source: String,
    output: String,
    dry_run: bool,
    blocked: bool,
    source_size_bytes: u64,
    output_size_bytes: Option<u64>,
    estimated_bytes: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    downscaled: bool,
    original_trashed: bool,
    warning: Option<String>,
    error: Option<String>,
    note: Option<String>,
}

pub(super) fn run_compress(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_compress_help();
        return Ok(0);
    }

    let mut preset: Option<CompressPreset> = None;
    let mut target_size: Option<u64> = None;
    let mut output: Option<PathBuf> = None;
    let mut replace = false;
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "-p" | "--preset" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    preset = Some(match v.trim().to_ascii_lowercase().as_str() {
                        "high" => CompressPreset::High,
                        "medium" | "med" => CompressPreset::Medium,
                        "small" => CompressPreset::Small,
                        _ => {
                            return Err(CliError::Usage(format!(
                                "invalid --preset '{v}' (use high, medium, or small)"
                            )));
                        }
                    });
                }
                "-t" | "--target" | "--target-size" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    let bytes = parse_target_size_bytes(&v).map_err(CliError::Usage)?;
                    target_size = Some(bytes);
                }
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "--replace" => replace = true,
                "-n" | "--dry-run" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'compress' (run 'ars help compress')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.is_empty() {
        return Err(CliError::Usage(
            "pass at least one video file to compress".into(),
        ));
    }
    if preset.is_some() && target_size.is_some() {
        return Err(CliError::Usage(
            "choose either --preset or --target, not both".into(),
        ));
    }
    if replace && output.is_some() {
        return Err(CliError::Usage(
            "cannot combine --replace with --output".into(),
        ));
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, files.len() > 1)?),
        None => None,
    };

    let mode = if target_size.is_some() {
        CompressPreset::TargetSize
    } else {
        preset.unwrap_or(CompressPreset::Medium)
    };

    let paths = require_ffmpeg()?;
    let caps = if dry_run {
        EncoderCaps::default()
    } else {
        probe_encoders(&paths.ffmpeg).map_err(CliError::Failed)?
    };
    let backend = FfmpegBackend::new(paths);
    let cancel = cancel_flag();
    let mut results = Vec::with_capacity(files.len());

    for source in &files {
        ensure_file(source)?;
        let probe = backend.probe_with_cancel(source, cancel)?;
        let plan = plan_compress(&probe, mode, target_size, replace, None);

        if dry_run {
            if json {
                results.push(CompressOutputJson {
                    source: source.display().to_string(),
                    output: plan.output_path.display().to_string(),
                    dry_run: true,
                    blocked: plan.blocked,
                    source_size_bytes: probe.size_bytes,
                    output_size_bytes: None,
                    estimated_bytes: plan.estimated_bytes,
                    width: plan.out_width,
                    height: plan.out_height,
                    downscaled: plan.downscaled,
                    original_trashed: false,
                    warning: plan.warning,
                    error: plan.error,
                    note: None,
                });
            } else if !quiet {
                let res_label = match (plan.out_width, plan.out_height) {
                    (Some(w), Some(h)) => format!("{w}x{h}"),
                    _ => "unknown".into(),
                };
                let est = plan
                    .estimated_bytes
                    .map(media::format_bytes)
                    .unwrap_or_else(|| "unknown".into());
                println!(
                    "[DRY RUN] {} ({}) -> {} (est. {}, {}{})",
                    short_name(source),
                    media::format_bytes(probe.size_bytes),
                    plan.output_path.display(),
                    est,
                    res_label,
                    if plan.downscaled { ", downscaled" } else { "" }
                );
                if let Some(w) = &plan.warning {
                    println!("  warning: {w}");
                }
                if let Some(e) = &plan.error {
                    println!("  blocked: {e}");
                }
            }
            continue;
        }

        if plan.blocked {
            return Err(CliError::Failed(plan.error.unwrap_or_else(|| {
                format!(
                    "{} cannot be compressed with these settings.",
                    short_name(source)
                )
            })));
        }

        let mut progress = ProgressLine::new(short_name(source), quiet, json);
        let req = CompressRequest {
            source: source.clone(),
            plan: plan.clone(),
            caps: caps.clone(),
            replace_original: replace,
            expected_duration_secs: probe.duration_secs,
        };
        let outcome = backend.compress(&req, cancel, &mut |p| progress.update(p))?;
        progress.finish();

        let final_path = match validated_output.as_deref() {
            Some(dest) => relocate_output(&outcome.output_path, dest)?,
            None => outcome.output_path,
        };

        if json {
            results.push(CompressOutputJson {
                source: source.display().to_string(),
                output: final_path.display().to_string(),
                dry_run: false,
                blocked: false,
                source_size_bytes: probe.size_bytes,
                output_size_bytes: Some(outcome.output_size_bytes),
                estimated_bytes: plan.estimated_bytes,
                width: plan.out_width,
                height: plan.out_height,
                downscaled: plan.downscaled,
                original_trashed: outcome.original_trashed,
                warning: outcome.trash_warning.or(plan.warning),
                error: None,
                note: outcome.note,
            });
        } else if !quiet {
            println!(
                "Compressed: {} ({} -> {})",
                final_path.display(),
                media::format_bytes(probe.size_bytes),
                media::format_bytes(outcome.output_size_bytes)
            );
            if let Some(note) = &outcome.note {
                println!("  note: {note}");
            }
            if let Some(w) = &outcome.trash_warning {
                eprintln!("warning: {w}");
            }
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(0)
}

pub(super) fn print_compress_help() {
    println!(
        "USAGE:\n  \
           ars compress [options] <file...>\n\n\
         Compresses videos using a quality preset or a target file size.\n\n\
         OPTIONS:\n  \
           -p, --preset <level>   Quality preset: high, medium (default), or small\n  \
           -t, --target <size>    Target size (e.g. '25MB', '100 MB', '1.5GB')\n  \
           -o, --output <path>    Output file path (or directory for multiple inputs)\n  \
           --replace              Replace original file (moves original to Trash)\n  \
           -n, --dry-run          Show planned resolution and estimated size only\n  \
           --json                 Output structured JSON\n  \
           -q, --quiet            Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// trim
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct TrimOutputJson {
    source: String,
    output: String,
    mode: &'static str,
    accuracy: &'static str,
    start_secs: f64,
    end_secs: f64,
    duration_secs: Option<f64>,
    original_trashed: bool,
    note: Option<String>,
    warning: Option<String>,
}

pub(super) fn run_trim(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_trim_help();
        return Ok(0);
    }

    let mut start_raw: Option<String> = None;
    let mut end_raw: Option<String> = None;
    let mut mode = CutMode::Keep;
    let mut accuracy = CutAccuracy::Fast;
    let mut output: Option<PathBuf> = None;
    let mut replace = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "--start" | "-s" => start_raw = Some(take_value(flag, inline, &mut iter)?),
                "--end" | "-e" => end_raw = Some(take_value(flag, inline, &mut iter)?),
                "--keep" => mode = CutMode::Keep,
                "--cut-out" | "--cut" => mode = CutMode::CutOut,
                "--fast" => accuracy = CutAccuracy::Fast,
                "--exact" => accuracy = CutAccuracy::Exact,
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "--replace" => replace = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'trim' (run 'ars help trim')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.len() != 1 {
        return Err(CliError::Usage("trim takes exactly one input video".into()));
    }
    if start_raw.is_none() && end_raw.is_none() {
        return Err(CliError::Usage(
            "specify --start and/or --end (e.g. --start 0:10 --end 1:30)".into(),
        ));
    }
    if replace && output.is_some() {
        return Err(CliError::Usage(
            "cannot combine --replace with --output".into(),
        ));
    }

    let source = &files[0];
    ensure_file(source)?;
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, false)?),
        None => None,
    };

    let paths = require_ffmpeg()?;
    let caps = if accuracy == CutAccuracy::Exact {
        probe_encoders(&paths.ffmpeg).map_err(CliError::Failed)?
    } else {
        EncoderCaps::default()
    };
    let backend = FfmpegBackend::new(paths);
    let cancel = cancel_flag();
    let probe = backend.probe_with_cancel(source, cancel)?;
    let total = probe
        .duration_secs
        .filter(|d| d.is_finite() && *d > 0.2)
        .ok_or_else(|| CliError::Failed("Could not determine video duration.".into()))?;

    let start_secs = match start_raw {
        Some(raw) => parse_timestamp(&raw).map_err(CliError::Usage)?,
        None => 0.0,
    };
    let end_secs = match end_raw {
        Some(raw) => parse_timestamp(&raw).map_err(CliError::Usage)?,
        None => total,
    };
    let ext = trim_output_ext(source);
    let out_path = unique_output_path(source, "trimmed", ext, replace);
    let has_audio = probe.streams.iter().any(|s| s.kind == StreamKind::Audio);

    let req = TrimRequest {
        source: source.clone(),
        output_path: out_path,
        output_ext: ext,
        start_secs,
        end_secs,
        total_duration_secs: total,
        has_audio,
        mode,
        accuracy,
        caps,
        replace_original: replace,
    };

    let mut progress = ProgressLine::new(short_name(source), quiet, json);
    let outcome = backend.trim(&req, cancel, &mut |p| progress.update(p))?;
    progress.finish();

    let final_path = match validated_output.as_deref() {
        Some(dest) => relocate_output(&outcome.output_path, dest)?,
        None => outcome.output_path,
    };

    if json {
        print_json(&TrimOutputJson {
            source: source.display().to_string(),
            output: final_path.display().to_string(),
            mode: match mode {
                CutMode::Keep => "keep",
                CutMode::CutOut => "cut_out",
            },
            accuracy: match accuracy {
                CutAccuracy::Fast => "fast",
                CutAccuracy::Exact => "exact",
            },
            start_secs,
            end_secs,
            duration_secs: outcome.duration_secs,
            original_trashed: outcome.original_trashed,
            note: outcome.note,
            warning: outcome.trash_warning,
        })?;
    } else if !quiet {
        let dur = outcome
            .duration_secs
            .map(format_timestamp)
            .unwrap_or_else(|| "unknown".into());
        println!("Trimmed: {} (duration {dur})", final_path.display());
        if let Some(note) = &outcome.note {
            println!("  note: {note}");
        }
        if let Some(w) = &outcome.trash_warning {
            eprintln!("warning: {w}");
        }
    }

    Ok(0)
}

pub(super) fn print_trim_help() {
    println!(
        "USAGE:\n  \
           ars trim [options] <file>\n\n\
         Keep a time range (default) or cut a section out of a video.\n\n\
         OPTIONS:\n  \
           -s, --start <time>   Start time (e.g. 12, 0:15, 1:02:30.5; default 0)\n  \
           -e, --end <time>     End time (default end of video)\n  \
           --keep               Keep the [start, end] range (default)\n  \
           --cut-out            Remove the [start, end] section and stitch the rest\n  \
           --fast               Fast lossless keyframe cut (default)\n  \
           --exact              Frame-accurate cut with re-encoding\n  \
           -o, --output <path>  Output file path\n  \
           --replace            Replace original file (moves original to Trash)\n  \
           --json               Output structured JSON\n  \
           -q, --quiet          Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// join
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct JoinOutputJson {
    sources: Vec<String>,
    output: Option<String>,
    dry_run: bool,
    lossless_compatible: bool,
    compatibility_reason: Option<String>,
    accuracy: &'static str,
    duration_secs: Option<f64>,
    note: Option<String>,
}

pub(super) fn run_join(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_join_help();
        return Ok(0);
    }

    let mut forced_accuracy: Option<CutAccuracy> = None;
    let mut output: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "--fast" => forced_accuracy = Some(CutAccuracy::Fast),
                "--exact" => forced_accuracy = Some(CutAccuracy::Exact),
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "-n" | "--dry-run" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'join' (run 'ars help join')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.len() < 2 {
        return Err(CliError::Usage(
            "pass at least 2 video files to join".into(),
        ));
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, false)?),
        None => None,
    };

    let paths = require_ffmpeg()?;
    let backend = FfmpegBackend::new(paths.clone());
    let cancel = cancel_flag();
    let mut sources = Vec::with_capacity(files.len());
    for file in &files {
        ensure_file(file)?;
        let probe = backend.probe_with_cancel(file, cancel)?;
        sources.push((file.clone(), probe));
    }

    let probe_refs: Vec<&MediaProbe> = sources.iter().map(|(_, p)| p).collect();
    let compat = check_join_compat(&probe_refs);
    let accuracy = match forced_accuracy {
        Some(acc) => acc,
        None if compat.lossless_ok => CutAccuracy::Fast,
        None => CutAccuracy::Exact,
    };
    let accuracy_str = match accuracy {
        CutAccuracy::Fast => "fast",
        CutAccuracy::Exact => "exact",
    };

    if dry_run {
        if json {
            print_json(&JoinOutputJson {
                sources: files.iter().map(|p| p.display().to_string()).collect(),
                output: None,
                dry_run: true,
                lossless_compatible: compat.lossless_ok,
                compatibility_reason: compat.reason,
                accuracy: accuracy_str,
                duration_secs: None,
                note: None,
            })?;
        } else if !quiet {
            println!(
                "Join check ({} clips): lossless_ok={} (mode: {})",
                files.len(),
                compat.lossless_ok,
                accuracy_str
            );
            if let Some(reason) = &compat.reason {
                println!("  reason: {reason}");
            }
        }
        return Ok(0);
    }

    let caps = if accuracy == CutAccuracy::Exact {
        probe_encoders(&paths.ffmpeg).map_err(CliError::Failed)?
    } else {
        EncoderCaps::default()
    };

    let first_path = &files[0];
    let ext = trim_output_ext(first_path);
    let out_path = unique_output_path(first_path, "joined", ext, false);
    let req = JoinRequest {
        sources,
        output_path: out_path,
        output_ext: ext,
        accuracy,
        caps,
    };

    let mut progress = ProgressLine::new("Joining", quiet, json);
    let outcome = backend.join(&req, cancel, &mut |p| progress.update(p))?;
    progress.finish();

    let final_path = match validated_output.as_deref() {
        Some(dest) => relocate_output(&outcome.output_path, dest)?,
        None => outcome.output_path,
    };

    if json {
        print_json(&JoinOutputJson {
            sources: files.iter().map(|p| p.display().to_string()).collect(),
            output: Some(final_path.display().to_string()),
            dry_run: false,
            lossless_compatible: compat.lossless_ok,
            compatibility_reason: compat.reason,
            accuracy: accuracy_str,
            duration_secs: outcome.duration_secs,
            note: outcome.note,
        })?;
    } else if !quiet {
        let dur = outcome
            .duration_secs
            .map(format_timestamp)
            .unwrap_or_else(|| "unknown".into());
        println!(
            "Joined {} clips ({accuracy_str}): {} (duration {dur})",
            files.len(),
            final_path.display()
        );
        if let Some(note) = &outcome.note {
            println!("  note: {note}");
        }
    }

    Ok(0)
}

pub(super) fn print_join_help() {
    println!(
        "USAGE:\n  \
           ars join [options] <file1> <file2> [more...]\n\n\
         Concatenates two or more videos. Uses Fast lossless join when streams match,\n\
         or Exact re-encoding otherwise (unless --fast or --exact is forced).\n\n\
         OPTIONS:\n  \
           --fast               Require Fast lossless join (fail if streams differ)\n  \
           --exact              Always re-encode for seamless join\n  \
           -o, --output <path>  Output file path\n  \
           -n, --dry-run        Check join compatibility without writing\n  \
           --json               Output structured JSON\n  \
           -q, --quiet          Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// diagnose / fix
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct IssueJson {
    severity: &'static str,
    message: String,
    fixable: bool,
}

#[derive(Serialize)]
struct DiagnoseOutputJson {
    source: String,
    mode: &'static str,
    issues: Vec<IssueJson>,
    fixed_output: Option<String>,
    original_trashed: bool,
    warning: Option<String>,
}

pub(super) fn run_diagnose(args: &[OsString], default_fix: bool) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_diagnose_help();
        return Ok(0);
    }

    let mut deep = false;
    let mut do_fix = default_fix;
    let mut force_fix = default_fix;
    let mut output: Option<PathBuf> = None;
    let mut replace = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "--deep" => deep = true,
                "--quick" => deep = false,
                "--fix" => do_fix = true,
                "--force-fix" => {
                    do_fix = true;
                    force_fix = true;
                }
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "--replace" => replace = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'diagnose' (run 'ars help diagnose')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.is_empty() {
        return Err(CliError::Usage(
            "pass at least one video file to diagnose".into(),
        ));
    }
    if replace && output.is_some() {
        return Err(CliError::Usage(
            "cannot combine --replace with --output".into(),
        ));
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, files.len() > 1)?),
        None => None,
    };

    let backend = FfmpegBackend::new(require_ffmpeg()?);
    let cancel = cancel_flag();
    let scan_mode = if deep {
        ScanMode::Deep
    } else {
        ScanMode::Quick
    };
    let mode_str = if deep { "deep" } else { "quick" };

    let mut results = Vec::with_capacity(files.len());
    let mut unfixed_errors = false;

    for source in &files {
        ensure_file(source)?;
        let mut progress = ProgressLine::new(short_name(source), quiet, json);
        let report = backend.scan(source, scan_mode, cancel, &mut |p| progress.update(p))?;
        progress.finish();

        let issues_json: Vec<IssueJson> = report
            .issues
            .iter()
            .map(|i| IssueJson {
                severity: match i.severity {
                    IssueSeverity::Info => "info",
                    IssueSeverity::Warning => "warning",
                    IssueSeverity::Error => "error",
                },
                message: i.message.clone(),
                fixable: i.fixable,
            })
            .collect();

        let mut fixed_output = None;
        let mut original_trashed = false;
        let mut warning = None;

        let should_fix = do_fix && (force_fix || report.can_be_fixed());
        if should_fix {
            let mut fix_progress =
                ProgressLine::new(format!("Fixing {}", short_name(source)), quiet, json);
            let req = FixRequest {
                source: source.clone(),
                replace_original: replace,
                expected_duration_secs: report.probe.duration_secs,
            };
            let saved = backend.fix(&req, cancel, &mut |p| fix_progress.update(p))?;
            fix_progress.finish();
            let final_path = match validated_output.as_deref() {
                Some(dest) => relocate_output(&saved.output_path, dest)?,
                None => saved.output_path,
            };
            fixed_output = Some(final_path);
            original_trashed = saved.original_trashed;
            warning = saved.trash_warning;
        } else if report.has_errors() {
            unfixed_errors = true;
        }

        if json {
            results.push(DiagnoseOutputJson {
                source: source.display().to_string(),
                mode: mode_str,
                issues: issues_json,
                fixed_output: fixed_output.map(|p| p.display().to_string()),
                original_trashed,
                warning,
            });
        } else if !quiet {
            println!("{} ({mode_str} scan):", source.display());
            if report.issues.is_empty() {
                println!("  OK — no issues found.");
            } else {
                for issue in &report.issues {
                    let sev = match issue.severity {
                        IssueSeverity::Info => "INFO",
                        IssueSeverity::Warning => "WARN",
                        IssueSeverity::Error => "ERROR",
                    };
                    let fix_tag = if issue.fixable { " [fixable]" } else { "" };
                    println!("  [{sev}]{fix_tag} {}", issue.message);
                }
            }
            if let Some(out) = &fixed_output {
                println!("  Fixed -> {}", out.display());
            }
            if let Some(w) = &warning {
                eprintln!("warning: {w}");
            }
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(if unfixed_errors { 2 } else { 0 })
}

pub(super) fn print_diagnose_help() {
    println!(
        "USAGE:\n  \
           ars diagnose [options] <file...>\n  \
           ars fix [options] <file...>\n\n\
         Scans videos for playback problems and optionally repairs them.\n\
         'ars fix' runs repair automatically.\n\n\
         OPTIONS:\n  \
           --quick              Fast header/metadata check (default)\n  \
           --deep               Full decode scan to detect hidden damage\n  \
           --fix                Repair files with fixable issues\n  \
           --force-fix          Repair even if no issues were reported\n  \
           -o, --output <path>  Output file path (or directory for multiple inputs)\n  \
           --replace            Replace original when fixing (moves original to Trash)\n  \
           --json               Output structured JSON\n  \
           -q, --quiet          Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// recover
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct RecoverOutputJson {
    source: String,
    format: String,
    mode: &'static str,
    complete: bool,
    cut_off: bool,
    reference_used: Option<String>,
    dry_run: bool,
    output: Option<String>,
    duration_secs: Option<f64>,
    sound_lost: bool,
}

fn recovery_mode_str(mode: RecoveryMode) -> &'static str {
    match mode {
        RecoveryMode::DirectSalvage => "direct_salvage",
        RecoveryMode::NeedsReferenceMp4 => "needs_reference_mp4",
        RecoveryMode::NeedsReferenceMkv => "needs_reference_mkv",
    }
}

pub(super) fn run_recover(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_recover_help();
        return Ok(0);
    }

    let mut reference: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "-r" | "--reference" => {
                    reference = Some(abs_path(&take_path(flag, inline, &mut iter)?));
                }
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "-n" | "--dry-run" | "--inspect" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'recover' (run 'ars help recover')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.is_empty() {
        return Err(CliError::Usage(
            "pass at least one damaged video file to recover".into(),
        ));
    }
    if let Some(ref_path) = &reference {
        ensure_file(ref_path)?;
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, files.len() > 1)?),
        None => None,
    };

    let paths = if dry_run {
        discover_ffmpeg(&engine::data_dir())
    } else {
        Some(require_ffmpeg()?)
    };
    let cancel = cancel_flag();
    let mut known_refs: Vec<PathBuf> = reference.iter().cloned().collect();
    let mut results = Vec::with_capacity(files.len());

    for broken in &files {
        ensure_file(broken)?;
        let assessment = inspect_broken(broken);
        let needs_ref = matches!(
            assessment.mode,
            RecoveryMode::NeedsReferenceMp4 | RecoveryMode::NeedsReferenceMkv
        );

        if dry_run {
            if json {
                results.push(RecoverOutputJson {
                    source: broken.display().to_string(),
                    format: assessment.format_label,
                    mode: recovery_mode_str(assessment.mode),
                    complete: assessment.complete,
                    cut_off: assessment.cut_off,
                    reference_used: reference.as_ref().map(|p| p.display().to_string()),
                    dry_run: true,
                    output: None,
                    duration_secs: None,
                    sound_lost: false,
                });
            } else if !quiet {
                println!(
                    "{}: format={} size={} mode={} complete={} cut_off={}",
                    broken.display(),
                    assessment.format_label,
                    media::format_bytes(assessment.size_bytes),
                    recovery_mode_str(assessment.mode),
                    assessment.complete,
                    assessment.cut_off
                );
            }
            continue;
        }

        let chosen_ref = if let Some(explicit) = &reference {
            Some(explicit.clone())
        } else if needs_ref {
            if !quiet && !json {
                eprintln!(
                    "Searching folder for a matching reference video for {}…",
                    short_name(broken)
                );
            }
            let found = paths
                .as_ref()
                .and_then(|p| find_reference(broken, &known_refs, p, cancel));
            if let Some(ref f) = found
                && !known_refs.contains(f)
            {
                known_refs.push(f.clone());
            }
            found
        } else {
            None
        };

        let mut progress = ProgressLine::new(short_name(broken), quiet, json);
        let outcome = recover_video(
            chosen_ref.as_deref(),
            broken,
            paths.as_ref(),
            cancel,
            &mut |frac| progress.update_fraction("Recovering", frac),
        )?;
        progress.finish();

        let final_path = match validated_output.as_deref() {
            Some(dest) => relocate_output(&outcome.output_path, dest)?,
            None => outcome.output_path,
        };

        if json {
            results.push(RecoverOutputJson {
                source: broken.display().to_string(),
                format: assessment.format_label,
                mode: recovery_mode_str(assessment.mode),
                complete: assessment.complete,
                cut_off: assessment.cut_off,
                reference_used: chosen_ref.map(|p| p.display().to_string()),
                dry_run: false,
                output: Some(final_path.display().to_string()),
                duration_secs: outcome.duration_secs,
                sound_lost: outcome.sound_lost,
            });
        } else if !quiet {
            let dur = outcome
                .duration_secs
                .map(media::format_duration)
                .unwrap_or_else(|| "unknown".into());
            println!("Recovered: {} (duration {dur})", final_path.display());
            if let Some(r) = &chosen_ref {
                println!("  reference: {}", r.display());
            }
            if outcome.sound_lost {
                println!("  note: sound could not be recovered from this recording");
            }
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(0)
}

pub(super) fn print_recover_help() {
    println!(
        "USAGE:\n  \
           ars recover [options] <broken-file...>\n\n\
         Recovers damaged or truncated MP4, MOV, MKV, WebM, AVI, and other recordings.\n\
         When a reference recording from the same camera is needed, Ars searches the\n\
         same folder automatically unless --reference is given.\n\n\
         OPTIONS:\n  \
           -r, --reference <file>  Good video from the same camera to borrow headers from\n  \
           -o, --output <path>     Output file path (or directory for multiple inputs)\n  \
           --inspect, --dry-run    Inspect damage classification only (pure Rust, instant)\n  \
           --json                  Output structured JSON\n  \
           -q, --quiet             Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// tracks (audio & subtitles)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct TrackEntryJson {
    track_number: usize,
    stream_index: u32,
    codec: String,
    language: Option<String>,
    title: Option<String>,
    channels: Option<u32>,
    keep: bool,
    default: bool,
    forced: bool,
}

#[derive(Serialize)]
struct TracksOutputJson {
    source: String,
    action: &'static str,
    audio: Vec<TrackEntryJson>,
    subtitles: Vec<TrackEntryJson>,
    external_subtitles: Vec<String>,
    output: Option<String>,
    extracted_subtitles: Vec<String>,
    original_trashed: bool,
    warning: Option<String>,
}

fn tracks_to_json(entries: &[TrackEntry]) -> Vec<TrackEntryJson> {
    entries
        .iter()
        .enumerate()
        .map(|(i, t)| TrackEntryJson {
            track_number: i + 1,
            stream_index: t.stream_index,
            codec: t.codec.clone(),
            language: t.language.clone(),
            title: t.title.clone(),
            channels: t.channels,
            keep: t.keep,
            default: t.is_default,
            forced: t.is_forced,
        })
        .collect()
}

fn parse_track_indices(raw: &str, flag: &str) -> Result<Vec<usize>, CliError> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let n: usize = trimmed.parse().ok().filter(|&n| n >= 1).ok_or_else(|| {
            CliError::Usage(format!(
                "invalid 1-based track number '{trimmed}' for {flag}"
            ))
        })?;
        out.push(n);
    }
    if out.is_empty() {
        return Err(CliError::Usage(format!(
            "{flag} expects comma-separated 1-based track numbers (e.g. 1,2)"
        )));
    }
    Ok(out)
}

fn parse_external_sub_arg(raw: &str) -> Result<ExternalSub, CliError> {
    let (path_str, explicit_lang) = if let Some((left, right)) = raw.rsplit_once(':')
        && !left.is_empty()
        && !right.is_empty()
        && right.len() <= 16
        && right
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && Path::new(left).is_file()
    {
        (left, Some(right))
    } else {
        (raw, None)
    };
    let path = abs_path(Path::new(path_str));
    ensure_file(&path)?;
    if !is_subtitle_file(&path) {
        return Err(CliError::Usage(format!(
            "unsupported subtitle file '{}' (supported: .srt, .ass, .ssa, .vtt)",
            path.display()
        )));
    }
    let language = explicit_lang.map(|l| normalize_lang(l).unwrap_or(l).to_owned());
    Ok(ExternalSub {
        path,
        language,
        is_default: false,
    })
}

fn apply_keep_indices(entries: &mut [TrackEntry], keep: &[usize]) {
    for (i, entry) in entries.iter_mut().enumerate() {
        entry.keep = keep.contains(&(i + 1));
        if !entry.keep {
            entry.is_default = false;
        }
    }
    if !entries.iter().any(|t| t.keep && t.is_default)
        && let Some(first) = entries.iter_mut().find(|t| t.keep)
    {
        first.is_default = true;
    }
}

pub(super) fn run_tracks(args: &[OsString]) -> Result<i32, CliError> {
    if args.is_empty() || has_help_flag(args) {
        print_tracks_help();
        return Ok(0);
    }

    let mut list_only = false;
    let mut extract_subs = false;
    let mut rules = BatchTrackRules::default();
    let mut keep_audio: Option<Vec<usize>> = None;
    let mut keep_subs: Option<Vec<usize>> = None;
    let mut extra_subs: Vec<ExternalSub> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut replace = false;
    let mut dry_run = false;
    let mut json = false;
    let mut quiet = false;
    let mut has_edit_flag = false;
    let mut files = Vec::new();

    let mut iter = args.iter();
    let mut literal = false;
    while let Some(arg) = iter.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal
            && let Some(s) = arg.to_str()
            && s.starts_with('-')
            && s != "-"
        {
            let (flag, inline) = split_flag(s);
            match flag {
                "--list" => list_only = true,
                "--prefer-audio" => {
                    rules.preferred_audio_lang = Some(take_value(flag, inline, &mut iter)?);
                    has_edit_flag = true;
                }
                "--audio-only" => {
                    rules.preferred_audio_lang = Some(take_value(flag, inline, &mut iter)?);
                    rules.audio_filter = TrackFilter::KeepPreferredOnly;
                    has_edit_flag = true;
                }
                "--remove-audio" => {
                    rules.audio_filter = TrackFilter::RemoveAll;
                    has_edit_flag = true;
                }
                "--keep-audio" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    keep_audio = Some(parse_track_indices(&v, flag)?);
                    has_edit_flag = true;
                }
                "--prefer-sub" => {
                    rules.preferred_sub_lang = Some(take_value(flag, inline, &mut iter)?);
                    has_edit_flag = true;
                }
                "--sub-only" => {
                    rules.preferred_sub_lang = Some(take_value(flag, inline, &mut iter)?);
                    rules.sub_filter = TrackFilter::KeepPreferredOnly;
                    has_edit_flag = true;
                }
                "--remove-subs" => {
                    rules.sub_filter = TrackFilter::RemoveAll;
                    has_edit_flag = true;
                }
                "--keep-subs" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    keep_subs = Some(parse_track_indices(&v, flag)?);
                    has_edit_flag = true;
                }
                "--auto-subs" => {
                    rules.auto_pair_subs = true;
                    has_edit_flag = true;
                }
                "--add-sub" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    extra_subs.push(parse_external_sub_arg(&v)?);
                    has_edit_flag = true;
                }
                "--strip-sub-style" => {
                    rules.strip_subtitle_styling = true;
                    has_edit_flag = true;
                }
                "--shift-subs" => {
                    let v = take_value(flag, inline, &mut iter)?;
                    let ms: i64 = v.trim().parse().map_err(|_| {
                        CliError::Usage(format!(
                            "invalid --shift-subs '{v}' (pass signed milliseconds like 500 or -1200)"
                        ))
                    })?;
                    rules.subtitle_shift_ms = ms;
                    has_edit_flag = true;
                }
                "--remove-tags" => {
                    rules.remove_tags = true;
                    has_edit_flag = true;
                }
                "--remove-chapters" => {
                    rules.remove_chapters = true;
                    has_edit_flag = true;
                }
                "--extract-subs" => extract_subs = true,
                "-o" | "--output" => output = Some(take_path(flag, inline, &mut iter)?),
                "--replace" => replace = true,
                "-n" | "--dry-run" => dry_run = true,
                "--json" => json = true,
                "-q" | "--quiet" => quiet = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown option '{flag}' for 'tracks' (run 'ars help tracks')"
                    )));
                }
            }
            continue;
        }
        files.push(abs_path(Path::new(arg)));
    }

    if files.is_empty() {
        return Err(CliError::Usage("pass at least one video file".into()));
    }
    if replace && output.is_some() {
        return Err(CliError::Usage(
            "cannot combine --replace with --output".into(),
        ));
    }
    let validated_output = match &output {
        Some(dest) => Some(validate_output_target(dest, files.len() > 1)?),
        None => None,
    };

    // Default to listing tracks when no edit or extract flags are provided.
    if !has_edit_flag && !extract_subs {
        list_only = true;
    }

    let backend = FfmpegBackend::new(require_ffmpeg()?);
    let cancel = cancel_flag();
    let mut results = Vec::with_capacity(files.len());

    for source in &files {
        ensure_file(source)?;
        let probe = backend.probe_with_cancel(source, cancel)?;
        let (mut audio, mut subtitles) = tracks_from_probe(&probe);
        let mut external_subs = extra_subs.clone();
        let nearby = if rules.auto_pair_subs {
            let subs: Vec<PathBuf> = source
                .parent()
                .and_then(|dir| std::fs::read_dir(engine::extended_path(dir)).ok())
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    is_subtitle_file(p)
                        && std::fs::symlink_metadata(engine::extended_path(p))
                            .is_ok_and(|m| m.file_type().is_file())
                })
                .collect();
            find_matching_external_subs_in_list(source, &subs)
        } else {
            Vec::new()
        };
        apply_batch_rules_with_nearby(
            &mut audio,
            &mut subtitles,
            &mut external_subs,
            &rules,
            &nearby,
        );
        if let Some(indices) = &keep_audio {
            apply_keep_indices(&mut audio, indices);
        }
        if let Some(indices) = &keep_subs {
            apply_keep_indices(&mut subtitles, indices);
        }

        if list_only || dry_run {
            let action = if list_only { "list" } else { "dry_run" };
            if json {
                results.push(TracksOutputJson {
                    source: source.display().to_string(),
                    action,
                    audio: tracks_to_json(&audio),
                    subtitles: tracks_to_json(&subtitles),
                    external_subtitles: external_subs
                        .iter()
                        .map(|s| s.path.display().to_string())
                        .collect(),
                    output: None,
                    extracted_subtitles: Vec::new(),
                    original_trashed: false,
                    warning: None,
                });
            } else if !quiet {
                println!("{}:", source.display());
                println!("  Audio ({}):", audio.len());
                for (i, t) in audio.iter().enumerate() {
                    let state = if t.keep { "KEEP" } else { "DROP" };
                    let def = if t.is_default { " [default]" } else { "" };
                    println!("    {}. [{state}] {}{def}", i + 1, track_label(t, i));
                }
                println!("  Subtitles ({}):", subtitles.len());
                for (i, t) in subtitles.iter().enumerate() {
                    let state = if t.keep { "KEEP" } else { "DROP" };
                    let def = if t.is_default { " [default]" } else { "" };
                    let forced = if t.is_forced { " [forced]" } else { "" };
                    println!(
                        "    {}. [{state}] {}{def}{forced}",
                        i + 1,
                        track_label(t, i)
                    );
                }
                if !external_subs.is_empty() {
                    println!("  External subtitles to add ({}):", external_subs.len());
                    for s in &external_subs {
                        let lang = s.language.as_deref().unwrap_or("und");
                        println!("    + {} ({lang})", s.path.display());
                    }
                }
            }
            continue;
        }

        if extract_subs {
            let mut progress = ProgressLine::new(short_name(source), quiet, json);
            let extracted = extract_subtitles(
                &backend,
                source,
                &subtitles,
                rules.strip_subtitle_styling,
                rules.subtitle_shift_ms,
                cancel,
                &mut |p| progress.update(p),
            )?;
            progress.finish();
            if json {
                results.push(TracksOutputJson {
                    source: source.display().to_string(),
                    action: "extract_subs",
                    audio: tracks_to_json(&audio),
                    subtitles: tracks_to_json(&subtitles),
                    external_subtitles: Vec::new(),
                    output: None,
                    extracted_subtitles: extracted
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect(),
                    original_trashed: false,
                    warning: None,
                });
            } else if !quiet {
                for p in &extracted {
                    println!("Extracted: {}", p.display());
                }
            }
            continue;
        }

        let plan = TrackEditPlan {
            source: source.clone(),
            audio: audio.clone(),
            subtitles: subtitles.clone(),
            external_subs: external_subs.clone(),
            strip_subtitle_styling: rules.strip_subtitle_styling,
            subtitle_shift_ms: rules.subtitle_shift_ms,
            remove_tags: rules.remove_tags,
            remove_chapters: rules.remove_chapters,
            replace_original: replace,
            expected_duration_secs: probe.duration_secs,
        };
        let mut progress = ProgressLine::new(short_name(source), quiet, json);
        let saved = apply_tracks(&backend, &plan, cancel, &mut |p| progress.update(p))?;
        progress.finish();

        let final_path = match validated_output.as_deref() {
            Some(dest) => relocate_output(&saved.output_path, dest)?,
            None => saved.output_path,
        };

        if json {
            results.push(TracksOutputJson {
                source: source.display().to_string(),
                action: "apply",
                audio: tracks_to_json(&audio),
                subtitles: tracks_to_json(&subtitles),
                external_subtitles: external_subs
                    .iter()
                    .map(|s| s.path.display().to_string())
                    .collect(),
                output: Some(final_path.display().to_string()),
                extracted_subtitles: Vec::new(),
                original_trashed: saved.original_trashed,
                warning: saved.trash_warning,
            });
        } else if !quiet {
            println!("Saved: {}", final_path.display());
            if let Some(w) = &saved.trash_warning {
                eprintln!("warning: {w}");
            }
        }
    }

    if json {
        print_json(&results)?;
    }
    Ok(0)
}

pub(super) fn print_tracks_help() {
    println!(
        "USAGE:\n  \
           ars tracks [options] <file...>\n\n\
         Lists, filters, reorders, adds, shifts, or extracts audio & subtitle tracks.\n\
         Running with no edit flags lists all audio and subtitle tracks.\n\n\
         OPTIONS:\n  \
           --list                   List tracks without editing\n  \
           --prefer-audio <lang>    Put language first & default (e.g. jpn, eng)\n  \
           --audio-only <lang>      Keep only audio matching <lang> (if present)\n  \
           --remove-audio           Remove all audio tracks\n  \
           --keep-audio <1,2,...>   Keep only these 1-based audio track numbers\n  \
           --prefer-sub <lang|none> Put subtitle language first & default (or 'none')\n  \
           --sub-only <lang>        Keep only subtitles matching <lang> (if present)\n  \
           --remove-subs            Remove all subtitle tracks\n  \
           --keep-subs <1,2,...>    Keep only these 1-based subtitle track numbers\n  \
           --auto-subs              Auto-attach matching external subtitles in same folder\n  \
           --add-sub <path[:lang]>  Attach an external .srt/.ass/.ssa/.vtt file (repeatable)\n  \
           --strip-sub-style        Strip ASS/SSA subtitle styling\n  \
           --shift-subs <ms>        Shift subtitle timing by signed milliseconds\n  \
           --remove-tags            Strip container metadata tags\n  \
           --remove-chapters        Strip chapter markers\n  \
           --extract-subs           Extract kept subtitle tracks to external files\n  \
           -o, --output <path>      Output file path (or directory for multiple inputs)\n  \
           --replace                Replace original file (moves original to Trash)\n  \
           -n, --dry-run            Preview kept/dropped tracks without writing\n  \
           --json                   Output structured JSON\n  \
           -q, --quiet              Suppress normal output"
    );
}

// ---------------------------------------------------------------------------
// ffmpeg
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct FfmpegStatusJson {
    found: bool,
    ffmpeg: Option<String>,
    ffprobe: Option<String>,
    video_encoder_mp4: Option<String>,
    audio_encoder_mp4: Option<String>,
}

pub(super) fn run_ffmpeg(args: &[OsString]) -> Result<i32, CliError> {
    if has_help_flag(args) {
        print_ffmpeg_help();
        return Ok(0);
    }

    let mut action = "status";
    let mut json = false;
    for arg in args {
        let Some(s) = arg.to_str() else {
            return Err(CliError::Usage("unexpected argument for 'ffmpeg'".into()));
        };
        match s {
            "status" => action = "status",
            "install" => action = "install",
            "--json" => json = true,
            _ => {
                return Err(CliError::Usage(format!(
                    "unknown argument '{s}' for 'ffmpeg' (use 'status' or 'install')"
                )));
            }
        }
    }

    let data_dir = engine::data_dir();
    let cancel = cancel_flag();

    match action {
        "install" => {
            let paths = download_ffmpeg(&data_dir, cancel, &mut |status| {
                if !json {
                    eprintln!("{status}");
                }
            })
            .map_err(CliError::Failed)?;
            if json {
                print_json(&FfmpegStatusJson {
                    found: true,
                    ffmpeg: Some(paths.ffmpeg.display().to_string()),
                    ffprobe: Some(paths.ffprobe.display().to_string()),
                    video_encoder_mp4: None,
                    audio_encoder_mp4: None,
                })?;
            } else {
                println!("Installed FFmpeg:  {}", paths.ffmpeg.display());
                println!("Installed ffprobe: {}", paths.ffprobe.display());
            }
            Ok(0)
        }
        _ => {
            let found = discover_ffmpeg(&data_dir);
            let (vid, aud) = if let Some(ref p) = found {
                let caps = probe_encoders(&p.ffmpeg).ok();
                (
                    caps.as_ref()
                        .and_then(|c| c.pick_video("mp4").ok())
                        .map(|e| e.ffmpeg_name().to_owned()),
                    caps.as_ref()
                        .and_then(|c| c.pick_audio("mp4").ok())
                        .map(|e| e.ffmpeg_name().to_owned()),
                )
            } else {
                (None, None)
            };

            if json {
                print_json(&FfmpegStatusJson {
                    found: found.is_some(),
                    ffmpeg: found.as_ref().map(|p| p.ffmpeg.display().to_string()),
                    ffprobe: found.as_ref().map(|p| p.ffprobe.display().to_string()),
                    video_encoder_mp4: vid,
                    audio_encoder_mp4: aud,
                })?;
            } else if let Some(p) = &found {
                println!("ffmpeg:  {}", p.ffmpeg.display());
                println!("ffprobe: {}", p.ffprobe.display());
                if let Some(v) = &vid {
                    println!("video encoder (mp4): {v}");
                }
                if let Some(a) = &aud {
                    println!("audio encoder (mp4): {a}");
                }
            } else {
                println!(
                    "FFmpeg not found. Install ffmpeg via your package manager or run 'ars ffmpeg install'."
                );
            }
            Ok(if found.is_some() { 0 } else { 1 })
        }
    }
}

pub(super) fn print_ffmpeg_help() {
    println!(
        "USAGE:\n  \
           ars ffmpeg [status|install] [--json]\n\n\
         Shows which FFmpeg/ffprobe binaries Ars uses, or downloads Ars's verified\n\
         FFmpeg build into Ars's data directory."
    );
}
