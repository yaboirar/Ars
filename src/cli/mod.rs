//! Full command-line interface for Ars.
//!
//! Runs headlessly before GUI or single-instance startup so every Ars tool works from a Linux
//! terminal, SSH session, or shell script without loading any display backend or altering the
//! player and UI code paths.

mod media_ops;
mod rename;

use crate::engine;
use crate::media::{self, JobProgress, MediaError};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// How `main()` should continue after inspecting command-line arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// No CLI subcommand matched; continue with normal GUI / player startup.
    Gui,
    /// User asked to play files (`ars play <files...>`); route straight into Ars Player.
    Play(Vec<PathBuf>),
    /// CLI command finished with this process exit code.
    Handled(i32),
}

static CANCELLED: AtomicBool = AtomicBool::new(false);

pub(super) fn cancel_flag() -> &'static AtomicBool {
    &CANCELLED
}

#[cfg(target_os = "linux")]
extern "C" fn handle_sigint(_sig: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn install_signal_handler() {
    CANCELLED.store(false, Ordering::Relaxed);
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_sigint as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_sigint as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn install_signal_handler() {
    CANCELLED.store(false, Ordering::Relaxed);
}

pub(super) fn stderr_is_tty() -> bool {
    #[cfg(target_os = "linux")]
    {
        unsafe { libc::isatty(libc::STDERR_FILENO) != 0 }
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Checks whether `args` invokes a headless CLI command.
///
/// Leaves `ars` (no args), `ars <video>`, `ars --play`, `ars --files`, `ars --remux`,
/// `ars --compress`, `ars --trim`, `ars --diagnose`, `ars --recover`, `ars --tracks`,
/// `ars --benchmark`, `ars --smoke-test`, and `--renderer=*` completely untouched.
pub fn dispatch(args: &[OsString]) -> Dispatch {
    let Some(first) = args.get(1).and_then(|s| s.to_str()) else {
        return Dispatch::Gui;
    };
    let rest = &args[2..];

    match first {
        "-h" | "--help" | "help" => {
            let topic = rest.first().and_then(|s| s.to_str());
            Dispatch::Handled(print_help(topic))
        }
        "-V" | "--version" | "version" => {
            println!("ars {}", crate::APP_VERSION);
            Dispatch::Handled(0)
        }
        "play" => handle_play(rest),
        "info" | "probe" => run_subcommand(|| media_ops::run_info(rest)),
        "rename" => run_subcommand(|| rename::run_rename(rest)),
        "undo" => run_subcommand(|| rename::run_undo(rest)),
        "remux" | "convert" => run_subcommand(|| media_ops::run_remux(rest)),
        "compress" => run_subcommand(|| media_ops::run_compress(rest)),
        "trim" => run_subcommand(|| media_ops::run_trim(rest)),
        "join" => run_subcommand(|| media_ops::run_join(rest)),
        "diagnose" => run_subcommand(|| media_ops::run_diagnose(rest, false)),
        "fix" => run_subcommand(|| media_ops::run_diagnose(rest, true)),
        "recover" => run_subcommand(|| media_ops::run_recover(rest)),
        "tracks" => run_subcommand(|| media_ops::run_tracks(rest)),
        "ffmpeg" => run_subcommand(|| media_ops::run_ffmpeg(rest)),
        _ => Dispatch::Gui,
    }
}

fn run_subcommand(f: impl FnOnce() -> Result<i32, CliError>) -> Dispatch {
    install_signal_handler();
    let code = match f() {
        Ok(code) => code,
        Err(CliError::Canceled) => {
            eprintln!("Canceled.");
            130
        }
        Err(CliError::Usage(msg)) => {
            eprintln!("error: {msg}");
            2
        }
        Err(CliError::Failed(msg)) => {
            eprintln!("error: {msg}");
            1
        }
    };
    media::sandbox::end_starts();
    Dispatch::Handled(code)
}

fn handle_play(args: &[OsString]) -> Dispatch {
    if args.is_empty() || has_help_flag(args) {
        print_play_help();
        return Dispatch::Handled(0);
    }
    let mut files = Vec::new();
    let mut literal = false;
    for arg in args {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal && arg.to_string_lossy().starts_with('-') {
            eprintln!(
                "error: unknown option '{}' for 'play' (run 'ars help play')",
                arg.to_string_lossy()
            );
            return Dispatch::Handled(2);
        }
        if !arg.is_empty() {
            files.push(abs_path(Path::new(arg)));
        }
    }
    if files.is_empty() {
        eprintln!("error: pass at least one video or audio file to play");
        return Dispatch::Handled(2);
    }
    Dispatch::Play(files)
}

#[derive(Debug)]
pub(super) enum CliError {
    Usage(String),
    Failed(String),
    Canceled,
}

impl From<MediaError> for CliError {
    fn from(err: MediaError) -> Self {
        match err {
            MediaError::Canceled => Self::Canceled,
            MediaError::Failed(msg) => Self::Failed(msg),
        }
    }
}

pub(super) fn has_help_flag(args: &[OsString]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
    }
    false
}

/// Converts a potentially relative CLI path to an absolute path so `parent()` is always a real
/// directory (needed by disk-space checks and sibling temp files).
pub(super) fn abs_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Reads the value for an option like `--flag value` or `--flag=value`.
pub(super) fn take_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut std::slice::Iter<'a, OsString>,
) -> Result<String, CliError> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    let next = iter
        .next()
        .ok_or_else(|| CliError::Usage(format!("missing value for {flag}")))?;
    next.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CliError::Usage(format!("non-UTF-8 value for {flag}")))
}

