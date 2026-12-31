//! Ownership-based scan. No drive-wide filename matching or shared-log deletion.
use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND},
    System::Registry::*,
};
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
fn open(key: &str, write: bool) -> Result<Option<Key>, String> {
    let mut handle = std::ptr::null_mut();
    let name = wide(key.as_ref());
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY | if write { KEY_SET_VALUE } else { 0 },
            &mut handle,
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status != 0 {
        return Err(format!(
            "Cannot access Ars cleanup location {key}: Windows error {status}"
        ));
    }
    Ok(Some(Key(handle)))
}
fn recorded_locations() -> Result<Vec<PathBuf>, String> {
    let Some(key) = open("Software\\Ars\\InstallLocations", false)? else {
        return Ok(vec![]);
    };
    let mut paths = Vec::new();
    for index in 0..1024 {
        let mut name = vec![0u16; 32768];
        let mut length = name.len() as u32;
        let status = unsafe {
            RegEnumValueW(
                key.0,
                index,
                name.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            return Ok(paths);
        }
        if status != 0 {
            return Err(format!(
                "Cannot read installation inventory: Windows error {status}"
            ));
        }
        let path = PathBuf::from(OsString::from_wide(&name[..length as usize]));
        if !path.is_absolute() || path.components().count() < 3 {
            return Err("Invalid recorded Ars installation folder.".into());
        }
        paths.push(path);
    }
    Err("Installation inventory exceeds the supported limit.".into())
}
fn remove_file(path: &Path, count: &mut usize) -> Result<(), String> {
    if path.file_name().is_some_and(|n| {
        let n = n.to_string_lossy().to_ascii_lowercase();
        n == "ars-broker.exe" || n.starts_with("ars-shell-") && n.ends_with(".dll")
    }) {
        crate::shell_locks::unlink_image(path)?;
        *count += 1;
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => {
            *count += 1;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove {}: {e}", path.display())),
    }
}
fn program_leftovers(root: &Path, count: &mut usize) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    if crate::is_reparse_point(&metadata) {
        return Err(format!(
            "Recorded installation is a link; cleanup stopped: {}",
            root.display()
        ));
    }
    let is_real_dir = |p: &Path| {
        fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !crate::is_reparse_point(&m))
    };
    let integration = root.join("Ars.Integration");
    let assets = root.join("assets");
    let screenshots = assets.join("screenshots");
    if is_real_dir(&assets) && is_real_dir(&screenshots) {
        for name in [
            "home.png",
            "light.png",
            "settings.png",
            "configuration.png",
            "naming-rules.png",
            "player.png",
            "linux.png",
            "linux-player.png",
            "explorer-menu.png",
            "home.jpg",
            "linux.webp",
        ] {
            remove_file(&screenshots.join(name), count)?;
        }
        for folder in [&screenshots, &assets] {
            match fs::remove_dir(folder) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    let docs = root.join("docs");
    if is_real_dir(&docs) {
        for name in [
            "usage.md",
            "building.md",
            "performance.md",
            "signing.md",
            "contributing.md",
            "changelog.md",
            "compress-and-trim-join.md",
        ] {
            remove_file(&docs.join(name), count)?;
        }
        let licenses = docs.join("licenses");
        if is_real_dir(&licenses) {
            for name in [
                "third-party-notices.md",
                "dependency-licenses.md",
                "Allo-OFL.txt",
                "FFmpeg-LGPLv3.txt",
                "FFmpeg-GPLv3.txt",
            ] {
                remove_file(&licenses.join(name), count)?;
            }
            match fs::remove_dir(&licenses) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        match fs::remove_dir(&docs) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let ffmpeg = root.join("ffmpeg");
    // Where the player had its own copy once.
    let ffmpeg_lgpl = root.join("ffmpeg-lgpl");
    let plugins = root.join("plugins");
    for (folder, names) in [
        (&integration, &["Ars.identity.msix", "icon.png"][..]),
        (
            &plugins,
            &["Ars.aex", "ArsPremiere.prm", "ArsPremiereEffects.aex"][..],
        ),
        (
            &ffmpeg,
            &[
                "ffmpeg.exe",
                "ffprobe.exe",
                "avcodec-63.dll",
                "avdevice-63.dll",
                "avfilter-12.dll",
                "avformat-63.dll",
                "avutil-61.dll",
                "swresample-7.dll",
                "swscale-10.dll",
                "LICENSE.txt",
            ][..],
        ),
        (
            &ffmpeg_lgpl,
            &[
                "avcodec-63.dll",
                "avformat-63.dll",
                "avutil-61.dll",
                "swresample-7.dll",
                "COPYING.LGPLv3.txt",
                "COPYING.GPLv3.txt",
            ][..],
        ),
    ] {
        if !is_real_dir(folder) {
            continue;
        }
        for name in names {
            remove_file(&folder.join(name), count)?;
        }
        match fs::remove_dir(folder) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let owned = [
            "ars.exe",
            "ars-maintenance.exe",
            "ars-broker.exe",
            "uninstall.exe",
            "license",
            "readme.md",
            "changelog.md",
            "third_party_notices.md",
            "dependency_licenses.md",
            "nsis-license.txt",
        ]
        .contains(&name.as_str())
            || (name.starts_with("ars-shell-") && name.ends_with(".dll"));
        let path = entry.path();
        if owned && fs::symlink_metadata(&path).is_ok_and(|m| !crate::is_dir_attr(&m)) {
            remove_file(&path, count)?;
        }
    }
    // A custom install folder may contain unrelated user files. Never recursively delete it.
    match fs::remove_dir(root) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}
pub fn clean() -> Result<(), String> {
    let locations = recorded_locations()?;
    let mut count = 0;
    println!("Scanning recorded Ars folders and app-specific Windows caches...");
    for root in &locations {
        program_leftovers(root, &mut count)?;
    }
    let mut executables: Vec<_> = locations
        .iter()
        .flat_map(|root| [root.join("Ars.exe"), root.join("Uninstall.exe")])
        .collect();
    if let Some(key) = open(
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
        false,
    )? {
        executables.extend(discover_cached_executables(&key)?);
    }
    executables.sort();
    executables.dedup();
    // Delete only exact executable-path values, preserving all other apps' cached entries.
    for key_name in [
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
        r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
    ] {
        let Some(key) = open(key_name, true)? else {
            continue;
        };
        for path in &executables {
            for suffix in if key_name.ends_with("MuiCache") {
                &[".FriendlyAppName", ".ApplicationCompany"][..]
            } else {
                &[""][..]
            } {
                let mut name = path.as_os_str().to_os_string();
                name.push(suffix);
                let name = wide(&name);
                let status = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
                if status == 0 {
                    count += 1;
                } else if status != ERROR_FILE_NOT_FOUND {
                    return Err(format!(
                        "Could not remove an Ars cache entry: Windows error {status}"
                    ));
                }
            }
        }
    }
    count += clean_ufh_shc(&executables)?;
    println!("Removed {count} verified leftover items.");
    Ok(())
}
fn parse_multi_sz(units: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    for part in units.split(|u| *u == 0) {
        if part.is_empty() {
            continue;
        }
        out.push(String::from_utf16_lossy(part));
    }
    out
}
fn is_ars_shc_entry(strings: &[String], menu_dir: Option<&str>, exes: &[String]) -> bool {
    let norm = |s: &str| s.trim().replace('/', "\\").to_ascii_lowercase();
    let matches_menu = menu_dir.is_some_and(|dir| {
        strings.first().is_some_and(|first| {
            let f = norm(first);
            f.starts_with(dir)
        })
    });
    let matches_exe = strings.iter().skip(1).any(|item| {
        let low = norm(item);
        exes.contains(&low)
    });
    matches_menu || matches_exe
}
fn clean_ufh_shc(executables: &[PathBuf]) -> Result<usize, String> {
    let Some(key) = open(r"Software\Microsoft\Windows\CurrentVersion\UFH\SHC", true)? else {
        return Ok(0);
    };
    let menu_dir = std::env::var_os("APPDATA").map(|d| {
        let mut p = PathBuf::from(d);
        p.push("Microsoft");
        p.push("Windows");
        p.push("Start Menu");
        p.push("Programs");
        p.push("Ars");
        let mut s = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    });
    let exes: Vec<String> = executables
        .iter()
        .map(|p| p.to_string_lossy().replace('/', "\\").to_ascii_lowercase())
        .collect();
    let mut to_delete: Vec<Vec<u16>> = Vec::new();
    each_value(key.0, |name, kind, data| {
        if kind == REG_MULTI_SZ
            && is_ars_shc_entry(&parse_multi_sz(data), menu_dir.as_deref(), &exes)
        {
            to_delete.push(name.iter().copied().chain(Some(0)).collect());
        }
    })
    .map_err(|e| format!("Cannot read Windows Start Menu history cache: {e}"))?;
    let mut removed = 0;
    for val_name in to_delete {
        let status = unsafe { RegDeleteValueW(key.0, val_name.as_ptr()) };
        if status == 0 {
            removed += 1;
        } else if status != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Could not remove an Ars Start Menu history entry: Windows error {status}"
            ));
        }
    }
    Ok(removed)
}
fn discover_cached_executables(key: &Key) -> Result<Vec<PathBuf>, String> {
    let mut result = Vec::new();
    each_value(key.0, |name, kind, data| {
        let text = String::from_utf16_lossy(data)
            .trim_end_matches('\0')
            .to_ascii_lowercase();
        let is_ours = ["ars", "ars player", "ars video manager", "ars installer"].contains(&&*text);
        let suffix = ".friendlyappname";
        let label = String::from_utf16_lossy(name).to_ascii_lowercase();
        if kind != REG_SZ || !is_ours || !label.ends_with(suffix) {
            return;
        }
        let path = PathBuf::from(OsString::from_wide(&name[..name.len() - suffix.len()]));
        if path.is_absolute()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            result.push(path);
        }
    })
    .map_err(|e| format!("Cannot finish app-cache scan: {e}"))?;
    Ok(result)
}
/// Looks at the name, the kind and the text of every value of a registry key.
fn each_value(key: HKEY, mut look: impl FnMut(&[u16], u32, &[u16])) -> Result<(), String> {
    let mut name = vec![0u16; 32768];
    let mut data = vec![0u16; 32768];
    for index in 0..65536 {
        let mut length = name.len() as u32;
        let mut bytes = (data.len() * 2) as u32;
        let mut kind = 0;
        let status = unsafe {
            RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match status {
            0 => {
                let units = (bytes as usize / 2).min(data.len());
                let length = (length as usize).min(name.len());
                look(&name[..length], kind, &data[..units]);
            }
            ERROR_NO_MORE_ITEMS => return Ok(()),
            _ => return Err(format!("Windows error {status}")),
        }
    }
    Err("there are too many entries".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ufh_shc_matcher_targets_only_ars_shortcuts_and_exes() {
        let menu =
            Some(r"c:\users\demo\appdata\roaming\microsoft\windows\start menu\programs\ars\");
        let exes = vec![
            r"c:\users\demo\appdata\local\programs\ars\ars.exe".to_owned(),
            r"c:\users\demo\appdata\local\programs\ars\uninstall.exe".to_owned(),
        ];
        assert!(is_ars_shc_entry(
            &[
                r"C:\Users\demo\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Ars\Ars.lnk"
                    .into(),
                r"C:\Users\demo\AppData\Local\Programs\Ars\Ars.exe".into(),
            ],
            menu,
            &exes,
        ));
        assert!(is_ars_shc_entry(
            &[
                r"C:\Users\demo\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Other\Ars2.lnk"
                    .into(),
                r"C:\Users\demo\AppData\Local\Programs\Ars\Uninstall.exe".into(),
            ],
            menu,
            &exes,
        ));
        assert!(!is_ars_shc_entry(
            &[
                r"C:\Users\demo\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Arsenal\Arsenal.lnk"
                    .into(),
                r"C:\Program Files\Arsenal\Arsenal.exe".into(),
            ],
            menu,
            &exes,
        ));
    }
    #[test]
    fn old_install_scan_preserves_unrelated_files() {
        let root = std::env::temp_dir().join(format!("ars-leftover-scan-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Ars.exe"), b"app").unwrap();
        fs::write(root.join("ars-shell-012345abcdef.dll"), b"old component").unwrap();
        fs::write(root.join("My video.mkv"), b"video").unwrap();
        let screenshots = root.join("assets/screenshots");
        fs::create_dir_all(&screenshots).unwrap();
        for name in ["home.jpg", "explorer-menu.png", "linux.webp", "Keep.png"] {
            fs::write(screenshots.join(name), b"fixture").unwrap();
        }
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/performance.md"), b"report").unwrap();
        fs::write(root.join("docs/Keep.md"), b"unrelated").unwrap();
        fs::write(root.join("docs/changelog.md"), b"changelog").unwrap();
        fs::create_dir_all(root.join("docs/licenses")).unwrap();
        fs::write(
            root.join("docs/licenses/dependency-licenses.md"),
            b"licenses",
        )
        .unwrap();
        fs::write(root.join("docs/licenses/Keep.txt"), b"unrelated").unwrap();
        fs::create_dir_all(root.join("ffmpeg")).unwrap();
        for name in [
            "ffmpeg.exe",
            "ffprobe.exe",
            "avcodec-63.dll",
            "avdevice-63.dll",
            "avfilter-12.dll",
            "avformat-63.dll",
            "avutil-61.dll",
            "swresample-7.dll",
            "swscale-10.dll",
            "LICENSE.txt",
        ] {
            fs::write(root.join("ffmpeg").join(name), b"tool").unwrap();
        }
        let mut count = 0;
        program_leftovers(&root, &mut count).unwrap();
        assert_eq!(count, 18);
        assert!(!root.join("ffmpeg").exists());
        assert!(!screenshots.join("linux.webp").exists());
        assert!(!root.join("docs/licenses/dependency-licenses.md").exists());
        assert!(!root.join("docs/changelog.md").exists());
        assert!(root.join("docs/licenses/Keep.txt").is_file());
        assert!(root.join("docs/Keep.md").is_file());
        assert!(screenshots.join("Keep.png").is_file());
        assert!(root.join("My video.mkv").is_file());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn leftover_scan_refuses_junction_root_and_skips_junction_subdir() {
        use std::os::windows::process::CommandExt;
        let base =
            std::env::temp_dir().join(format!("ars-leftover-junction-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("install");
        let target = base.join("target");
        let junction_root = base.join("install-link");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&target).unwrap();
        let target_doc = target.join("changelog.md");
        fs::write(&target_doc, b"unrelated").unwrap();
        let cmd = std::env::var_os("SystemRoot").map_or_else(
            || PathBuf::from("cmd.exe"),
            |r| PathBuf::from(r).join("System32").join("cmd.exe"),
        );
        let docs_link = root.join("docs");
        let s1 = std::process::Command::new(&cmd)
            .args([
                "/C",
                "mklink",
                "/J",
                &docs_link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        assert!(s1.success());
        let s2 = std::process::Command::new(&cmd)
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_root.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        assert!(s2.success());
        let mut count = 0;
        assert!(program_leftovers(&junction_root, &mut count).is_err());
        program_leftovers(&root, &mut count).unwrap();
        assert_eq!(count, 0);
        assert!(target_doc.is_file());
        fs::remove_dir(&docs_link).unwrap();
        fs::remove_dir(&junction_root).unwrap();
        fs::remove_dir_all(base).unwrap();
    }
}
