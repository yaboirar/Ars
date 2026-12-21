//! Small Explorer command: no scanning, renaming, network access or UI in Explorer.
#![allow(non_snake_case)]
#[allow(dead_code)]
#[path = "../../src/containers.rs"]
mod containers;
#[allow(dead_code)]
#[path = "../../src/selection.rs"]
mod selection;
use std::{
    cell::{Cell, RefCell},
    ffi::{OsString, c_void},
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows::{
    Win32::{
        Foundation::{
            BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG,
            E_NOTIMPL, E_POINTER, HMODULE, POINT, S_FALSE, S_OK,
        },
        System::{
            Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl},
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
        },
        UI::Shell::{
            ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand,
            IEnumExplorerCommand_Impl, IExecuteCommand, IExecuteCommand_Impl, IExplorerCommand,
            IExplorerCommand_Impl, IObjectWithSelection, IObjectWithSelection_Impl,
            IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
        },
    },
    core::{Error, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Result, implement},
};
pub const CLASS_ID: GUID = GUID::from_u128(0xb8a9bdb0_03e4_4f1a_bdea_28654a8f7db4);
pub const CLASSIC_RENAME: GUID = GUID::from_u128(0x9ca3d8f3_5068_49e3_b792_94c125f1eacc);
pub const CLASSIC_REMUX: GUID = GUID::from_u128(0x9ca3d8f3_5068_49e3_b792_94c125f1eacd);
pub const CLASSIC_DIAGNOSE: GUID = GUID::from_u128(0x9ca3d8f3_5068_49e3_b792_94c125f1eace);
pub const CLASSIC_RECOVER: GUID = GUID::from_u128(0x9ca3d8f3_5068_49e3_b792_94c125f1eacf);
pub const CLASSIC_TRACKS: GUID = GUID::from_u128(0x9ca3d8f3_5068_49e3_b792_94c125f1ead0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Rename,
    Remux,
    Diagnose,
    Recover,
    Tracks,
}

impl Action {
    const ALL: [Self; 5] = [
        Self::Rename,
        Self::Remux,
        Self::Diagnose,
        Self::Recover,
        Self::Tracks,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Rename => "Rename Videos",
            Self::Remux => "Change Format",
            Self::Diagnose => "Diagnose & Fix",
            Self::Recover => "Recover Video",
            Self::Tracks => "Audio & Subtitles",
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Rename => "Rename the selected videos",
            Self::Remux => "Change format of the selected videos",
            Self::Diagnose => "Scan and fix the selected videos",
            Self::Recover => "Recover a corrupted or unplayable video",
            Self::Tracks => "Manage audio and subtitle tracks",
        }
    }

    fn flag(self) -> &'static str {
        match self {
            Self::Rename => "--selection",
            Self::Remux => "--remux-selection",
            Self::Diagnose => "--diagnose-selection",
            Self::Recover => "--recover-selection",
            Self::Tracks => "--tracks-selection",
        }
    }

    fn canonical_id(self) -> GUID {
        match self {
            Self::Rename => CLASSIC_RENAME,
            Self::Remux => CLASSIC_REMUX,
            Self::Diagnose => CLASSIC_DIAGNOSE,
            Self::Recover => CLASSIC_RECOVER,
            Self::Tracks => CLASSIC_TRACKS,
        }
    }
}

