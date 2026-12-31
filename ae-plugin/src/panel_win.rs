//! Pure-Rust Win32 native view host embedding Ars's `egui_software_backend` UI directly inside
//! an After Effects dockable panel HWND (or an owned floating window fallback).
//!
//! Flicker-free architecture:
//! - Sets `WS_CLIPCHILDREN` on AE's container HWND so AE never paints over our child view.
//! - Uses `comctl32::SetWindowSubclass` (never touches `GWLP_USERDATA`) to track parent `WM_SIZE`
//!   and `WM_WINDOWPOSCHANGED` synchronously for smooth instant resizing when docking/dragging.
//! - Uses a persistent Win32 DIB section (`CreateDIBSection` + `CreateCompatibleDC` + `BitBlt`)
//!   for atomic flicker-free blitting with zero GPU context conflict.
//! - Feeds monitor DPI via `RawInput::viewports[ROOT].native_pixels_per_point` without resetting
//!   `egui::Context::zoom_factor`, preventing any zoom/layout oscillation.
use crate::ae_native::AeNativeBridge;
use crate::ae_ui::AePanelApp;
use ars::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, ViewportId,
};
use ars::egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GlobalFree, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC, GetDeviceCaps, HBITMAP, HDC, HGDIOBJ,
    InvalidateRect, LOGPIXELSX, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F12, VK_HOME, VK_INSERT,
    VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, RemoveWindowSubclass,
    SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DLGC_WANTALLKEYS, DefWindowProcW, DestroyWindow, GWL_STYLE,
    GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZEALL,
    IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsWindow, IsWindowVisible, KillTimer,
    LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WHEEL_DELTA, WM_CAPTURECHANGED, WM_CHAR,
    WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_WINDOWPOSCHANGED, WNDCLASSW,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPED, WS_SYSMENU,
    WS_THICKFRAME, WS_VISIBLE,
};

const CHILD_CLASS: &[u16] = &[
    b'A' as u16,
    b'r' as u16,
    b's' as u16,
    b'A' as u16,
    b'e' as u16,
    b'P' as u16,
    b'a' as u16,
    b'n' as u16,
    b'e' as u16,
    b'l' as u16,
    b'C' as u16,
    b'l' as u16,
    b's' as u16,
    0,
];
const TIMER_ID: usize = 1;
const SUBCLASS_ID: usize = 0x4152_5331; // 'ARS1'
const CF_UNICODETEXT: u32 = 13;
const WM_MOUSELEAVE: u32 = 0x02A3;

static REGISTER_CLASS: Once = Once::new();

/// Resolves the directory containing `Ars.aex` so Ars finds local FFmpeg offline.
pub fn current_module_dir() -> Option<PathBuf> {
    let mut hmod = ptr::null_mut();
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            current_module_dir as *const u16,
            &mut hmod,
        )
    };
    if ok == 0 || hmod.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 {
        return None;
    }
    let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    p.parent().map(PathBuf::from)
}

