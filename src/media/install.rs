use super::process::{ProcessError, run_command_cancelable};
use super::sha256::Sha256;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, atomic::AtomicBool};

static EXTRA_BUNDLE_DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Registers additional local directories to search for bundled `ffmpeg`/`ffprobe`
/// when Ars runs embedded inside a host plugin (e.g. `Ars.aex`). Never called by
/// standalone `ars.exe`.
pub fn register_plugin_dirs(dirs: Vec<PathBuf>) {
    let _ = EXTRA_BUNDLE_DIRS.set(dirs);
}

#[derive(Clone, Debug)]
pub struct FfmpegPaths {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

#[cfg(windows)]
const FFMPEG_EXE: &str = "ffmpeg.exe";
#[cfg(windows)]
const FFPROBE_EXE: &str = "ffprobe.exe";
#[cfg(not(windows))]
const FFMPEG_EXE: &str = "ffmpeg";
#[cfg(not(windows))]
const FFPROBE_EXE: &str = "ffprobe";

pub fn managed_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tools").join("ffmpeg")
}

fn pair_in_dir(dir: &Path) -> Option<FfmpegPaths> {
    let ffmpeg = dir.join(FFMPEG_EXE);
    let ffprobe = dir.join(FFPROBE_EXE);
    if ffmpeg.is_file() && ffprobe.is_file() {
        Some(FfmpegPaths { ffmpeg, ffprobe })
    } else {
        None
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    // An empty or relative entry means "whatever folder Ars was started from", which could be
    // a downloads folder holding a planted ffmpeg.exe.
    for dir in std::env::split_paths(&paths).filter(|d| d.is_absolute()) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Where the FFmpeg that comes with Ars can be: beside the app, or in `lib` after a Linux install.
fn bundled_dirs(app_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![app_dir.join("ffmpeg"), app_dir.to_path_buf()];
    dirs.extend(installed_dir(app_dir));
    dirs
}

/// Where a Linux install keeps it.
fn installed_dir(app_dir: &Path) -> Option<PathBuf> {
    let prefix = app_dir.parent().filter(|_| cfg!(not(windows)))?;
    Some(prefix.join("lib/ars/ffmpeg"))
}

/// The FFmpeg for playing. An installed Ars is in `/usr/bin`, beside the one of the system, which
/// the tools use because it can have better encoders. Ours needs less memory.
pub fn discover_ffmpeg_for_player(data_dir: &Path) -> Option<FfmpegPaths> {
    let app = std::env::current_exe().ok();
    let own = app
        .as_deref()
        .and_then(Path::parent)
        .and_then(installed_dir);
    own.and_then(|dir| pair_in_dir(&dir))
        .or_else(|| discover_ffmpeg(data_dir))
}

/// Checks (1) the FFmpeg that comes with Ars, (2) registered plugin/Ars dirs (embedded mode),
/// (3) `<data_dir>/tools/ffmpeg/`, (4) `PATH`.
pub fn discover_ffmpeg(data_dir: &Path) -> Option<FfmpegPaths> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(found) = bundled_dirs(dir).iter().find_map(|dir| pair_in_dir(dir))
    {
        return Some(found);
    }
    if let Some(extra) = EXTRA_BUNDLE_DIRS.get() {
        for base in extra {
            if let Some(found) = bundled_dirs(base).iter().find_map(|dir| pair_in_dir(dir)) {
                return Some(found);
            }
        }
    }
    if let Some(found) = pair_in_dir(&managed_dir(data_dir)) {
        return Some(found);
    }
    let ffmpeg = find_on_path(FFMPEG_EXE)?;
    let ffprobe = find_on_path(FFPROBE_EXE)?;
    Some(FfmpegPaths { ffmpeg, ffprobe })
}

fn why(error: ProcessError) -> String {
    match error {
        ProcessError::Canceled => "Canceled.".into(),
        ProcessError::Io(message) => message,
    }
}

fn verify_pair_runs(paths: &FfmpegPaths, cancel: &AtomicBool) -> Result<(), String> {
    for bin in [&paths.ffmpeg, &paths.ffprobe] {
        let out = run_command_cancelable(bin, &[OsString::from("-version")], cancel, None)
            .map_err(why)?;
        if !out.success {
            return Err(format!(
                "Downloaded binary failed to run: {}",
                bin.display()
            ));
        }
    }
    Ok(())
}

fn find_named_file_recursive(root: &Path, target: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::engine::is_reparse_or_symlink(&path, &meta) {
            continue;
        }
        if meta.file_type().is_file() {
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(target))
            {
                return Some(path);
            }
        } else if meta.file_type().is_dir()
            && let Some(found) = find_named_file_recursive(&path, target)
        {
            return Some(found);
        }
    }
    None
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = fs::File::open(crate::engine::extended_path(path)).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn parse_checksum_for(listing: &str, filename: &str) -> Option<String> {
    for line in listing.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        let name = name.trim_start_matches('*');
        if name == filename && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

struct DownloadSpec {
    url: &'static str,
    archive_name: &'static str,
    pinned_sha256: Option<&'static str>,
    checksums_url: Option<&'static str>,
}

fn platform_spec() -> Result<DownloadSpec, String> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        return Ok(DownloadSpec {
            url: "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip",
            archive_name: "ffmpeg-9.1-essentials_build.zip",
            pinned_sha256: Some("b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd"),
            checksums_url: None,
        });
    }
    #[cfg(all(windows, target_arch = "aarch64"))]
    {
        return Ok(DownloadSpec {
            url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/ffmpeg-n8.1-latest-winarm64-lgpl-8.1.zip",
            archive_name: "ffmpeg-n8.1-latest-winarm64-lgpl-8.1.zip",
            pinned_sha256: None,
            checksums_url: Some(
                "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/checksums.sha256",
            ),
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Ok(DownloadSpec {
            url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz",
            archive_name: "ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz",
            pinned_sha256: None,
            checksums_url: Some(
                "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/checksums.sha256",
            ),
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return Ok(DownloadSpec {
            url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/ffmpeg-n8.1-latest-linuxarm64-lgpl-8.1.tar.xz",
            archive_name: "ffmpeg-n8.1-latest-linuxarm64-lgpl-8.1.tar.xz",
            pinned_sha256: None,
            checksums_url: Some(
                "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/checksums.sha256",
            ),
        });
    }
    #[allow(unreachable_code)]
    Err("Automatic FFmpeg download is not supported on this platform.".into())
}

fn curl_bin() -> PathBuf {
    #[cfg(windows)]
    {
        super::process::windows_program("curl.exe")
    }
    #[cfg(not(windows))]
    {
        "curl".into()
    }
}

fn tar_bin() -> PathBuf {
    #[cfg(windows)]
    {
        super::process::windows_program("tar.exe")
    }
    #[cfg(not(windows))]
    {
        "tar".into()
    }
}

fn is_safe_archive_entry(entry: &str) -> bool {
    let trimmed = entry.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains('\0') {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    for part in trimmed.split(['/', '\\']) {
        if part == ".." {
            return false;
        }
    }
    true
}

fn ensure_real_dir(path: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_dir() || crate::engine::is_reparse_or_symlink(path, &meta) {
            return Err("Refusing to write FFmpeg through a symlink or junction.".into());
        }
        return Ok(());
    }
    fs::create_dir_all(path).map_err(|e| e.to_string())?;
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_dir() || crate::engine::is_reparse_or_symlink(path, &meta) {
        return Err("Refusing to write FFmpeg through a symlink or junction.".into());
    }
    Ok(())
}

/// Removes what a download left behind that crashed or was killed. The player and the tools are
/// two programs, so the other one may be downloading right now.
pub fn sweep_stages(data_dir: &Path) {
    let entries = fs::read_dir(data_dir.join("tools")).into_iter().flatten();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let owner = name.to_str().and_then(|name| name.strip_prefix("stage-"));
        let is_dead = owner.is_some_and(|pid| {
            pid.parse()
                .is_ok_and(|pid| !super::fs_safe::is_pid_alive(pid))
        });
        if is_dead
            && fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_dir() && !crate::engine::is_reparse_or_symlink(&path, &m))
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Downloads FFmpeg into `<data_dir>/tools/ffmpeg/`, verifies SHA-256 before extraction,
/// validates archive member paths, extracts only `ffmpeg` and `ffprobe`, and confirms both run.
pub fn download_ffmpeg(
    data_dir: &Path,
    cancel: &AtomicBool,
    on_status: &mut dyn FnMut(&str),
) -> Result<FfmpegPaths, String> {
    let spec = platform_spec()?;
    let target_dir = managed_dir(data_dir);
    let tools = data_dir.join("tools");
    ensure_real_dir(&tools)?;
    if fs::symlink_metadata(&target_dir).is_ok() {
        ensure_real_dir(&target_dir)?;
    }
    sweep_stages(data_dir);
    let stage = tools.join(format!("stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    let archive = stage.join(spec.archive_name);

    let result = (|| {
        let expected_hash = if let Some(pinned) = spec.pinned_sha256 {
            pinned.to_owned()
        } else if let Some(cs_url) = spec.checksums_url {
            on_status("Fetching FFmpeg checksum…");
            let out = run_command_cancelable(
                &curl_bin(),
                &[
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--tlsv1.2",
                    "--max-filesize",
                    "1048576",
                    "--connect-timeout",
                    "15",
                    "--max-time",
                    "30",
                    "--",
                    cs_url,
                ]
                .map(OsString::from),
                cancel,
                None,
            )
            .map_err(why)?;
            if !out.success {
                return Err(format!("Could not fetch checksum file: {}", out.stderr));
            }
            let listing = out.stdout_lines.join("\n");
            parse_checksum_for(&listing, spec.archive_name)
                .ok_or_else(|| "Checksum entry not found for this FFmpeg archive.".to_owned())?
        } else {
            return Err("No checksum available for FFmpeg download.".into());
        };

        on_status("Downloading FFmpeg…");
        let dl = run_command_cancelable(
            &curl_bin(),
            &[
                OsString::from("-fsSL"),
                OsString::from("--proto"),
                OsString::from("=https"),
                OsString::from("--proto-redir"),
                OsString::from("=https"),
                OsString::from("--tlsv1.2"),
                OsString::from("--max-filesize"),
                OsString::from("268435456"),
                OsString::from("--connect-timeout"),
                OsString::from("15"),
                OsString::from("--max-time"),
                OsString::from("600"),
                OsString::from("-o"),
                archive.as_os_str().to_os_string(),
                OsString::from("--"),
                OsString::from(spec.url),
            ],
            cancel,
            None,
        )
        .map_err(why)?;
        if !dl.success {
            return Err(format!("FFmpeg download failed: {}", dl.stderr.trim()));
        }

        on_status("Verifying checksum…");
        let actual_hash = sha256_file(&archive)?;
        if actual_hash != expected_hash {
            return Err(format!(
                "Checksum mismatch for FFmpeg archive (expected {expected_hash}, got {actual_hash})."
            ));
        }

        on_status("Extracting FFmpeg…");
        let listing = run_command_cancelable(
            &tar_bin(),
            &[OsString::from("-tf"), archive.as_os_str().to_os_string()],
            cancel,
            None,
        )
        .map_err(why)?;
        if !listing.success {
            return Err(format!(
                "Could not inspect FFmpeg archive: {}",
                listing.stderr.trim()
            ));
        }
        if listing
            .stdout_lines
            .iter()
            .any(|e| !is_safe_archive_entry(e))
        {
            return Err("FFmpeg archive contains an unsafe file path.".into());
        }
        let extract_dir = stage.join("extracted");
        fs::create_dir_all(&extract_dir).map_err(|e| e.to_string())?;
        #[cfg(target_os = "linux")]
        let tar_args = vec![
            OsString::from("--no-same-owner"),
            OsString::from("--no-same-permissions"),
            OsString::from("-xf"),
            archive.as_os_str().to_os_string(),
            OsString::from("-C"),
            extract_dir.as_os_str().to_os_string(),
        ];
        #[cfg(not(target_os = "linux"))]
        let tar_args = vec![
            OsString::from("-xf"),
            archive.as_os_str().to_os_string(),
            OsString::from("-C"),
            extract_dir.as_os_str().to_os_string(),
        ];
        let ex = run_command_cancelable(&tar_bin(), &tar_args, cancel, None).map_err(why)?;
        if !ex.success {
            return Err(format!(
                "Could not extract FFmpeg archive: {}",
                ex.stderr.trim()
            ));
        }

        let ff = find_named_file_recursive(&extract_dir, FFMPEG_EXE)
            .ok_or("FFmpeg binary not found in archive.")?;
        let fp = find_named_file_recursive(&extract_dir, FFPROBE_EXE)
            .ok_or("ffprobe binary not found in archive.")?;

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&ff, &fp] {
                if let Ok(mut perms) = fs::metadata(p).map(|m| m.permissions()) {
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(p, perms);
                }
            }
        }

        // Verify staged binaries run BEFORE touching the managed install folder.
        let staged_paths = FfmpegPaths {
            ffmpeg: ff.clone(),
            ffprobe: fp.clone(),
        };
        on_status("Checking FFmpeg…");
        verify_pair_runs(&staged_paths, cancel)?;

        ensure_real_dir(&target_dir)?;
        let final_ff = target_dir.join(FFMPEG_EXE);
        let final_fp = target_dir.join(FFPROBE_EXE);
        // Copy both to `.part` files first so an interrupted copy never leaves a
        // truncated binary that discovery would trust on the next launch.
        let part_ff = target_dir.join(format!("{FFMPEG_EXE}.part"));
        let part_fp = target_dir.join(format!("{FFPROBE_EXE}.part"));
        let copy_parts = || -> Result<(), String> {
            fs::copy(&ff, &part_ff).map_err(|e| e.to_string())?;
            fs::copy(&fp, &part_fp).map_err(|e| e.to_string())?;
            Ok(())
        };
        if let Err(e) = copy_parts() {
            let _ = fs::remove_file(&part_ff);
            let _ = fs::remove_file(&part_fp);
            return Err(format!("Could not install FFmpeg: {e}"));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&part_ff, &part_fp] {
                if let Ok(mut perms) = fs::metadata(p).map(|m| m.permissions()) {
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(p, perms);
                }
            }
            fs::rename(&part_ff, &final_ff).map_err(|e| {
                let _ = fs::remove_file(&part_ff);
                let _ = fs::remove_file(&part_fp);
                e.to_string()
            })?;
            fs::rename(&part_fp, &final_fp).map_err(|e| {
                let _ = fs::remove_file(&part_fp);
                e.to_string()
            })?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let bak_ff = target_dir.join(format!("{FFMPEG_EXE}.bak"));
            let bak_fp = target_dir.join(format!("{FFPROBE_EXE}.bak"));
            let _ = fs::remove_file(&bak_ff);
            let _ = fs::remove_file(&bak_fp);
            let had_ff = final_ff.exists() && fs::rename(&final_ff, &bak_ff).is_ok();
            let had_fp = final_fp.exists() && fs::rename(&final_fp, &bak_fp).is_ok();
            if let Err(e) = fs::rename(&part_ff, &final_ff) {
                if had_ff {
                    let _ = fs::rename(&bak_ff, &final_ff);
                }
                if had_fp {
                    let _ = fs::rename(&bak_fp, &final_fp);
                }
                let _ = fs::remove_file(&part_ff);
                let _ = fs::remove_file(&part_fp);
                return Err(e.to_string());
            }
            if let Err(e) = fs::rename(&part_fp, &final_fp) {
                let _ = fs::remove_file(&final_ff);
                if had_ff {
                    let _ = fs::rename(&bak_ff, &final_ff);
                }
                if had_fp {
                    let _ = fs::rename(&bak_fp, &final_fp);
                }
                let _ = fs::remove_file(&part_fp);
                return Err(e.to_string());
            }
            let _ = fs::remove_file(&bak_ff);
            let _ = fs::remove_file(&bak_fp);
        }

        Ok(FfmpegPaths {
            ffmpeg: final_ff,
            ffprobe: final_fp,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_entry_validation_rejects_traversal_and_absolute_paths() {
        assert!(is_safe_archive_entry("ffmpeg-8.1/bin/ffmpeg"));
        assert!(is_safe_archive_entry("ffmpeg-8.1/bin/ffprobe"));
        assert!(is_safe_archive_entry("./ffmpeg-8.1/bin/ffmpeg"));
        assert!(!is_safe_archive_entry("../evil"));
        assert!(!is_safe_archive_entry("a/../../b"));
        assert!(!is_safe_archive_entry("/etc/passwd"));
        assert!(!is_safe_archive_entry("\\Windows\\System32\\cmd.exe"));
        assert!(!is_safe_archive_entry("C:\\evil.exe"));
        assert!(!is_safe_archive_entry("ffmpeg\0bad"));
    }

    #[test]
    fn parse_checksum_matches_exact_filename() {
        let hash = "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd";
        let listing = format!("{hash} *ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz\n");
        assert_eq!(
            parse_checksum_for(&listing, "ffmpeg-n8.1-latest-linux64-lgpl-8.1.tar.xz").as_deref(),
            Some(hash)
        );
        assert_eq!(parse_checksum_for(&listing, "other.tar.xz"), None);
    }

    #[test]
    fn hashes_file_streaming() {
        let path = std::env::temp_dir().join(format!("ars-sha-test-{}.bin", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let got = sha256_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            got,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn only_downloads_of_programs_that_are_gone_are_swept() {
        let data = std::env::temp_dir().join(format!("ars-sweep-{}", std::process::id()));
        let tools = data.join("tools");
        // No program has this number: they are multiples of 4 on Windows, and below 2^22 on Linux.
        let names = [
            format!("stage-{}", std::process::id()),
            "stage-4194305".into(),
            "stage-other".into(),
            "ffmpeg".into(),
        ];
        for name in &names {
            fs::create_dir_all(tools.join(name)).unwrap();
        }
        sweep_stages(&data);
        let left = names.map(|name| tools.join(name).exists());
        let _ = fs::remove_dir_all(&data);
        assert_eq!(left, [true, false, true, true]);
    }
}
