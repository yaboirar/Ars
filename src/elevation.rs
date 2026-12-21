//! Narrow administrator handoff. Call only after an explicit user action.
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::*, System::Threading::*, UI::Shell::*, UI::WindowsAndMessaging::SW_HIDE,
};
#[cfg(windows)]
pub fn run(path: &Path, action: &str) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    if !matches!(action, "trust-modern" | "remove-modern-trust") {
        return Err("Unsupported elevated maintenance action.".into());
    }
    if !path.is_absolute() {
        return Err("Maintenance helper path must be absolute.".into());
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "Maintenance helper executable is missing.".to_owned())?;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    if !meta.file_type().is_file()
        || meta.file_type().is_symlink()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err("Maintenance helper path is not a regular file.".into());
    }
    let path_canon = path.canonicalize().map_err(|e| e.to_string())?;
    let exe_canon = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    if path_canon.parent() != exe_canon.parent()
        || !path_canon
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("ars-maintenance.exe"))
    {
        return Err("Refusing to elevate an untrusted maintenance helper.".into());
    }
    let dir_wide: Vec<u16> = path_canon
        .parent()
        .ok_or("Invalid maintenance helper directory.")?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let file: Vec<u16> = path_canon
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = "runas".encode_utf16().chain(Some(0)).collect();
    let args: Vec<u16> = action.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of_val(&info) as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = args.as_ptr();
        info.lpDirectory = dir_wide.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            return Err(if GetLastError() == ERROR_CANCELLED {
                "Windows approval was cancelled. Nothing was enabled.".into()
            } else {
                std::io::Error::last_os_error().to_string()
            });
        }
        if info.hProcess.is_null() {
            return Err("Windows returned no integration process.".into());
        }
        let wait = WaitForSingleObject(info.hProcess, 120_000);
        let mut exit = 1;
        let read = if wait == WAIT_OBJECT_0 {
            GetExitCodeProcess(info.hProcess, &mut exit)
        } else {
            0
        };
        CloseHandle(info.hProcess);
        if wait != WAIT_OBJECT_0 || read == 0 || exit != 0 {
            return Err("Windows could not complete the integration change. The classic menu remains available.".into());
        }
    }
    Ok(())
}
#[cfg(not(windows))]
pub fn run(_path: &Path, _action: &str) -> Result<(), String> {
    Err("This action is only available on Windows.".into())
}