/// Dynamic `GetDpiForWindow` lookup cached once so the DLL stays loadable even on Windows 7/8
/// (AE CS5/CC 2014) with zero per-frame allocations.
pub(crate) fn window_dpi_scale(hwnd: HWND) -> f32 {
    type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
    static GET_DPI_FN: OnceLock<Option<GetDpiForWindowFn>> = OnceLock::new();

    if !hwnd.is_null() {
        let func = GET_DPI_FN.get_or_init(|| unsafe {
            let user32: [u16; 11] = [
                b'u' as u16,
                b's' as u16,
                b'e' as u16,
                b'r' as u16,
                b'3' as u16,
                b'2' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            let h = GetModuleHandleW(user32.as_ptr());
            if h.is_null() {
                return None;
            }
            GetProcAddress(h, c"GetDpiForWindow".as_ptr().cast())
                .map(|sym| std::mem::transmute::<_, GetDpiForWindowFn>(sym))
        });
        if let Some(f) = func {
            let dpi = unsafe { f(hwnd) };
            if dpi >= 48 {
                return (dpi as f32 / 96.0).clamp(0.75, 4.0);
            }
        }
    }
    let dc = unsafe { GetDC(hwnd) };
    let dpi = if !dc.is_null() {
        let d = unsafe { GetDeviceCaps(dc, LOGPIXELSX as i32) };
        unsafe { ReleaseDC(hwnd, dc) };
        d
    } else {
        96
    };
    (dpi.max(72) as f32 / 96.0).clamp(0.75, 4.0)
}

fn ensure_class_registered() {
    REGISTER_CLASS.call_once(|| unsafe {
        let mut hmod = ptr::null_mut();
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            ensure_class_registered as *const u16,
            &mut hmod,
        );
        // No CS_HREDRAW | CS_VREDRAW: we handle sizing smoothly with our DIB backbuffer.
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(panel_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hmod,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: CHILD_CLASS.as_ptr(),
        };
        RegisterClassW(&wc);
    });
}

/// Safe `comctl32` subclass on AE's container HWND (never touches `GWLP_USERDATA`).
unsafe extern "system" fn parent_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid: usize,
    ref_data: usize,
) -> LRESULT {
    let child = ref_data as HWND;
    if (msg == WM_SIZE || msg == WM_WINDOWPOSCHANGED)
        && !child.is_null()
        && unsafe { IsWindow(child) } != 0
    {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);
            SetWindowPos(
                child,
                ptr::null_mut(),
                0,
                0,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            InvalidateRect(child, ptr::null(), 0);
            UpdateWindow(child);
        }
    } else if msg == WM_ERASEBKGND && !child.is_null() && unsafe { IsWindow(child) } != 0 {
        return 1;
    } else if msg == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(hwnd, Some(parent_subclass_proc), uid) };
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Persistent offscreen 32-bit BGRA Win32 DIB section for atomic `BitBlt` painting.
pub(crate) struct DibBackbuffer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut [u8; 4],
    width: usize,
    height: usize,
}

impl DibBackbuffer {
    pub(crate) fn new() -> Self {
        Self {
            mem_dc: ptr::null_mut(),
            bitmap: ptr::null_mut(),
            old_obj: ptr::null_mut(),
            bits: ptr::null_mut(),
            width: 0,
            height: 0,
        }
    }