static OBJECTS: AtomicUsize = AtomicUsize::new(0);
static LOCKS: AtomicUsize = AtomicUsize::new(0);
struct Live;
impl Live {
    fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn executable() -> Result<PathBuf> {
    let mut module = HMODULE::default();
    // The address belongs to this DLL; UNCHANGED_REFCOUNT avoids leaking a module reference.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(DllGetClassObject as *const () as *const u16),
            &mut module,
        )?;
    }
    let mut buffer = vec![0u16; 32768];
    let len = unsafe { GetModuleFileNameW(module, &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(Error::from_win32());
    }
    let dll = PathBuf::from(OsString::from_wide(&buffer[..len]));
    Ok(dll
        .parent()
        .ok_or_else(|| Error::from(E_FAIL))?
        .join("Ars.exe"))
}
fn paths(items: Option<&IShellItemArray>) -> Result<Vec<PathBuf>> {
    let items = items.ok_or_else(|| Error::from(E_INVALIDARG))?;
    // Shell owns the array and keeps it alive for the call. Every returned string is freed.
    unsafe {
        let count = items.GetCount()?;
        if count == 0 || count as usize > selection::MAX_FILES {
            return Err(Error::from(E_INVALIDARG));
        }
        let mut files = Vec::with_capacity(count as usize);
        for index in 0..count {
            let name = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            if name.0.is_null() {
                return Err(Error::from(E_INVALIDARG));
            }
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0.cast()));
            if !selection::supported(&path) || !path.is_absolute() {
                return Err(Error::from(E_INVALIDARG));
            }
            files.push(path);
        }
        Ok(files)
    }
}
fn text(value: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    // Explorer takes ownership of the COM-allocated copy.
    unsafe { SHStrDupW(PCWSTR(wide.as_ptr())) }
}
#[implement(IExplorerCommand, IExecuteCommand, IObjectWithSelection)]
struct Command {
    _live: Live,
    action: Action,
    selection: RefCell<Option<IShellItemArray>>,
}
impl IObjectWithSelection_Impl for Command_Impl {
    fn SetSelection(&self, items: Option<&IShellItemArray>) -> Result<()> {
        paths(items)?;
        *self.selection.borrow_mut() = items.cloned();
        Ok(())
    }
    fn GetSelection(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *out = std::ptr::null_mut();
        }
        let items = self.selection.borrow();
        let items = items.as_ref().ok_or_else(|| Error::from(E_INVALIDARG))?;
        unsafe { items.query(iid, out).ok() }
    }
}
impl IExecuteCommand_Impl for Command_Impl {
    fn SetKeyState(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn SetParameters(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn SetPosition(&self, _: &POINT) -> Result<()> {
        Ok(())
    }
    fn SetShowWindow(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn SetNoShowUI(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn SetDirectory(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn Execute(&self) -> Result<()> {
        let sel = self.selection.borrow().clone();
        self.Invoke(sel.as_ref(), None)
    }
}
fn command_state(items: Option<&IShellItemArray>, ok_to_be_slow: BOOL) -> Result<u32> {
    if !ok_to_be_slow.as_bool()
        && let Some(array) = items
        && let Ok(count) = unsafe { array.GetCount() }
        && count > 64
    {
        let first_ok = unsafe {
            array
                .GetItemAt(0)
                .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
                .map(|name| {
                    if name.0.is_null() {
                        return false;
                    }
                    let path = PathBuf::from(OsString::from_wide(name.as_wide()));
                    CoTaskMemFree(Some(name.0.cast()));
                    selection::supported(&path) && path.is_absolute()
                })
                .unwrap_or(false)
        };
        if !first_ok {
            return Ok(ECS_HIDDEN.0 as u32);
        }
        const E_PENDING: HRESULT = HRESULT(0x8000000Au32 as i32);
        return Err(Error::from(E_PENDING));
    }
    Ok(if paths(items).is_ok() {
        ECS_ENABLED.0 as u32
    } else {
        ECS_HIDDEN.0 as u32
    })
}
impl IExplorerCommand_Impl for Command_Impl {
    fn GetTitle(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text(self.action.title())
    }
    fn GetIcon(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text(&format!("{},0", executable()?.display()))
    }
    fn GetToolTip(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text(self.action.tooltip())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(self.action.canonical_id())
    }
    fn GetState(&self, items: Option<&IShellItemArray>, ok_to_be_slow: BOOL) -> Result<u32> {
        let fallback = self.selection.borrow().clone();
        command_state(items.or(fallback.as_ref()), ok_to_be_slow)
    }
    fn Invoke(&self, items: Option<&IShellItemArray>, _: Option<&IBindCtx>) -> Result<()> {
        let fallback = self.selection.borrow().clone();
        let files = paths(items.or(fallback.as_ref()))?;
        let exe = executable()?;
        if !selection::is_regular_file(&exe) {
            return Err(Error::new(E_FAIL, "Ars executable is missing or invalid."));
        }
        let id = unsafe { windows::Win32::System::Com::CoCreateGuid()? };
        let request = selection::write_request(&selection::directory(), &format!("{id:?}"), &files)
            .map_err(|e| Error::new(E_FAIL, e))?;
        // Pass a single manifest argument, avoiding command-line limits and shell interpolation.
        let result = std::process::Command::new(exe)
            .arg(self.action.flag())
            .arg(&request)
            .spawn();
        if let Err(error) = result {
            let _ = std::fs::remove_file(request);
            return Err(Error::new(E_FAIL, error.to_string()));
        }
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(0)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(Error::from(E_NOTIMPL))
    }
}
#[implement(IEnumExplorerCommand)]
struct SubCommandEnum {
    _live: Live,
    index: Cell<usize>,
    selection: Option<IShellItemArray>,
}
impl IEnumExplorerCommand_Impl for SubCommandEnum_Impl {
    fn Next(
        &self,
        celt: u32,
        puicommand: *mut Option<IExplorerCommand>,
        pceltfetched: *mut u32,
    ) -> HRESULT {
        if puicommand.is_null() {
            return E_POINTER;
        }
        if celt > 1 && pceltfetched.is_null() {
            return E_INVALIDARG;
        }
        if !pceltfetched.is_null() {
            unsafe {
                *pceltfetched = 0;
            }
        }
        if celt == 0 {
            return S_OK;
        }
        let mut idx = self.index.get();
        let mut fetched = 0u32;
        while fetched < celt && idx < Action::ALL.len() {
            let cmd: IExplorerCommand = Command {
                _live: Live::new(),
                action: Action::ALL[idx],
                selection: RefCell::new(self.selection.clone()),
            }
            .into();
            unsafe {
                std::ptr::write(puicommand.add(fetched as usize), Some(cmd));
            }
            idx += 1;
            fetched += 1;
        }
        self.index.set(idx);
        if !pceltfetched.is_null() {
            unsafe {
                *pceltfetched = fetched;
            }
        }
        if fetched == celt { S_OK } else { S_FALSE }
    }
    fn Skip(&self, celt: u32) -> Result<()> {
        let next = self.index.get().saturating_add(celt as usize);
        if next <= Action::ALL.len() {
            self.index.set(next);
            Ok(())
        } else {
            self.index.set(Action::ALL.len());
            Err(Error::from(S_FALSE))
        }
    }
    fn Reset(&self) -> Result<()> {
        self.index.set(0);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(SubCommandEnum {
            _live: Live::new(),
            index: Cell::new(self.index.get()),
            selection: self.selection.clone(),
        }
        .into())
    }
}
#[implement(IExplorerCommand, IObjectWithSelection)]
struct RootCommand {
    _live: Live,
    selection: RefCell<Option<IShellItemArray>>,
}
impl IObjectWithSelection_Impl for RootCommand_Impl {
    fn SetSelection(&self, items: Option<&IShellItemArray>) -> Result<()> {
        paths(items)?;
        *self.selection.borrow_mut() = items.cloned();
        Ok(())
    }
    fn GetSelection(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *out = std::ptr::null_mut();
        }
        let items = self.selection.borrow();
        let items = items.as_ref().ok_or_else(|| Error::from(E_INVALIDARG))?;
        unsafe { items.query(iid, out).ok() }
    }
}
impl IExplorerCommand_Impl for RootCommand_Impl {
    fn GetTitle(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text("Ars")
    }
    fn GetIcon(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text(&format!("{},0", executable()?.display()))
    }
    fn GetToolTip(&self, _: Option<&IShellItemArray>) -> Result<PWSTR> {
        text("Rename, convert, or fix selected videos")
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLASS_ID)
    }
    fn GetState(&self, items: Option<&IShellItemArray>, ok_to_be_slow: BOOL) -> Result<u32> {
        let fallback = self.selection.borrow().clone();
        command_state(items.or(fallback.as_ref()), ok_to_be_slow)
    }
    fn Invoke(&self, _: Option<&IShellItemArray>, _: Option<&IBindCtx>) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Ok(SubCommandEnum {
            _live: Live::new(),
            index: Cell::new(0),
            selection: self.selection.borrow().clone(),
        }
        .into())
    }
}
#[implement(IClassFactory)]
struct Factory {
    _live: Live,
    action: Option<Action>,
}
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Option<&IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *out = std::ptr::null_mut();
        }
        if outer.is_some() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        let command: IExplorerCommand = match self.action {
            Some(action) => Command {
                _live: Live::new(),
                action,
                selection: RefCell::new(None),
            }
            .into(),
            None => RootCommand {
                _live: Live::new(),
                selection: RefCell::new(None),
            }
            .into(),
        };
        // COM supplies valid writable out and IID pointers; query adds the returned reference.
        unsafe { command.query(iid, out).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            let _ = LOCKS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        }
        Ok(())
    }
}
pub fn class_factory() -> IClassFactory {
    Factory {
        _live: Live::new(),
        action: None,
    }
    .into()
}
pub fn action_class_factory(action: Action) -> IClassFactory {
    Factory {
        _live: Live::new(),
        action: Some(action),
    }
    .into()
}
pub fn server_idle() -> bool {
    server_idle_for(1)
}
pub fn server_idle_for(factories: usize) -> bool {
    OBJECTS.load(Ordering::SeqCst) <= factories && LOCKS.load(Ordering::SeqCst) == 0
}
/// # Safety
/// Called by COM with valid IID/CLSID and writable output pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || class.is_null() || iid.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = std::ptr::null_mut();
    }
    let clsid = unsafe { *class };
    let action = if clsid == CLASS_ID {
        None
    } else if clsid == CLASSIC_RENAME {
        Some(Action::Rename)
    } else if clsid == CLASSIC_REMUX {
        Some(Action::Remux)
    } else if clsid == CLASSIC_DIAGNOSE {
        Some(Action::Diagnose)
    } else if clsid == CLASSIC_RECOVER {
        Some(Action::Recover)
    } else if clsid == CLASSIC_TRACKS {
        Some(Action::Tracks)
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory {
        _live: Live::new(),
        action,
    }
    .into();
    unsafe { factory.query(iid, out) }
}
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 && LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
