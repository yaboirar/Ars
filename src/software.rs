//! Native pixel-buffer integration. No GPU device, shader compiler, or web runtime.
use crate::{App, Context, StartupSelection};
use eframe::egui::{self, ViewportId};
use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};
struct Wake {
    when: Instant,
    vsync: bool,
}
#[cfg(windows)]
struct VsyncPacer {
    state: Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}
#[cfg(windows)]
impl VsyncPacer {
    fn start(proxy: winit::event_loop::EventLoopProxy<Wake>) -> Self {
        let state = Arc::new((
            std::sync::Mutex::new((false, false)),
            std::sync::Condvar::new(),
        ));
        let bg = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("ars-vsync".into())
            .spawn(move || {
                let (lock, cv) = &*bg;
                loop {
                    {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !guard.0 && !guard.1 {
                            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.1 {
                            break;
                        }
                        guard.0 = false;
                    }
                    // Pace directly on Windows DWM monitor VBlank (avoids 15.6 ms timer quantization).
                    let hr = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
                    if hr < 0 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    if proxy
                        .send_event(Wake {
                            when: Instant::now(),
                            vsync: true,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
        Self { state, thread }
    }
    fn arm(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.0 && !guard.1 {
            guard.0 = true;
            cv.notify_one();
        }
    }
}
#[cfg(windows)]
impl Drop for VsyncPacer {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.1 = true;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
struct Runner {
    // Surface must be released before its context/window.
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    buffer_context: Option<softbuffer::Context<Arc<Window>>>,
    input: Option<egui_winit::State>,
    window: Option<Arc<Window>>,
    ctx: Context,
    in_run: Arc<AtomicBool>,
    painter: EguiSoftwareRender,
    app: Option<App>,
    viewport: egui::ViewportBuilder,
    smoke: Option<PathBuf>,
    selection: Option<StartupSelection>,
    due: Option<Instant>,
    last_frame_start: Option<Instant>,
    frame_interval: Duration,
    needs_paint: bool,
    painted_size: Option<(u32, u32)>,
    last_frame_hash: Option<u64>,
    last_dark_mode: Option<bool>,
    #[cfg(windows)]
    vsync: VsyncPacer,
    #[cfg(windows)]
    damage_tracked: bool,
    #[cfg(target_os = "linux")]
    drag_after_restore: bool,
    events: Vec<egui::Event>,
    close_requested: bool,
    error: Option<String>,
    paint_ms: Vec<f64>,
}
fn frame_interval_from_mhz(mhz: Option<u32>) -> Duration {
    let mhz = mhz.unwrap_or(60_000).clamp(30_000, 240_000);
    Duration::from_nanos(1_000_000_000_000 / u64::from(mhz))
}
fn monitor_frame_interval(window: &Window) -> Duration {
    frame_interval_from_mhz(
        window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz()),
    )
}
fn hash_primitives(primitives: &[egui::ClippedPrimitive], pixels_per_point: f32) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    #[inline(always)]
    fn mix(h: &mut u64, v: u64) {
        *h ^= v;
        *h = h.wrapping_mul(PRIME);
    }
    let mut h = OFFSET;
    mix(&mut h, u64::from(pixels_per_point.to_bits()));
    mix(&mut h, primitives.len() as u64);
    for cp in primitives {
        mix(
            &mut h,
            u64::from(cp.clip_rect.min.x.to_bits())
                | (u64::from(cp.clip_rect.min.y.to_bits()) << 32),
        );
        mix(
            &mut h,
            u64::from(cp.clip_rect.max.x.to_bits())
                | (u64::from(cp.clip_rect.max.y.to_bits()) << 32),
        );
        match &cp.primitive {
            egui::epaint::Primitive::Mesh(mesh) => {
                mix(
                    &mut h,
                    match mesh.texture_id {
                        egui::TextureId::Managed(id) => id,
                        egui::TextureId::User(id) => id ^ 0x9e3779b97f4a7c15,
                    },
                );
                mix(&mut h, mesh.vertices.len() as u64);
                mix(&mut h, mesh.indices.len() as u64);
                for v in &mesh.vertices {
                    mix(
                        &mut h,
                        u64::from(v.pos.x.to_bits()) | (u64::from(v.pos.y.to_bits()) << 32),
                    );
                    mix(
                        &mut h,
                        u64::from(v.uv.x.to_bits()) | (u64::from(v.uv.y.to_bits()) << 32),
                    );
                    mix(&mut h, u64::from(u32::from_le_bytes(v.color.to_array())));
                }
                for chunk in mesh.indices.chunks(2) {
                    let lo = u64::from(chunk[0]);
                    let hi = chunk.get(1).map_or(0, |&x| u64::from(x) << 32);
                    mix(&mut h, lo | hi);
                }
            }
            egui::epaint::Primitive::Callback(_) => {
                mix(&mut h, 0x55aa55aa);
            }
        }
    }
    h
}
fn next_due(
    requested: Instant,
    last_frame_start: Option<Instant>,
    frame_interval: Duration,
    existing: Option<Instant>,
) -> Instant {
    let earliest =
        last_frame_start.map_or(requested, |start| requested.max(start + frame_interval));
    existing.map_or(earliest, |old| old.min(earliest))
}
impl Runner {
    fn schedule(&mut self, when: Instant) {
        self.needs_paint = true;
        self.due = Some(next_due(
            when,
            self.last_frame_start,
            self.frame_interval,
            self.due,
        ));
    }
    fn paint_if_due(&mut self, el: &ActiveEventLoop) {
        if self.due.is_some_and(|due| due <= Instant::now()) {
            self.due = None;
            if let Err(e) = self.paint(el, false) {
                self.error = Some(e);
                el.exit();
            }
        }
    }
    fn paint(&mut self, el: &ActiveEventLoop, exposed: bool) -> Result<(), String> {
        let started = Instant::now();
        let window = self.window.as_ref().unwrap();
        #[cfg(target_os = "linux")]
        if self.drag_after_restore && !window.is_maximized() {
            self.drag_after_restore = false;
            if self.ctx.input(|i| i.pointer.primary_down()) {
                let _ = window.drag_window();
                self.events.push(egui::Event::PointerButton {
                    pos: self
                        .ctx
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or_default(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                self.ctx.request_repaint();
            }
        }
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 || window.is_minimized() == Some(true) {
            return Ok(());
        }
        if !self.needs_paint && self.painted_size == Some((size.width, size.height)) {
            let buffer = self
                .surface
                .as_mut()
                .unwrap()
                .buffer_mut()
                .map_err(|e| e.to_string())?;
            // Windows and X11 retain the previous pixels. An expose/move can
            // present them directly without rebuilding or rasterizing the UI.
            if buffer.age() == 1 {
                #[cfg(windows)]
                {
                    let damage = if self.damage_tracked {
                        take_damage(size.width, size.height)
                    } else {
                        Some(softbuffer::Rect {
                            x: 0,
                            y: 0,
                            width: NonZeroU32::new(size.width).unwrap(),
                            height: NonZeroU32::new(size.height).unwrap(),
                        })
                    };
                    buffer
                        .present_with_damage(damage.as_slice())
                        .map_err(|e| e.to_string())?;
                }
                #[cfg(not(windows))]
                buffer.present().map_err(|e| e.to_string())?;
                return Ok(());
            }
        }
        self.needs_paint = false;
        self.last_frame_start = Some(started);
        let input = self.input.as_mut().unwrap();
        let mut raw = input.take_egui_input(window);
        raw.predicted_dt = self.frame_interval.as_secs_f32();
        let info = raw.viewports.entry(ViewportId::ROOT).or_default();
        egui_winit::update_viewport_info(info, &self.ctx, window, false);
        if self.close_requested {
            info.events.push(egui::ViewportEvent::Close);
        }
        raw.events.append(&mut self.events);
        // Keep wheel scrolling crisp, instant, and blur-free (no viscous exponential tail).
        raw.events = instant_wheel_events(std::mem::take(&mut raw.events), &self.ctx);
        self.in_run.store(true, Ordering::Release);
        let prev_zoom = self.app.as_ref().unwrap().effective_zoom;
        let mut out = self
            .ctx
            .run(raw, |ctx| self.app.as_mut().unwrap().update_ui(ctx));
        let new_zoom = self.app.as_ref().unwrap().effective_zoom;
        let zoom_changed = (new_zoom - prev_zoom).abs() > 0.005;
        if zoom_changed {
            let new_ppp = (window.scale_factor() as f32 * new_zoom).max(0.1);
            let mut fresh = input.take_egui_input(window);
            fresh.events.clear();
            fresh.predicted_dt = self.frame_interval.as_secs_f32();
            fresh.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(size.width as f32 / new_ppp, size.height as f32 / new_ppp),
            ));
            let info = fresh.viewports.entry(ViewportId::ROOT).or_default();
            egui_winit::update_viewport_info(info, &self.ctx, window, false);
            let second = self
                .ctx
                .run(fresh, |ctx| self.app.as_mut().unwrap().update_ui(ctx));
            out.textures_delta.append(second.textures_delta);
            out.shapes = second.shapes;
            out.pixels_per_point = second.pixels_per_point;
            out.platform_output = second.platform_output;
            out.viewport_output = second.viewport_output;
            self.last_frame_hash = None;
        }
        self.in_run.store(false, Ordering::Release);
        input.handle_platform_output(window, out.platform_output);
        let mut actions = Vec::new();
        let mut close = self.close_requested;
        let mut repaint_delay = Duration::MAX;
        if let Some(v) = out.viewport_output.get(&ViewportId::ROOT) {
            repaint_delay = v.repaint_delay;
            let mut info = egui::ViewportInfo::default();
            for command in &v.commands {
                match command {
                    egui::ViewportCommand::Close => close = true,
                    egui::ViewportCommand::CancelClose => close = false,
                    _ => {}
                }
            }
            let commands = v.commands.clone();
            #[cfg(target_os = "linux")]
            let commands = {
                let mut commands = commands;
                if window.is_maximized()
                    && commands
                        .iter()
                        .any(|c| matches!(c, egui::ViewportCommand::StartDrag))
                {
                    // Xfce does not restore borderless maximized windows on move.
                    // Wait for the window manager's restore before starting its move.
                    commands.retain(|c| !matches!(c, egui::ViewportCommand::StartDrag));
                    window.set_maximized(false);
                    self.drag_after_restore = true;
                    repaint_delay = repaint_delay.min(Duration::from_millis(30));
                }
                commands
            };
            #[cfg(target_os = "linux")]
            let native_drag = commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::StartDrag));
            egui_winit::process_viewport_commands(
                &self.ctx,
                &mut info,
                commands,
                window,
                &mut actions,
            );
            #[cfg(target_os = "linux")]
            if native_drag {
                // The window manager consumes mouse-up during a native move.
                // Release only the UI's press so the next drag is a new gesture.
                self.events.push(egui::Event::PointerButton {
                    pos: self
                        .ctx
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or_default(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                repaint_delay = Duration::ZERO;
            }
        }
        self.close_requested = false;
        if close {
            self.app.as_mut().unwrap().save_settings();
            el.exit();
            return Ok(());
        }
        let surface = self.surface.as_mut().unwrap();
        let resized = self.painted_size != Some((size.width, size.height));
        if resized {
            surface
                .resize(
                    NonZeroU32::new(size.width).unwrap(),
                    NonZeroU32::new(size.height).unwrap(),
                )
                .map_err(|e| e.to_string())?;
            self.last_frame_hash = None;
        }
        let mut buffer = surface.buffer_mut().map_err(|e| e.to_string())?;
        let primitives = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let frame_hash = hash_primitives(&primitives, out.pixels_per_point);
        let unchanged = !resized
            && out.textures_delta.is_empty()
            && buffer.age() == 1
            && self.last_frame_hash == Some(frame_hash)
            && actions.is_empty();
        if unchanged {
            #[cfg(windows)]
            if self.damage_tracked {
                if let Some(damage) = take_damage(size.width, size.height) {
                    buffer
                        .present_with_damage(&[damage])
                        .map_err(|e| e.to_string())?;
                }
            } else if exposed {
                buffer.present().map_err(|e| e.to_string())?;
            }
            #[cfg(not(windows))]
            if exposed {
                buffer.present().map_err(|e| e.to_string())?;
            }
        } else {
            let pixels: &mut [[u8; 4]] = bytemuck::cast_slice_mut(&mut buffer);
            let dark_mode = self.app.as_ref().is_some_and(|a| a.settings.dark_mode);
            let bg = if dark_mode {
                [20, 20, 20, 255]
            } else {
                // BGRA of warm brownish Mondstadt parchment background #ECE6DA
                [0xDA, 0xE6, 0xEC, 0xFF]
            };
            let w = size.width as usize;
            let h = size.height as usize;
            let expected = w
                .checked_mul(h)
                .ok_or_else(|| "Window dimensions overflow".to_owned())?;
            if pixels.len() < expected {
                return Err("Surface buffer smaller than window dimensions".to_owned());
            }
            if resized || zoom_changed || self.last_dark_mode != Some(dark_mode) {
                pixels.fill(bg);
            } else {
                for y in 0..h.min(2) {
                    pixels[y * w..(y + 1) * w].fill(bg);
                }
                for y in h.saturating_sub(2)..h {
                    pixels[y * w..(y + 1) * w].fill(bg);
                }
                for y in 0..h {
                    let row = y * w;
                    pixels[row..row + w.min(2)].fill(bg);
                    pixels[row + w.saturating_sub(2)..row + w].fill(bg);
                }
            }
            self.last_dark_mode = Some(dark_mode);
            self.painter.render(
                &mut BufferMutRef::new(pixels, w, h),
                &primitives,
                &out.textures_delta,
                out.pixels_per_point,
            );
            for action in actions {
                if let egui_winit::ActionRequested::Screenshot(user_data) = action {
                    let rgb: Vec<u8> = pixels.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
                    self.events.push(egui::Event::Screenshot {
                        viewport_id: ViewportId::ROOT,
                        user_data,
                        image: Arc::new(egui::ColorImage::from_rgb(
                            [size.width as usize, size.height as usize],
                            &rgb,
                        )),
                    });
                    repaint_delay = Duration::ZERO;
                }
            }
            #[cfg(windows)]
            if self.damage_tracked {
                let _ = take_damage(size.width, size.height);
            }
            buffer.present().map_err(|e| e.to_string())?;
            self.painted_size = Some((size.width, size.height));
            self.last_frame_hash = Some(frame_hash);
        }
        if repaint_delay == Duration::ZERO {
            #[cfg(windows)]
            {
                self.needs_paint = true;
                self.due = None;
                self.vsync.arm();
            }
            #[cfg(not(windows))]
            self.schedule(started + self.frame_interval);
        } else if repaint_delay < Duration::MAX {
            self.schedule(Instant::now() + repaint_delay);
        }
        if self.smoke.is_some() {
            self.paint_ms.push(started.elapsed().as_secs_f64() * 1000.);
        }
        Ok(())
    }
}

/// egui eases every notched wheel step over ~0.1–0.3 s, which on a CPU renderer means
/// several full-window redraws per notch and a scroll that lands late. egui applies
/// small point deltas (< 8 pt) at once, so each notch is passed on as small steps that
/// all arrive in this same frame. Ctrl/Cmd+wheel (zoom) is left untouched.
fn instant_wheel_events(events: Vec<egui::Event>, ctx: &egui::Context) -> Vec<egui::Event> {
    const STEP: f32 = 7.5;
    let line = ctx.options(|o| o.input_options.line_scroll_speed);
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        let egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            modifiers,
        } = ev
        else {
            out.push(ev);
            continue;
        };
        if modifiers.ctrl || modifiers.command {
            out.push(ev);
            continue;
        }
        let points = delta * 1.45 * line;
        let steps = (points.length() / STEP).ceil().clamp(1., 400.);
        let each = points / steps;
        for _ in 0..steps as usize {
            out.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: each,
                modifiers,
            });
        }
    }
    out
}

#[cfg(windows)]
thread_local! {
    static PAINT_DAMAGE: std::cell::Cell<Option<[i32; 4]>> = const { std::cell::Cell::new(None) };
}

#[cfg(windows)]
unsafe extern "system" fn track_damage(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    w: usize,
    l: isize,
    id: usize,
    _data: usize,
) -> isize {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::GetUpdateRect,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass},
            WindowsAndMessaging::{WM_NCDESTROY, WM_PAINT},
        },
    };
    // Capture before winit validates WM_PAINT, including paints it defers during
    // native move/resize loops. No app pointers, allocations, or timers retained.
    unsafe {
        if message == WM_PAINT {
            let mut r = RECT::default();
            if GetUpdateRect(hwnd, &mut r, 0) != 0 {
                PAINT_DAMAGE.with(|pending| {
                    pending.set(Some(merge_damage(
                        pending.get(),
                        [r.left, r.top, r.right, r.bottom],
                    )))
                });
            }
        } else if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(track_damage), id);
            PAINT_DAMAGE.with(|pending| pending.set(None));
        }
        DefSubclassProc(hwnd, message, w, l)
    }
}

