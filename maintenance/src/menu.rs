//! Keep packaged and classic registrations mutually exclusive.
use std::path::{Path, PathBuf};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
    System::Registry::*,
    UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_FLUSHNOWAIT, SHChangeNotify},
};
#[allow(dead_code)]
#[path = "../../src/containers.rs"]
mod containers;
const CLASS: &str = "{B8A9BDB0-03E4-4F1A-BDEA-28654A8F7DB4}";
const BROKER_RENAME: &str = "{9CA3D8F3-5068-49E3-B792-94C125F1EACC}";
const BROKER_REMUX: &str = "{9CA3D8F3-5068-49E3-B792-94C125F1EACD}";
const BROKER_DIAGNOSE: &str = "{9CA3D8F3-5068-49E3-B792-94C125F1EACE}";
const BROKER_RECOVER: &str = "{9CA3D8F3-5068-49E3-B792-94C125F1EACF}";
const BROKER_TRACKS: &str = "{9CA3D8F3-5068-49E3-B792-94C125F1EAD0}";
const CLASSES: &str = r"Software\Classes";
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn set(key: &str, name: &str, value: &str) -> Result<(), String> {
    unsafe {
        let mut handle = std::ptr::null_mut();
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            std::ptr::null(),
            &mut handle,
            std::ptr::null_mut(),
        );
        if code != 0 {
            return Err(format!("Cannot create Ars menu registration: {code}"));
        }
        let value = wide(value);
        let code = RegSetValueExW(
            handle,
            wide(name).as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        );
        RegCloseKey(handle);
        if code != 0 {
            return Err(format!("Cannot write Ars menu registration: {code}"));
        }
        Ok(())
    }
}
fn remove(path: &str) -> Result<(), String> {
    unsafe {
        // Open the 64-bit view explicitly. Delete only Ars's named key.
        let mut key = std::ptr::null_mut();
        let code = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(path).as_ptr(),
            0,
            KEY_ALL_ACCESS | KEY_WOW64_64KEY,
            &mut key,
        );
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if code != 0 {
            return Err(format!("Cannot open Ars menu registration: {code}"));
        }
        let code = RegDeleteTreeW(key, std::ptr::null());
        RegCloseKey(key);
        if code != 0 {
            return Err(format!("Cannot clear Ars menu registration: {code}"));
        }
        let code = RegDeleteKeyExW(HKEY_CURRENT_USER, wide(path).as_ptr(), KEY_WOW64_64KEY, 0);
        if code != 0 && code != ERROR_FILE_NOT_FOUND {
            return Err(format!("Cannot remove Ars menu registration: {code}"));
        }
        Ok(())
    }
}
fn apply(base: &str, root: &Path, dll: Option<&Path>) -> Result<(), String> {
    remove(&format!(r"{base}\CLSID\{CLASS}"))?;
    let actions = [
        ("01_Rename", "Rename Videos", BROKER_RENAME),
        ("02_Format", "Change Format", BROKER_REMUX),
        ("03_Diagnose", "Diagnose & Fix", BROKER_DIAGNOSE),
        ("04_Recover", "Recover Video", BROKER_RECOVER),
        ("05_Tracks", "Audio & Subtitles", BROKER_TRACKS),
    ];
    if let Some(dll) = dll {
        for (_, label, clsid) in actions {
            set(
                &format!(r"{base}\CLSID\{clsid}"),
                "",
                &format!("Ars {label} command"),
            )?;
            set(
                &format!(r"{base}\CLSID\{clsid}\LocalServer32"),
                "",
                &format!("\"{}\" --com-server", dll.display()),
            )?;
            set(
                &format!(r"{base}\CLSID\{clsid}\LocalServer32"),
                "ServerExecutable",
                &dll.to_string_lossy(),
            )?;
        }
    }
    for (ext, _) in containers::VIDEO_CONTAINERS {
        let key = format!(r"{base}\SystemFileAssociations\.{ext}\shell\Ars");
        remove(&key)?;
        if dll.is_some() {
            set(&key, "MUIVerb", "Ars")?;
            set(
                &key,
                "Icon",
                &format!("{},0", root.join("Ars.exe").display()),
            )?;
            set(&key, "SubCommands", "")?;
            for (sub, label, clsid) in actions {
                let sk = format!(r"{key}\shell\{sub}");
                set(&sk, "", label)?;
                set(&sk, "MultiSelectModel", "Player")?;
                set(&format!(r"{sk}\command"), "DelegateExecute", clsid)?;
                set(&format!(r"{sk}\command"), "", "")?;
            }
        }
    }
    if dll.is_none() {
        for (_, _, clsid) in actions {
            remove(&format!(r"{base}\CLSID\{clsid}"))?;
        }
    }
    Ok(())
}
fn notify() {
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_FLUSHNOWAIT,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}
fn startup(root: Option<&Path>) -> Result<(), String> {
    let key = r"Software\Microsoft\Windows\CurrentVersion\Run";
    if let Some(root) = root {
        return set(
            key,
            "ArsMenuHost",
            &format!(
                "\"{}\" --com-server --resident",
                root.join("ars-broker.exe").display()
            ),
        );
    }
    unsafe {
        let mut handle = std::ptr::null_mut();
        let code = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            0,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            &mut handle,
        );
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if code != 0 {
            return Err(format!("Cannot update Ars menu startup: {code}"));
        }
        let code = RegDeleteValueW(handle, wide("ArsMenuHost").as_ptr());
        RegCloseKey(handle);
        if code != 0 && code != ERROR_FILE_NOT_FOUND {
            return Err(format!("Cannot remove Ars menu startup: {code}"));
        }
    }
    Ok(())
}
pub fn packaged() -> Result<(), String> {
    startup(None)?;
    apply(CLASSES, Path::new(""), None)?;
    for clsid in [
        BROKER_RENAME,
        BROKER_REMUX,
        BROKER_DIAGNOSE,
        BROKER_RECOVER,
        BROKER_TRACKS,
    ] {
        remove(&format!(r"Software\Classes\AppID\{clsid}"))?;
    }
    remove(r"Software\Classes\AppID\ars-broker.exe")?;
    notify();
    Ok(())
}
pub fn clear() -> Result<(), String> {
    packaged()
}
fn dll(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err("The integration location must be absolute.".into());
    }
    let dll = root.join("ars-broker.exe");
    if !crate::is_regular_file(&dll) {
        return Err("The installed Explorer handler is missing. Run setup to repair Ars.".into());
    }
    Ok(dll)
}
pub fn classic(root: &Path) -> Result<(), String> {
    let dll = dll(root)?;
    crate::broker_control::stop(root)?;
    crate::modern::unregister()?;
    apply(CLASSES, root, Some(&dll))?;
    startup(None)?;
    notify();
    Ok(())
}
pub fn sync(root: &Path) -> Result<(), String> {
    if crate::modern::enabled()? {
        packaged()
    } else {
        classic(root)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn exists(path: &str) -> bool {
        unsafe {
            let mut key = std::ptr::null_mut();
            let code = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                KEY_READ | KEY_WOW64_64KEY,
                &mut key,
            );
            if code == 0 {
                RegCloseKey(key);
            }
            code == 0
        }
    }
    #[test]
    fn repeated_mode_switches_preserve_other_commands_and_never_leave_both() {
        let base = format!(r"Software\ArsMenuTest-{}", std::process::id());
        let root = Path::new(r"C:\Ars fixture");
        let dll = root.join("ars-shell-012345abcdef.dll");
        let other = format!(r"{base}\SystemFileAssociations\.mkv\shell\AnotherApp");
        set(&other, "", "Keep me").unwrap();
        for _ in 0..3 {
            apply(&base, root, Some(&dll)).unwrap();
            for (ext, _) in containers::VIDEO_CONTAINERS {
                assert!(exists(&format!(
                    r"{base}\SystemFileAssociations\.{ext}\shell\Ars"
                )));
            }
            assert!(exists(&format!(
                r"{base}\CLSID\{BROKER_RENAME}\LocalServer32"
            )));
            assert!(exists(&format!(
                r"{base}\CLSID\{BROKER_REMUX}\LocalServer32"
            )));
            assert!(exists(&format!(
                r"{base}\CLSID\{BROKER_DIAGNOSE}\LocalServer32"
            )));
            assert!(exists(&format!(
                r"{base}\CLSID\{BROKER_RECOVER}\LocalServer32"
            )));
            assert!(exists(&format!(
                r"{base}\CLSID\{BROKER_TRACKS}\LocalServer32"
            )));
            assert!(exists(&format!(
                r"{base}\SystemFileAssociations\.mkv\shell\Ars\shell\01_Rename\command"
            )));
            assert!(exists(&format!(
                r"{base}\SystemFileAssociations\.mkv\shell\Ars\shell\02_Format\command"
            )));
            assert!(exists(&format!(
                r"{base}\SystemFileAssociations\.mkv\shell\Ars\shell\03_Diagnose\command"
            )));
            assert!(exists(&format!(
                r"{base}\SystemFileAssociations\.mkv\shell\Ars\shell\04_Recover\command"
            )));
            assert!(exists(&format!(
                r"{base}\SystemFileAssociations\.mkv\shell\Ars\shell\05_Tracks\command"
            )));
            assert!(!exists(&format!(r"{base}\CLSID\{CLASS}")));
            apply(&base, root, None).unwrap();
            for (ext, _) in containers::VIDEO_CONTAINERS {
                assert!(!exists(&format!(
                    r"{base}\SystemFileAssociations\.{ext}\shell\Ars"
                )));
            }
            assert!(!exists(&format!(r"{base}\CLSID\{CLASS}")));
            assert!(!exists(&format!(r"{base}\CLSID\{BROKER_RENAME}")));
            assert!(!exists(&format!(r"{base}\CLSID\{BROKER_REMUX}")));
            assert!(!exists(&format!(r"{base}\CLSID\{BROKER_DIAGNOSE}")));
            assert!(!exists(&format!(r"{base}\CLSID\{BROKER_RECOVER}")));
            assert!(!exists(&format!(r"{base}\CLSID\{BROKER_TRACKS}")));
            assert!(exists(&other));
        }
        remove(&base).unwrap();
    }
}
