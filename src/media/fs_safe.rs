use super::{MediaError, SavedFile};
use crate::engine;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

fn create_sibling_dot_path(dir: &Path, prefix: &str, ext: &str) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let meta = fs::symlink_metadata(engine::extended_path(dir))
        .map_err(|e| format!("Output folder unavailable: {e}"))?;
    if !meta.file_type().is_dir() || engine::is_reparse_or_symlink(dir, &meta) {
        return Err(
            "This folder is a link to another place. Open the real folder and try again.".into(),
        );
    }
    let clean_ext = ext.trim_start_matches('.');
    for _ in 0..10_000 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("{prefix}-{}-{n}.{clean_ext}", std::process::id()));
        if fs::symlink_metadata(engine::extended_path(&candidate)).is_err() {
            return Ok(candidate);
        }
    }
    Err("Could not allocate a unique temporary filename.".into())
}

pub fn create_sibling_temp_path(dir: &Path, ext: &str) -> Result<PathBuf, String> {
    create_sibling_dot_path(dir, ".ars-tmp", ext)
}

pub fn create_sibling_backup_path(dir: &Path, ext: &str) -> Result<PathBuf, String> {
    create_sibling_dot_path(dir, ".ars-bak", ext)
}

fn parse_temp_pid(name: &str) -> Option<u32> {
    // Only sweep scratch temp outputs; never auto-delete `*-bak-*` backups.
    let rest = name.strip_prefix(".ars-tmp-")?;
    let pid_str = rest.split('-').next()?;
    pid_str.parse::<u32>().ok()
}

#[cfg(windows)]
pub(super) fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return true;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            // Access denied (5) means the process exists under another user/elevation.
            return std::io::Error::last_os_error().raw_os_error() == Some(5);
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE
    }
}

#[cfg(target_os = "linux")]
pub(super) fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Removes orphaned `.ars-tmp-<dead-pid>-*` files from `dir` (direct children only).
/// Never touches `*-bak-*` backups or rename staging files.
pub fn sweep_stale_temps_in_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(engine::extended_path(dir)) else {
        return;
    };
    let my_pid = std::process::id();
    for entry in entries.filter_map(Result::ok) {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Some(pid) = parse_temp_pid(name) else {
            continue;
        };
        if pid == my_pid || is_pid_alive(pid) {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(engine::extended_path(&path))
            && meta.file_type().is_file()
            && !engine::is_reparse_or_symlink(&path, &meta)
        {
            let _ = fs::remove_file(engine::extended_path(&path));
        }
    }
}

pub fn required_space_for(source_bytes: u64) -> u64 {
    let headroom = (64 * 1024 * 1024u64).max(source_bytes / 20);
    source_bytes.saturating_add(headroom)
}

#[cfg(windows)]
pub fn free_space_bytes(dir: &Path) -> Result<u64, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let ext = engine::extended_path(dir);
    let wide: Vec<u16> = ext.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_avail = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(free_avail)
    }
}

#[cfg(target_os = "linux")]
pub fn free_space_bytes(dir: &Path) -> Result<u64, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

pub fn check_free_space(dir: &Path, required_bytes: u64) -> Result<u64, String> {
    let avail = free_space_bytes(dir)?;
    if avail < required_bytes {
        return Err(format!(
            "Not enough free space in output folder (need {}, have {}).",
            super::format_bytes(required_bytes),
            super::format_bytes(avail)
        ));
    }
    Ok(avail)
}

pub fn non_colliding_output_path(
    source: &Path,
    target_ext: &str,
    suffix: &str,
) -> Result<PathBuf, String> {
    let parent = source.parent().ok_or("Invalid source path.")?;
    let stem = source
        .file_stem()
        .ok_or("Invalid source filename.")?
        .to_string_lossy();
    let clean_ext = target_ext.trim_start_matches('.');
    let src_ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let same_ext = src_ext.eq_ignore_ascii_case(clean_ext);

    let first = if same_ext {
        parent.join(format!("{stem} ({suffix}).{clean_ext}"))
    } else {
        parent.join(format!("{stem}.{clean_ext}"))
    };
    if fs::symlink_metadata(engine::extended_path(&first)).is_err() {
        return Ok(first);
    }
    for n in 1..10_000u32 {
        let candidate = if n == 1 && !same_ext {
            parent.join(format!("{stem} ({suffix}).{clean_ext}"))
        } else {
            let num = if same_ext { n + 1 } else { n };
            parent.join(format!("{stem} ({suffix} {num}).{clean_ext}"))
        };
        if fs::symlink_metadata(engine::extended_path(&candidate)).is_err() {
            return Ok(candidate);
        }
    }
    Err("Too many files with the same name in this folder.".into())
}