/// Reads a path value for an option like `-o path` or `--output=path`.
pub(super) fn take_path<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut std::slice::Iter<'a, OsString>,
) -> Result<PathBuf, CliError> {
    if let Some(v) = inline {
        if v.is_empty() {
            return Err(CliError::Usage(format!("empty path for {flag}")));
        }
        return Ok(PathBuf::from(v));
    }
    let next = iter
        .next()
        .ok_or_else(|| CliError::Usage(format!("missing path for {flag}")))?;
    if next.is_empty() {
        return Err(CliError::Usage(format!("empty path for {flag}")));
    }
    Ok(PathBuf::from(next))
}

/// Splits `--name=value` into `("--name", Some("value"))` or returns `(raw, None)`.
pub(super) fn split_flag(raw: &str) -> (&str, Option<&str>) {
    if raw.starts_with("--")
        && let Some((k, v)) = raw.split_once('=')
    {
        return (k, Some(v));
    }
    (raw, None)
}

/// Moves a newly created Ars output file to a user-requested `-o <dest>` path (supporting both a
/// file target and an existing destination directory, and falling back cleanly across filesystems).
pub(super) fn relocate_output(actual: &Path, requested: &Path) -> Result<PathBuf, CliError> {
    let target = if requested.is_dir() {
        let name = actual
            .file_name()
            .ok_or_else(|| CliError::Failed("invalid output filename".into()))?;
        requested.join(name)
    } else {
        requested.to_path_buf()
    };
    let target = abs_path(&target);
    if engine::key(actual) == engine::key(&target) {
        return Ok(actual.to_path_buf());
    }
    if std::fs::symlink_metadata(engine::extended_path(&target)).is_ok() {
        return Err(CliError::Failed(format!(
            "output already exists: {} (original output kept at {})",
            target.display(),
            actual.display()
        )));
    }
    let Some(parent) = target.parent() else {
        return Err(CliError::Failed(format!(
            "invalid output path: {}",
            target.display()
        )));
    };
    if !parent.is_dir() {
        return Err(CliError::Failed(format!(
            "output directory does not exist: {} (original output kept at {})",
            parent.display(),
            actual.display()
        )));
    }
    match engine::move_no_replace(actual, &target) {
        Ok(()) => Ok(target),
        Err(_) => {
            // Cross-filesystem fallback: copy into a sibling temp file, then move into place.
            let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("tmp");
            let temp = media::fs_safe::TempFileGuard::new(parent, ext)
                .map_err(|e| CliError::Failed(format!("could not create temp file: {e}")))?;
            std::fs::copy(
                engine::extended_path(actual),
                engine::extended_path(&temp.0),
            )
            .map_err(|e| {
                CliError::Failed(format!(
                    "could not copy output to {}: {e} (original output kept at {})",
                    target.display(),
                    actual.display()
                ))
            })?;
            engine::move_no_replace(&temp.0, &target).map_err(|e| {
                CliError::Failed(format!(
                    "could not place output at {}: {e} (original output kept at {})",
                    target.display(),
                    actual.display()
                ))
            })?;
            let _ = std::fs::remove_file(engine::extended_path(actual));
            Ok(target)
        }
    }
}

