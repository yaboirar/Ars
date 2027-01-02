//! Offline detection, installation, and syncing of Ars's native editor plugins:
//! - Adobe After Effects (`Plug-ins\Ars\Ars.aex`)
//! - Adobe Premiere Pro & Media Encoder (`MediaCore\Ars\ArsPremiere.prm` + `ArsPremiereEffects.aex`)
//! - EffectCraft (`%APPDATA%\EffectCraft\helpers\effectcraft-helper-ars.exe`)
//!
//! Never contacts Adobe online or any cloud service: scans local Windows registry keys and
//! standard/custom directories only.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::media::sha256::Sha256;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub const AE_PLUGIN_FILENAME: &str = "Ars.aex";
pub const PREMIERE_PRM_FILENAME: &str = "ArsPremiere.prm";
pub const PREMIERE_FX_FILENAME: &str = "ArsPremiereEffects.aex";
pub const EFFECTCRAFT_HELPER_FILENAME: &str = "effectcraft-helper-ars.exe";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AeInstallation {
    pub label: String,
    pub plugin_dir: PathBuf,
    pub installed: bool,
    pub installed_bytes: Option<u64>,
    pub installed_outdated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PremierePluginBinaries {
    pub importer_exporter: Option<PathBuf>,
    pub effects: Option<PathBuf>,
}

impl PremierePluginBinaries {
    pub fn any_available(&self) -> bool {
        self.importer_exporter.is_some() || self.effects.is_some()
    }

    pub fn all_available(&self) -> bool {
        self.importer_exporter.is_some() && self.effects.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PremiereInstallation {
    pub label: String,
    pub plugin_dir: PathBuf,
    pub installed: bool,
    pub prm_installed: bool,
    pub effects_installed: bool,
    pub installed_outdated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectCraftInstallation {
    pub label: String,
    pub helpers_dir: PathBuf,
    pub detected: bool,
    pub installed: bool,
    pub installed_bytes: Option<u64>,
    pub installed_outdated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AeSyncReport {
    pub updated: usize,
    pub already_current: usize,
    pub skipped_locked: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditorSyncReport {
    pub ae_updated: usize,
    pub premiere_updated: usize,
    pub effectcraft_updated: usize,
    pub already_current: usize,
    pub skipped_locked: usize,
}

impl EditorSyncReport {
    pub fn total_updated(&self) -> usize {
        self.ae_updated + self.premiere_updated + self.effectcraft_updated
    }
}

#[derive(Default)]
pub struct EditorPluginsState {
    pub scanned: bool,
    pub ae_installs: Vec<AeInstallation>,
    pub plugin_source: Option<PathBuf>,
    pub premiere_installs: Vec<PremiereInstallation>,
    pub premiere_sources: PremierePluginBinaries,
    pub effectcraft_installs: Vec<EffectCraftInstallation>,
    pub effectcraft_source: Option<PathBuf>,
    custom_ae_dirs: Vec<PathBuf>,
    custom_premiere_dirs: Vec<PathBuf>,
    custom_effectcraft_dirs: Vec<PathBuf>,
    pub status: String,
    pub error: bool,
}

impl EditorPluginsState {
    pub fn ensure_scanned(&mut self, app_root: Option<&Path>) {
        if !self.scanned {
            self.refresh(app_root);
        }
    }

    pub fn refresh(&mut self, app_root: Option<&Path>) {
        self.scanned = true;
        self.plugin_source = locate_ae_plugin_binary(app_root);
        self.premiere_sources = locate_premiere_plugin_binaries(app_root);
        self.effectcraft_source = locate_ars_exe(app_root);
        self.rebuild_lists();
    }

    fn rebuild_lists(&mut self) {
        let mut ae = discover_after_effects_with_source(self.plugin_source.as_deref());
        for dir in &self.custom_ae_dirs {
            let norm = normalize_plugin_dir(dir);
            if !ae.iter().any(|e| same_path(&e.plugin_dir, &norm)) {
                ae.push(inspect_ae_dir(
                    custom_ae_label(&norm),
                    norm,
                    self.plugin_source.as_deref(),
                ));
            }
        }
        self.ae_installs = ae;

        let mut pr = discover_premiere_pro_with_sources(&self.premiere_sources);
        for dir in &self.custom_premiere_dirs {
            let norm = normalize_premiere_plugin_dir(dir);
            if !pr.iter().any(|e| same_path(&e.plugin_dir, &norm)) {
                pr.push(inspect_premiere_dir(
                    custom_premiere_label(&norm),
                    norm,
                    &self.premiere_sources,
                ));
            }
        }
        self.premiere_installs = pr;

        let mut ec = discover_effectcraft_with_source(self.effectcraft_source.as_deref());
        for dir in &self.custom_effectcraft_dirs {
            let norm = normalize_effectcraft_helpers_dir(dir);
            if !ec.iter().any(|e| same_path(&e.helpers_dir, &norm)) {
                ec.push(inspect_effectcraft_dir(
                    custom_effectcraft_label(&norm),
                    norm,
                    true,
                    self.effectcraft_source.as_deref(),
                ));
            }
        }
        self.effectcraft_installs = ec;
    }

    pub fn sync_and_refresh(&mut self, app_root: Option<&Path>) {
        let report = sync_installed_plugins(app_root);
        self.refresh(app_root);
        let total = report.total_updated();
        if total > 0 {
            self.error = false;
            self.status = format!("Updated Ars editor plugins in {total} installation(s).");
        } else if report.skipped_locked > 0 {
            self.error = true;
            self.status =
                "Close any open video editor to finish updating the bundled Ars plugins.".into();
        }
    }

    pub fn install_to(&mut self, plugin_dir: &Path) {
        let Some(src) = self.plugin_source.clone() else {
            self.error = true;
            self.status = "Ars.aex was not found beside Ars. Reinstall Ars to restore it.".into();
            return;
        };
        let norm = normalize_plugin_dir(plugin_dir);
        match install_ae_plugin(&src, &norm) {
            Ok(dest) => {
                self.error = false;
                self.status = format!(
                    "Installed Ars.aex to {}. Restart After Effects and open Window -> Ars.",
                    dest.display()
                );
                if !self.custom_ae_dirs.iter().any(|d| same_path(d, &norm)) {
                    self.custom_ae_dirs.push(norm);
                }
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn remove_from(&mut self, plugin_dir: &Path) {
        match remove_ae_plugin(plugin_dir) {
            Ok(()) => {
                self.error = false;
                self.status = "Removed Ars.aex. Restart After Effects to finish.".into();
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn install_premiere_to(&mut self, plugin_dir: &Path) {
        if !self.premiere_sources.all_available() {
            self.error = true;
            self.status =
                "Premiere Pro plugins were not found beside Ars. Reinstall Ars to restore them."
                    .into();
            return;
        }
        let norm = normalize_premiere_plugin_dir(plugin_dir);
        match install_premiere_plugins(&self.premiere_sources, &norm) {
            Ok(dests) => {
                self.error = false;
                let dir_display = dests
                    .first()
                    .and_then(|p| p.parent())
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| norm.display().to_string());
                self.status = format!(
                    "Installed Premiere Pro plugins to {dir_display}. Restart Premiere Pro and Media Encoder."
                );
                if !self
                    .custom_premiere_dirs
                    .iter()
                    .any(|d| same_path(d, &norm))
                {
                    self.custom_premiere_dirs.push(norm);
                }
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn remove_premiere_from(&mut self, plugin_dir: &Path) {
        match remove_premiere_plugins(plugin_dir) {
            Ok(()) => {
                self.error = false;
                self.status =
                    "Removed Premiere Pro plugins. Restart Premiere Pro and Media Encoder to finish."
                        .into();
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn install_effectcraft_to(&mut self, helpers_dir: &Path) {
        let Some(src) = self.effectcraft_source.clone() else {
            self.error = true;
            self.status =
                "Ars.exe was not found. Reinstall Ars to restore EffectCraft support.".into();
            return;
        };
        let norm = normalize_effectcraft_helpers_dir(helpers_dir);
        match install_effectcraft_helper(&src, &norm) {
            Ok(dest) => {
                self.error = false;
                self.status = format!(
                    "Installed EffectCraft helper to {}. Restart EffectCraft if it is open.",
                    dest.display()
                );
                if !self
                    .custom_effectcraft_dirs
                    .iter()
                    .any(|d| same_path(d, &norm))
                {
                    self.custom_effectcraft_dirs.push(norm);
                }
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn remove_effectcraft_from(&mut self, helpers_dir: &Path) {
        match remove_effectcraft_helper(helpers_dir) {
            Ok(()) => {
                self.error = false;
                self.status = "Removed EffectCraft helper.".into();
                self.rebuild_lists();
            }
            Err(e) => {
                self.error = true;
                self.status = e;
            }
        }
    }

    pub fn install_custom_folder(&mut self, picked_dir: &Path) {
        match classify_custom_editor_folder(picked_dir) {
            Some(CustomEditorKind::EffectCraft) => self.install_effectcraft_to(picked_dir),
            Some(CustomEditorKind::PremierePro) => self.install_premiere_to(picked_dir),
            Some(CustomEditorKind::AfterEffects) => self.install_to(picked_dir),
            None => {
                self.error = true;
                self.status = "Select an After Effects Plug-ins, Premiere Pro MediaCore, or EffectCraft helpers folder.".into();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomEditorKind {
    AfterEffects,
    PremierePro,
    EffectCraft,
}

/// Identifies which editor a user-picked folder belongs to based on path and marker files.
pub fn classify_custom_editor_folder(picked_dir: &Path) -> Option<CustomEditorKind> {
    let lower = picked_dir.to_string_lossy().to_ascii_lowercase();
    let has_parent_file = |name: &str| picked_dir.parent().is_some_and(|p| p.join(name).is_file());

    if lower.contains("effectcraft")
        || picked_dir.join("effectcraft.exe").is_file()
        || picked_dir.join(EFFECTCRAFT_HELPER_FILENAME).is_file()
        || has_parent_file("effectcraft.exe")
    {
        return Some(CustomEditorKind::EffectCraft);
    }
    if lower.contains("mediacore")
        || lower.contains("premiere")
        || lower.contains("media encoder")
        || picked_dir.join("Adobe Premiere Pro.exe").is_file()
        || picked_dir.join("Ars").join(PREMIERE_PRM_FILENAME).is_file()
    {
        return Some(CustomEditorKind::PremierePro);
    }
    if lower.contains("after effects")
        || picked_dir.join("AfterFX.exe").is_file()
        || has_parent_file("AfterFX.exe")
        || picked_dir.join("Ars").join(AE_PLUGIN_FILENAME).is_file()
    {
        return Some(CustomEditorKind::AfterEffects);
    }
    None
}

/// Keeps every already-connected After Effects installation synced with the bundled `Ars.aex`.
/// Never installs into an After Effects copy where the user hasn't connected Ars.
pub fn sync_installed_ae_plugins(app_root: Option<&Path>) -> AeSyncReport {
    let mut report = AeSyncReport::default();
    #[cfg(not(debug_assertions))]
    if app_root.is_none() {
        return report;
    }
    let Some(src) = locate_ae_plugin_binary(app_root) else {
        return report;
    };
    for inst in discover_after_effects_with_source(Some(&src)) {
        if !inst.installed {
            continue;
        }
        if !inst.installed_outdated {
            report.already_current += 1;
            continue;
        }
        match install_ae_plugin(&src, &inst.plugin_dir) {
            Ok(_) => report.updated += 1,
            Err(_) => report.skipped_locked += 1,
        }
    }
    report
}

/// Keeps every already-connected After Effects, Premiere Pro / Media Encoder, and EffectCraft
/// installation synced silently and idempotently with Ars's bundled binaries.
/// Never installs into an editor where the user has not already connected Ars.
pub fn sync_installed_plugins(app_root: Option<&Path>) -> EditorSyncReport {
    #[cfg(windows)]
    let _plugin_sync_guard = EditorPluginSyncGuard::acquire();
    let mut report = EditorSyncReport::default();

    let ae = sync_installed_ae_plugins(app_root);
    report.ae_updated = ae.updated;
    report.already_current += ae.already_current;
    report.skipped_locked += ae.skipped_locked;

    let pr_sources = locate_premiere_plugin_binaries(app_root);
    if pr_sources.any_available() {
        for inst in discover_premiere_pro_with_sources(&pr_sources) {
            if !inst.installed {
                continue;
            }
            if !inst.installed_outdated {
                report.already_current += 1;
                continue;
            }
            match sync_premiere_installation(&pr_sources, &inst.plugin_dir) {
                Ok(true) => report.premiere_updated += 1,
                Ok(false) => report.already_current += 1,
                Err(_) => report.skipped_locked += 1,
            }
        }
    }

    if let Some(ars_exe) = locate_ars_exe(app_root) {
        for inst in discover_effectcraft_with_source(Some(&ars_exe)) {
            if !inst.installed {
                continue;
            }
            if !inst.installed_outdated {
                report.already_current += 1;
                continue;
            }
            match install_effectcraft_helper(&ars_exe, &inst.helpers_dir) {
                Ok(_) => report.effectcraft_updated += 1,
                Err(_) => report.skipped_locked += 1,
            }
        }
    }

    report
}

fn sync_premiere_installation(
    sources: &PremierePluginBinaries,
    plugin_dir: &Path,
) -> Result<bool, String> {
    let (Some(prm_src), Some(fx_src)) = (&sources.importer_exporter, &sources.effects) else {
        return Ok(false);
    };
    let target_dir = normalize_premiere_plugin_dir(plugin_dir).join("Ars");
    atomic_update_premiere_plugin_pair(
        prm_src,
        fx_src,
        &target_dir,
        "Premiere Pro and Media Encoder",
    )
}

fn file_sha256(path: &Path) -> Option<[u8; 32]> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize())
}

#[cfg(windows)]
fn same_physical_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let (Ok(fa), Ok(fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let mut ia: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let mut ib: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok_a = unsafe { GetFileInformationByHandle(fa.as_raw_handle() as _, &mut ia) != 0 };
    let ok_b = unsafe { GetFileInformationByHandle(fb.as_raw_handle() as _, &mut ib) != 0 };
    ok_a && ok_b
        && ia.dwVolumeSerialNumber == ib.dwVolumeSerialNumber
        && ia.nFileIndexHigh == ib.nFileIndexHigh
        && ia.nFileIndexLow == ib.nFileIndexLow
}

#[cfg(not(windows))]
fn same_physical_file(_a: &Path, _b: &Path) -> bool {
    false
}

/// Compares two files using length + NTFS file identity fast-path + streaming SHA-256.
pub fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    if same_physical_file(a, b) {
        return true;
    }
    match (file_sha256(a), file_sha256(b)) {
        (Some(ha), Some(hb)) => ha == hb,
        _ => false,
    }
}

fn temp_sibling_path(dest: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = dest
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let tmp_name = format!(".{name}.ars-tmp.{pid}.{seq}");
    dest.parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(tmp_name))
}

fn format_write_error(dest: &Path, host_name: &str, err: &std::io::Error) -> String {
    if err.kind() == ErrorKind::PermissionDenied {
        if dest.exists() {
            format!(
                "Could not update {} ({err}). Close {host_name} first, or run Ars as administrator.",
                dest.display()
            )
        } else {
            format!(
                "Administrator permission is required to write to {}. Run Ars as administrator.",
                dest.display()
            )
        }
    } else {
        format!(
            "Could not write {} ({err}). Close {host_name} first, or run Ars as administrator.",
            dest.display()
        )
    }
}

#[cfg(windows)]
struct EditorPluginSyncGuard {
    handle: isize,
}

#[cfg(windows)]
impl EditorPluginSyncGuard {
    fn acquire() -> Self {
        use windows_sys::Win32::System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject};
        let name: Vec<u16> = "Local\\ArsEditorPluginSync"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if !handle.is_null() {
            unsafe {
                WaitForSingleObject(handle, INFINITE);
            }
        }
        Self {
            handle: handle as isize,
        }
    }
}

#[cfg(windows)]
impl Drop for EditorPluginSyncGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::ReleaseMutex;
            unsafe {
                ReleaseMutex(self.handle as _);
                CloseHandle(self.handle as _);
            }
        }
    }
}

/// Refuses symlink/junction on `dest` and its parent immediately before replace.
fn refuse_symlink_dest(dest: &Path, what: &str) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        refuse_symlink_path(parent, what)?;
    }
    if dest.exists() {
        refuse_symlink_path(dest, what)?;
    }
    Ok(())
}

/// Updates PRM and FX together, staging both copies before renaming either file.
fn atomic_update_premiere_plugin_pair(
    prm_src: &Path,
    fx_src: &Path,
    target_dir: &Path,
    host_name: &str,
) -> Result<bool, String> {
    refuse_symlink_existing_ancestors(target_dir, "plugin folder")?;
    std::fs::create_dir_all(target_dir).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            format!(
                "Administrator permission is required to create {}. Run Ars as administrator.",
                target_dir.display()
            )
        } else {
            format!("Could not create {} ({e}).", target_dir.display())
        }
    })?;
    refuse_symlink_path(target_dir, "plugin folder")?;
    let prm_dest = target_dir.join(PREMIERE_PRM_FILENAME);
    let fx_dest = target_dir.join(PREMIERE_FX_FILENAME);
    let need_prm = !files_identical(prm_src, &prm_dest);
    let need_fx = !files_identical(fx_src, &fx_dest);
    if !need_prm && !need_fx {
        return Ok(false);
    }
    if need_prm && need_fx {
        refuse_symlink_path(prm_src, "plugin source")?;
        refuse_symlink_path(fx_src, "plugin source")?;
        let fx_tmp = temp_sibling_path(&fx_dest);
        let prm_tmp = temp_sibling_path(&prm_dest);
        if let Err(e) = std::fs::copy(fx_src, &fx_tmp) {
            let _ = std::fs::remove_file(&fx_tmp);
            let _ = std::fs::remove_file(&prm_tmp);
            return Err(format_write_error(&fx_dest, host_name, &e));
        }
        if let Err(e) = std::fs::copy(prm_src, &prm_tmp) {
            let _ = std::fs::remove_file(&fx_tmp);
            let _ = std::fs::remove_file(&prm_tmp);
            return Err(format_write_error(&prm_dest, host_name, &e));
        }
        refuse_symlink_dest(&fx_dest, "plugin file")?;
        if let Err(e) = std::fs::rename(&fx_tmp, &fx_dest) {
            let _ = std::fs::remove_file(&fx_tmp);
            let _ = std::fs::remove_file(&prm_tmp);
            return Err(format_write_error(&fx_dest, host_name, &e));
        }
        refuse_symlink_dest(&prm_dest, "plugin file")?;
        if let Err(e) = std::fs::rename(&prm_tmp, &prm_dest) {
            let _ = std::fs::remove_file(&prm_tmp);
            return Err(format_write_error(&prm_dest, host_name, &e));
        }
        return Ok(true);
    }
    if need_fx {
        atomic_copy_file(fx_src, &fx_dest, host_name)?;
    }
    if need_prm {
        atomic_copy_file(prm_src, &prm_dest, host_name)?;
    }
    Ok(true)
}

/// Self-contained reparse/symlink check so `editor_plugins.rs` compiles in both `ars` and `ars-maintenance`.
fn is_reparse_or_symlink(path: &Path, meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindFirstFileW, WIN32_FIND_DATAW,
        };
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        const IO_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;
        if meta.file_type().is_symlink() {
            return true;
        }
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            return false;
        }
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if path.is_absolute() && wide.len() >= 240 {
            let already = wide.len() >= 4
                && wide[0] == b'\\' as u16
                && wide[1] == b'\\' as u16
                && (wide[2] == b'?' as u16 || wide[2] == b'.' as u16)
                && wide[3] == b'\\' as u16;
            if !already {
                let mut prefixed =
                    if wide.len() >= 2 && wide[0] == b'\\' as u16 && wide[1] == b'\\' as u16 {
                        let mut p: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
                        p.extend_from_slice(&wide[2..]);
                        p
                    } else {
                        let mut p: Vec<u16> = r"\\?\".encode_utf16().collect();
                        p.extend_from_slice(&wide);
                        p
                    };
                prefixed.push(0);
                wide = prefixed;
            } else {
                wide.push(0);
            }
        } else {
            wide.push(0);
        }
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if handle == (-1isize as *mut _) {
            // Fail closed when reparse tag cannot be inspected.
            return true;
        }
        unsafe { FindClose(handle) };
        (data.dwReserved0 & IO_REPARSE_TAG_NAME_SURROGATE) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        meta.file_type().is_symlink()
    }
}

/// Refuses symlink/junction paths so a hostile link cannot redirect plugin writes.
fn refuse_symlink_path(path: &Path, what: &str) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("Could not read {} ({}): {e}", what, path.display()))?;
    if is_reparse_or_symlink(path, &meta) {
        return Err(format!(
            "Refusing to use {what} through a symlink or junction ({}).",
            path.display()
        ));
    }
    Ok(())
}

/// Walks upward and rejects symlink/junction path components that already exist.
fn refuse_symlink_existing_ancestors(path: &Path, what: &str) -> Result<(), String> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.exists() {
            refuse_symlink_path(p, what)?;
        }
        cur = p.parent();
    }
    Ok(())
}

fn atomic_copy_file(src: &Path, dest: &Path, host_name: &str) -> Result<(), String> {
    refuse_symlink_path(src, "plugin source")?;
    if let Some(parent) = dest.parent() {
        refuse_symlink_existing_ancestors(parent, "plugin folder")?;
    }
    if dest.is_file() {
        refuse_symlink_path(dest, "plugin file")?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            if e.kind() == ErrorKind::PermissionDenied {
                format!(
                    "Administrator permission is required to create {}. Run Ars as administrator.",
                    parent.display()
                )
            } else {
                format!(
                    "Could not create {} ({e}). If {host_name} is in Program Files, run Ars as administrator.",
                    parent.display()
                )
            }
        })?;
    }
    let tmp = temp_sibling_path(dest);
    if let Err(e) = std::fs::copy(src, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format_write_error(dest, host_name, &e));
    }
    refuse_symlink_dest(dest, "plugin file")?;
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format_write_error(dest, host_name, &e));
    }
    Ok(())
}

