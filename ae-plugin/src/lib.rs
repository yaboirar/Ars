//! Ars — Native Pure-Rust After Effects AEGP Plugin (`Ars.aex`).
//!
//! Zero C++, zero Adobe online/Cloud dependency, zero external service or browser runtime.
//! Supports 64-bit After Effects from CS5 / CC 2014 through AE 2020 through AE 2026 / 2027+.
mod ae_abi;
mod ae_native;
mod ae_ui;
mod aeio_in;
mod aeio_out;
mod audio_fx;
#[cfg(windows)]
mod options_dlg;
#[cfg(windows)]
mod panel_win;
mod sub_fx;
mod sys_fonts;

use ae_abi::{
    AEGP_CreatePanelRefcon, AEGP_FlyoutMenuCmdID, AEGP_FlyoutMenuItem, AEGP_PanelFunctions1,
    AEGP_PanelH, AEGP_PanelRefcon, AEGP_PlatformViewRef, AeSuites, kA_Err_NONE, log_line,
};
use ae_native::AeNativeBridge;
use after_effects_sys::*;
use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

const PANEL_MATCH_NAME_Z: &[u8] = b"com.yaboirar.ars.panel\0";
const PLUGIN_NAME_Z: &[u8] = b"Ars\0";
const PLUGIN_MATCH_NAME_Z: &[u8] = b"com.yaboirar.ars\0";
const PLUGIN_CATEGORY_Z: &[u8] = b"General Plugin\0";
const PLUGIN_ENTRY_POINT_Z: &[u8] = b"EntryPointFunc\0";
const PLUGIN_SUPPORT_URL_Z: &[u8] = b"https://github.com/yaboirar/Ars\0";
const KIND_AEGP: A_long = 0x4145_6778; // 'AEgx'
const KIND_EFFECT: A_long = 0x6546_4B54; // 'eFKT'
const FX_NAME_Z: &[u8] = b"Ars Audio Track\0";
const FX_MATCH_NAME_Z: &[u8] = b"ARS Audio Track\0";
const FX_CATEGORY_Z: &[u8] = b"Audio\0";
const FX_ENTRY_POINT_Z: &[u8] = b"ArsAudioEffectMain\0";
const SUB_FX_NAME_Z: &[u8] = b"Ars Subtitles\0";
const SUB_FX_MATCH_NAME_Z: &[u8] = b"ARS Subtitles\0";
const SUB_FX_CATEGORY_Z: &[u8] = b"Ars\0";
const SUB_FX_ENTRY_POINT_Z: &[u8] = b"ArsSubEffectMain\0";
const AE_RESERVED_INFO: A_long = 8;

struct PluginState {
    suites: AeSuites,
    menu_cmd: AEGP_Command,
    bridge: Arc<AeNativeBridge>,
    last_poll: Instant,
    has_polled: bool,
    last_fast: ae_abi::AeFastState,
    last_sub_sig: (Option<String>, i32, i32),
    cached_subs: Vec<ae_native::AeSubLayer>,
    #[cfg(windows)]
    docked_hwnd: Arc<AtomicIsize>,
    #[cfg(windows)]
    floating_hwnd: Arc<AtomicIsize>,
}