    pub(crate) fn ensure(&mut self, w: usize, h: usize) -> Option<&mut [[u8; 4]]> {
        if w == 0 || h == 0 {
            return None;
        }
        if self.width != w || self.height != h || self.bits.is_null() {
            self.release();
            unsafe {
                let screen_dc = GetDC(ptr::null_mut());
                let mem_dc = CreateCompatibleDC(screen_dc);
                if !screen_dc.is_null() {
                    ReleaseDC(ptr::null_mut(), screen_dc);
                }
                if mem_dc.is_null() {
                    return None;
                }
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w as i32,
                        biHeight: -(h as i32), // top-down DIB
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        biSizeImage: 0,
                        biXPelsPerMeter: 0,
                        biYPelsPerMeter: 0,
                        biClrUsed: 0,
                        biClrImportant: 0,
                    },
                    bmiColors: [std::mem::zeroed()],
                };
                let mut raw_bits: *mut c_void = ptr::null_mut();
                let bmp = CreateDIBSection(
                    mem_dc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut raw_bits,
                    ptr::null_mut(),
                    0,
                );
                if bmp.is_null() || raw_bits.is_null() {
                    DeleteDC(mem_dc);
                    return None;
                }
                let old_obj = SelectObject(mem_dc, bmp as HGDIOBJ);
                self.mem_dc = mem_dc;
                self.bitmap = bmp;
                self.old_obj = old_obj;
                self.bits = raw_bits.cast();
                self.width = w;
                self.height = h;
            }
        }
        Some(unsafe { std::slice::from_raw_parts_mut(self.bits, self.width * self.height) })
    }

    pub(crate) fn blit_to(&self, dst_dc: HDC) {
        if self.mem_dc.is_null() || self.width == 0 || self.height == 0 {
            return;
        }
        unsafe {
            BitBlt(
                dst_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                self.mem_dc,
                0,
                0,
                SRCCOPY,
            );
        }
    }

    fn release(&mut self) {
        unsafe {
            if !self.mem_dc.is_null() {
                if !self.old_obj.is_null() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                DeleteDC(self.mem_dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap as HGDIOBJ);
            }
        }
        self.mem_dc = ptr::null_mut();
        self.bitmap = ptr::null_mut();
        self.old_obj = ptr::null_mut();
        self.bits = ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for DibBackbuffer {
    fn drop(&mut self) {
        self.release();
    }
}

pub struct PanelHost {
    hwnd: HWND,
    parent: HWND,
    hwnd_slot: Arc<AtomicIsize>,
    ctx: Context,
    app: AePanelApp,
    software: EguiSoftwareRender,
    dib: DibBackbuffer,
    dpi: f32,
    effective_ppp: f32,
    started: Instant,
    events: Vec<Event>,
    dropped: Vec<egui::DroppedFile>,
    pointer_pos: Option<Pos2>,
    tracking_leave: bool,
    needs_repaint: bool,
    next_repaint_at: Option<Instant>,
    timer_ms: u32,
    cursor: egui::CursorIcon,
    wants_keyboard: bool,
    is_floating: bool,
}

impl PanelHost {
    /// Creates an embedded child HWND inside After Effects' dockable panel container HWND.
    pub fn attach_to_panel(
        parent_hwnd: HWND,
        bridge: Arc<AeNativeBridge>,
        hwnd_slot: Arc<AtomicIsize>,
    ) -> Option<HWND> {
        ensure_class_registered();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 520,
            bottom: 640,
        };
        unsafe {
            // Clip our child out of AE's parent paint region -> zero overpaint flicker!
            let style = GetWindowLongPtrW(parent_hwnd, GWL_STYLE);
            SetWindowLongPtrW(parent_hwnd, GWL_STYLE, style | (WS_CLIPCHILDREN as isize));
            GetClientRect(parent_hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(160);
        let h = (rc.bottom - rc.top).max(160);

        let mut hmod = ptr::null_mut();
        unsafe {
            let _ = GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                Self::attach_to_panel as *const u16,
                &mut hmod,
            );
        }

        let child = unsafe {
            CreateWindowExW(
                0,
                CHILD_CLASS.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                w,
                h,
                parent_hwnd,
                ptr::null_mut(),
                hmod,
                ptr::null(),
            )
        };
        if child.is_null() {
            return None;
        }
        Self::init_state(child, parent_hwnd, bridge, hwnd_slot, false);

        // Safe comctl32 subclassing (never touches GWLP_USERDATA).
        unsafe {
            let ok = SetWindowSubclass(
                parent_hwnd,
                Some(parent_subclass_proc),
                SUBCLASS_ID,
                child as usize,
            );
            crate::ae_abi::log_line(&format!(
                "Parent subclass installed={ok} initial_size={w}x{h}"
            ));
        }
        Some(child)
    }

    /// Fallback: creates a native owned floating tool window parented to AE's main HWND.
    pub fn create_floating(
        owner_hwnd: HWND,
        bridge: Arc<AeNativeBridge>,
        hwnd_slot: Arc<AtomicIsize>,
    ) -> Option<HWND> {
        ensure_class_registered();
        let mut hmod = ptr::null_mut();
        unsafe {
            let _ = GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                Self::create_floating as *const u16,
                &mut hmod,
            );
        }
        let title: Vec<u16> = "Ars - After Effects\0".encode_utf16().collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CHILD_CLASS.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED
                    | WS_CAPTION
                    | WS_SYSMENU
                    | WS_THICKFRAME
                    | WS_VISIBLE
                    | WS_CLIPCHILDREN,
                160,
                120,
                920,
                640,
                owner_hwnd,
                ptr::null_mut(),
                hmod,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        Self::init_state(hwnd, owner_hwnd, bridge, hwnd_slot, true);
        Some(hwnd)
    }

    pub fn toggle_floating(hwnd: HWND) -> bool {
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return false;
        }
        unsafe {
            if IsWindowVisible(hwnd) != 0 {
                ShowWindow(hwnd, SW_HIDE);
                false
            } else {
                ShowWindow(hwnd, SW_SHOW);
                InvalidateRect(hwnd, ptr::null(), 0);
                true
            }
        }
    }

    pub fn destroy_hwnd(hwnd: HWND) {
        if !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0 {
            unsafe { DestroyWindow(hwnd) };
        }
    }

    fn init_state(
        hwnd: HWND,
        parent: HWND,
        bridge: Arc<AeNativeBridge>,
        hwnd_slot: Arc<AtomicIsize>,
        is_floating: bool,
    ) {
        hwnd_slot.store(hwnd as isize, Ordering::Release);
        let dpi = window_dpi_scale(hwnd);
        let ctx = Context::default();
        let app = AePanelApp::new(&ctx, bridge);
        let software = EguiSoftwareRender::new(ColorFieldOrder::Bgra);
        let host = Box::new(PanelHost {
            hwnd,
            parent,
            hwnd_slot,
            ctx,
            app,
            software,
            dib: DibBackbuffer::new(),
            dpi,
            effective_ppp: dpi,
            started: Instant::now(),
            events: Vec::with_capacity(32),
            dropped: Vec::new(),
            pointer_pos: None,
            tracking_leave: false,
            needs_repaint: true,
            next_repaint_at: None,
            timer_ms: 160,
            cursor: egui::CursorIcon::Default,
            wants_keyboard: false,
            is_floating,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(host) as isize);
            DragAcceptFiles(hwnd, 1);
            SetTimer(hwnd, TIMER_ID, 160, None);
            InvalidateRect(hwnd, ptr::null(), 0);
        }
    }

    fn sync_size_with_parent(&mut self) -> bool {
        if self.is_floating || self.parent.is_null() || unsafe { IsWindow(self.parent) } == 0 {
            return false;
        }
        let mut prc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut crc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetClientRect(self.parent, &mut prc);
            GetClientRect(self.hwnd, &mut crc);
            let pw = (prc.right - prc.left).max(1);
            let ph = (prc.bottom - prc.top).max(1);
            if pw != crc.right - crc.left || ph != crc.bottom - crc.top {
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    pw,
                    ph,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                self.needs_repaint = true;
                return true;
            }
        }
        false
    }

    fn paint(&mut self) {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = (rc.right - rc.left).max(1) as usize;
        let h = (rc.bottom - rc.top).max(1) as usize;
        let dpi = window_dpi_scale(self.hwnd);
        self.dpi = dpi;

        // Compute effective pixels_per_point WITHOUT resetting ctx.zoom_factor()!
        let zoom = self.ctx.zoom_factor().clamp(0.5, 2.5);
        let ppp = (dpi * zoom).max(0.5);
        self.effective_ppp = ppp;

        let logical = Vec2::new(w as f32 / ppp, h as f32 / ppp);
        let mut raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, logical)),
            time: Some(self.started.elapsed().as_secs_f64()),
            modifiers: current_modifiers(),
            events: std::mem::take(&mut self.events),
            dropped_files: std::mem::take(&mut self.dropped),
            focused: true,
            ..Default::default()
        };
        raw_input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(dpi);

        let full_output = self.ctx.run(raw_input, |ctx| {
            self.app.update(ctx);
        });
        self.effective_ppp = full_output.pixels_per_point;

        self.wants_keyboard = self.ctx.wants_keyboard_input();
        self.cursor = full_output.platform_output.cursor_icon;
        handle_platform_output(&full_output.platform_output);

        // Schedule next repaint cleanly (33 ms only while animating/loading; 160 ms idle).
        self.needs_repaint = false;
        self.next_repaint_at = None;
        for vp in full_output.viewport_output.values() {
            if vp.repaint_delay.is_zero() {
                self.needs_repaint = true;
            } else if vp.repaint_delay < Duration::from_secs(60) {
                let target = Instant::now() + vp.repaint_delay;
                self.next_repaint_at =
                    Some(self.next_repaint_at.map_or(target, |prev| prev.min(target)));
            }
        }
        self.sync_timer();

        let bg = self.app.bg_rgba();
        let bgra = [bg[2], bg[1], bg[0], 255];

        if let Some(pixels) = self.dib.ensure(w, h) {
            pixels.fill(bgra);
            let clipped = self
                .ctx
                .tessellate(full_output.shapes, full_output.pixels_per_point);
            let mut buf = BufferMutRef::new(pixels, w, h);
            self.software.render(
                &mut buf,
                &clipped,
                &full_output.textures_delta,
                full_output.pixels_per_point,
            );
        }

        let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        if !hdc.is_null() {
            self.dib.blit_to(hdc);
            unsafe { EndPaint(self.hwnd, &ps) };
        }
    }

    fn sync_timer(&mut self) {
        let want_ms = if self.needs_repaint || self.next_repaint_at.is_some() {
            33
        } else {
            160
        };
        if self.timer_ms != want_ms {
            self.timer_ms = want_ms;
            unsafe {
                SetTimer(self.hwnd, TIMER_ID, want_ms, None);
            }
        }
    }

    fn request_paint(&mut self) {
        self.needs_repaint = true;
        self.sync_timer();
        unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
    }
}

