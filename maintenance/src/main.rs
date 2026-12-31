//! Installer-only helper. Never scans or deletes user video folders.
#[path = "../../src/broker_control.rs"]
mod broker_control;
#[path = "../../src/editor_plugins.rs"]
#[allow(dead_code)]
mod editor_plugins;
#[path = "../../src/elevation.rs"]
mod elevation;
mod leftovers;
mod local_signing;
mod menu;
mod modern;
#[path = "../../src/media/sha256.rs"]
mod sha256;
mod media {
    pub(crate) use crate::sha256;
}
mod shell_locks;
mod trust;
use std::{
    fs,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        RemoteDesktop::ProcessIdToSessionId,
        Threading::GetCurrentProcessId,
    },
};
fn running() -> Result<bool, String> {
    // Only inspect process names in this logon session. Never terminate a process.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            CloseHandle(snapshot);
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut found = false;
        let mut valid = Process32FirstW(snapshot, &mut entry) != 0;
        while valid {
            let end = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("ars.exe") {
                let mut other = u32::MAX;
                if ProcessIdToSessionId(entry.th32ProcessID, &mut other) != 0 && other == session {
                    found = true;
                    break;
                }
            }
            valid = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        Ok(found)
    }
}
pub(crate) fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}
pub(crate) fn is_dir_attr(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
    meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0
}
pub(crate) fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && !is_reparse_point(&m))
}
fn remove_dir_no_follow(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if is_reparse_point(&meta) {
        // Remove only the junction/symlink itself; never recurse into its target.
        // On Windows, junctions have FILE_ATTRIBUTE_DIRECTORY even when FileType::is_dir() is false.
        return if is_dir_attr(&meta) {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        };
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            remove_dir_no_follow(&entry.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}
fn clear_profile(path: &Path, parent: &Path) -> Result<(), String> {
    // Resolve and check the parent before removal. The leaf is fixed, never a user-supplied folder.
    if !parent.is_absolute()
        || path.file_name().is_none_or(|name| name != "Ars")
        || path.parent().and_then(|p| p.canonicalize().ok())
            != Some(parent.canonicalize().map_err(|e| e.to_string())?)
    {
        return Err("Refusing to remove data outside Ars's profile folder.".into());
    }
    remove_dir_no_follow(path).map_err(|e| format!("Could not remove Ars data: {e}"))
}
fn run() -> Result<i32, String> {
    match std::env::args().nth(1).as_deref() {
        Some("modern-status") => Ok(if modern::enabled()? { 0 } else { 10 }),
        Some("prune-legacy") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            shell_locks::prune(&root)?;
            Ok(0)
        }
        Some("stop-broker") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            broker_control::stop(&root)?;
            Ok(0)
        }
        Some("unregister-menu") => {
            menu::clear()?;
            modern::unregister()?;
            Ok(0)
        }
        Some("sync-menu" | "classic-menu") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            if std::env::args().nth(1).as_deref() == Some("classic-menu") {
                menu::classic(&root)?;
            } else {
                menu::sync(&root)?;
            }
            Ok(0)
        }
        Some("trust-ready") => Ok(if trust::available() { 0 } else { 10 }),
        Some("trust-modern") => {
            trust::change(true)?;
            Ok(0)
        }
        Some("remove-modern-trust") => {
            trust::change(false)?;
            Ok(0)
        }
        Some("clean-integration-trust") => {
            let silent = std::env::args().any(|a| a == "--silent");
            if trust::available()
                && trust::owned()
                && let Err(err) = trust::change(false)
            {
                if silent {
                    eprintln!(
                        "Skipped removing local integration trust during silent uninstall: {err}"
                    );
                } else {
                    elevation::run(
                        &std::env::current_exe().map_err(|e| e.to_string())?,
                        "remove-modern-trust",
                    )?;
                }
            }
            Ok(0)
        }
        Some("release-shell") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            shell_locks::release(&root)?;
            Ok(0)
        }
        Some("check-running") => Ok(if running()? { 10 } else { 0 }),
        Some("register-modern") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            modern::register(&root)?;
            Ok(0)
        }
        Some("unregister-modern") => {
            modern::unregister()?;
            Ok(0)
        }
        Some("clean-local-signing") => {
            local_signing::remove()?;
            Ok(0)
        }
        Some("clean-data") => {
            if running()? {
                return Err("Close Ars before removing its saved data.".into());
            }
            let parent = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .ok_or("Windows local app-data directory is unavailable.")?;
            clear_profile(&parent.join("Ars"), &parent)?;
            Ok(0)
        }
        Some("sync-ae-plugins" | "sync-editor-plugins") => {
            let root = std::env::args_os()
                .nth(2)
                .map(PathBuf::from)
                .ok_or("Missing installation directory.")?;
            let report = editor_plugins::sync_installed_plugins(Some(&root));
            let total = report.total_updated();
            if total > 0 {
                println!(
                    "Updated Ars editor plugins in {total} installation(s) (After Effects: {}, Premiere Pro: {}, EffectCraft: {}).",
                    report.ae_updated, report.premiere_updated, report.effectcraft_updated
                );
            } else if report.skipped_locked > 0 {
                println!(
                    "Skipped {} locked editor plugin(s); Ars will finish syncing after the editor closes.",
                    report.skipped_locked
                );
            }
            Ok(0)
        }
        Some("clean-leftovers") => {
            if running()? {
                return Err("Close Ars before removing leftovers.".into());
            }
            leftovers::clean()?;
            Ok(0)
        }
        _ => Err("Unknown maintenance action.".into()),
    }
}
fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_locked_profile_is_reported_and_can_be_retried() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("ars-locked-profile-{}", std::process::id()));
        let data = root.join("Ars");
        fs::create_dir_all(&data).unwrap();
        let file = data.join("settings.json");
        fs::write(&file, b"settings").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        assert!(clear_profile(&data, &root).is_err());
        assert!(data.exists());
        drop(lock);
        clear_profile(&data, &root).unwrap();
        assert!(!data.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cleanup_removes_all_owned_data_and_preserves_adjacent_files() {
        let root = std::env::temp_dir().join(format!("ars-maintenance-{}", std::process::id()));
        let data = root.join("Ars");
        fs::create_dir_all(data.join("Selections")).unwrap();
        fs::write(data.join("settings.json"), b"{}").unwrap();
        fs::write(data.join("Selections/request.json"), b"{}").unwrap();
        fs::write(data.join("native-last-batch.json"), b"{}").unwrap();
        let video = root.join("Video.mkv");
        fs::write(&video, b"video").unwrap();
        assert!(clear_profile(&root, &root).is_err());
        assert!(clear_profile(&data, &root.join("Selections")).is_err());
        clear_profile(&data, &root).unwrap();
        assert!(!data.exists());
        assert!(video.is_file());
        clear_profile(&data, &root).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn clear_profile_removes_nested_junction_without_touching_target() {
        use std::os::windows::process::CommandExt;
        let root =
            std::env::temp_dir().join(format!("ars-junction-profile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("Ars");
        let target = root.join("ProtectedTarget");
        let styles = data.join("styles");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&target).unwrap();
        let sentinel = target.join("keep.txt");
        fs::write(&sentinel, b"do not delete").unwrap();
        let cmd = std::env::var_os("SystemRoot").map_or_else(
            || PathBuf::from("cmd.exe"),
            |r| PathBuf::from(r).join("System32").join("cmd.exe"),
        );
        let status = std::process::Command::new(cmd)
            .args([
                "/C",
                "mklink",
                "/J",
                &styles.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
        assert!(is_reparse_point(&fs::symlink_metadata(&styles).unwrap()));
        clear_profile(&data, &root).unwrap();
        assert!(!data.exists());
        assert!(sentinel.is_file());
        assert_eq!(fs::read(&sentinel).unwrap(), b"do not delete");
        fs::remove_dir_all(root).unwrap();
    }
}