#[cfg(windows)]
fn read_recycle_bin_dword(guid: &str, value_name: &str) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    let subkey =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    let subkey_w: Vec<u16> = std::ffi::OsStr::new(&subkey)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let val_w: Vec<u16> = std::ffi::OsStr::new(value_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let opened =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if opened != 0 {
        return None;
    }
    let mut kind = 0u32;
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut kind,
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if rc == 0 && kind == REG_DWORD && size == 4 {
        Some(data)
    } else {
        None
    }
}

#[cfg(windows)]
fn check_can_recycle(clean_path: &str, file_len: u64) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    const DRIVE_FIXED: u32 = 3;

    if clean_path.starts_with(r"\\") {
        return Err("Network shares do not have a Windows Recycle Bin.".into());
    }
    if clean_path.encode_utf16().count() >= 255 {
        return Err("File path is too long for the Windows Recycle Bin.".into());
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(clean_path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut vol_root = vec![0u16; 261];
    let ok =
        unsafe { GetVolumePathNameW(wide.as_ptr(), vol_root.as_mut_ptr(), vol_root.len() as u32) };
    if ok == 0 {
        return Err("Could not verify Recycle Bin support on this drive.".into());
    }
    let drive_type = unsafe { GetDriveTypeW(vol_root.as_ptr()) };
    if drive_type != DRIVE_FIXED {
        return Err("This drive does not support the Windows Recycle Bin.".into());
    }
    let mut vol_name = vec![0u16; 64];
    let ok_name = unsafe {
        GetVolumeNameForVolumeMountPointW(
            vol_root.as_ptr(),
            vol_name.as_mut_ptr(),
            vol_name.len() as u32,
        )
    };
    if ok_name != 0 {
        let len = vol_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(vol_name.len());
        let name = String::from_utf16_lossy(&vol_name[..len]);
        if let Some(start) = name.find('{')
            && let Some(end) = name[start..].find('}')
        {
            let guid = &name[start..=start + end];
            if read_recycle_bin_dword(guid, "NukeOnDelete").is_some_and(|v| v != 0) {
                return Err("Recycle Bin is disabled for this drive.".into());
            }
            if let Some(max_cap_mib) = read_recycle_bin_dword(guid, "MaxCapacity") {
                let limit_bytes = (u64::from(max_cap_mib)).saturating_mul(1024 * 1024);
                if file_len > limit_bytes {
                    return Err("File is larger than the Recycle Bin limit on this drive.".into());
                }
                return Ok(());
            }
        }
    }
    // Conservative fallback when MaxCapacity isn't configured in registry.
    let mut total_bytes = 0u64;
    let ok_space = unsafe {
        GetDiskFreeSpaceExW(
            vol_root.as_ptr(),
            std::ptr::null_mut(),
            &mut total_bytes,
            std::ptr::null_mut(),
        )
    };
    if ok_space == 0 || (total_bytes > 0 && file_len > total_bytes / 20) {
        return Err("File may exceed the Recycle Bin limit on this drive.".into());
    }
    Ok(())
}

#[cfg(windows)]
pub fn trash_file(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let meta = fs::symlink_metadata(engine::extended_path(path)).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || engine::is_reparse_or_symlink(path, &meta) {
        return Err("Refusing to move a non-regular file or link to Recycle Bin.".into());
    }
    // SHFileOperationW expects double-null-terminated UTF-16 and rejects \\?\ prefixes.
    let raw = path.as_os_str().to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    check_can_recycle(clean, meta.len())?;
    let from: Vec<u16> = Path::new(clean)
        .as_os_str()
        .encode_wide()
        .chain([0u16, 0u16])
        .collect();
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted != 0 {
        return Err(format!(
            "Could not move original to Recycle Bin (code {code})."
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn utc_timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0i64, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    // Howard Hinnant civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}")
}

#[cfg(target_os = "linux")]
fn ensure_private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.to_string()),
    }
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_dir() || engine::is_reparse_or_symlink(path, &meta) {
        return Err("Refusing to move file into a symlinked Trash directory.".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn trash_file(path: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || engine::is_reparse_or_symlink(path, &meta) {
        return Err("Refusing to move a non-regular file or symlink to Trash.".into());
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/share")
        })
        .join("Trash");
    if let Some(parent) = base.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let files_dir = base.join("files");
    let info_dir = base.join("info");
    ensure_private_dir(&base)?;
    ensure_private_dir(&files_dir)?;
    ensure_private_dir(&info_dir)?;
    let name = path
        .file_name()
        .ok_or("Invalid filename.")?
        .to_string_lossy()
        .into_owned();
    let abs = path.canonicalize().map_err(|e| e.to_string())?;
    let mut encoded = String::with_capacity(abs.as_os_str().as_bytes().len());
    for &b in abs.as_os_str().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(b as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{b:02X}");
            }
        }
    }
    let info = format!(
        "[Trash Info]\nPath={encoded}\nDeletionDate={}\n",
        utc_timestamp_now()
    );
    let mut dest_name = name.clone();
    let mut i = 1u32;
    let (info_path, dest) = loop {
        let info_cand = info_dir.join(format!("{dest_name}.trashinfo"));
        let dest_cand = files_dir.join(&dest_name);
        if fs::symlink_metadata(&dest_cand).is_ok() {
            dest_name = format!("{name}.{i}");
            i += 1;
            continue;
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_cand)
        {
            Ok(mut f) => {
                if let Err(e) = f.write_all(info.as_bytes()).and_then(|()| f.sync_data()) {
                    drop(f);
                    let _ = fs::remove_file(&info_cand);
                    return Err(e.to_string());
                }
                break (info_cand, dest_cand);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                dest_name = format!("{name}.{i}");
                i += 1;
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Err(e) = fs::rename(path, &dest) {
        let _ = fs::remove_file(&info_path);
        if e.raw_os_error() == Some(libc::EXDEV) {
            return Err("Original is on a different filesystem than Trash.".into());
        }
        return Err(format!("Could not move original to Trash: {e}"));
    }
    Ok(())
}

/// `wanted`, or the next free name when another program took it while the new file was made.
fn still_free(wanted: &Path) -> PathBuf {
    let free = |p: &Path| fs::symlink_metadata(engine::extended_path(p)).is_err();
    if free(wanted) {
        return wanted.to_path_buf();
    }
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let ext = wanted.extension().unwrap_or_default().to_string_lossy();
    (2..10_000)
        .map(|n| wanted.with_file_name(format!("{stem} ({n}).{ext}")))
        .find(|p| free(p))
        .unwrap_or_else(|| wanted.to_path_buf())
}

/// A file beside the finished ones that is deleted again, unless it was moved to its own place.
pub struct TempFileGuard(pub PathBuf);

impl TempFileGuard {
    pub fn new(dir: &Path, ext: &str) -> Result<Self, MediaError> {
        create_sibling_temp_path(dir, ext)
            .map(Self)
            .map_err(MediaError::Failed)
    }

    pub fn with_text(dir: &Path, ext: &str, text: &str) -> Result<Self, MediaError> {
        let guard = Self::new(dir, ext)?;
        fs::write(engine::extended_path(&guard.0), text.as_bytes())
            .map_err(|e| MediaError::Failed(e.to_string()))?;
        Ok(guard)
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(engine::extended_path(&self.0));
    }
}

/// Puts the finished file in its place, after `verify` has looked at it.
pub fn place(
    temp: &Path,
    source: &Path,
    target: &Path,
    replace_original: bool,
    cancel: &AtomicBool,
    verify: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<SavedFile, MediaError> {
    let placed = finalize_media_output(temp, source, target, replace_original, cancel, verify);
    match placed {
        Ok((output_path, original_trashed, trash_warning)) => Ok(SavedFile {
            output_path,
            original_trashed,
            trash_warning,
        }),
        Err(e) if e == "Canceled." => Err(MediaError::Canceled),
        Err(e) => Err(MediaError::Failed(e)),
    }
}

/// The folder of a video and how big the video is.
pub fn folder_and_size(source: &Path) -> Result<(&Path, u64), MediaError> {
    let folder = source.parent();
    let folder = folder.ok_or_else(|| MediaError::Failed("Invalid source path.".into()))?;
    let meta = fs::symlink_metadata(engine::extended_path(source));
    let meta = meta.map_err(|e| MediaError::Failed(e.to_string()))?;
    Ok((folder, meta.len()))
}

/// Verifies `temp` before touching the source or placing `final_target`, and honors `cancel` until
/// the first file is moved. Returns `(output_path, original_trashed, optional_trash_warning)`.
fn finalize_media_output(
    temp: &Path,
    source: &Path,
    final_target: &Path,
    replace_original: bool,
    cancel: &AtomicBool,
    verify: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(PathBuf, bool, Option<String>), String> {
    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(engine::extended_path(temp));
        return Err("Canceled.".into());
    }
    if let Err(e) = verify(temp) {
        let _ = fs::remove_file(engine::extended_path(temp));
        if cancel.load(Ordering::Relaxed) {
            return Err("Canceled.".into());
        }
        return Err(format!(
            "The new video did not pass the check, so the original was kept. ({e})"
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(engine::extended_path(temp));
        return Err("Canceled.".into());
    }

    let same_slot = engine::key(source) == engine::key(final_target);
    let free_name = if same_slot {
        final_target.to_path_buf()
    } else {
        still_free(final_target)
    };
    let final_target = free_name.as_path();
    if !replace_original {
        if let Err(e) = engine::move_no_replace(temp, final_target) {
            let _ = fs::remove_file(engine::extended_path(temp));
            return Err(format!("Could not place output file: {e}"));
        }
        return Ok((final_target.to_path_buf(), false, None));
    }

    if same_slot {
        let parent = source.parent().ok_or("Invalid source path.")?;
        let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("mkv");
        let backup = match create_sibling_backup_path(parent, ext) {
            Ok(b) => b,
            Err(e) => {
                let _ = fs::remove_file(engine::extended_path(temp));
                return Err(format!("Could not prepare backup; original untouched: {e}"));
            }
        };
        if let Err(e) = engine::move_no_replace(source, &backup) {
            let _ = fs::remove_file(engine::extended_path(temp));
            return Err(format!(
                "Could not move original aside; original untouched: {e}"
            ));
        }
        if let Err(e) = engine::move_no_replace(temp, final_target) {
            let rollback = engine::move_no_replace(&backup, source);
            let _ = fs::remove_file(engine::extended_path(temp));
            return Err(match rollback {
                Ok(()) => format!("Could not place output file; original restored: {e}"),
                Err(re) => format!(
                    "Could not place output file ({e}) and rollback failed ({re}). Original is kept at: {}",
                    backup.display()
                ),
            });
        }
        let (recycle_path, moved_readable) =
            match non_colliding_output_path(source, ext, "original") {
                Ok(p) if engine::move_no_replace(&backup, &p).is_ok() => (p, true),
                _ => (backup, false),
            };
        return match trash_file(&recycle_path) {
            Ok(()) => Ok((final_target.to_path_buf(), true, None)),
            Err(_) => {
                let kept = if moved_readable {
                    let name = recycle_path.file_name().unwrap_or_default();
                    name.to_string_lossy().into_owned()
                } else {
                    recycle_path.display().to_string()
                };
                let note =
                    format!("The original could not go to the Recycle Bin. It was kept as {kept}.");
                Ok((final_target.to_path_buf(), false, Some(note)))
            }
        };
    }

    // Place new file FIRST so source is never trashed if placement fails.
    if let Err(e) = engine::move_no_replace(temp, final_target) {
        let _ = fs::remove_file(engine::extended_path(temp));
        return Err(format!(
            "Could not place output file; original untouched: {e}"
        ));
    }
    match trash_file(source) {
        Ok(()) => Ok((final_target.to_path_buf(), true, None)),
        Err(_) => Ok((
            final_target.to_path_buf(),
            false,
            Some("The original could not go to the Recycle Bin, so it was kept.".into()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collision_avoidance_never_overwrites_existing() {
        let root = std::env::temp_dir().join(format!("ars-col-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("Movie.mkv");
        fs::write(&src, b"src").unwrap();
        let p1 = non_colliding_output_path(&src, "mp4", "converted").unwrap();
        assert_eq!(p1.file_name().unwrap(), "Movie.mp4");
        fs::write(&p1, b"existing").unwrap();
        let p2 = non_colliding_output_path(&src, "mp4", "converted").unwrap();
        assert_eq!(p2.file_name().unwrap(), "Movie (converted).mp4");
        fs::write(&p2, b"existing2").unwrap();
        let p3 = non_colliding_output_path(&src, "mp4", "converted").unwrap();
        assert_eq!(p3.file_name().unwrap(), "Movie (converted 2).mp4");
        let f1 = non_colliding_output_path(&src, "mkv", "fixed").unwrap();
        assert_eq!(f1.file_name().unwrap(), "Movie (fixed).mkv");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_keeps_source_when_verify_fails() {
        let root = std::env::temp_dir().join(format!("ars-fin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("ep.mkv");
        let tmp = create_sibling_temp_path(&root, "mp4").unwrap();
        let out = root.join("ep.mp4");
        fs::write(&src, b"source").unwrap();
        fs::write(&tmp, b"bad").unwrap();
        let err = finalize_media_output(&tmp, &src, &out, true, &AtomicBool::new(false), |_| {
            Err("bad streams".into())
        });
        assert!(err.is_err());
        assert!(src.exists());
        assert!(!tmp.exists());
        assert!(!out.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_name_taken_during_the_job_does_not_waste_it() {
        let root = std::env::temp_dir().join(format!("ars-taken-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("ep.mkv");
        let out = root.join("ep.mp4");
        fs::write(&src, b"source").unwrap();
        fs::write(&out, b"someone else's").unwrap();
        let tmp = create_sibling_temp_path(&root, "mp4").unwrap();
        fs::write(&tmp, b"new").unwrap();
        let (saved, ..) =
            finalize_media_output(&tmp, &src, &out, false, &AtomicBool::new(false), |_| Ok(()))
                .unwrap();
        assert_eq!(saved, root.join("ep (2).mp4"));
        assert_eq!(fs::read(&out).unwrap(), b"someone else's");
        assert_eq!(fs::read(&saved).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn same_slot_rollback_restores_source_when_temp_missing() {
        let root = std::env::temp_dir().join(format!("ars-rollback-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("ep.mkv");
        let tmp = create_sibling_temp_path(&root, "mkv").unwrap();
        fs::write(&src, b"original-bytes").unwrap();
        let err =
            finalize_media_output(&tmp, &src, &src, true, &AtomicBool::new(false), |_| Ok(()));
        assert!(err.is_err());
        assert_eq!(fs::read(&src).unwrap(), b"original-bytes");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sweep_stale_temps_removes_only_dead_pid_files() {
        let root = std::env::temp_dir().join(format!("ars-sweep-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dead_tmp = root.join(".ars-tmp-99999999-0.mkv");
        let dead_bak = root.join(".ars-bak-99999999-1.mkv");
        let live_tmp = root.join(format!(".ars-tmp-{}-0.mkv", std::process::id()));
        let stage = root.join(".ars-stage-99999999-0-0.mkv");
        for p in [&dead_tmp, &dead_bak, &live_tmp, &stage] {
            fs::write(p, b"x").unwrap();
        }
        sweep_stale_temps_in_dir(&root);
        assert!(!dead_tmp.exists());
        assert!(dead_bak.exists());
        assert!(live_tmp.exists());
        assert!(stage.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