fn current_modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 };
    let ctrl = down(VK_CONTROL);
    Modifiers {
        alt: down(VK_MENU),
        ctrl,
        shift: down(VK_SHIFT),
        mac_cmd: false,
        command: ctrl,
    }
}

fn lparam_pos(lparam: LPARAM, ppp: f32) -> Pos2 {
    let x = (lparam & 0xFFFF) as i16 as f32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
    Pos2::new(x / ppp, y / ppp)
}

fn vk_to_key(vk: u16) -> Option<Key> {
    match vk {
        VK_BACK => Some(Key::Backspace),
        VK_TAB => Some(Key::Tab),
        VK_RETURN => Some(Key::Enter),
        VK_ESCAPE => Some(Key::Escape),
        VK_SPACE => Some(Key::Space),
        VK_PRIOR => Some(Key::PageUp),
        VK_NEXT => Some(Key::PageDown),
        VK_END => Some(Key::End),
        VK_HOME => Some(Key::Home),
        VK_LEFT => Some(Key::ArrowLeft),
        VK_UP => Some(Key::ArrowUp),
        VK_RIGHT => Some(Key::ArrowRight),
        VK_DOWN => Some(Key::ArrowDown),
        VK_INSERT => Some(Key::Insert),
        VK_DELETE => Some(Key::Delete),
        0x30 => Some(Key::Num0),
        0x31 => Some(Key::Num1),
        0x32 => Some(Key::Num2),
        0x33 => Some(Key::Num3),
        0x34 => Some(Key::Num4),
        0x35 => Some(Key::Num5),
        0x36 => Some(Key::Num6),
        0x37 => Some(Key::Num7),
        0x38 => Some(Key::Num8),
        0x39 => Some(Key::Num9),
        0x41 => Some(Key::A),
        0x42 => Some(Key::B),
        0x43 => Some(Key::C),
        0x44 => Some(Key::D),
        0x45 => Some(Key::E),
        0x46 => Some(Key::F),
        0x47 => Some(Key::G),
        0x48 => Some(Key::H),
        0x49 => Some(Key::I),
        0x4A => Some(Key::J),
        0x4B => Some(Key::K),
        0x4C => Some(Key::L),
        0x4D => Some(Key::M),
        0x4E => Some(Key::N),
        0x4F => Some(Key::O),
        0x50 => Some(Key::P),
        0x51 => Some(Key::Q),
        0x52 => Some(Key::R),
        0x53 => Some(Key::S),
        0x54 => Some(Key::T),
        0x55 => Some(Key::U),
        0x56 => Some(Key::V),
        0x57 => Some(Key::W),
        0x58 => Some(Key::X),
        0x59 => Some(Key::Y),
        0x5A => Some(Key::Z),
        v if (VK_F1..=VK_F12).contains(&v) => match v - VK_F1 {
            0 => Some(Key::F1),
            1 => Some(Key::F2),
            2 => Some(Key::F3),
            3 => Some(Key::F4),
            4 => Some(Key::F5),
            5 => Some(Key::F6),
            6 => Some(Key::F7),
            7 => Some(Key::F8),
            8 => Some(Key::F9),
            9 => Some(Key::F10),
            10 => Some(Key::F11),
            _ => Some(Key::F12),
        },
        _ => None,
    }
}

fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let out = if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut len = 0usize;
                while len < 1_000_000 && *p.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                GlobalUnlock(h);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        out
    }
}

fn write_clipboard_text(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    GlobalFree(h);
                }
            } else {
                GlobalFree(h);
            }
        }
        CloseClipboard();
    }
}

fn handle_platform_output(out: &egui::PlatformOutput) {
    for cmd in &out.commands {
        if let egui::OutputCommand::CopyText(text) = cmd {
            write_clipboard_text(text);
        }
    }
}

fn apply_cursor(icon: egui::CursorIcon) {
    let id = match icon {
        egui::CursorIcon::PointingHand => IDC_HAND,
        egui::CursorIcon::Text => IDC_IBEAM,
        egui::CursorIcon::ResizeHorizontal | egui::CursorIcon::ResizeColumn => IDC_SIZEWE,
        egui::CursorIcon::ResizeVertical | egui::CursorIcon::ResizeRow => IDC_SIZENS,
        egui::CursorIcon::ResizeNwSe => IDC_SIZENWSE,
        egui::CursorIcon::ResizeNeSw => IDC_SIZENESW,
        egui::CursorIcon::Move | egui::CursorIcon::Grab | egui::CursorIcon::Grabbing => IDC_SIZEALL,
        _ => IDC_ARROW,
    };
    unsafe {
        let cur = LoadCursorW(ptr::null_mut(), id);
        if !cur.is_null() {
            SetCursor(cur);
        }
    }
}