fn atomic_link_or_copy_file(src: &Path, dest: &Path, host_name: &str) -> Result<(), String> {
    refuse_symlink_path(src, "helper source")?;
    if let Some(parent) = dest.parent() {
        refuse_symlink_existing_ancestors(parent, "helpers folder")?;
    }
    if dest.is_file() {
        refuse_symlink_path(dest, "helper file")?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            if e.kind() == ErrorKind::PermissionDenied {
                format!(
                    "Administrator permission is required to create {}. Run Ars as administrator.",
                    parent.display()
                )
            } else {
                format!("Could not create {} ({e}).", parent.display())
            }
        })?;
    }
    if dest.is_file() && files_identical(src, dest) {
        return Ok(());
    }
    let tmp = temp_sibling_path(dest);
    let linked = std::fs::hard_link(src, &tmp).is_ok();
    if !linked {
        let _ = std::fs::remove_file(&tmp);
        if let Err(e) = std::fs::copy(src, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format_write_error(dest, host_name, &e));
        }
    }
    refuse_symlink_dest(dest, "helper file")?;
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format_write_error(dest, host_name, &e));
    }
    Ok(())
}

fn locate_bundled_plugin(
    app_root: Option<&Path>,
    bundled_name: &str,
    dev_dll_name: &str,
) -> Option<PathBuf> {
    #[cfg(not(debug_assertions))]
    let _ = dev_dll_name;
    let mut candidates = Vec::new();
    if let Some(root) = app_root {
        candidates.push(root.join("plugins").join(bundled_name));
        candidates.push(root.join(bundled_name));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        if app_root.is_none() {
            candidates.push(dir.join("plugins").join(bundled_name));
        }
        #[cfg(debug_assertions)]
        {
            candidates.push(dir.join("plugins").join(bundled_name));
            candidates.push(dir.join(bundled_name));
            candidates.push(dir.join(dev_dll_name));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("release").join(bundled_name));
                candidates.push(parent.join("release").join(dev_dll_name));
                candidates.push(parent.join("debug").join(dev_dll_name));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Locates the compiled `Ars.aex` bundled beside Ars (or in a local Cargo target dir).
pub fn locate_ae_plugin_binary(app_root: Option<&Path>) -> Option<PathBuf> {
    locate_bundled_plugin(app_root, AE_PLUGIN_FILENAME, "ars_ae.dll")
}

/// Locates `ArsPremiere.prm` and `ArsPremiereEffects.aex` bundled beside Ars (or in Cargo target).
pub fn locate_premiere_plugin_binaries(app_root: Option<&Path>) -> PremierePluginBinaries {
    PremierePluginBinaries {
        importer_exporter: locate_bundled_plugin(
            app_root,
            PREMIERE_PRM_FILENAME,
            "ars_premiere.dll",
        ),
        effects: locate_bundled_plugin(app_root, PREMIERE_FX_FILENAME, "ars_pr_fx.dll"),
    }
}

/// Locates `Ars.exe` for linking/copying into EffectCraft's helpers directory.
/// Explicitly avoids returning `ars-maintenance.exe` when invoked by the installer helper.
pub fn locate_ars_exe(app_root: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = app_root {
        candidates.push(root.join("Ars.exe"));
        candidates.push(root.join("ars.exe"));
    }
    if let Ok(exe) = std::env::current_exe() {
        let is_ars_exe = exe
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("ars"));
        if is_ars_exe {
            candidates.push(exe.clone());
        }
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("Ars.exe"));
            candidates.push(dir.join("ars.exe"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("release").join("Ars.exe"));
                candidates.push(parent.join("release").join("ars.exe"));
                candidates.push(parent.join("debug").join("ars.exe"));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Installs `src` (`Ars.aex`) into `<plugin_dir>/Ars/Ars.aex`.
pub fn install_ae_plugin(src: &Path, plugin_dir: &Path) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err(format!("Plugin binary not found: {}", src.display()));
    }
    let target_dir = normalize_plugin_dir(plugin_dir).join("Ars");
    let dest = target_dir.join(AE_PLUGIN_FILENAME);
    atomic_copy_file(src, &dest, "After Effects")?;
    Ok(dest)
}

/// Removes `<plugin_dir>/Ars/Ars.aex` (and the empty `Ars` subfolder if nothing else is inside).
pub fn remove_ae_plugin(plugin_dir: &Path) -> Result<(), String> {
    let target_dir = normalize_plugin_dir(plugin_dir).join("Ars");
    let dest = target_dir.join(AE_PLUGIN_FILENAME);
    if dest.is_file() {
        std::fs::remove_file(&dest).map_err(|e| {
            format!(
                "Could not remove {} ({e}). Close After Effects first, or run Ars as administrator.",
                dest.display()
            )
        })?;
    }
    let _ = std::fs::remove_dir(&target_dir);
    Ok(())
}

/// Installs `ArsPremiere.prm` and `ArsPremiereEffects.aex` together into `<plugin_dir>/Ars/`.
pub fn install_premiere_plugins(
    sources: &PremierePluginBinaries,
    plugin_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let Some(prm_src) = &sources.importer_exporter else {
        return Err(
            "ArsPremiere.prm was not found beside Ars. Reinstall Ars to restore it.".into(),
        );
    };
    let Some(fx_src) = &sources.effects else {
        return Err(
            "ArsPremiereEffects.aex was not found beside Ars. Reinstall Ars to restore it.".into(),
        );
    };
    if !prm_src.is_file() {
        return Err(format!("Plugin binary not found: {}", prm_src.display()));
    }
    if !fx_src.is_file() {
        return Err(format!("Plugin binary not found: {}", fx_src.display()));
    }
    let target_dir = normalize_premiere_plugin_dir(plugin_dir).join("Ars");
    atomic_update_premiere_plugin_pair(
        prm_src,
        fx_src,
        &target_dir,
        "Premiere Pro and Media Encoder",
    )?;
    let prm_dest = target_dir.join(PREMIERE_PRM_FILENAME);
    let fx_dest = target_dir.join(PREMIERE_FX_FILENAME);
    Ok(vec![prm_dest, fx_dest])
}

/// Removes `ArsPremiere.prm` and `ArsPremiereEffects.aex` from `<plugin_dir>/Ars/`,
/// preserving any unrelated files (such as `Ars.aex`) in the same folder.
pub fn remove_premiere_plugins(plugin_dir: &Path) -> Result<(), String> {
    let target_dir = normalize_premiere_plugin_dir(plugin_dir).join("Ars");
    for filename in [PREMIERE_PRM_FILENAME, PREMIERE_FX_FILENAME] {
        let dest = target_dir.join(filename);
        if dest.is_file() {
            std::fs::remove_file(&dest).map_err(|e| {
                format!(
                    "Could not remove {} ({e}). Close Premiere Pro and Media Encoder first, or run Ars as administrator.",
                    dest.display()
                )
            })?;
        }
    }
    let _ = std::fs::remove_dir(&target_dir);
    Ok(())
}

/// Installs `effectcraft-helper-ars.exe` into `<helpers_dir>` using an NTFS hardlink when on the
/// same volume, falling back to an atomic copy otherwise.
pub fn install_effectcraft_helper(
    src_ars_exe: &Path,
    helpers_dir: &Path,
) -> Result<PathBuf, String> {
    if !src_ars_exe.is_file() {
        return Err(format!("Ars binary not found: {}", src_ars_exe.display()));
    }
    let target_dir = normalize_effectcraft_helpers_dir(helpers_dir);
    let dest = target_dir.join(EFFECTCRAFT_HELPER_FILENAME);
    atomic_link_or_copy_file(src_ars_exe, &dest, "EffectCraft")?;
    Ok(dest)
}

/// Removes `effectcraft-helper-ars.exe` from `<helpers_dir>`.
pub fn remove_effectcraft_helper(helpers_dir: &Path) -> Result<(), String> {
    let target_dir = normalize_effectcraft_helpers_dir(helpers_dir);
    let dest = target_dir.join(EFFECTCRAFT_HELPER_FILENAME);
    if dest.is_file() {
        std::fs::remove_file(&dest).map_err(|e| {
            format!(
                "Could not remove {} ({e}). Close EffectCraft first.",
                dest.display()
            )
        })?;
    }
    Ok(())
}

/// Accepts either an AE install root (`Adobe After Effects 2020`), `Support Files`, `Plug-ins`,
/// or the `Ars` subfolder inside `Plug-ins`.
pub fn normalize_plugin_dir(dir: &Path) -> PathBuf {
    let lower = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower == "ars"
        && let Some(parent) = dir.parent()
    {
        return parent.to_path_buf();
    }
    if lower == "plug-ins" || lower == "plugins" || lower == "mediacore" {
        return dir.to_path_buf();
    }
    if lower == "support files" {
        return dir.join("Plug-ins");
    }
    let sf = dir.join("Support Files").join("Plug-ins");
    if sf.is_dir() {
        return sf;
    }
    let direct = dir.join("Plug-ins");
    if direct.is_dir() {
        return direct;
    }
    dir.to_path_buf()
}

/// Accepts a `MediaCore` directory, `Common\Plug-ins`, `Common\Plug-ins\7.0`, a Premiere Pro /
/// Media Encoder install directory, `Plug-ins\Common`, or an `Ars` subfolder.
pub fn normalize_premiere_plugin_dir(dir: &Path) -> PathBuf {
    let lower = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower == "ars"
        && let Some(parent) = dir.parent()
    {
        return parent.to_path_buf();
    }
    if lower == "mediacore" {
        return dir.to_path_buf();
    }
    let mc_direct = dir.join("MediaCore");
    if mc_direct.is_dir() {
        return mc_direct;
    }
    let mc_70 = dir.join("7.0").join("MediaCore");
    if mc_70.is_dir() {
        return mc_70;
    }
    let common_mc = dir
        .join("Common")
        .join("Plug-ins")
        .join("7.0")
        .join("MediaCore");
    if common_mc.is_dir() {
        return common_mc;
    }
    if lower == "common" {
        let mc = dir.join("Plug-ins").join("7.0").join("MediaCore");
        if mc.is_dir() {
            return mc;
        }
        return dir.to_path_buf();
    }
    let pi_common = dir.join("Plug-ins").join("Common");
    if pi_common.is_dir() {
        return pi_common;
    }
    let sf_pi_common = dir.join("Support Files").join("Plug-ins").join("Common");
    if sf_pi_common.is_dir() {
        return sf_pi_common;
    }
    if lower == "plug-ins" || lower == "plugins" {
        let c = dir.join("Common");
        if c.is_dir() {
            return c;
        }
        return dir.to_path_buf();
    }
    let direct = dir.join("Plug-ins");
    if direct.is_dir() {
        return direct;
    }
    dir.to_path_buf()
}

/// Accepts either an EffectCraft `helpers` folder or the parent `EffectCraft` appdata folder.
pub fn normalize_effectcraft_helpers_dir(dir: &Path) -> PathBuf {
    let lower = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower == "helpers" {
        return dir.to_path_buf();
    }
    if lower == "effectcraft" {
        return dir.join("helpers");
    }
    let sub = dir.join("helpers");
    if sub.is_dir() {
        return sub;
    }
    dir.to_path_buf()
}

fn custom_ae_label(plugin_dir: &Path) -> String {
    for anc in plugin_dir.ancestors() {
        if let Some(name) = anc.file_name().map(|s| s.to_string_lossy())
            && name.to_ascii_lowercase().contains("after effects")
        {
            return name.into_owned();
        }
    }
    plugin_dir.display().to_string()
}

fn custom_premiere_label(plugin_dir: &Path) -> String {
    let path_lower = plugin_dir.to_string_lossy().to_ascii_lowercase();
    if path_lower.contains("mediacore") {
        for ver in ["7.0", "cs6", "cs5.5", "cs5"] {
            if path_lower.contains(&format!("\\{ver}\\"))
                || path_lower.contains(&format!("/{ver}/"))
            {
                return if ver == "7.0" {
                    "Premiere Pro & Media Encoder (MediaCore 7.0)".into()
                } else {
                    format!("Premiere Pro {} (MediaCore)", ver.to_ascii_uppercase())
                };
            }
        }
        return "Premiere Pro & Media Encoder (MediaCore)".into();
    }
    for anc in plugin_dir.ancestors() {
        if let Some(name) = anc.file_name().map(|s| s.to_string_lossy()) {
            let lower = name.to_ascii_lowercase();
            if lower.contains("premiere") || lower.contains("media encoder") {
                return name.into_owned();
            }
        }
    }
    plugin_dir.display().to_string()
}

fn custom_effectcraft_label(helpers_dir: &Path) -> String {
    if let Some(default_dir) = default_effectcraft_helpers_dir()
        && same_path(helpers_dir, &default_dir)
    {
        return "EffectCraft".into();
    }
    format!("EffectCraft ({})", helpers_dir.display())
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches(['\\', '/']))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn inspect_ae_dir(label: String, plugin_dir: PathBuf, source: Option<&Path>) -> AeInstallation {
    let aex = plugin_dir.join("Ars").join(AE_PLUGIN_FILENAME);
    let installed_bytes = std::fs::metadata(&aex).ok().map(|m| m.len());
    let installed = installed_bytes.is_some();
    let installed_outdated = installed && source.is_some_and(|src| !files_identical(src, &aex));
    AeInstallation {
        label,
        plugin_dir,
        installed,
        installed_bytes,
        installed_outdated,
    }
}

fn inspect_premiere_dir(
    label: String,
    plugin_dir: PathBuf,
    sources: &PremierePluginBinaries,
) -> PremiereInstallation {
    let ars_dir = plugin_dir.join("Ars");
    let prm = ars_dir.join(PREMIERE_PRM_FILENAME);
    let fx = ars_dir.join(PREMIERE_FX_FILENAME);
    let prm_installed = prm.is_file();
    let effects_installed = fx.is_file();
    let installed = prm_installed || effects_installed;
    let prm_outdated = sources
        .importer_exporter
        .as_deref()
        .is_some_and(|src| !prm_installed || !files_identical(src, &prm));
    let fx_outdated = sources
        .effects
        .as_deref()
        .is_some_and(|src| !effects_installed || !files_identical(src, &fx));
    let installed_outdated = installed && (prm_outdated || fx_outdated);
    PremiereInstallation {
        label,
        plugin_dir,
        installed,
        prm_installed,
        effects_installed,
        installed_outdated,
    }
}

fn inspect_effectcraft_dir(
    label: String,
    helpers_dir: PathBuf,
    detected: bool,
    source: Option<&Path>,
) -> EffectCraftInstallation {
    let exe = helpers_dir.join(EFFECTCRAFT_HELPER_FILENAME);
    let installed_bytes = std::fs::metadata(&exe).ok().map(|m| m.len());
    let installed = installed_bytes.is_some();
    let installed_outdated = installed && source.is_some_and(|src| !files_identical(src, &exe));
    EffectCraftInstallation {
        label,
        helpers_dir,
        detected: detected || installed,
        installed,
        installed_bytes,
        installed_outdated,
    }
}

/// Default EffectCraft helpers directory (`%APPDATA%\EffectCraft\helpers` on Windows).
pub fn default_effectcraft_helpers_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("EffectCraft").join("helpers"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Offline scan of installed After Effects versions (CS5 through AE 2027+).
pub fn discover_after_effects() -> Vec<AeInstallation> {
    discover_after_effects_with_source(None)
}

/// Offline scan of installed After Effects versions, comparing any installed `Ars.aex`
/// against `source` (the bundled `plugins/Ars.aex` inside Ars) to detect outdated copies.
pub fn discover_after_effects_with_source(source: Option<&Path>) -> Vec<AeInstallation> {
    let mut found: Vec<AeInstallation> = Vec::new();

    #[cfg(windows)]
    {
        for (label, dir) in registry_ae_plugin_dirs() {
            push_ae_if_valid(&mut found, label, dir, source);
        }
        // Also scan common drives for portable/unofficial installs without registry keys.
        for drive in ['C', 'D', 'E', 'F', 'G'] {
            for base in [
                format!("{drive}:\\Program Files\\Adobe"),
                format!("{drive}:\\Adobe"),
            ] {
                let Ok(entries) = std::fs::read_dir(&base) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.to_ascii_lowercase().contains("after effects") {
                        continue;
                    }
                    let plugin_dir = entry.path().join("Support Files").join("Plug-ins");
                    push_ae_if_valid(&mut found, name, plugin_dir, source);
                }
            }
        }
    }

    #[cfg(not(windows))]
    let _ = source;

    found.sort_by(|a, b| a.label.cmp(&b.label));
    found
}

/// Offline scan of Adobe Premiere Pro & Media Encoder plugin directories
/// (`Common\Plug-ins\{7.0, CS6, CS5.5, CS5}\MediaCore` plus standalone install directories).
pub fn discover_premiere_pro() -> Vec<PremiereInstallation> {
    discover_premiere_pro_with_sources(&PremierePluginBinaries::default())
}

/// Offline scan of Adobe Premiere Pro & Media Encoder plugin directories, comparing any installed
/// `ArsPremiere.prm` and `ArsPremiereEffects.aex` against `sources` via SHA-256.
pub fn discover_premiere_pro_with_sources(
    sources: &PremierePluginBinaries,
) -> Vec<PremiereInstallation> {
    let mut found: Vec<PremiereInstallation> = Vec::new();

    #[cfg(windows)]
    {
        let mediacore_versions = [
            ("7.0", "Premiere Pro & Media Encoder"),
            ("CS6", "Premiere Pro CS6 (MediaCore)"),
            ("CS5.5", "Premiere Pro CS5.5 (MediaCore)"),
            ("CS5", "Premiere Pro CS5 (MediaCore)"),
        ];

        let mut adobe_roots: Vec<PathBuf> = Vec::new();
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            adobe_roots.push(PathBuf::from(pf).join("Adobe"));
        }
        for drive in ['C', 'D', 'E', 'F', 'G'] {
            for base in [
                PathBuf::from(format!("{drive}:\\Program Files\\Adobe")),
                PathBuf::from(format!("{drive}:\\Adobe")),
            ] {
                if !adobe_roots
                    .iter()
                    .any(|existing| same_path(existing, &base))
                {
                    adobe_roots.push(base);
                }
            }
        }

        // 1. Shared MediaCore directories (CC 2014–2026+ uses 7.0, plus CS6/CS5.5/CS5).
        for root in &adobe_roots {
            for (ver, label) in mediacore_versions {
                let mc = root
                    .join("Common")
                    .join("Plug-ins")
                    .join(ver)
                    .join("MediaCore");
                push_premiere_if_valid(&mut found, label.to_owned(), mc, sources);
            }
        }

        // 2. Registry entries for Premiere Pro and Adobe Media Encoder.
        for (label, dir) in registry_premiere_plugin_dirs() {
            push_premiere_if_valid(&mut found, label, dir, sources);
        }

        // 3. Direct folder scan for Premiere Pro / Media Encoder installations across drives.
        for root in &adobe_roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let lower = name.to_ascii_lowercase();
                if !lower.contains("premiere pro") && !lower.contains("media encoder") {
                    continue;
                }
                let path = entry.path();
                let candidates = [
                    path.join("Plug-ins").join("Common"),
                    path.join("Support Files").join("Plug-ins").join("Common"),
                ];
                if let Some(plugin_dir) = candidates.into_iter().find(|p| p.is_dir()) {
                    push_premiere_if_valid(&mut found, name, plugin_dir, sources);
                }
            }
        }
    }

    #[cfg(not(windows))]
    let _ = sources;

    // Sort MediaCore 7.0 first, then other MediaCore versions, then alphabetical.
    found.sort_by(|a, b| {
        let rank = |inst: &PremiereInstallation| -> u8 {
            let l = inst.label.to_ascii_lowercase();
            let p = inst.plugin_dir.to_string_lossy().to_ascii_lowercase();
            if (p.contains("7.0") && p.contains("mediacore"))
                || l.contains("mediacore 7.0")
                || l == "premiere pro & media encoder"
            {
                0
            } else if p.contains("mediacore") || l.contains("mediacore") {
                1
            } else {
                2
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.label.cmp(&b.label))
    });
    found
}