fn register_offline_ffmpeg_dirs() {
    let mut dirs: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    if let Some(mod_dir) = panel_win::current_module_dir() {
        dirs.push(mod_dir.clone());
        if let Some(p) = mod_dir.parent() {
            dirs.push(p.to_path_buf());
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join("Programs").join("Ars"));
        dirs.push(local.join("Ars"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        dirs.push(pf.join("Ars"));
    }
    ars::register_plugin_dirs(dirs);
}

// ---------------------------------------------------------------------------
// AEGP Panel Callbacks (Window -> Ars)
// ---------------------------------------------------------------------------

unsafe extern "C" fn panel_get_snap_sizes(
    _refcon: AEGP_PanelRefcon,
    _snap_sizes: *mut A_LPoint,
    num_sizes: *mut A_long,
) -> A_Err {
    if !num_sizes.is_null() {
        unsafe { *num_sizes = 0 };
    }
    kA_Err_NONE
}

unsafe extern "C" fn panel_populate_flyout(
    _refcon: AEGP_PanelRefcon,
    _items: *mut AEGP_FlyoutMenuItem,
    in_out_num: *mut A_long,
) -> A_Err {
    if !in_out_num.is_null() {
        unsafe { *in_out_num = 0 };
    }
    kA_Err_NONE
}

unsafe extern "C" fn panel_do_flyout_command(
    _refcon: AEGP_PanelRefcon,
    _cmd_id: AEGP_FlyoutMenuCmdID,
) -> A_Err {
    kA_Err_NONE
}

unsafe extern "C" fn create_panel_hook(
    _plugin_id: AEGP_PluginID,
    refcon: AEGP_CreatePanelRefcon,
    container: AEGP_PlatformViewRef,
    panel_h: AEGP_PanelH,
    out_fn_table: *mut AEGP_PanelFunctions1,
    out_refcon: *mut AEGP_PanelRefcon,
) -> A_Err {
    let res = std::panic::catch_unwind(|| unsafe {
        if refcon.is_null() || container.is_null() {
            return;
        }
        let state = &mut *(refcon as *mut PluginState);
        if let Some(panel_s) = state.suites.panel
            && let Some(set_title) = (*panel_s).AEGP_SetTitle
        {
            let _ = set_title(panel_h, PLUGIN_NAME_Z.as_ptr());
        }
        if !out_fn_table.is_null() {
            *out_fn_table = AEGP_PanelFunctions1 {
                GetSnapSizes: Some(panel_get_snap_sizes),
                PopulateFlyout: Some(panel_populate_flyout),
                DoFlyoutCommand: Some(panel_do_flyout_command),
            };
        }
        if !out_refcon.is_null() {
            *out_refcon = refcon as AEGP_PanelRefcon;
        }
        #[cfg(windows)]
        {
            let parent = container as windows_sys::Win32::Foundation::HWND;
            let bridge = state.bridge.clone();
            let slot = Arc::clone(&state.docked_hwnd);
            if panel_win::PanelHost::attach_to_panel(parent, bridge, slot).is_some() {
                let snap = ae_native::poll_snapshot(&state.suites);
                state.bridge.update_snapshot(snap);
                log_line("Attached native Rust Ars panel to AE container HWND");
            } else {
                log_line("Failed to create child HWND for AE panel container");
            }
        }
    });
    if res.is_err() {
        log_line("Recovered from panic in create_panel_hook");
    }
    kA_Err_NONE
}

// ---------------------------------------------------------------------------
// AEGP Command, UpdateMenu, Idle, and Death Hooks
// ---------------------------------------------------------------------------

unsafe extern "C" fn command_hook(
    global_refcon: AEGP_GlobalRefcon,
    _refcon: AEGP_CommandRefcon,
    command: AEGP_Command,
    _hook_priority: AEGP_HookPriority,
    _already_handled: A_Boolean,
    handled_pb: *mut A_Boolean,
) -> A_Err {
    let res = std::panic::catch_unwind(|| unsafe {
        if global_refcon.is_null() {
            return;
        }
        let state = &mut *(global_refcon as *mut PluginState);
        if command != state.menu_cmd {
            return;
        }
        if !handled_pb.is_null() {
            *handled_pb = 1;
        }
        if let Some(panel_s) = state.suites.panel
            && let Some(toggle) = (*panel_s).AEGP_ToggleVisibility
        {
            let err = toggle(PANEL_MATCH_NAME_Z.as_ptr());
            if err == kA_Err_NONE {
                return;
            }
            log_line(&format!(
                "AEGP_ToggleVisibility returned err={err}; opening fallback window"
            ));
        }
        #[cfg(windows)]
        {
            let fh =
                state.floating_hwnd.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
            if fh.is_null() || windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(fh) == 0 {
                let owner = state.suites.main_hwnd() as windows_sys::Win32::Foundation::HWND;
                let bridge = state.bridge.clone();
                let slot = Arc::clone(&state.floating_hwnd);
                if panel_win::PanelHost::create_floating(owner, bridge, slot).is_some() {
                    let snap = ae_native::poll_snapshot(&state.suites);
                    state.bridge.update_snapshot(snap);
                }
            } else {
                let _ = panel_win::PanelHost::toggle_floating(fh);
            }
        }
    });
    if res.is_err() {
        log_line("Recovered from panic in command_hook");
    }
    kA_Err_NONE
}

unsafe extern "C" fn update_menu_hook(
    global_refcon: AEGP_GlobalRefcon,
    _refcon: AEGP_UpdateMenuRefcon,
    _active_window: AEGP_WindowType,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if global_refcon.is_null() {
            return;
        }
        let state = &*(global_refcon as *const PluginState);
        if let Some(enable) = (*state.suites.command).AEGP_EnableCommand {
            let _ = enable(state.menu_cmd);
        }
        let mut shown: A_Boolean = 0;
        if let Some(panel_s) = state.suites.panel
            && let Some(is_shown) = (*panel_s).AEGP_IsShown
        {
            let mut front: A_Boolean = 0;
            let _ = is_shown(PANEL_MATCH_NAME_Z.as_ptr(), &mut shown, &mut front);
        } else {
            #[cfg(windows)]
            {
                let fh = state.floating_hwnd.load(Ordering::Acquire)
                    as windows_sys::Win32::Foundation::HWND;
                if !fh.is_null()
                    && windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(fh) != 0
                    && windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(fh) != 0
                {
                    shown = 1;
                }
            }
        }
        if let Some(check) = (*state.suites.command).AEGP_CheckMarkMenuCommand {
            let _ = check(state.menu_cmd, shown);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn idle_hook(
    global_refcon: AEGP_GlobalRefcon,
    _refcon: AEGP_IdleRefcon,
    max_sleep_pl: *mut A_long,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if global_refcon.is_null() {
            return;
        }
        let state = &mut *(global_refcon as *mut PluginState);

        let panel_visible = {
            #[cfg(windows)]
            {
                let vis = |h: windows_sys::Win32::Foundation::HWND| {
                    !h.is_null()
                        && windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h) != 0
                        && windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) != 0
                };
                vis(state.docked_hwnd.load(Ordering::Acquire)
                    as windows_sys::Win32::Foundation::HWND)
                    || vis(state.floating_hwnd.load(Ordering::Acquire)
                        as windows_sys::Win32::Foundation::HWND)
            }
            #[cfg(not(windows))]
            {
                false
            }
        };
        if !max_sleep_pl.is_null() {
            *max_sleep_pl = if panel_visible { 220 } else { 500 };
        }

        // Never run ExtendScript while After Effects is actively rendering in Render Queue
        // or while a genuine modal dialog has disabled AE's main frame window.
        if aeio_out::has_active_encode() || state.suites.is_render_queue_busy() {
            if !max_sleep_pl.is_null() {
                *max_sleep_pl = 500;
            }
            return;
        }
        #[cfg(windows)]
        {
            if options_dlg::is_dialog_open() {
                if !max_sleep_pl.is_null() {
                    *max_sleep_pl = 500;
                }
                return;
            }
            let mut main_hwnd: *mut c_void = ptr::null_mut();
            if let Some(u) = state.suites.utility
                && let Some(get_main) = (*u).AEGP_GetMainHWND
            {
                let _ = get_main((&mut main_hwnd as *mut *mut c_void).cast());
            }
            let dh =
                state.docked_hwnd.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HWND;
            let raw_root = if !main_hwnd.is_null() {
                main_hwnd as windows_sys::Win32::Foundation::HWND
            } else if !dh.is_null() {
                dh
            } else {
                ptr::null_mut()
            };
            if !raw_root.is_null() {
                let root = windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(
                    raw_root,
                    windows_sys::Win32::UI::WindowsAndMessaging::GA_ROOT,
                );
                let frame = if !root.is_null() { root } else { raw_root };
                // Only skip when AE's top-level main window is genuinely disabled by a modal
                // dialog (Output Module Settings, Render Settings, Save As, Preferences, Alerts).
                // Undocked non-modal AE panels leave the main frame enabled.
                let enabled =
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(frame);
                if enabled == 0 {
                    if !max_sleep_pl.is_null() {
                        *max_sleep_pl = 500;
                    }
                    return;
                }
            }
        }

        let pending = state.bridge.take_actions();
        let had_actions = !pending.is_empty();
        for action in pending {
            if let Some(fb) = ae_native::execute_action(&state.suites, action) {
                state.bridge.push_feedback(fb);
            }
        }

        // Pure-C selection check (never calls ExtendScript, never deadlocks Character panel
        // font dropdowns, never cancels Type Tool text selection).
        let fast = state.suites.fast_ui_state();
        let prev_fast = state.last_fast;
        let mut dirty = had_actions;
        if panel_visible {
            let fast_changed = !state.has_polled
                || !fast.available
                || fast.active_item != prev_fast.active_item
                || fast.num_layers != prev_fast.num_layers
                || fast.active_layer != prev_fast.active_layer;

            // Never run passive `AEGP_ExecuteScript` while a Text layer is active OR while
            // `active_layer == 0` (Character panel / Paragraph panel / font combobox focused,
            // where AEGP_GetActiveLayer returns NULL even during an active Type Tool edit!).
            let should_poll = if had_actions || !state.has_polled {
                true
            } else if fast.available {
                fast.active_layer != 0 && !fast.active_layer_is_text && fast_changed
            } else {
                state.last_poll.elapsed() >= Duration::from_millis(1500)
            };

            if should_poll {
                state.last_poll = Instant::now();
                state.has_polled = true;
                let mut snap = ae_native::poll_snapshot(&state.suites);
                if state.bridge.want_subtitles() {
                    let sig = (snap.comp_name.clone(), snap.sub_sig.0, snap.sub_sig.1);
                    if had_actions || sig != state.last_sub_sig {
                        state.cached_subs = if snap.sub_sig.1 > 0 {
                            ae_native::poll_subtitle_cues(&state.suites)
                        } else {
                            Vec::new()
                        };
                        state.last_sub_sig = sig;
                    }
                    snap.sub_layers = state.cached_subs.clone();
                }
                dirty |= state.bridge.update_snapshot(snap);
            }
        }
        state.last_fast = fast;

        if dirty {
            #[cfg(windows)]
            {
                let dh = state.docked_hwnd.load(Ordering::Acquire)
                    as windows_sys::Win32::Foundation::HWND;
                if !dh.is_null() && windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(dh) != 0 {
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(dh, ptr::null(), 0);
                }
                let fh = state.floating_hwnd.load(Ordering::Acquire)
                    as windows_sys::Win32::Foundation::HWND;
                if !fh.is_null() && windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(fh) != 0 {
                    windows_sys::Win32::Graphics::Gdi::InvalidateRect(fh, ptr::null(), 0);
                }
            }
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn death_hook(
    global_refcon: AEGP_GlobalRefcon,
    _refcon: AEGP_DeathRefcon,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if global_refcon.is_null() {
            return;
        }
        let state = Box::from_raw(global_refcon as *mut PluginState);
        audio_fx::shutdown_all_streams();
        aeio_in::shutdown_all_decoders();
        aeio_out::shutdown_all_encodes();
        ars::media::vram_cache::shutdown();
        if let Some(panel_s) = state.suites.panel
            && let Some(unreg) = (*panel_s).AEGP_UnRegisterCreatePanelHook
        {
            let _ = unreg(PANEL_MATCH_NAME_Z.as_ptr());
        }
        #[cfg(windows)]
        {
            let fh = state.floating_hwnd.swap(0, Ordering::AcqRel)
                as windows_sys::Win32::Foundation::HWND;
            let dh =
                state.docked_hwnd.swap(0, Ordering::AcqRel) as windows_sys::Win32::Foundation::HWND;
            panel_win::PanelHost::destroy_hwnd(fh);
            panel_win::PanelHost::destroy_hwnd(dh);
        }
        log_line("Ars AEGP unloaded cleanly.");
    });
    kA_Err_NONE
}

// ---------------------------------------------------------------------------
// Entry Points (CS5..2026 PiPL + AE 2024..2027+ PluginDataEntryFunction)
// ---------------------------------------------------------------------------

unsafe fn init_plugin(
    pica_basic_p: *mut SPBasicSuite,
    major_version: A_long,
    minor_version: A_long,
    aegp_plugin_id: AEGP_PluginID,
    global_refcon_p: *mut AEGP_GlobalRefcon,
) -> A_Err {
    if pica_basic_p.is_null() {
        return 1;
    }
    register_offline_ffmpeg_dirs();
    ars::media::vram_cache::set_logger(ae_abi::log_line);
    ae_abi::sweep_ae_audio_cache();
    log_line(&format!(
        "EntryPointFunc v{major_version}.{minor_version} plugin_id={aegp_plugin_id}"
    ));

    let suites = match unsafe { AeSuites::acquire_all(pica_basic_p, aegp_plugin_id) } {
        Ok(s) => s,
        Err(e) => {
            log_line(&format!("Suite acquisition failed: {e}"));
            return 1;
        }
    };

    let mut menu_cmd: AEGP_Command = 0;
    if let Some(get_cmd) = unsafe { (*suites.command).AEGP_GetUniqueCommand } {
        let _ = unsafe { get_cmd(&mut menu_cmd) };
    }
    if let Some(insert_cmd) = unsafe { (*suites.command).AEGP_InsertMenuCommand }
        && let Ok(name) = CString::new("Ars")
    {
        let _ = unsafe {
            insert_cmd(
                menu_cmd,
                name.as_ptr(),
                AEGP_Menu_WINDOW as AEGP_MenuID,
                AEGP_MENU_INSERT_SORTED,
            )
        };
    }

    let bridge = AeNativeBridge::new();
    let state = Box::new(PluginState {
        suites,
        menu_cmd,
        bridge,
        last_poll: Instant::now() - Duration::from_secs(1),
        has_polled: false,
        last_fast: ae_abi::AeFastState::default(),
        last_sub_sig: (None, -1, -1),
        cached_subs: Vec::new(),
        #[cfg(windows)]
        docked_hwnd: Arc::new(AtomicIsize::new(0)),
        #[cfg(windows)]
        floating_hwnd: Arc::new(AtomicIsize::new(0)),
    });
    let state_ptr = Box::into_raw(state);
    if !global_refcon_p.is_null() {
        unsafe { *global_refcon_p = state_ptr as AEGP_GlobalRefcon };
    }

    let st = unsafe { &*state_ptr };
    unsafe {
        if let Some(reg_cmd) = (*st.suites.register).AEGP_RegisterCommandHook {
            let _ = reg_cmd(
                aegp_plugin_id,
                AEGP_HP_BeforeAE as AEGP_HookPriority,
                st.menu_cmd,
                Some(command_hook),
                ptr::null_mut(),
            );
        }
        if let Some(reg_menu) = (*st.suites.register).AEGP_RegisterUpdateMenuHook {
            let _ = reg_menu(aegp_plugin_id, Some(update_menu_hook), ptr::null_mut());
        }
        if let Some(reg_idle) = (*st.suites.register).AEGP_RegisterIdleHook {
            let _ = reg_idle(aegp_plugin_id, Some(idle_hook), ptr::null_mut());
        }
        if let Some(reg_death) = (*st.suites.register).AEGP_RegisterDeathHook {
            let _ = reg_death(aegp_plugin_id, Some(death_hook), ptr::null_mut());
        }
        if let Some(panel_s) = st.suites.panel
            && let Some(reg_panel) = (*panel_s).AEGP_RegisterCreatePanelHook
        {
            let err = reg_panel(
                aegp_plugin_id,
                PANEL_MATCH_NAME_Z.as_ptr(),
                Some(create_panel_hook),
                state_ptr as AEGP_CreatePanelRefcon,
                0, // in_paint_backgroundB = FALSE: our child HWND paints 100% of its client area (no flicker)
            );
            log_line(&format!("AEGP_RegisterCreatePanelHook err={err}"));
        }
        let _ = aeio_in::register_importer(st.suites.register, aegp_plugin_id);
        let _ = aeio_out::register_output_module(st.suites.register, aegp_plugin_id);
    }
    kA_Err_NONE
}

/// Primary AEGP plugin entry point invoked by After Effects on startup.
///
/// # Safety
/// Must only be called by the After Effects host with valid `pica_basic_p` and `global_refcon_p`
/// pointers adhering to the AEGP C ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn EntryPointFunc(
    pica_basic_p: *mut SPBasicSuite,
    major_version: A_long,
    minor_version: A_long,
    aegp_plugin_id: AEGP_PluginID,
    global_refcon_p: *mut AEGP_GlobalRefcon,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        init_plugin(
            pica_basic_p,
            major_version,
            minor_version,
            aegp_plugin_id,
            global_refcon_p,
        )
    })
    .unwrap_or(1)
}