#[cfg(windows)]
fn take_damage(width: u32, height: u32) -> Option<softbuffer::Rect> {
    PAINT_DAMAGE.with(|pending| clipped_damage(pending.take()?, width, height))
}

#[cfg(any(windows, test))]
fn merge_damage(previous: Option<[i32; 4]>, next: [i32; 4]) -> [i32; 4] {
    previous.map_or(next, |p| {
        [
            p[0].min(next[0]),
            p[1].min(next[1]),
            p[2].max(next[2]),
            p[3].max(next[3]),
        ]
    })
}

#[cfg(any(windows, test))]
fn clipped_damage(rect: [i32; 4], width: u32, height: u32) -> Option<softbuffer::Rect> {
    let left = i64::from(rect[0]).clamp(0, i64::from(width));
    let top = i64::from(rect[1]).clamp(0, i64::from(height));
    let right = i64::from(rect[2]).clamp(left, i64::from(width));
    let bottom = i64::from(rect[3]).clamp(top, i64::from(height));
    Some(softbuffer::Rect {
        x: left as u32,
        y: top as u32,
        width: NonZeroU32::new((right - left) as u32)?,
        height: NonZeroU32::new((bottom - top) as u32)?,
    })
}

impl ApplicationHandler<Wake> for Runner {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let result = (|| -> Result<(), String> {
            let window = Arc::new(
                egui_winit::create_window(&self.ctx, el, &self.viewport)
                    .map_err(|e| e.to_string())?,
            );
            self.frame_interval = monitor_frame_interval(&window);
            let hwnd = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get() as usize),
                _ => None,
            };
            #[cfg(windows)]
            if let Some(hwnd) = hwnd {
                // Fall back to the original full cached present if registration fails.
                self.damage_tracked = unsafe {
                    windows_sys::Win32::UI::Shell::SetWindowSubclass(
                        hwnd as _,
                        Some(track_damage),
                        0x414e5054,
                        0,
                    ) != 0
                };
                use windows_sys::Win32::Graphics::Dwm::{
                    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
                };
                let preference = DWMWCP_ROUND;
                // This is the window just created by this UI thread; DWM copies the value.
                unsafe {
                    DwmSetWindowAttribute(
                        hwnd as _,
                        DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                        (&preference as *const i32).cast(),
                        std::mem::size_of_val(&preference) as u32,
                    );
                }
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
                    LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW,
                    WM_SETICON,
                };
                unsafe {
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let res_id = std::ptr::without_provenance::<u16>(1);
                    let big = LoadImageW(
                        hinst,
                        res_id,
                        IMAGE_ICON,
                        GetSystemMetrics(SM_CXICON),
                        GetSystemMetrics(SM_CYICON),
                        LR_DEFAULTCOLOR | LR_SHARED,
                    );
                    if !big.is_null() {
                        SendMessageW(hwnd as _, WM_SETICON, ICON_BIG as usize, big as isize);
                    }
                    let small = LoadImageW(
                        hinst,
                        res_id,
                        IMAGE_ICON,
                        GetSystemMetrics(SM_CXSMICON),
                        GetSystemMetrics(SM_CYSMICON),
                        LR_DEFAULTCOLOR | LR_SHARED,
                    );
                    if !small.is_null() {
                        SendMessageW(hwnd as _, WM_SETICON, ICON_SMALL as usize, small as isize);
                    }
                }
            }
            let buffer_context =
                softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
            let surface = softbuffer::Surface::new(&buffer_context, window.clone())
                .map_err(|e| e.to_string())?;
            let input = egui_winit::State::new(
                self.ctx.clone(),
                ViewportId::ROOT,
                &window,
                Some(window.scale_factor() as f32),
                None,
                None,
            );
            let mut app = App::initialize_core(
                &self.ctx,
                self.smoke.clone(),
                self.selection.is_none(),
                hwnd,
            );
            if let Some(dir) = &self.smoke {
                let _ = std::fs::write(
                    dir.join("graphics.json"),
                    r#"{"adapter":"Native pixel buffer","backend":"CPU rasterizer","type":"Cpu"}"#,
                );
            }
            if let Some(selection) = self.selection.take() {
                app.request_selection(selection, &self.ctx);
            }
            self.app = Some(app);
            self.input = Some(input);
            self.surface = Some(surface);
            self.buffer_context = Some(buffer_context);
            window.request_redraw();
            self.window = Some(window);
            Ok(())
        })();
        if let Err(e) = result {
            self.error = Some(e);
            el.exit();
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, event: Wake) {
        if event.vsync {
            if self.needs_paint {
                self.due = None;
                if let Err(e) = self.paint(el, false) {
                    self.error = Some(e);
                    el.exit();
                }
            }
            return;
        }
        self.schedule(event.when);
        self.paint_if_due(el);
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        if window.id() != id {
            return;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            self.due = None;
            if let Err(e) = self.paint(el, true) {
                self.error = Some(e);
                el.exit();
            }
            return;
        }
        if matches!(event, WindowEvent::CloseRequested) {
            self.close_requested = true;
        }
        // Moving the existing surface does not change a single client-area pixel.
        // Still refresh monitor cadence in case the window moved to another display.
        if matches!(event, WindowEvent::Moved(_)) {
            self.frame_interval = monitor_frame_interval(window);
            return;
        }
        if matches!(
            event,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
        ) {
            self.frame_interval = monitor_frame_interval(window);
        }
        let response = self.input.as_mut().unwrap().on_window_event(window, &event);
        if response.repaint || self.close_requested {
            let now = Instant::now();
            let due_now = self
                .last_frame_start
                .is_none_or(|start| now.duration_since(start) >= self.frame_interval);
            if due_now || self.close_requested {
                self.needs_paint = true;
                self.due = None;
                if let Err(e) = self.paint(el, false) {
                    self.error = Some(e);
                    el.exit();
                }
            } else {
                #[cfg(windows)]
                {
                    self.needs_paint = true;
                    self.due = None;
                    self.vsync.arm();
                }
                #[cfg(not(windows))]
                self.schedule(now);
            }
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.paint_if_due(el);
        if let Some(due) = self.due {
            el.set_control_flow(ControlFlow::WaitUntil(due));
        } else {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        if let Some(app) = &mut self.app {
            app.save_settings();
        }
        if let Some(dir) = &self.smoke {
            self.paint_ms.sort_by(f64::total_cmp);
            let n = self.paint_ms.len();
            if n > 0 {
                let _ = std::fs::write(
                    dir.join("drawing.json"),
                    serde_json::json!({
                        "frames": n,
                        "mean_full_frame_ms": self.paint_ms.iter().sum::<f64>() / n as f64,
                        "p95_full_frame_ms": self.paint_ms[(n - 1) * 95 / 100],
                        "max_full_frame_ms": self.paint_ms[n - 1]
                    })
                    .to_string(),
                );
            }
        }
    }
}
pub fn run(
    viewport: egui::ViewportBuilder,
    smoke: Option<PathBuf>,
    selection: Option<StartupSelection>,
) -> eframe::Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event()
        .build()
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    let proxy = event_loop.create_proxy();
    #[cfg(windows)]
    let vsync = VsyncPacer::start(event_loop.create_proxy());
    let in_run = Arc::new(AtomicBool::new(false));
    let in_run_cb = Arc::clone(&in_run);
    let ctx = Context::default();
    ctx.set_request_repaint_callback(move |r| {
        if in_run_cb.load(Ordering::Acquire) {
            return;
        }
        let _ = proxy.send_event(Wake {
            when: Instant::now() + r.delay,
            vsync: false,
        });
    });
    let mut runner = Runner {
        surface: None,
        buffer_context: None,
        input: None,
        window: None,
        ctx,
        in_run,
        // Direct rendering avoids per-frame multi-MB cached primitive allocations and
        // triple-pass full-screen alpha blending during scrolling and animations.
        painter: EguiSoftwareRender::new(ColorFieldOrder::Bgra).with_caching(false),
        app: None,
        viewport,
        smoke,
        selection,
        due: None,
        last_frame_start: None,
        frame_interval: frame_interval_from_mhz(None),
        needs_paint: true,
        painted_size: None,
        last_frame_hash: None,
        last_dark_mode: None,
        #[cfg(windows)]
        vsync,
        #[cfg(windows)]
        damage_tracked: false,
        #[cfg(target_os = "linux")]
        drag_after_restore: false,
        events: Vec::new(),
        close_requested: false,
        error: None,
        paint_ms: Vec::new(),
    };
    event_loop
        .run_app(&mut runner)
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    if let Some(e) = runner.error {
        return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
            e,
        ))));
    }
    Ok(())
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    #[test]
    fn damage_copies_only_the_invalid_visible_pixels() {
        let r = clipped_damage([-5, -2, 40, 30], 100, 80).unwrap();
        assert_eq!((r.x, r.y, r.width.get(), r.height.get()), (0, 0, 40, 30));
        let r = clipped_damage([90, 70, 150, 150], 100, 80).unwrap();
        assert_eq!((r.x, r.y, r.width.get(), r.height.get()), (90, 70, 10, 10));
        assert!(clipped_damage([100, 0, 120, 10], 100, 80).is_none());
        assert!(clipped_damage([40, 20, 10, 5], 100, 80).is_none());
    }

    #[test]
    fn deferred_paint_regions_are_merged_without_losing_exposed_pixels() {
        let first = merge_damage(None, [10, 20, 30, 40]);
        let union = merge_damage(Some(first), [60, 5, 80, 15]);
        assert_eq!(union, [10, 5, 80, 40]);
        let damage = clipped_damage(union, 100, 80).unwrap();
        assert_eq!(
            (damage.x, damage.y, damage.width.get(), damage.height.get()),
            (10, 5, 70, 35)
        );
    }

    #[test]
    fn frame_pacing_tracks_monitor_refresh_from_frame_start() {
        assert_eq!(
            frame_interval_from_mhz(None),
            Duration::from_nanos(16_666_666)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(100_000)),
            Duration::from_millis(10)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(144_000)),
            Duration::from_nanos(6_944_444)
        );
        // Clamp extreme or bogus refresh rates cleanly.
        assert_eq!(
            frame_interval_from_mhz(Some(1_000)),
            Duration::from_nanos(33_333_333)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(999_000)),
            Duration::from_nanos(4_166_666)
        );

        let start = Instant::now();
        let interval = Duration::from_millis(10);
        // An immediate repaint requested 3ms into a frame schedules at start + 10ms, not end + 16ms.
        assert_eq!(
            next_due(
                start + Duration::from_millis(3),
                Some(start),
                interval,
                None
            ),
            start + interval
        );
        // A later timer keeps its requested deadline.
        let later = start + Duration::from_millis(280);
        assert_eq!(next_due(later, Some(start), interval, None), later);
        // An earlier wakeup preempts a pending delayed timer.
        assert_eq!(
            next_due(
                start + Duration::from_millis(5),
                Some(start),
                interval,
                Some(later)
            ),
            start + interval
        );
    }
}