/// Offline scan of EffectCraft helper directory (`%APPDATA%\EffectCraft\helpers`).
pub fn discover_effectcraft() -> Vec<EffectCraftInstallation> {
    discover_effectcraft_with_source(None)
}

/// Offline scan of EffectCraft helper directory, comparing installed `effectcraft-helper-ars.exe`
/// against `source` (`Ars.exe`) via NTFS file identity + SHA-256.
pub fn discover_effectcraft_with_source(source: Option<&Path>) -> Vec<EffectCraftInstallation> {
    #[cfg(windows)]
    {
        let mut found = Vec::new();
        if let Some(helpers_dir) = default_effectcraft_helpers_dir() {
            let appdata_ec = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .map(|p| p.join("EffectCraft"));
            let local_ec = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .map(|p| p.join("EffectCraft"));
            let detected = appdata_ec.as_deref().is_some_and(Path::is_dir)
                || local_ec.as_deref().is_some_and(Path::is_dir);
            found.push(inspect_effectcraft_dir(
                "EffectCraft".into(),
                helpers_dir,
                detected,
                source,
            ));
        }
        found
    }
    #[cfg(not(windows))]
    {
        let _ = source;
        Vec::new()
    }
}

#[cfg(windows)]
fn push_ae_if_valid(
    list: &mut Vec<AeInstallation>,
    label: String,
    plugin_dir: PathBuf,
    source: Option<&Path>,
) {
    if !plugin_dir.is_dir() {
        return;
    }
    if list.iter().any(|e| same_path(&e.plugin_dir, &plugin_dir)) {
        return;
    }
    list.push(inspect_ae_dir(label, plugin_dir, source));
}

