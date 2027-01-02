//! Pure-Rust After Effects AEGP ABI layer supporting CS5 / CC 2014 through AE 2026 / 2027+.
//!
//! Uses frozen CS5-compatible suite versions (`RegisterSuite5`, `CommandSuite1`, `MemorySuite1`,
//! `UtilitySuite5`, `RQItemSuite3`, `PanelSuite1`) with automatic negotiation, 512 KB bounded
//! log rotation, and automatic 14-day audio temp cache pruning.
#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals)]

use after_effects_sys::*;
use std::ffi::{CStr, c_char, c_void};
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

pub const kSPNoError: i32 = 0;
pub const kA_Err_NONE: A_Err = 0;
const MAX_LOG_BYTES: u64 = 512 * 1024;
const AUDIO_CACHE_TTL: Duration = Duration::from_secs(14 * 24 * 3600);
const CROP_PNG_TTL: Duration = Duration::from_secs(3600);
static LOG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

// ---------------------------------------------------------------------------
// AEGP_PanelSuite1 (AE_GeneralPlugPanels.h — stable from AE CS5 through 2027+)
// ---------------------------------------------------------------------------

pub type AEGP_CreatePanelRefcon = *mut c_void;
pub type AEGP_PanelRefcon = *mut c_void;
pub type AEGP_PanelH = *mut c_void;
pub type AEGP_PlatformViewRef = *mut c_void;
pub type AEGP_FlyoutMenuCmdID = A_long;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct AEGP_FlyoutMenuItem {
    pub indent: A_u_long,
    pub type_: A_long,
    pub enabledB: A_Boolean,
    pub cmdID: AEGP_FlyoutMenuCmdID,
    pub utf8NameZ: *const A_u_char,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct AEGP_PanelFunctions1 {
    pub GetSnapSizes: Option<
        unsafe extern "C" fn(
            refcon: AEGP_PanelRefcon,
            snapSizes: *mut A_LPoint,
            numSizesP: *mut A_long,
        ) -> A_Err,
    >,
    pub PopulateFlyout: Option<
        unsafe extern "C" fn(
            refcon: AEGP_PanelRefcon,
            itemsP: *mut AEGP_FlyoutMenuItem,
            in_out_numItemsP: *mut A_long,
        ) -> A_Err,
    >,
    pub DoFlyoutCommand: Option<
        unsafe extern "C" fn(refcon: AEGP_PanelRefcon, commandID: AEGP_FlyoutMenuCmdID) -> A_Err,
    >,
}

pub type AEGP_CreatePanelHook = Option<
    unsafe extern "C" fn(
        plugin_id: AEGP_PluginID,
        refconP: AEGP_CreatePanelRefcon,
        container: AEGP_PlatformViewRef,
        panelH: AEGP_PanelH,
        outFunctionTable: *mut AEGP_PanelFunctions1,
        outRefcon: *mut AEGP_PanelRefcon,
    ) -> A_Err,
>;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct AEGP_PanelSuite1 {
    pub AEGP_RegisterCreatePanelHook: Option<
        unsafe extern "C" fn(
            in_plugin_id: AEGP_PluginID,
            in_utf8_match_nameZ: *const A_u_char,
            in_create_panel_hook_func: AEGP_CreatePanelHook,
            in_refconP: AEGP_CreatePanelRefcon,
            in_paint_backgroundB: A_Boolean,
        ) -> A_Err,
    >,
    pub AEGP_UnRegisterCreatePanelHook:
        Option<unsafe extern "C" fn(in_utf8_match_nameZ: *const A_u_char) -> A_Err>,
    pub AEGP_SetTitle: Option<
        unsafe extern "C" fn(in_panelH: AEGP_PanelH, in_utf8_nameZ: *const A_u_char) -> A_Err,
    >,
    pub AEGP_ToggleVisibility:
        Option<unsafe extern "C" fn(in_utf8_match_nameZ: *const A_u_char) -> A_Err>,
    pub AEGP_IsShown: Option<
        unsafe extern "C" fn(
            in_utf8_match_nameZ: *const A_u_char,
            out_tab_is_shownB: *mut A_Boolean,
            out_panel_is_frontmostB: *mut A_Boolean,
        ) -> A_Err,
    >,
}

// ---------------------------------------------------------------------------
// Bounded diagnostic log (%LOCALAPPDATA%\Ars\ae-plugin.log) & cache hygiene
// ---------------------------------------------------------------------------

pub fn ars_local_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Ars")
}