/// Alias AEGP entry point for hosts querying `AEGPEntryPointFunc`.
///
/// # Safety
/// Must only be called by the After Effects host with valid AEGP C ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn AEGPEntryPointFunc(
    pica_basic_p: *mut SPBasicSuite,
    major_version: A_long,
    minor_version: A_long,
    aegp_plugin_id: AEGP_PluginID,
    global_refcon_p: *mut AEGP_GlobalRefcon,
) -> A_Err {
    unsafe {
        EntryPointFunc(
            pica_basic_p,
            major_version,
            minor_version,
            aegp_plugin_id,
            global_refcon_p,
        )
    }
}

// AE 2024–2027+ dynamic PiPL-free discovery callbacks (coexists cleanly with Win32 PiPL resource).
type PluginDataCb1 = unsafe extern "C" fn(
    *mut c_void,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    A_long,
    A_long,
    A_long,
    A_long,
) -> A_Err;

type PluginDataCb2 = unsafe extern "C" fn(
    *mut c_void,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    A_long,
    A_long,
    A_long,
    A_long,
    *const A_u_char,
) -> A_Err;

type PluginDataCb3 = unsafe extern "C" fn(
    *mut c_void,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
    A_long,
    A_long,
    A_long,
    A_long,
    *const A_u_char,
    *const A_u_char,
    *const A_u_char,
) -> A_Err;