/// Validates a custom `-o` path up front before spending time encoding.
pub(super) fn validate_output_target(dest: &Path, multi_input: bool) -> Result<PathBuf, CliError> {
    let dest = abs_path(dest);
    if multi_input {
        if !dest.is_dir() {
            return Err(CliError::Usage(format!(
                "--output must be an existing directory when processing multiple files: {}",
                dest.display()
            )));
        }
        return Ok(dest);
    }
    if dest.is_dir() {
        return Ok(dest);
    }
    if std::fs::symlink_metadata(engine::extended_path(&dest)).is_ok() {
        return Err(CliError::Failed(format!(
            "output file already exists: {}",
            dest.display()
        )));
    }
    if let Some(parent) = dest.parent()
        && !parent.is_dir()
    {
        return Err(CliError::Failed(format!(
            "output directory does not exist: {}",
            parent.display()
        )));
    }
    Ok(dest)
}

/// Terminal progress line helper (writes only to TTY stderr unless quiet/JSON).
pub(super) struct ProgressLine {
    enabled: bool,
    shown: bool,
    prefix: String,
}

impl ProgressLine {
    pub(super) fn new(prefix: impl Into<String>, quiet: bool, json: bool) -> Self {
        Self {
            enabled: !quiet && !json && stderr_is_tty(),
            shown: false,
            prefix: prefix.into(),
        }
    }

    pub(super) fn update(&mut self, progress: JobProgress) {
        if !self.enabled {
            return;
        }
        let mut stderr = io::stderr().lock();
        let pct = progress
            .fraction
            .map(|f| format!("{:3.0}%", (f.clamp(0.0, 1.0)) * 100.0))
            .unwrap_or_else(|| " ...".into());
        let eta = progress
            .secs_left
            .filter(|s| s.is_finite() && *s >= 1.0)
            .map(|s| format!(" ({} left)", media::format_duration(s)))
            .unwrap_or_default();
        let _ = write!(
            stderr,
            "\r\x1b[2K{}: {} {}{}",
            self.prefix, pct, progress.status, eta
        );
        let _ = stderr.flush();
        self.shown = true;
    }

    pub(super) fn update_fraction(&mut self, label: &str, fraction: Option<f32>) {
        self.update(JobProgress {
            fraction,
            secs_left: None,
            status: label.into(),
        });
    }

    pub(super) fn finish(&mut self) {
        if self.shown {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
            self.shown = false;
        }
    }
}

impl Drop for ProgressLine {
    fn drop(&mut self) {
        self.finish();
    }
}

pub(super) fn print_json<T: serde::Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| CliError::Failed(format!("failed to serialize JSON: {e}")))?;
    println!("{text}");
    Ok(())
}

fn print_help(topic: Option<&str>) -> i32 {
    match topic {
        None => {
            println!(
                "Ars {} — Fast local video player & toolkit (GUI + CLI)\n\n\
                 USAGE:\n  \
                   ars                          Open the desktop app\n  \
                   ars <video...>               Play video(s) in Ars Player\n  \
                   ars <command> [options]      Run a tool from the terminal\n\n\
                 COMMANDS:\n  \
                   play       Open file(s) in Ars Player\n  \
                   info       Inspect streams, codecs, duration, and faststart (alias: probe)\n  \
                   rename     Batch-rename episodes and movies with preview & undo\n  \
                   undo       Undo the last rename batch\n  \
                   remux      Losslessly change container format (alias: convert)\n  \
                   compress   Compress video by preset (high/medium/small) or target size\n  \
                   trim       Keep or cut out a time range (fast lossless or exact)\n  \
                   join       Join multiple videos together (fast lossless or exact)\n  \
                   diagnose   Scan videos for playback issues (optionally --fix)\n  \
                   fix        Repair playback issues (remux/rebuild timestamps & index)\n  \
                   recover    Recover damaged or truncated MP4/MOV/MKV/AVI recordings\n  \
                   tracks     List, filter, reorder, add, or extract audio & subtitle tracks\n  \
                   ffmpeg     Show discovered FFmpeg/ffprobe paths or download FFmpeg\n  \
                   help       Show help for a command\n  \
                   version    Show Ars version\n\n\
                 GUI LAUNCH FLAGS (existing desktop integration):\n  \
                   --play, --files, --remux, --compress, --trim, --diagnose, --recover, --tracks\n\n\
                 Run 'ars help <command>' or 'ars <command> --help' for command options.",
                crate::APP_VERSION
            );
            0
        }
        Some("play") => {
            print_play_help();
            0
        }
        Some("info" | "probe") => {
            media_ops::print_info_help();
            0
        }
        Some("rename") => {
            rename::print_rename_help();
            0
        }
        Some("undo") => {
            rename::print_undo_help();
            0
        }
        Some("remux" | "convert") => {
            media_ops::print_remux_help();
            0
        }
        Some("compress") => {
            media_ops::print_compress_help();
            0
        }
        Some("trim") => {
            media_ops::print_trim_help();
            0
        }
        Some("join") => {
            media_ops::print_join_help();
            0
        }
        Some("diagnose" | "fix") => {
            media_ops::print_diagnose_help();
            0
        }
        Some("recover") => {
            media_ops::print_recover_help();
            0
        }
        Some("tracks") => {
            media_ops::print_tracks_help();
            0
        }
        Some("ffmpeg") => {
            media_ops::print_ffmpeg_help();
            0
        }
        Some(other) => {
            eprintln!("error: unknown help topic '{other}' (run 'ars --help')");
            2
        }
    }
}