pub fn log_line(msg: &str) {
    let _guard = LOG_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = ars_local_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("ae-plugin.log");
    if std::fs::metadata(&log_path)
        .map(|m| m.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let old_path = dir.join("ae-plugin.old.log");
        let _ = std::fs::remove_file(&old_path);
        let _ = std::fs::rename(&log_path, &old_path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(f, "[ars-ae] {msg}");
    }
}

/// Cleans up legacy audio cache files and any stale `ars_crop_*.png` scratch frames in `%TEMP%`.
pub fn sweep_ae_audio_cache() {
    let now = SystemTime::now();
    // 1. Clean legacy %LOCALAPPDATA%\Ars\ae_audio
    let dir = ars_local_dir().join("ae_audio");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let is_tmp = name.ends_with(".tmp.wav");
            let is_legacy = name.ends_with(".wav") || name.ends_with(".ars");
            if !is_tmp && !is_legacy {
                continue;
            }
            let stale = is_tmp
                || entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > AUDIO_CACHE_TTL);
            if stale {
                let _ = std::fs::remove_file(&path);
            }
        }
        let _ = std::fs::remove_dir(&dir);
    }
    // 2. Sweep stale `ars_crop_*.png` temp frames left if AE crashed mid-Auto-Detect
    if let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with("ars_crop_")
                && name.ends_with(".png")
                && entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > CROP_PNG_TTL)
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic multi-version PICA suite container (AE CS5 through AE 2027+)
// ---------------------------------------------------------------------------

struct AcquiredSuite {
    name: &'static [u8],
    version: i32,
}

pub struct AeSuites {
    pub spbasic: *const SPBasicSuite,
    pub plugin_id: AEGP_PluginID,
    pub register: *const AEGP_RegisterSuite5,
    pub command: *const AEGP_CommandSuite1,
    pub memory: *const AEGP_MemorySuite1,
    pub panel: Option<*const AEGP_PanelSuite1>,
    pub utility: Option<*const AEGP_UtilitySuite5>,
    pub rq_item: Option<*const AEGP_RQItemSuite3>,
    pub item: Option<*const AEGP_ItemSuite8>,
    pub comp: Option<*const AEGP_CompSuite7>,
    pub layer: Option<*const AEGP_LayerSuite7>,
    acquired: Vec<AcquiredSuite>,
}

/// Pure-C AE selection & playhead snapshot (zero ExtendScript, ~2 microseconds, never
/// interrupts Type Tool text editing or selection).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AeFastState {
    pub available: bool,
    pub active_item: usize,
    pub num_layers: i32,
    pub active_layer: usize,
    pub active_layer_is_text: bool,
    pub comp_time_val: i64,
    pub comp_time_scale: u32,
}

unsafe fn acquire_raw(
    spbasic: *const SPBasicSuite,
    name_z: &'static [u8],
    version: i32,
) -> Option<*const c_void> {
    let acquire = unsafe { (*spbasic).AcquireSuite }?;
    let mut ptr: *const c_void = ptr::null();
    let err = unsafe { acquire(name_z.as_ptr() as *const c_char, version, &mut ptr) };
    if err == kSPNoError && !ptr.is_null() {
        Some(ptr)
    } else {
        None
    }
}

