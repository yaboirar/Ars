#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
#[cfg(windows)]
pub fn trusted_install_root() -> Option<PathBuf> {
    let key: Vec<_> = "Software\\Ars".encode_utf16().chain(Some(0)).collect();
    let name: Vec<_> = "InstallDir".encode_utf16().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 32768];
    let mut bytes = (buffer.len() * 2) as u32;
    // Bounded, read-only lookup of the per-user installer registration.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if result != 0 || bytes < 2 {
        return None;
    }
    let units = (bytes as usize / 2).min(buffer.len()).saturating_sub(1);
    let reg_path = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..units]));
    if !reg_path.is_absolute() {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let exe_dir = exe.parent()?;
    let reg_canon = reg_path.canonicalize().ok()?;
    if !reg_canon
        .to_string_lossy()
        .eq_ignore_ascii_case(&exe_dir.to_string_lossy())
    {
        return None;
    }
    let uninstaller = exe_dir.join("Uninstall.exe");
    crate::selection::is_regular_file(&uninstaller).then(|| exe_dir.to_path_buf())
}
#[cfg(not(windows))]
pub fn trusted_install_root() -> Option<PathBuf> {
    None
}
pub fn installed() -> Option<PathBuf> {
    trusted_install_root().map(|dir| dir.join("Uninstall.exe"))
}
const NOT_OPENED: &str = "The uninstaller did not open. Run the Ars setup again.";
pub fn launch(path: &Path, parent_pid: u32) -> Result<(), String> {
    if !path.is_absolute()
        || !crate::selection::is_regular_file(path)
        || !trusted_install_root().is_some_and(|dir| path == dir.join("Uninstall.exe"))
    {
        return Err(NOT_OPENED.into());
    }
    std::process::Command::new(path)
        .arg(format!("/FROMAPP={parent_pid}"))
        .spawn()
        .map(|_| ())
        .map_err(|_| NOT_OPENED.into())
}