/// AE 2024+ PiPL-free plugin discovery callback (v1).
///
/// # Safety
/// Must only be called by After Effects with a valid `in_ptr` context and registration `callback`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PluginDataEntryFunction(
    in_ptr: *mut c_void,
    callback: PluginDataCb1,
    _sp_basic: *mut SPBasicSuite,
) -> A_Err {
    unsafe {
        // Adobe SDK rule: AEGP registration comes first, followed by Effect registration.
        let err = callback(
            in_ptr,
            PLUGIN_NAME_Z.as_ptr(),
            PLUGIN_MATCH_NAME_Z.as_ptr(),
            PLUGIN_CATEGORY_Z.as_ptr(),
            PLUGIN_ENTRY_POINT_Z.as_ptr(),
            KIND_AEGP,
            AEGP_INITFUNC_MAJOR_VERSION as A_long,
            AEGP_INITFUNC_MINOR_VERSION as A_long,
            AE_RESERVED_INFO,
        );
        let _ = callback(
            in_ptr,
            FX_NAME_Z.as_ptr(),
            FX_MATCH_NAME_Z.as_ptr(),
            FX_CATEGORY_Z.as_ptr(),
            FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
        );
        let _ = callback(
            in_ptr,
            SUB_FX_NAME_Z.as_ptr(),
            SUB_FX_MATCH_NAME_Z.as_ptr(),
            SUB_FX_CATEGORY_Z.as_ptr(),
            SUB_FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
        );
        err
    }
}