unsafe extern "system" fn panel_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr_val = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr_val == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let host = unsafe { &mut *(ptr_val as *mut PanelHost) };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle_msg(host, hwnd, msg, wparam, lparam)
    }));
    match res {
        Ok(Some(v)) => v,
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        Err(_) => {
            crate::ae_abi::log_line("Recovered from panic in panel_wndproc");
            0
        }
    }
}

fn handle_msg(
    host: &mut PanelHost,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match msg {
        WM_ERASEBKGND => Some(1),
        WM_PAINT => {
            host.paint();
            Some(0)
        }
        WM_SIZE => {
            host.request_paint();
            Some(0)
        }
        WM_DPICHANGED => {
            host.dpi = window_dpi_scale(hwnd);
            host.request_paint();
            Some(0)
        }
        WM_TIMER => {
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return Some(0);
            }
            let resized = host.sync_size_with_parent();
            let due = host.next_repaint_at.is_some_and(|t| Instant::now() >= t);
            if resized || host.needs_repaint || due {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            Some(0)
        }
        WM_MOUSEMOVE => {
            if !host.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
                host.tracking_leave = true;
            }
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.pointer_pos = Some(pos);
            host.events.push(Event::PointerMoved(pos));
            host.request_paint();
            Some(0)
        }
        WM_MOUSELEAVE => {
            host.tracking_leave = false;
            host.pointer_pos = None;
            host.events.push(Event::PointerGone);
            host.request_paint();
            Some(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            unsafe {
                SetFocus(hwnd);
                SetCapture(hwnd);
            }
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.pointer_pos = Some(pos);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_LBUTTONUP => {
            unsafe { ReleaseCapture() };
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.pointer_pos = Some(pos);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_RBUTTONDOWN => {
            unsafe { SetFocus(hwnd) };
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed: true,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_RBUTTONUP => {
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed: false,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_MBUTTONDOWN => {
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Middle,
                pressed: true,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_MBUTTONUP => {
            let pos = lparam_pos(lparam, host.effective_ppp);
            host.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Middle,
                pressed: false,
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_CAPTURECHANGED => {
            host.request_paint();
            Some(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16 as i16) as f32 / WHEEL_DELTA as f32;
            host.events.push(Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0.0, delta * 3.0),
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wparam >> 16) as u16 as i16) as f32 / WHEEL_DELTA as f32;
            host.events.push(Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(-delta * 3.0, 0.0),
                modifiers: current_modifiers(),
            });
            host.request_paint();
            Some(0)
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) == 1 {
                apply_cursor(host.cursor);
                return Some(1);
            }
            None
        }
        WM_GETDLGCODE => {
            if host.wants_keyboard {
                Some(DLGC_WANTALLKEYS as isize)
            } else {
                None
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam as u16;
            let mods = current_modifiers();
            let repeat = (lparam & (1 << 30)) != 0;
            if mods.ctrl {
                match vk {
                    0x43 => {
                        host.events.push(Event::Copy);
                        host.request_paint();
                        return Some(0);
                    }
                    0x58 => {
                        host.events.push(Event::Cut);
                        host.request_paint();
                        return Some(0);
                    }
                    0x56 => {
                        if let Some(txt) = read_clipboard_text() {
                            host.events.push(Event::Paste(txt));
                            host.request_paint();
                        }
                        return Some(0);
                    }
                    _ => {}
                }
            }
            if let Some(key) = vk_to_key(vk) {
                host.events.push(Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat,
                    modifiers: mods,
                });
                host.request_paint();
            }
            Some(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam as u16;
            if let Some(key) = vk_to_key(vk) {
                host.events.push(Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: false,
                    repeat: false,
                    modifiers: current_modifiers(),
                });
                host.request_paint();
            }
            Some(0)
        }
        WM_CHAR => {
            let ch = wparam as u32;
            if ch >= 0x20
                && ch != 0x7F
                && let Some(c) = char::from_u32(ch)
            {
                host.events.push(Event::Text(c.to_string()));
                host.request_paint();
            }
            Some(0)
        }
        WM_DROPFILES => {
            let hdrop = wparam as HDROP;
            let count = unsafe { DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0) };
            for i in 0..count {
                let len = unsafe { DragQueryFileW(hdrop, i, ptr::null_mut(), 0) } as usize;
                if len > 0 {
                    let mut buf = vec![0u16; len + 1];
                    unsafe { DragQueryFileW(hdrop, i, buf.as_mut_ptr(), (len + 1) as u32) };
                    let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
                    host.dropped.push(egui::DroppedFile {
                        path: Some(p),
                        ..Default::default()
                    });
                }
            }
            unsafe { DragFinish(hdrop) };
            host.request_paint();
            Some(0)
        }
        WM_DESTROY => {
            let _ = host.hwnd_slot.compare_exchange(
                hwnd as isize,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            if !host.is_floating && !host.parent.is_null() && unsafe { IsWindow(host.parent) } != 0
            {
                unsafe {
                    RemoveWindowSubclass(host.parent, Some(parent_subclass_proc), SUBCLASS_ID)
                };
            }
            unsafe {
                KillTimer(hwnd, TIMER_ID);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            let raw = host as *mut PanelHost;
            unsafe {
                let _ = Box::from_raw(raw);
            }
            Some(0)
        }
        _ => None,
    }
}