impl AeSuites {
    pub unsafe fn acquire_all(
        spbasic: *const SPBasicSuite,
        plugin_id: AEGP_PluginID,
    ) -> Result<Self, &'static str> {
        let mut acquired = Vec::new();
        let mut try_get = |name: &'static [u8], version: i32| -> Option<*const c_void> {
            let p = unsafe { acquire_raw(spbasic, name, version) }?;
            acquired.push(AcquiredSuite { name, version });
            Some(p)
        };

        let register = try_get(kAEGPRegisterSuite, kAEGPRegisterSuiteVersion5 as i32)
            .ok_or("AEGP Register Suite v5 unavailable")?
            as *const AEGP_RegisterSuite5;
        let command = try_get(kAEGPCommandSuite, kAEGPCommandSuiteVersion1 as i32)
            .ok_or("AEGP Command Suite v1 unavailable")?
            as *const AEGP_CommandSuite1;
        let memory = try_get(kAEGPMemorySuite, kAEGPMemorySuiteVersion1 as i32)
            .ok_or("AEGP Memory Suite v1 unavailable")?
            as *const AEGP_MemorySuite1;

        let mut panel = None;
        for candidate in [
            b"AEGP Workspace Panel Suite\0".as_slice(),
            b"AE Panel Utils Suite\0".as_slice(),
            b"AEGP Panel Suite\0".as_slice(),
        ] {
            if let Some(p) = try_get(candidate, 1) {
                let s = CStr::from_bytes_with_nul(candidate)
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_default();
                log_line(&format!("Acquired panel suite: '{s}' v1"));
                panel = Some(p as *const AEGP_PanelSuite1);
                break;
            }
        }
        if panel.is_none() {
            log_line("No AEGP Panel Suite acquired; falling back to owned floating window mode.");
        }

        let utility = try_get(kAEGPUtilitySuite, kAEGPUtilitySuiteVersion5 as i32)
            .map(|p| p as *const AEGP_UtilitySuite5);
        let rq_item = try_get(kAEGPRQItemSuite, kAEGPRQItemSuiteVersion3 as i32)
            .map(|p| p as *const AEGP_RQItemSuite3);
        let item = try_get(kAEGPItemSuite, kAEGPItemSuiteVersion8 as i32)
            .map(|p| p as *const AEGP_ItemSuite8);
        let comp = try_get(kAEGPCompSuite, kAEGPCompSuiteVersion7 as i32)
            .map(|p| p as *const AEGP_CompSuite7);
        let layer = try_get(kAEGPLayerSuite, kAEGPLayerSuiteVersion7 as i32)
            .map(|p| p as *const AEGP_LayerSuite7);

        log_line(&format!(
            "Suites ready: util={} rq={} panel={} item={} comp={} layer={}",
            utility.is_some(),
            rq_item.is_some(),
            panel.is_some(),
            item.is_some(),
            comp.is_some(),
            layer.is_some(),
        ));

        Ok(Self {
            spbasic,
            plugin_id,
            register,
            command,
            memory,
            panel,
            utility,
            rq_item,
            item,
            comp,
            layer,
            acquired,
        })
    }

    pub unsafe fn main_hwnd(&self) -> isize {
        let Some(u) = self.utility else { return 0 };
        let Some(f) = (unsafe { (*u).AEGP_GetMainHWND }) else {
            return 0;
        };
        let mut hwnd: *mut c_void = ptr::null_mut();
        if unsafe { f((&mut hwnd as *mut *mut c_void).cast()) } == kA_Err_NONE {
            hwnd as isize
        } else {
            0
        }
    }

    /// Pure-C check for active item, layer count, and active layer (including whether it is a
    /// Text layer) without calling `AEGP_ExecuteScript` — never exits Type Tool text editing.
    pub unsafe fn fast_ui_state(&self) -> AeFastState {
        let (Some(item_s), Some(comp_s), Some(layer_s)) = (self.item, self.comp, self.layer) else {
            return AeFastState::default();
        };
        let mut out = AeFastState {
            available: true,
            ..AeFastState::default()
        };
        let Some(get_active_item) = (unsafe { (*item_s).AEGP_GetActiveItem }) else {
            return out;
        };
        let mut item_h: AEGP_ItemH = ptr::null_mut();
        if unsafe { get_active_item(&mut item_h) } != kA_Err_NONE || item_h.is_null() {
            return out;
        }
        out.active_item = item_h as usize;

        if let Some(get_type) = unsafe { (*item_s).AEGP_GetItemType } {
            let mut item_type: AEGP_ItemType = 0;
            if unsafe { get_type(item_h, &mut item_type) } == kA_Err_NONE
                && item_type == AEGP_ItemType_COMP as AEGP_ItemType
            {
                if let Some(get_time) = unsafe { (*item_s).AEGP_GetItemCurrentTime } {
                    let mut ct = A_Time { value: 0, scale: 1 };
                    if unsafe { get_time(item_h, &mut ct) } == kA_Err_NONE {
                        out.comp_time_val = ct.value as i64;
                        out.comp_time_scale = ct.scale;
                    }
                }
                if let Some(get_comp) = unsafe { (*comp_s).AEGP_GetCompFromItem } {
                    let mut comp_h: AEGP_CompH = ptr::null_mut();
                    if unsafe { get_comp(item_h, &mut comp_h) } == kA_Err_NONE && !comp_h.is_null()
                    {
                        if let Some(get_num) = unsafe { (*layer_s).AEGP_GetCompNumLayers } {
                            let mut num: A_long = 0;
                            if unsafe { get_num(comp_h, &mut num) } == kA_Err_NONE {
                                out.num_layers = num;
                            }
                        }
                        if let Some(get_active_ly) = unsafe { (*layer_s).AEGP_GetActiveLayer } {
                            let mut ly_h: AEGP_LayerH = ptr::null_mut();
                            if unsafe { get_active_ly(&mut ly_h) } == kA_Err_NONE && !ly_h.is_null()
                            {
                                out.active_layer = ly_h as usize;
                                if let Some(get_obj) = unsafe { (*layer_s).AEGP_GetLayerObjectType }
                                {
                                    let mut obj_type: AEGP_ObjectType = 0;
                                    if unsafe { get_obj(ly_h, &mut obj_type) } == kA_Err_NONE {
                                        out.active_layer_is_text =
                                            obj_type == AEGP_ObjectType_TEXT as AEGP_ObjectType;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Pure-C check returning `true` while After Effects is actively rendering in Render Queue,
    /// so `idle_hook` never executes ExtendScript mid-render.
    pub unsafe fn is_render_queue_busy(&self) -> bool {
        let Some(rq) = self.rq_item else {
            return false;
        };
        let (Some(get_num), Some(get_by_idx), Some(get_state)) = (unsafe {
            (
                (*rq).AEGP_GetNumRQItems,
                (*rq).AEGP_GetRQItemByIndex,
                (*rq).AEGP_GetRenderState,
            )
        }) else {
            return false;
        };
        let mut num: A_long = 0;
        if unsafe { get_num(&mut num) } != kA_Err_NONE || num <= 0 {
            return false;
        }
        for i in 0..num {
            let mut item_h: AEGP_RQItemRefH = ptr::null_mut();
            if unsafe { get_by_idx(i, &mut item_h) } == kA_Err_NONE && !item_h.is_null() {
                let mut status: AEGP_RenderItemStatusType = 0;
                if unsafe { get_state(item_h, &mut status) } == kA_Err_NONE
                    && status == AEGP_RenderItemStatus_RENDERING as AEGP_RenderItemStatusType
                {
                    return true;
                }
            }
        }
        false
    }
}

impl Drop for AeSuites {
    fn drop(&mut self) {
        if self.spbasic.is_null() {
            return;
        }
        if let Some(release) = unsafe { (*self.spbasic).ReleaseSuite } {
            for s in self.acquired.iter().rev() {
                let _ = unsafe { release(s.name.as_ptr() as *const c_char, s.version) };
            }
        }
    }
}
