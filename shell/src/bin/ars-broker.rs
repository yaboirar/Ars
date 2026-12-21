//! Classic menu activation runs here, never inside Explorer.
#![windows_subsystem = "windows"]
#[path = "../../../src/broker_control.rs"]
mod broker_control;
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Com::*,
            Threading::{CreateEventW, SetEvent},
        },
        UI::WindowsAndMessaging::*,
    },
    core::{PCWSTR, Result},
};
struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}
fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let root = std::env::current_exe()
            .map_err(|e| {
                windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
            })?
            .parent()
            .ok_or_else(|| {
                windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    "Missing broker installation directory.",
                )
            })?
            .to_path_buf();
        let name = broker_control::event_name(&root)
            .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e))?;
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let done = OwnedHandle(CreateEventW(
            None,
            true,
            false,
            PCWSTR(wide(&(name.clone() + ".Stopped")).as_ptr()),
        )?);
        let stop = OwnedHandle(CreateEventW(
            None,
            true,
            false,
            PCWSTR(wide(&name).as_ptr()),
        )?);
        let root_factory = ars_shell::class_factory();
        let rename_factory = ars_shell::action_class_factory(ars_shell::Action::Rename);
        let remux_factory = ars_shell::action_class_factory(ars_shell::Action::Remux);
        let diagnose_factory = ars_shell::action_class_factory(ars_shell::Action::Diagnose);
        let recover_factory = ars_shell::action_class_factory(ars_shell::Action::Recover);
        let tracks_factory = ars_shell::action_class_factory(ars_shell::Action::Tracks);
        let c_rename = CoRegisterClassObject(
            &ars_shell::CLASSIC_RENAME,
            &rename_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let c_remux = CoRegisterClassObject(
            &ars_shell::CLASSIC_REMUX,
            &remux_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let c_diagnose = CoRegisterClassObject(
            &ars_shell::CLASSIC_DIAGNOSE,
            &diagnose_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let c_recover = CoRegisterClassObject(
            &ars_shell::CLASSIC_RECOVER,
            &recover_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let c_tracks = CoRegisterClassObject(
            &ars_shell::CLASSIC_TRACKS,
            &tracks_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let c_modern = CoRegisterClassObject(
            &ars_shell::CLASS_ID,
            &root_factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        let ready = OwnedHandle(CreateEventW(
            None,
            true,
            true,
            PCWSTR(wide(&(name + ".Ready")).as_ptr()),
        )?);
        let resident = std::env::args().any(|s| s == "--resident");
        let mut idle = Instant::now();
        'pump: loop {
            let wait = MsgWaitForMultipleObjects(
                Some(&[stop.0]),
                false,
                if resident { u32::MAX } else { 1000 },
                QS_ALLINPUT,
            );
            if wait == WAIT_OBJECT_0 {
                break;
            }
            if wait != WAIT_TIMEOUT && wait.0 != WAIT_OBJECT_0.0 + 1 {
                break;
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'pump;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !ars_shell::server_idle_for(6) {
                idle = Instant::now();
            }
            if !resident && idle.elapsed() >= Duration::from_secs(30) {
                break;
            }
        }
        let r1 = CoRevokeClassObject(c_rename);
        let r2 = CoRevokeClassObject(c_remux);
        let r3 = CoRevokeClassObject(c_diagnose);
        let r4 = CoRevokeClassObject(c_recover);
        let r5 = CoRevokeClassObject(c_tracks);
        let r6 = CoRevokeClassObject(c_modern);
        drop(tracks_factory);
        drop(recover_factory);
        drop(diagnose_factory);
        drop(remux_factory);
        drop(rename_factory);
        drop(root_factory);
        CoUninitialize();
        let _ = SetEvent(done.0);
        drop(ready);
        drop(done);
        drop(stop);
        r1.and(r2).and(r3).and(r4).and(r5).and(r6)
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("Ars menu host: {error}");
        std::process::exit(1);
    }
}