/// AE 2024+ PiPL-free plugin discovery callback (v2, with support URL).
///
/// # Safety
/// Must only be called by After Effects with a valid `in_ptr` context and registration `callback`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PluginDataEntryFunction2(
    in_ptr: *mut c_void,
    callback: PluginDataCb2,
    _sp_basic: *mut SPBasicSuite,
    _host_name: *const c_char,
    _host_version: *const c_char,
) -> A_Err {
    unsafe {
        let err = callback(
            in_ptr,
            PLUGIN_NAME_Z.as_ptr(),
            PLUGIN_MATCH_NAME_Z.as_ptr(),
            PLUGIN_CATEGORY_Z.as_ptr(),
            PLUGIN_ENTRY_POINT_Z.as_ptr(),
            KIND_AEGP,
            AEGP_INITFUNC_MAJOR_VERSION as A_long,
            AEGP_INITFUNC_MINOR_VERSION as A_long,
            AE_RESERVED_INFO,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
        );
        let _ = callback(
            in_ptr,
            FX_NAME_Z.as_ptr(),
            FX_MATCH_NAME_Z.as_ptr(),
            FX_CATEGORY_Z.as_ptr(),
            FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
        );
        let _ = callback(
            in_ptr,
            SUB_FX_NAME_Z.as_ptr(),
            SUB_FX_MATCH_NAME_Z.as_ptr(),
            SUB_FX_CATEGORY_Z.as_ptr(),
            SUB_FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
        );
        err
    }
}