#[cfg(windows)]
fn push_premiere_if_valid(
    list: &mut Vec<PremiereInstallation>,
    label: String,
    plugin_dir: PathBuf,
    sources: &PremierePluginBinaries,
) {
    if !plugin_dir.is_dir() {
        return;
    }
    if list.iter().any(|e| same_path(&e.plugin_dir, &plugin_dir)) {
        return;
    }
    list.push(inspect_premiere_dir(label, plugin_dir, sources));
}

#[cfg(windows)]
mod win_reg {
    use std::path::PathBuf;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
        RegQueryValueExW,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn read_sz(hkey: HKEY, name: &str) -> Option<String> {
        let wname = to_wide(name);
        let mut kind = 0u32;
        let mut bytes = 0u32;
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if st != 0 || kind != REG_SZ || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if st != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    pub fn enum_hklm_subkeys<F>(subkey_path: &str, mut f: F)
    where
        F: FnMut(&str, HKEY),
    {
        let root_name = to_wide(subkey_path);
        let mut root: HKEY = std::ptr::null_mut();
        let st = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                root_name.as_ptr(),
                0,
                KEY_READ,
                &mut root,
            )
        };
        if st != 0 || root.is_null() {
            return;
        }
        let mut idx = 0u32;
        loop {
            let mut name_buf = [0u16; 128];
            let mut name_len = name_buf.len() as u32;
            let st = unsafe {
                RegEnumKeyExW(
                    root,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if st != 0 {
                break;
            }
            idx += 1;
            let ver = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let mut sub: HKEY = std::ptr::null_mut();
            if unsafe { RegOpenKeyExW(root, name_buf.as_ptr(), 0, KEY_READ, &mut sub) } == 0
                && !sub.is_null()
            {
                f(&ver, sub);
                unsafe { RegCloseKey(sub) };
            }
        }
        unsafe { RegCloseKey(root) };
    }

    pub fn path_from_sz(hkey: HKEY, name: &str) -> Option<PathBuf> {
        read_sz(hkey, name)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }
}

#[cfg(windows)]
fn registry_ae_plugin_dirs() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    win_reg::enum_hklm_subkeys("SOFTWARE\\Adobe\\After Effects", |ver, sub| {
        let dir = win_reg::path_from_sz(sub, "PluginInstallPath").or_else(|| {
            win_reg::path_from_sz(sub, "InstallPath").and_then(|p| {
                let direct = p.join("Plug-ins");
                if direct.is_dir() {
                    Some(direct)
                } else {
                    let sf = p.join("Support Files").join("Plug-ins");
                    sf.is_dir().then_some(sf)
                }
            })
        });
        if let Some(dir) = dir
            && dir.is_dir()
        {
            let label = custom_ae_label(&dir);
            let label = if label.to_ascii_lowercase().contains("after effects") {
                label
            } else {
                format!("Adobe After Effects {ver}")
            };
            out.push((label, dir));
        }
    });
    out
}