fn print_play_help() {
    println!(
        "USAGE:\n  \
           ars play <file...>\n  \
           ars <file...>\n\n\
         Opens one or more video or audio files in Ars Player (reuses an open player window)."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaBackend;

    fn os(xs: &[&str]) -> Vec<OsString> {
        xs.iter().map(OsString::from).collect()
    }

    #[test]
    fn dispatch_preserves_all_existing_gui_invocations() {
        assert_eq!(dispatch(&os(&["ars"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "movie.mkv"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "--play", "a.mkv"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "--files", "a.mkv"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "--remux", "a.mkv"])), Dispatch::Gui);
        assert_eq!(
            dispatch(&os(&["ars", "--compress", "a.mkv"])),
            Dispatch::Gui
        );
        assert_eq!(dispatch(&os(&["ars", "--trim", "a.mkv"])), Dispatch::Gui);
        assert_eq!(
            dispatch(&os(&["ars", "--diagnose", "a.mkv"])),
            Dispatch::Gui
        );
        assert_eq!(dispatch(&os(&["ars", "--recover", "a.mkv"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "--tracks", "a.mkv"])), Dispatch::Gui);
        assert_eq!(dispatch(&os(&["ars", "--renderer=wgpu"])), Dispatch::Gui);
        assert_eq!(
            dispatch(&os(&["ars", "--software-rendering"])),
            Dispatch::Gui
        );
    }

    #[test]
    fn dispatch_routes_help_version_and_play() {
        assert_eq!(dispatch(&os(&["ars", "--help"])), Dispatch::Handled(0));
        assert_eq!(dispatch(&os(&["ars", "-h"])), Dispatch::Handled(0));
        assert_eq!(
            dispatch(&os(&["ars", "help", "rename"])),
            Dispatch::Handled(0)
        );
        assert_eq!(dispatch(&os(&["ars", "--version"])), Dispatch::Handled(0));
        assert_eq!(dispatch(&os(&["ars", "-V"])), Dispatch::Handled(0));
        assert_eq!(dispatch(&os(&["ars", "version"])), Dispatch::Handled(0));
        assert_eq!(
            dispatch(&os(&["ars", "help", "unknown-cmd"])),
            Dispatch::Handled(2)
        );

        match dispatch(&os(&["ars", "play", "clip.mkv"])) {
            Dispatch::Play(files) => {
                assert_eq!(files.len(), 1);
                assert!(files[0].is_absolute());
                assert!(files[0].ends_with("clip.mkv"));
            }
            other => panic!("expected Dispatch::Play, got {other:?}"),
        }
    }

    #[test]
    fn subcommand_help_flags_exit_zero() {
        for cmd in [
            "info", "probe", "rename", "undo", "remux", "convert", "compress", "trim", "join",
            "diagnose", "fix", "recover", "tracks", "ffmpeg", "play",
        ] {
            assert_eq!(
                dispatch(&os(&["ars", cmd, "--help"])),
                Dispatch::Handled(0),
                "{cmd} --help failed"
            );
        }
    }

    #[test]
    fn cli_usage_and_missing_file_exit_codes() {
        assert_eq!(
            dispatch(&os(&["ars", "remux", "clip.mkv"])),
            Dispatch::Handled(2)
        );
        assert_eq!(
            dispatch(&os(&["ars", "trim", "clip.mkv"])),
            Dispatch::Handled(2)
        );
        assert_eq!(
            dispatch(&os(&["ars", "join", "only-one.mkv"])),
            Dispatch::Handled(2)
        );
        assert_eq!(
            dispatch(&os(&["ars", "rename", "--unknown-flag", "."])),
            Dispatch::Handled(2)
        );
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "info",
                "/nonexistent/ars-cli-missing-video.mkv"
            ])),
            Dispatch::Handled(1)
        );
    }

    #[test]
    fn rename_dry_run_apply_and_undo_roundtrip() {
        let root = std::env::temp_dir().join(format!("ars-cli-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let videos = root.join("Frieren");
        let data = root.join("data");
        std::fs::create_dir_all(&videos).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let ep1 = videos.join("[SubsPlease] Frieren - 01 (1080p) [A1B2C3D4].mkv");
        let ep2 = videos.join("[SubsPlease] Frieren - 02 (1080p) [B5F6A7C8].mkv");
        std::fs::write(&ep1, b"ep1").unwrap();
        std::fs::write(&ep2, b"ep2").unwrap();

        let data_s = data.to_str().unwrap();
        let videos_s = videos.to_str().unwrap();

        // Dry run leaves files untouched.
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "rename",
                "--dry-run",
                "--json",
                "--data-dir",
                data_s,
                videos_s,
            ])),
            Dispatch::Handled(0)
        );
        assert!(ep1.is_file() && ep2.is_file());

        // Real rename renames both files and records undo journal.
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "rename",
                "--quiet",
                "--data-dir",
                data_s,
                videos_s,
            ])),
            Dispatch::Handled(0)
        );
        let new1 = videos.join("Frieren S01E01.mkv");
        let new2 = videos.join("Frieren S01E02.mkv");
        assert!(new1.is_file() && new2.is_file());
        assert!(!ep1.exists() && !ep2.exists());

        // Undo restores original filenames.
        assert_eq!(
            dispatch(&os(&["ars", "undo", "--json", "--data-dir", data_s])),
            Dispatch::Handled(0)
        );
        assert!(ep1.is_file() && ep2.is_file());
        assert!(!new1.exists() && !new2.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_movie_replace_presets_and_tags() {
        let root = std::env::temp_dir().join(format!("ars-cli-movie-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let movie = root.join("Spirited.Away.2001.1080p.BluRay.mkv");
        std::fs::write(&movie, b"movie").unwrap();

        assert_eq!(
            dispatch(&os(&["ars", "rename", "--list-presets"])),
            Dispatch::Handled(0)
        );
        assert_eq!(
            dispatch(&os(&["ars", "rename", "--list-tags"])),
            Dispatch::Handled(0)
        );

        assert_eq!(
            dispatch(&os(&[
                "ars",
                "rename",
                "--movie",
                "--movie-format",
                "standard",
                "--replace",
                " =.",
                "--quiet",
                "--data-dir",
                data.to_str().unwrap(),
                movie.to_str().unwrap(),
            ])),
            Dispatch::Handled(0)
        );
        assert!(root.join("Spirited.Away.(2001).mkv").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn media_cli_end_to_end_with_ffmpeg() {
        let Some(ff) = media::install::discover_ffmpeg(&engine::data_dir()) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("ars-cli-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let sub_eng = root.join("eng.srt");
        let sub_jpn = root.join("jpn.srt");
        std::fs::write(&sub_eng, "1\n00:00:00,500 --> 00:00:02,000\nHello\n").unwrap();
        std::fs::write(&sub_jpn, "1\n00:00:00,500 --> 00:00:02,000\nKonnichiwa\n").unwrap();

        let clip1 = root.join("clip1.mkv");
        let clip2 = root.join("clip2.mkv");
        for clip in [&clip1, &clip2] {
            let status = std::process::Command::new(&ff.ffmpeg)
                .args([
                    "-nostdin",
                    "-y",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=4:size=320x240:rate=24",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=4",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=880:duration=4",
                    "-i",
                    sub_eng.to_str().unwrap(),
                    "-i",
                    sub_jpn.to_str().unwrap(),
                    "-map",
                    "0:v",
                    "-map",
                    "1:a",
                    "-map",
                    "2:a",
                    "-map",
                    "3:s",
                    "-map",
                    "4:s",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-crf",
                    "10",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-c:s",
                    "srt",
                    "-metadata:s:a:0",
                    "language=jpn",
                    "-metadata:s:a:1",
                    "language=eng",
                    "-metadata:s:s:0",
                    "language=eng",
                    "-metadata:s:s:1",
                    "language=jpn",
                    clip.to_str().unwrap(),
                ])
                .status()
                .expect("spawn ffmpeg");
            assert!(status.success(), "fixture generation failed");
        }

        let c1 = clip1.to_str().unwrap();
        let c2 = clip2.to_str().unwrap();

        // 1. ffmpeg status & info
        assert_eq!(
            dispatch(&os(&["ars", "ffmpeg", "status", "--json"])),
            Dispatch::Handled(0)
        );
        assert_eq!(
            dispatch(&os(&["ars", "info", "--json", c1])),
            Dispatch::Handled(0)
        );

        // 2. remux (--dry-run and real conversion to MP4)
        assert_eq!(
            dispatch(&os(&["ars", "remux", "--to", "mp4", "--dry-run", c1])),
            Dispatch::Handled(0)
        );
        let remuxed = root.join("remuxed.mp4");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "remux",
                "--to",
                "mp4",
                "-o",
                remuxed.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(remuxed.is_file());

        // 3. compress (--dry-run and real compression)
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "compress",
                "--preset",
                "small",
                "--dry-run",
                c1
            ])),
            Dispatch::Handled(0)
        );
        let compressed = root.join("compressed.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "compress",
                "--preset",
                "small",
                "-o",
                compressed.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(compressed.is_file());
        assert!(
            std::fs::metadata(&compressed).unwrap().len()
                < std::fs::metadata(&clip1).unwrap().len()
        );

        // 4. trim (--exact)
        let trimmed = root.join("trimmed.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "trim",
                "--start",
                "0:01",
                "--end",
                "0:03",
                "--exact",
                "-o",
                trimmed.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(trimmed.is_file());

        // 5. join (--dry-run and real fast lossless join)
        assert_eq!(
            dispatch(&os(&["ars", "join", "--dry-run", "--json", c1, c2])),
            Dispatch::Handled(0)
        );
        let joined = root.join("joined.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "join",
                "--fast",
                "-o",
                joined.to_str().unwrap(),
                "--quiet",
                c1,
                c2,
            ])),
            Dispatch::Handled(0)
        );
        assert!(joined.is_file());

        // 6. diagnose and fix
        assert_eq!(
            dispatch(&os(&["ars", "diagnose", "--json", c1])),
            Dispatch::Handled(0)
        );
        let fixed = root.join("fixed.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "fix",
                "-o",
                fixed.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(fixed.is_file());

        // 7. recover (--inspect and direct salvage)
        assert_eq!(
            dispatch(&os(&["ars", "recover", "--inspect", "--json", c1])),
            Dispatch::Handled(0)
        );
        let recovered = root.join("recovered.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "recover",
                "-o",
                recovered.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(recovered.is_file());

        // 8. tracks (list, filter audio+subs, and extract subtitles)
        assert_eq!(
            dispatch(&os(&["ars", "tracks", "--list", "--json", c1])),
            Dispatch::Handled(0)
        );
        let edited = root.join("edited.mkv");
        assert_eq!(
            dispatch(&os(&[
                "ars",
                "tracks",
                "--audio-only",
                "eng",
                "--sub-only",
                "eng",
                "--remove-tags",
                "-o",
                edited.to_str().unwrap(),
                "--quiet",
                c1,
            ])),
            Dispatch::Handled(0)
        );
        assert!(edited.is_file());

        let backend = media::ffmpeg::FfmpegBackend::new(ff);
        let edited_probe = backend.probe(&edited).unwrap();
        let audio_streams: Vec<_> = edited_probe
            .streams
            .iter()
            .filter(|s| s.kind == media::StreamKind::Audio)
            .collect();
        let sub_streams: Vec<_> = edited_probe
            .streams
            .iter()
            .filter(|s| s.kind == media::StreamKind::Subtitle)
            .collect();
        assert_eq!(audio_streams.len(), 1);
        assert_eq!(audio_streams[0].language.as_deref(), Some("eng"));
        assert_eq!(sub_streams.len(), 1);
        assert_eq!(sub_streams[0].language.as_deref(), Some("eng"));

        assert_eq!(
            dispatch(&os(&["ars", "tracks", "--extract-subs", "--quiet", c1])),
            Dispatch::Handled(0)
        );
        let extracted_srts: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("clip1") && name.ends_with(".srt")
            })
            .collect();
        assert_eq!(extracted_srts.len(), 2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