/// AE 2025+ PiPL-free plugin discovery callback (v3, with keywords and description).
///
/// # Safety
/// Must only be called by After Effects with a valid `in_ptr` context and registration `callback`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PluginDataEntryFunction3(
    in_ptr: *mut c_void,
    callback: PluginDataCb3,
    _sp_basic: *mut SPBasicSuite,
    _host_name: *const c_char,
    _host_version: *const c_char,
) -> A_Err {
    const KEYWORDS_Z: &[u8] = b"video,audio,tracks,subtitles,crop,ars\0";
    const DESC_Z: &[u8] = b"Native Rust audio track switcher/mixer, subtitles, black-bar crop, MKV/AV1 importer & exporter for After Effects.\0";
    const FX_DESC_Z: &[u8] =
        b"Native multi-track audio switcher and live mixer for multi-audio video layers.\0";
    unsafe {
        let err = callback(
            in_ptr,
            PLUGIN_NAME_Z.as_ptr(),
            PLUGIN_MATCH_NAME_Z.as_ptr(),
            PLUGIN_CATEGORY_Z.as_ptr(),
            PLUGIN_ENTRY_POINT_Z.as_ptr(),
            KIND_AEGP,
            AEGP_INITFUNC_MAJOR_VERSION as A_long,
            AEGP_INITFUNC_MINOR_VERSION as A_long,
            AE_RESERVED_INFO,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
            KEYWORDS_Z.as_ptr(),
            DESC_Z.as_ptr(),
        );
        let _ = callback(
            in_ptr,
            FX_NAME_Z.as_ptr(),
            FX_MATCH_NAME_Z.as_ptr(),
            FX_CATEGORY_Z.as_ptr(),
            FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
            KEYWORDS_Z.as_ptr(),
            FX_DESC_Z.as_ptr(),
        );
        const SUB_FX_DESC_Z: &[u8] =
            b"Native embedded subtitle renderer (no extra layers) directly in Effect Controls.\0";
        let _ = callback(
            in_ptr,
            SUB_FX_NAME_Z.as_ptr(),
            SUB_FX_MATCH_NAME_Z.as_ptr(),
            SUB_FX_CATEGORY_Z.as_ptr(),
            SUB_FX_ENTRY_POINT_Z.as_ptr(),
            KIND_EFFECT,
            13,
            0,
            0,
            PLUGIN_SUPPORT_URL_Z.as_ptr(),
            KEYWORDS_Z.as_ptr(),
            SUB_FX_DESC_Z.as_ptr(),
        );
        err
    }
}