#[cfg(windows)]
fn registry_premiere_plugin_dirs() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for (reg_path, prefix) in [
        ("SOFTWARE\\Adobe\\Premiere Pro", "Adobe Premiere Pro"),
        (
            "SOFTWARE\\Adobe\\Adobe Media Encoder",
            "Adobe Media Encoder",
        ),
    ] {
        win_reg::enum_hklm_subkeys(reg_path, |ver, sub| {
            let dir = win_reg::path_from_sz(sub, "PluginInstallPath")
                .or_else(|| win_reg::path_from_sz(sub, "Plug-InsDir"))
                .or_else(|| {
                    win_reg::path_from_sz(sub, "InstallPath").map(|p| {
                        let c = p.join("Plug-ins").join("Common");
                        if c.is_dir() { c } else { p.join("Plug-ins") }
                    })
                });
            if let Some(dir) = dir
                && dir.is_dir()
            {
                let norm = normalize_premiere_plugin_dir(&dir);
                let label = custom_premiere_label(&norm);
                let label = if label.to_ascii_lowercase().contains("premiere")
                    || label.to_ascii_lowercase().contains("media encoder")
                    || label.to_ascii_lowercase().contains("mediacore")
                {
                    label
                } else {
                    format!("{prefix} {ver}")
                };
                out.push((label, norm));
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ars-editor-plugins-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_comparison_detects_same_length_content_change() {
        let dir = temp_test_dir("sha256");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"ArsPluginBinary_v1").unwrap();
        std::fs::write(&b, b"ArsPluginBinary_v1").unwrap();
        assert!(files_identical(&a, &b));

        // Same byte length, different content: SHA-256 must detect the difference.
        std::fs::write(&b, b"ArsPluginBinary_v2").unwrap();
        assert!(!files_identical(&a, &b));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn after_effects_install_update_and_remove() {
        let dir = temp_test_dir("ae");
        let src_dir = dir.join("src");
        let ae_plugins = dir
            .join("Adobe After Effects 2024")
            .join("Support Files")
            .join("Plug-ins");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&ae_plugins).unwrap();

        let src = src_dir.join(AE_PLUGIN_FILENAME);
        std::fs::write(&src, b"AE_PLUGIN_V1").unwrap();

        let before = inspect_ae_dir("AE 2024".into(), ae_plugins.clone(), Some(&src));
        assert!(!before.installed);
        assert!(!before.installed_outdated);

        let dest = install_ae_plugin(&src, &ae_plugins).unwrap();
        assert_eq!(dest, ae_plugins.join("Ars").join(AE_PLUGIN_FILENAME));
        assert!(files_identical(&src, &dest));

        let current = inspect_ae_dir("AE 2024".into(), ae_plugins.clone(), Some(&src));
        assert!(current.installed);
        assert!(!current.installed_outdated);

        std::fs::write(&src, b"AE_PLUGIN_V2").unwrap();
        let outdated = inspect_ae_dir("AE 2024".into(), ae_plugins.clone(), Some(&src));
        assert!(outdated.installed_outdated);

        install_ae_plugin(&src, &ae_plugins).unwrap();
        let updated = inspect_ae_dir("AE 2024".into(), ae_plugins.clone(), Some(&src));
        assert!(!updated.installed_outdated);
        assert_eq!(std::fs::read(&dest).unwrap(), b"AE_PLUGIN_V2");

        remove_ae_plugin(&ae_plugins).unwrap();
        assert!(!dest.exists());
        assert!(!ae_plugins.join("Ars").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn premiere_pro_install_sync_hash_check_and_remove_preserves_ae() {
        let dir = temp_test_dir("premiere");
        let src_dir = dir.join("src");
        let mediacore = dir
            .join("Common")
            .join("Plug-ins")
            .join("7.0")
            .join("MediaCore");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&mediacore).unwrap();

        let prm_src = src_dir.join(PREMIERE_PRM_FILENAME);
        let fx_src = src_dir.join(PREMIERE_FX_FILENAME);
        std::fs::write(&prm_src, b"PRM_PAYLOAD_V1").unwrap();
        std::fs::write(&fx_src, b"FX_PAYLOAD_V1").unwrap();

        let sources = PremierePluginBinaries {
            importer_exporter: Some(prm_src.clone()),
            effects: Some(fx_src.clone()),
        };

        // Initially not installed.
        let before = inspect_premiere_dir("MediaCore 7.0".into(), mediacore.clone(), &sources);
        assert!(!before.installed);
        assert!(!before.installed_outdated);

        // Install both binaries together.
        let installed_paths = install_premiere_plugins(&sources, &mediacore).unwrap();
        assert_eq!(installed_paths.len(), 2);
        assert!(mediacore.join("Ars").join(PREMIERE_PRM_FILENAME).is_file());
        assert!(mediacore.join("Ars").join(PREMIERE_FX_FILENAME).is_file());

        let after_install =
            inspect_premiere_dir("MediaCore 7.0".into(), mediacore.clone(), &sources);
        assert!(after_install.installed);
        assert!(after_install.prm_installed);
        assert!(after_install.effects_installed);
        assert!(!after_install.installed_outdated);

        // Update one bundled binary -> must detect outdated and sync cleanly.
        std::fs::write(&fx_src, b"FX_PAYLOAD_V2").unwrap();
        let outdated = inspect_premiere_dir("MediaCore 7.0".into(), mediacore.clone(), &sources);
        assert!(outdated.installed_outdated);

        assert!(sync_premiere_installation(&sources, &mediacore).unwrap());
        // Second sync is idempotent (no-op).
        assert!(!sync_premiere_installation(&sources, &mediacore).unwrap());

        let synced = inspect_premiere_dir("MediaCore 7.0".into(), mediacore.clone(), &sources);
        assert!(!synced.installed_outdated);
        assert_eq!(
            std::fs::read(mediacore.join("Ars").join(PREMIERE_FX_FILENAME)).unwrap(),
            b"FX_PAYLOAD_V2"
        );

        // Sibling Ars.aex in the same Ars folder must survive Premiere removal.
        let ae_sibling = mediacore.join("Ars").join(AE_PLUGIN_FILENAME);
        std::fs::write(&ae_sibling, b"AE_PLUGIN").unwrap();

        remove_premiere_plugins(&mediacore).unwrap();
        assert!(!mediacore.join("Ars").join(PREMIERE_PRM_FILENAME).exists());
        assert!(!mediacore.join("Ars").join(PREMIERE_FX_FILENAME).exists());
        assert!(ae_sibling.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effectcraft_install_sync_hash_check_and_remove() {
        let dir = temp_test_dir("effectcraft");
        let app_dir = dir.join("app");
        let helpers_dir = dir.join("EffectCraft").join("helpers");
        std::fs::create_dir_all(&app_dir).unwrap();

        let ars_exe = app_dir.join("Ars.exe");
        std::fs::write(&ars_exe, b"ARS_EXE_BUILD_001").unwrap();

        // Not installed yet.
        let before = inspect_effectcraft_dir(
            "EffectCraft".into(),
            helpers_dir.clone(),
            true,
            Some(&ars_exe),
        );
        assert!(!before.installed);
        assert!(!before.installed_outdated);

        // Install creates helpers dir and links/copies Ars.exe -> effectcraft-helper-ars.exe.
        let dest = install_effectcraft_helper(&ars_exe, &helpers_dir).unwrap();
        assert_eq!(dest, helpers_dir.join(EFFECTCRAFT_HELPER_FILENAME));
        assert!(dest.is_file());
        assert!(files_identical(&ars_exe, &dest));

        let after_install = inspect_effectcraft_dir(
            "EffectCraft".into(),
            helpers_dir.clone(),
            true,
            Some(&ars_exe),
        );
        assert!(after_install.installed);
        assert!(!after_install.installed_outdated);

        // Simulate installer replacing Ars.exe with a new build (unlink + write new file).
        std::fs::remove_file(&ars_exe).unwrap();
        std::fs::write(&ars_exe, b"ARS_EXE_BUILD_002_LONGER").unwrap();

        let outdated = inspect_effectcraft_dir(
            "EffectCraft".into(),
            helpers_dir.clone(),
            true,
            Some(&ars_exe),
        );
        assert!(outdated.installed);
        assert!(outdated.installed_outdated);

        // Re-installing/syncing updates effectcraft-helper-ars.exe atomically.
        install_effectcraft_helper(&ars_exe, &helpers_dir).unwrap();
        let synced = inspect_effectcraft_dir(
            "EffectCraft".into(),
            helpers_dir.clone(),
            true,
            Some(&ars_exe),
        );
        assert!(!synced.installed_outdated);
        assert_eq!(std::fs::read(&dest).unwrap(), b"ARS_EXE_BUILD_002_LONGER");

        // Keep unrelated sibling helper files intact on remove.
        let other = helpers_dir.join("effectcraft-helper-other.exe");
        std::fs::write(&other, b"OTHER_HELPER").unwrap();

        remove_effectcraft_helper(&helpers_dir).unwrap();
        assert!(!dest.exists());
        assert!(other.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_normalization_handles_nested_and_ars_subfolders() {
        let dir = temp_test_dir("norm");

        // After Effects
        let ae_root = dir.join("Adobe After Effects 2024");
        let ae_plugins = ae_root.join("Support Files").join("Plug-ins");
        std::fs::create_dir_all(ae_plugins.join("Ars")).unwrap();
        assert_eq!(normalize_plugin_dir(&ae_root), ae_plugins);
        assert_eq!(
            normalize_plugin_dir(&ae_root.join("Support Files")),
            ae_plugins
        );
        assert_eq!(normalize_plugin_dir(&ae_plugins), ae_plugins);
        assert_eq!(normalize_plugin_dir(&ae_plugins.join("Ars")), ae_plugins);

        // Premiere Pro MediaCore
        let common = dir.join("Common");
        let mc7 = common.join("Plug-ins").join("7.0").join("MediaCore");
        std::fs::create_dir_all(mc7.join("Ars")).unwrap();
        assert_eq!(normalize_premiere_plugin_dir(&common), mc7);
        assert_eq!(normalize_premiere_plugin_dir(&common.join("Plug-ins")), mc7);
        assert_eq!(normalize_premiere_plugin_dir(&mc7), mc7);
        assert_eq!(normalize_premiere_plugin_dir(&mc7.join("Ars")), mc7);

        // EffectCraft
        let ec_root = dir.join("EffectCraft");
        assert_eq!(
            normalize_effectcraft_helpers_dir(&ec_root),
            ec_root.join("helpers")
        );
        assert_eq!(
            normalize_effectcraft_helpers_dir(&ec_root.join("helpers")),
            ec_root.join("helpers")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn refuses_junction_in_premiere_plugin_ancestors() {
        let dir = temp_test_dir("junction");
        let real_target = dir.join("real_target");
        let link = dir.join("link_parent");
        std::fs::create_dir_all(&real_target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&real_target)
            .status();
        let Ok(st) = status else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !st.success() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let nested_dest = link.join("Ars").join("sub");
        let err = refuse_symlink_existing_ancestors(&nested_dest, "plugin folder")
            .expect_err("junction ancestor must be rejected");
        assert!(
            err.contains("symlink or junction"),
            "unexpected error message: {err}"
        );
        let prm_src = dir.join(PREMIERE_PRM_FILENAME);
        let fx_src = dir.join(PREMIERE_FX_FILENAME);
        std::fs::write(&prm_src, b"PRM").unwrap();
        std::fs::write(&fx_src, b"FX").unwrap();
        let pair_err = atomic_update_premiere_plugin_pair(
            &prm_src,
            &fx_src,
            &link.join("Ars"),
            "Premiere Pro",
        )
        .expect_err("pair update through junction must be rejected");
        assert!(
            pair_err.contains("symlink or junction"),
            "unexpected pair error message: {pair_err}"
        );
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_custom_editor_folder_detects_all_three_editors() {
        let dir = temp_test_dir("classify");
        let ec = dir.join("EffectCraft").join("helpers");
        let pr = dir
            .join("Common")
            .join("Plug-ins")
            .join("7.0")
            .join("MediaCore");
        let ae = dir
            .join("Adobe After Effects 2024")
            .join("Support Files")
            .join("Plug-ins");
        let unknown = dir.join("RandomFolder");
        assert_eq!(
            classify_custom_editor_folder(&ec),
            Some(CustomEditorKind::EffectCraft)
        );
        assert_eq!(
            classify_custom_editor_folder(&pr),
            Some(CustomEditorKind::PremierePro)
        );
        assert_eq!(
            classify_custom_editor_folder(&ae),
            Some(CustomEditorKind::AfterEffects)
        );
        assert_eq!(classify_custom_editor_folder(&unknown), None);

        // Marker-file detection without editor name in path
        let portable_ae = dir.join("portable_v1");
        std::fs::create_dir_all(portable_ae.join("Ars")).unwrap();
        std::fs::write(portable_ae.join("Ars").join(AE_PLUGIN_FILENAME), b"aex").unwrap();
        assert_eq!(
            classify_custom_editor_folder(&portable_ae),
            Some(CustomEditorKind::AfterEffects)
        );
        let portable_pr = dir.join("portable_v2");
        std::fs::create_dir_all(portable_pr.join("Ars")).unwrap();
        std::fs::write(portable_pr.join("Ars").join(PREMIERE_PRM_FILENAME), b"prm").unwrap();
        assert_eq!(
            classify_custom_editor_folder(&portable_pr),
            Some(CustomEditorKind::PremierePro)
        );
        let portable_ec = dir.join("portable_v3");
        std::fs::create_dir_all(&portable_ec).unwrap();
        std::fs::write(portable_ec.join(EFFECTCRAFT_HELPER_FILENAME), b"exe").unwrap();
        assert_eq!(
            classify_custom_editor_folder(&portable_ec),
            Some(CustomEditorKind::EffectCraft)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
