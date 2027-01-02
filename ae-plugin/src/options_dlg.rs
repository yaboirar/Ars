//! Native Win32 dark-titlebar modal Format Options dialog for After Effects Render Queue
//! (`Ars Video`). Matches After Effects CC / 2020–2026 Effect-Controls aesthetics (`#232323`
//! surface, `#2D8CEB` AE blue scrub values & segmented controls, Segoe UI typography).
use crate::aeio_out::{
    AUD_PCM, ArsOutputOptions, CODEC_AV1, CODEC_H265, CODEC_PRORES_422, CODEC_PRORES_4444,
    CODEC_VP9, CONT_GIF, CONT_MKV, CONT_MOV, CONT_MP4, CONT_WEBM, ENC_AUTO_GPU, ENC_CPU,
    HwEncoders, PIX_8BIT_420, PIX_8BIT_444, PIX_10BIT_420, RATE_BITRATE, RATE_CRF, RATE_TARGET_MB,
    cached_hw_encoders,
};
use crate::panel_win::{DibBackbuffer, window_dpi_scale};
use ars::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, Event, FontId, Id, Key,
    Layout, Modifiers, PointerButton, Pos2, RawInput, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, Vec2, ViewportId,
};
use ars::egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Instant;

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

pub fn is_dialog_open() -> bool {
    DIALOG_OPEN.load(Ordering::Acquire)
}

struct DialogOpenGuard;
impl Drop for DialogOpenGuard {
    fn drop(&mut self) {
        DIALOG_OPEN.store(false, Ordering::Release);
    }
}
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, IDC_ARROW, IDC_HAND,
    IDC_IBEAM, IDC_SIZEWE, IsWindow, LoadCursorW, MSG, PostMessageW, RegisterClassW, SM_CXSCREEN,
    SM_CYSCREEN, SW_SHOW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NULL, WM_PAINT, WM_SETCURSOR, WNDCLASSW,
    WS_CAPTION, WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_OVERLAPPED, WS_SYSMENU,
};

// Authentic After Effects CC / 2020–2026 Dark + Figma Tonal Palette
const BG: Color32 = Color32::from_rgb(0x23, 0x23, 0x23);
const BG_TOP: Color32 = Color32::from_rgb(0x1C, 0x1C, 0x1C);
const CARD: Color32 = Color32::from_rgb(0x2B, 0x2B, 0x2B);
const CHIP: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1E);
const TRACK_WELL: Color32 = Color32::from_rgb(0x1B, 0x1B, 0x1B);
const FIELD: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
const HOVER: Color32 = Color32::from_rgb(0x32, 0x32, 0x32);
const HAIRLINE: Color32 = Color32::from_rgb(0x2E, 0x2E, 0x2E);
const BORDER: Color32 = Color32::from_rgb(0x3A, 0x3A, 0x3A);
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEC, 0xEC);
const MUTED: Color32 = Color32::from_rgb(0x8A, 0x8A, 0x8A);
const AE_BLUE: Color32 = Color32::from_rgb(0x2D, 0x8C, 0xEB);
const AE_BLUE_HOV: Color32 = Color32::from_rgb(0x46, 0x9E, 0xF5);

const DLG_CLASS: &[u16] = &[
    b'A' as u16,
    b'r' as u16,
    b's' as u16,
    b'A' as u16,
    b'e' as u16,
    b'O' as u16,
    b'p' as u16,
    b't' as u16,
    b'D' as u16,
    b'l' as u16,
    b'g' as u16,
    0,
];
static REG_DLG: Once = Once::new();

/// Enables native Windows 10/11 dark titlebar via `dwmapi.dll!DwmSetWindowAttribute` (cached once).
unsafe fn enable_dark_titlebar(hwnd: HWND) {
    type DwmSetAttr = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
    static DWM_FN: OnceLock<Option<DwmSetAttr>> = OnceLock::new();
    let func = DWM_FN.get_or_init(|| unsafe {
        let dll: Vec<u16> = "dwmapi.dll\0".encode_utf16().collect();
        let h = LoadLibraryW(dll.as_ptr());
        if h.is_null() {
            return None;
        }
        GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr().cast())
            .map(|p| std::mem::transmute::<_, DwmSetAttr>(p))
    });
    if let Some(f) = func {
        let val: i32 = 1;
        // 20 = Windows 10 20H1+/Win11 DWMWA_USE_IMMERSIVE_DARK_MODE; 19 = older Win10 1903
        let _ = unsafe { f(hwnd, 20, (&val as *const i32).cast(), 4) };
        let _ = unsafe { f(hwnd, 19, (&val as *const i32).cast(), 4) };
    }
}

struct DlgState {
    hwnd: HWND,
    owner: HWND,
    ctx: Context,
    software: EguiSoftwareRender,
    dib: DibBackbuffer,
    dpi: f32,
    started: Instant,
    events: Vec<Event>,
    opts: ArsOutputOptions,
    hw: Option<HwEncoders>,
    cursor: CursorIcon,
    result: Option<ArsOutputOptions>,
    done: bool,
}

impl DlgState {
    /// Re-enables the owner window BEFORE destroying this dialog so Windows always returns
    /// focus to After Effects cleanly instead of activating a random background window.
    fn close_dialog(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        unsafe {
            if !self.owner.is_null() && IsWindow(self.owner) != 0 {
                EnableWindow(self.owner, 1);
                SetForegroundWindow(self.owner);
            }
            if !self.hwnd.is_null() && IsWindow(self.hwnd) != 0 {
                DestroyWindow(self.hwnd);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DlgAction {
    None,
    Ok,
    Cancel,
}

pub(crate) fn apply_dlg_visuals(ctx: &Context) {
    let mut s = (*ctx.style()).clone();
    s.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(10.0, egui::FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(11.0, egui::FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(11.0, egui::FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(11.0, egui::FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::new(12.5, egui::FontFamily::Proportional),
    );

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = Color32::from_rgb(0x27, 0x27, 0x27);
    v.window_corner_radius = CornerRadius::same(4);
    v.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x3C, 0x3C, 0x3C));
    v.extreme_bg_color = FIELD;
    v.faint_bg_color = HOVER;
    v.widgets.noninteractive.bg_fill = BG;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(3);
    v.widgets.inactive.bg_fill = CHIP;
    v.widgets.inactive.weak_bg_fill = CARD;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.corner_radius = CornerRadius::same(3);
    v.widgets.hovered.bg_fill = HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x4A, 0x4A, 0x4A));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.corner_radius = CornerRadius::same(3);
    v.widgets.active.bg_fill = Color32::from_rgb(0x38, 0x38, 0x38);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, AE_BLUE);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.active.corner_radius = CornerRadius::same(3);
    v.selection.bg_fill = Color32::from_rgb(0x1E, 0x45, 0x6E);
    v.selection.stroke = Stroke::new(1.0_f32, AE_BLUE);
    s.visuals = v;
    ctx.set_style(s);
}

pub(crate) fn render_output_options_ui(
    ctx: &Context,
    opts: &mut ArsOutputOptions,
    hw: Option<HwEncoders>,
) -> DlgAction {
    let mut action = DlgAction::None;

    // Top container selector bar (clean 1-row AE-style tab strip)
    egui::TopBottomPanel::top("ars_out_cont_bar")
        .exact_height(30.0)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(BG_TOP))
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            const CONTS: [(u8, &str); 5] = [
                (CONT_MP4, "MP4"),
                (CONT_WEBM, "WebM"),
                (CONT_MKV, "MKV"),
                (CONT_MOV, "MOV"),
                (CONT_GIF, "GIF"),
            ];
            let tw = rect.width() / CONTS.len() as f32;
            for (i, (cid, lbl)) in CONTS.iter().enumerate() {
                let r = Rect::from_min_size(
                    Pos2::new(rect.left() + i as f32 * tw, rect.top()),
                    Vec2::new(tw, rect.height()),
                );
                let resp = ui.interact(r, Id::new(("out_c", i)), Sense::click());
                let active = opts.container == *cid;
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if active {
                    ui.painter().rect_filled(r, 0.0, BG);
                    ui.painter().line_segment(
                        [
                            Pos2::new(r.left(), r.top() + 1.0),
                            Pos2::new(r.right(), r.top() + 1.0),
                        ],
                        Stroke::new(2.0_f32, AE_BLUE),
                    );
                } else if resp.hovered() {
                    ui.painter()
                        .rect_filled(r, 0.0, Color32::from_rgb(0x24, 0x24, 0x24));
                }
                let col = if active {
                    TEXT
                } else if resp.hovered() {
                    Color32::from_rgb(0xBA, 0xBA, 0xBA)
                } else {
                    MUTED
                };
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    *lbl,
                    FontId::proportional(11.5),
                    col,
                );
                if resp.clicked() && opts.container != *cid {
                    opts.container = *cid;
                    *opts = opts.sanitized();
                }
            }
            let by = rect.bottom() - 0.5;
            ui.painter().line_segment(
                [Pos2::new(rect.left(), by), Pos2::new(rect.right(), by)],
                Stroke::new(1.0_f32, HAIRLINE),
            );
        });

    // Clean single-row footer bar (Reset defaults on left, Cancel + OK on right — zero redundant summary dump)
    egui::TopBottomPanel::bottom("ars_out_footer")
        .exact_height(42.0)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(BG_TOP))
        .show(ctx, |ui| {
            let r = ui.max_rect();
            ui.painter().line_segment(
                [
                    Pos2::new(r.left(), r.top() + 0.5),
                    Pos2::new(r.right(), r.top() + 0.5),
                ],
                Stroke::new(1.0_f32, HAIRLINE),
            );
            let inner = Rect::from_min_max(
                Pos2::new(r.left() + 12.0, r.top()),
                Pos2::new(r.right() - 12.0, r.bottom()),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            if ghost_link(&mut child, "Reset defaults", MUTED) {
                *opts = ArsOutputOptions::default();
            }
            child.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if accent_btn(ui, "OK", 72.0) || ctx.input(|i| i.key_pressed(Key::Enter)) {
                    action = DlgAction::Ok;
                }
                if quiet_btn(ui, "Cancel", false, 72.0) || ctx.input(|i| i.key_pressed(Key::Escape))
                {
                    action = DlgAction::Cancel;
                }
            });
        });

    // Main flat inspector body (hairline sections, crisp 2-3px inputs, zero pill clutter)
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(BG).inner_margin(egui::Margin {
            left: 14,
            right: 14,
            top: 10,
            bottom: 10,
        }))
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

            if opts.container == CONT_GIF {
                section_label(ui, "ANIMATED GIF");
                prop_row(ui, "Palette", |ui| {
                    let full_w = ui.available_width();
                    if let Some(q) = seg_row(
                        ui,
                        "gif_q",
                        &[
                            (0u8, "High (256c)"),
                            (1, "Balanced"),
                            (2, "Compact (15fps)"),
                        ],
                        opts.crf.min(2),
                        full_w,
                    ) {
                        opts.crf = q;
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "2-pass adaptive palettegen + Sierra/Bayer dithering. Loops infinitely.",
                    )
                    .size(10.5)
                    .color(MUTED),
                );
                return;
            }

            // ── VIDEO SECTION ──
            section_label(ui, "VIDEO");
            let valid_codecs = ArsOutputOptions::valid_codecs_for(opts.container);
            let codec_name = |c: u8| match c {
                CODEC_PRORES_422 => "ProRes 422 HQ",
                CODEC_PRORES_4444 => "ProRes 4444 (Alpha)",
                other => ArsOutputOptions::codec_label(other),
            };
            prop_row(ui, "Codec", |ui| {
                if valid_codecs.len() <= 1 {
                    ui.label(RichText::new(codec_name(opts.codec)).size(11.0).color(TEXT));
                } else {
                    let w_ctrl = ui.available_width();
                    ae_combo(ui, "out_codec", w_ctrl, codec_name(opts.codec), |ui| {
                        for &c in valid_codecs {
                            if ui
                                .selectable_label(
                                    opts.codec == c,
                                    RichText::new(codec_name(c)).size(11.0),
                                )
                                .clicked()
                            {
                                opts.codec = c;
                                *opts = opts.sanitized();
                            }
                        }
                    });
                }
            });

            if opts.supports_gpu() {
                let badge = opts.resolved_encoder_badge(hw);
                let is_hw = matches!(badge, "NVENC" | "QSV" | "AMF" | "GPU");
                prop_row(ui, "Encoder", |ui| {
                    if let Some(m) = seg_row(
                        ui,
                        "out_enc",
                        &[(ENC_AUTO_GPU, "GPU"), (ENC_CPU, "CPU")],
                        opts.encoder_mode,
                        116.0,
                    ) {
                        opts.encoder_mode = m;
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new(badge).size(10.5).color(if is_hw {
                        AE_BLUE_HOV
                    } else {
                        MUTED
                    }));
                });
            }

            if !opts.is_prores() {
                prop_row(ui, "Rate Control", |ui| {
                    let w_ctrl = ui.available_width();
                    if let Some(rm) = seg_row(
                        ui,
                        "out_rm",
                        &[
                            (RATE_CRF, "Quality"),
                            (RATE_BITRATE, "Bitrate"),
                            (RATE_TARGET_MB, "Target Size"),
                        ],
                        opts.rate_mode,
                        w_ctrl,
                    ) {
                        opts.rate_mode = rm;
                    }
                });

                match opts.rate_mode {
                    RATE_CRF => {
                        let (hi, mid, sm) = match opts.codec {
                            CODEC_AV1 => (24u8, 30u8, 36u8),
                            CODEC_VP9 => (22u8, 29u8, 36u8),
                            CODEC_H265 => (20u8, 24u8, 29u8),
                            _ => (18u8, 22u8, 27u8),
                        };
                        prop_row(ui, "Quality (CQ)", |ui| {
                            ae_scrub_u8(ui, &mut opts.crf, 0..=51, "");
                            ui.add_space(8.0);
                            for (i, (val, lbl)) in [(hi, "High"), (mid, "Balanced"), (sm, "Small")]
                                .iter()
                                .enumerate()
                            {
                                if i > 0 {
                                    ui.label(
                                        RichText::new("·")
                                            .size(10.5)
                                            .color(Color32::from_rgb(0x55, 0x55, 0x55)),
                                    );
                                }
                                if preset_link(ui, lbl, opts.crf == *val) {
                                    opts.crf = *val;
                                }
                            }
                        });
                    }
                    RATE_BITRATE => {
                        prop_row(ui, "Bitrate", |ui| {
                            ae_scrub_f32(ui, &mut opts.bitrate_mbps, 1.0..=400.0, " Mbps");
                            ui.add_space(8.0);
                            for (i, (val, lbl)) in [(8.0f32, "8M"), (20.0, "20M"), (50.0, "50M")]
                                .iter()
                                .enumerate()
                            {
                                if i > 0 {
                                    ui.label(
                                        RichText::new("·")
                                            .size(10.5)
                                            .color(Color32::from_rgb(0x55, 0x55, 0x55)),
                                    );
                                }
                                if preset_link(ui, lbl, (opts.bitrate_mbps - *val).abs() < 0.5) {
                                    opts.bitrate_mbps = *val;
                                }
                            }
                        });
                    }
                    _ => {
                        prop_row(ui, "Target Size", |ui| {
                            ae_scrub_f32(ui, &mut opts.target_mb, 1.0..=16_384.0, " MB");
                            ui.add_space(8.0);
                            for (i, (val, lbl)) in [
                                (10.0f32, "10M"),
                                (25.0, "25M"),
                                (50.0, "50M"),
                                (100.0, "100M"),
                            ]
                            .iter()
                            .enumerate()
                            {
                                if i > 0 {
                                    ui.label(
                                        RichText::new("·")
                                            .size(10.5)
                                            .color(Color32::from_rgb(0x55, 0x55, 0x55)),
                                    );
                                }
                                if preset_link(ui, lbl, (opts.target_mb - *val).abs() < 0.5) {
                                    opts.target_mb = *val;
                                }
                            }
                        });
                    }
                }

                let pf_label = |pf: u8| match pf {
                    PIX_10BIT_420 => "10-bit 4:2:0",
                    PIX_8BIT_444 => "8-bit 4:4:4",
                    _ => "8-bit 4:2:0",
                };
                prop_row(ui, "Color", |ui| {
                    let w_ctrl = ui.available_width();
                    ae_combo(ui, "out_pf", w_ctrl, pf_label(opts.pix_fmt), |ui| {
                        for pf in [PIX_8BIT_420, PIX_10BIT_420, PIX_8BIT_444] {
                            if ui
                                .selectable_label(
                                    opts.pix_fmt == pf,
                                    RichText::new(pf_label(pf)).size(11.0),
                                )
                                .clicked()
                            {
                                opts.pix_fmt = pf;
                            }
                        }
                    });
                });
            } else {
                prop_row(ui, "Color", |ui| {
                    let txt = if opts.codec == CODEC_PRORES_4444 {
                        "12-bit YUVA 4:4:4:4 (Straight Alpha · BT.709)"
                    } else {
                        "10-bit YUV 4:2:2 HQ (BT.709)"
                    };
                    ui.label(RichText::new(txt).size(11.0).color(AE_BLUE_HOV));
                });
            }

            if matches!(opts.container, CONT_MP4 | CONT_MOV) {
                prop_row(ui, "Faststart", |ui| {
                    let mut fs = opts.faststart != 0;
                    if ae_checkbox(ui, &mut fs, "Optimize for web streaming") {
                        opts.faststart = if fs { 1 } else { 0 };
                    }
                });
            }

            ui.add_space(4.0);
            hairline(ui);
            ui.add_space(2.0);

            // ── AUDIO SECTION ──
            section_label(ui, "AUDIO");
            let valid_aud = ArsOutputOptions::valid_audio_for(opts.container);
            prop_row(ui, "Format", |ui| {
                if valid_aud.len() <= 1 {
                    ui.label(
                        RichText::new(ArsOutputOptions::audio_codec_label(opts.audio_codec))
                            .size(11.0)
                            .color(TEXT),
                    );
                } else {
                    ae_combo(
                        ui,
                        "out_ac",
                        88.0,
                        ArsOutputOptions::audio_codec_label(opts.audio_codec),
                        |ui| {
                            for &ac in valid_aud {
                                if ui
                                    .selectable_label(
                                        opts.audio_codec == ac,
                                        RichText::new(ArsOutputOptions::audio_codec_label(ac))
                                            .size(11.0),
                                    )
                                    .clicked()
                                {
                                    opts.audio_codec = ac;
                                }
                            }
                        },
                    );
                }
                ui.add_space(8.0);
                if opts.audio_codec != AUD_PCM {
                    let cur_kb = format!("{} kbps", opts.audio_kbps);
                    ae_combo(ui, "out_akb", 98.0, &cur_kb, |ui| {
                        for kb in [128u16, 192, 256, 320] {
                            let lbl = format!("{kb} kbps");
                            if ui
                                .selectable_label(
                                    opts.audio_kbps == kb,
                                    RichText::new(lbl).size(11.0),
                                )
                                .clicked()
                            {
                                opts.audio_kbps = kb;
                            }
                        }
                    });
                } else {
                    ui.label(RichText::new("24-bit Lossless").size(10.5).color(MUTED));
                }
            });
        });

    action
}

fn section_label(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(9.5)
            .color(Color32::from_rgb(0x76, 0x76, 0x76)),
    );
}

fn hairline(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(r.left(), r.center().y),
            Pos2::new(r.right(), r.center().y),
        ],
        Stroke::new(1.0_f32, HAIRLINE),
    );
}

/// Consistent 2-column Figma inspector row: fixed left label column (`92px`), controls aligned on
/// a single shared left axis so rows never stair-step.
fn prop_row(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui)) {
    const LABEL_W: f32 = 92.0;
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 25.0), Sense::hover());
    ui.painter().text(
        Pos2::new(r.left(), r.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.0),
        MUTED,
    );
    let ctrl_r = Rect::from_min_max(Pos2::new(r.left() + LABEL_W, r.top()), r.max);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(ctrl_r)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 4.0;
    content(&mut child);
}

fn ae_combo(ui: &mut Ui, id: &str, width: f32, selected: &str, add_contents: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 24.0;
        ui.spacing_mut().button_padding = Vec2::new(8.0, 4.0);
        ui.visuals_mut().widgets.inactive.bg_fill = TRACK_WELL;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = TRACK_WELL;
        ui.visuals_mut().widgets.inactive.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(0x32, 0x32, 0x32));
        ui.visuals_mut().widgets.hovered.bg_fill = Color32::from_rgb(0x24, 0x24, 0x24);
        ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::from_rgb(0x24, 0x24, 0x24);
        ui.visuals_mut().widgets.hovered.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(0x4A, 0x4A, 0x4A));
        ui.visuals_mut().widgets.open.bg_fill = Color32::from_rgb(0x24, 0x24, 0x24);
        ui.visuals_mut().widgets.open.weak_bg_fill = Color32::from_rgb(0x24, 0x24, 0x24);
        ui.visuals_mut().widgets.open.bg_stroke = Stroke::new(1.0_f32, AE_BLUE);
        ui.visuals_mut().widgets.inactive.corner_radius = CornerRadius::same(2);
        ui.visuals_mut().widgets.hovered.corner_radius = CornerRadius::same(2);
        ui.visuals_mut().widgets.open.corner_radius = CornerRadius::same(2);
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .selected_text(RichText::new(selected).size(11.0).color(TEXT))
            .show_ui(ui, |ui| {
                ui.set_min_width(width);
                add_contents(ui);
            });
    });
}

fn ae_checkbox(ui: &mut Ui, checked: &mut bool, label: &str) -> bool {
    let font = FontId::proportional(11.0);
    let tw = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
        .size()
        .x;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(14.0 + 7.0 + tw, 20.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *checked = !*checked;
    }
    let cb = Rect::from_center_size(
        Pos2::new(r.left() + 6.5, r.center().y),
        Vec2::new(13.0, 13.0),
    );
    if *checked {
        ui.painter().rect_filled(cb, CornerRadius::same(2), AE_BLUE);
        let p1 = Pos2::new(cb.left() + 3.0, cb.center().y + 0.2);
        let p2 = Pos2::new(cb.center().x - 0.8, cb.bottom() - 3.2);
        let p3 = Pos2::new(cb.right() - 2.6, cb.top() + 3.2);
        let chk = Stroke::new(1.5_f32, Color32::WHITE);
        ui.painter().line_segment([p1, p2], chk);
        ui.painter().line_segment([p2, p3], chk);
    } else {
        ui.painter().rect(
            cb,
            CornerRadius::same(2),
            FIELD,
            Stroke::new(
                1.0_f32,
                if resp.hovered() {
                    Color32::from_rgb(0x52, 0x52, 0x52)
                } else {
                    BORDER
                },
            ),
            StrokeKind::Inside,
        );
    }
    ui.painter().text(
        Pos2::new(cb.right() + 7.0, r.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        if *checked || resp.hovered() {
            TEXT
        } else {
            MUTED
        },
    );
    resp.clicked()
}

fn seg_row<T: Copy + PartialEq>(
    ui: &mut Ui,
    salt: &str,
    items: &[(T, &str)],
    current: T,
    total_w: f32,
) -> Option<T> {
    let mut out = None;
    let n = items.len().max(1) as f32;
    let font = FontId::proportional(10.5);
    let (r, _) = ui.allocate_exact_size(Vec2::new(total_w, 23.0), Sense::hover());
    ui.painter().rect_filled(r, 3.0, TRACK_WELL);
    let inner = r.shrink(2.0);
    let seg_w = inner.width() / n;
    for (i, (val, lbl)) in items.iter().enumerate() {
        let cr = Rect::from_min_size(
            Pos2::new(inner.left() + seg_w * i as f32, inner.top()),
            Vec2::new(seg_w, inner.height()),
        );
        let resp = ui.interact(cr, Id::new((salt, i)), Sense::click());
        let active = *val == current;
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if active {
            ui.painter()
                .rect_filled(cr, 2.0, Color32::from_rgb(0x3A, 0x3A, 0x3A));
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(cr, 2.0, Color32::from_rgb(0x26, 0x26, 0x26));
        }
        ui.painter().text(
            cr.center(),
            Align2::CENTER_CENTER,
            *lbl,
            font.clone(),
            if active {
                Color32::from_rgb(0xF2, 0xF2, 0xF2)
            } else {
                MUTED
            },
        );
        if resp.clicked() && !active {
            out = Some(*val);
        }
    }
    out
}

fn preset_link(ui: &mut Ui, label: &str, active: bool) -> bool {
    let font = FontId::proportional(10.5);
    let w = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
        .size()
        .x
        + 4.0;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 20.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fg = if active {
        AE_BLUE_HOV
    } else if resp.hovered() {
        TEXT
    } else {
        MUTED
    };
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, label, font, fg);
    resp.clicked()
}

fn ae_scrub_u8(ui: &mut Ui, val: &mut u8, range: std::ops::RangeInclusive<u8>, suffix: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(48.0, 22.0), Sense::hover());
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect(
        rect,
        2.0,
        if hovered {
            Color32::from_rgb(0x27, 0x27, 0x27)
        } else {
            TRACK_WELL
        },
        if hovered {
            Stroke::new(1.0_f32, Color32::from_rgb(0x4A, 0x4A, 0x4A))
        } else {
            Stroke::NONE
        },
        StrokeKind::Inside,
    );
    let mut vui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(4.0, 0.0)))
            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
    );
    vui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(2.0, 0.0);
        ui.spacing_mut().interact_size = Vec2::new(24.0, rect.height());
        ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
        ui.visuals_mut().widgets.inactive.fg_stroke =
            Stroke::new(1.0_f32, if hovered { AE_BLUE_HOV } else { TEXT });
        ui.visuals_mut().widgets.hovered.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.hovered.fg_stroke = Stroke::new(1.0_f32, AE_BLUE_HOV);
        ui.add(
            egui::DragValue::new(val)
                .range(range)
                .suffix(suffix)
                .speed(0.25),
        );
    });
}

fn ae_scrub_f32(ui: &mut Ui, val: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(76.0, 22.0), Sense::hover());
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect(
        rect,
        2.0,
        if hovered {
            Color32::from_rgb(0x27, 0x27, 0x27)
        } else {
            TRACK_WELL
        },
        if hovered {
            Stroke::new(1.0_f32, Color32::from_rgb(0x4A, 0x4A, 0x4A))
        } else {
            Stroke::NONE
        },
        StrokeKind::Inside,
    );
    let mut vui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(4.0, 0.0)))
            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
    );
    vui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(2.0, 0.0);
        ui.spacing_mut().interact_size = Vec2::new(24.0, rect.height());
        ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
        ui.visuals_mut().widgets.inactive.fg_stroke =
            Stroke::new(1.0_f32, if hovered { AE_BLUE_HOV } else { TEXT });
        ui.visuals_mut().widgets.hovered.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.hovered.fg_stroke = Stroke::new(1.0_f32, AE_BLUE_HOV);
        ui.add(
            egui::DragValue::new(val)
                .range(range)
                .suffix(suffix)
                .max_decimals(0)
                .speed(0.5),
        );
    });
}

fn accent_btn(ui: &mut Ui, label: &str, min_w: f32) -> bool {
    let font = FontId::proportional(11.0);
    let w = (ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
        .size()
        .x
        + 20.0)
        .max(min_w);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fill = if resp.hovered() { AE_BLUE_HOV } else { AE_BLUE };
    ui.painter().rect_filled(r, 3.0, fill);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        Color32::WHITE,
    );
    resp.clicked()
}

fn quiet_btn(ui: &mut Ui, label: &str, active: bool, min_w: f32) -> bool {
    let font = FontId::proportional(11.0);
    let w = (ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), TEXT)
        .size()
        .x
        + 16.0)
        .max(min_w);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fill = if active {
        Color32::from_rgb(0x38, 0x38, 0x38)
    } else if resp.hovered() {
        HOVER
    } else {
        CARD
    };
    ui.painter().rect(
        r,
        3.0,
        fill,
        Stroke::new(
            1.0_f32,
            if resp.hovered() {
                Color32::from_rgb(0x4A, 0x4A, 0x4A)
            } else {
                BORDER
            },
        ),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, label, font, TEXT);
    resp.clicked()
}

fn ghost_link(ui: &mut Ui, label: &str, color: Color32) -> bool {
    let font = FontId::proportional(11.0);
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), color);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fg = if resp.hovered() { TEXT } else { color };
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, label, font, fg);
    resp.clicked()
}

impl DlgState {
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

        let logical = Vec2::new(w as f32 / dpi, h as f32 / dpi);
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, logical)),
            time: Some(self.started.elapsed().as_secs_f64()),
            modifiers: cur_mods(),
            events: std::mem::take(&mut self.events),
            focused: true,
            ..Default::default()
        };
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(dpi);

        apply_dlg_visuals(&self.ctx);
        let mut action = DlgAction::None;
        let full = self.ctx.run(raw, |ctx| {
            action = render_output_options_ui(ctx, &mut self.opts, self.hw);
        });
        self.cursor = full.platform_output.cursor_icon;

        match action {
            DlgAction::Ok => {
                self.result = Some(self.opts.sanitized());
                self.close_dialog();
                return;
            }
            DlgAction::Cancel => {
                self.result = None;
                self.close_dialog();
                return;
            }
            DlgAction::None => {}
        }

        if let Some(pixels) = self.dib.ensure(w, h) {
            pixels.fill([BG.b(), BG.g(), BG.r(), 255]);
            let clipped = self.ctx.tessellate(full.shapes, full.pixels_per_point);
            let mut buf = BufferMutRef::new(pixels, w, h);
            self.software.render(
                &mut buf,
                &clipped,
                &full.textures_delta,
                full.pixels_per_point,
            );
        }
        let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        if !hdc.is_null() {
            self.dib.blit_to(hdc);
            unsafe { EndPaint(self.hwnd, &ps) };
        }
    }
}

fn cur_mods() -> Modifiers {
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

unsafe extern "system" fn dlg_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr_val = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr_val == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *(ptr_val as *mut DlgState) };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            st.paint();
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as f32 / st.dpi;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32 / st.dpi;
            st.events.push(Event::PointerMoved(Pos2::new(x, y)));
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_LBUTTONDOWN => {
            unsafe {
                SetFocus(hwnd);
                SetCapture(hwnd);
            }
            let x = (lparam & 0xFFFF) as i16 as f32 / st.dpi;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32 / st.dpi;
            st.events.push(Event::PointerButton {
                pos: Pos2::new(x, y),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: cur_mods(),
            });
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_LBUTTONUP => {
            unsafe { ReleaseCapture() };
            let x = (lparam & 0xFFFF) as i16 as f32 / st.dpi;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32 / st.dpi;
            st.events.push(Event::PointerButton {
                pos: Pos2::new(x, y),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: cur_mods(),
            });
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_KEYDOWN => {
            let k = match wparam as u16 {
                VK_BACK => Some(Key::Backspace),
                VK_DELETE => Some(Key::Delete),
                VK_LEFT => Some(Key::ArrowLeft),
                VK_RIGHT => Some(Key::ArrowRight),
                VK_RETURN => Some(Key::Enter),
                VK_ESCAPE => Some(Key::Escape),
                _ => None,
            };
            if let Some(key) = k {
                st.events.push(Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat: false,
                    modifiers: cur_mods(),
                });
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_CHAR => {
            let ch = wparam as u32;
            if ch >= 0x20
                && ch != 0x7F
                && let Some(c) = char::from_u32(ch)
            {
                st.events.push(Event::Text(c.to_string()));
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_DPICHANGED => {
            st.dpi = window_dpi_scale(hwnd);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) == 1 {
                let id = match st.cursor {
                    CursorIcon::PointingHand => IDC_HAND,
                    CursorIcon::Text => IDC_IBEAM,
                    CursorIcon::ResizeHorizontal | CursorIcon::ResizeColumn => IDC_SIZEWE,
                    _ => IDC_ARROW,
                };
                unsafe {
                    let cur = LoadCursorW(ptr::null_mut(), id);
                    if !cur.is_null() {
                        SetCursor(cur);
                    }
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            st.close_dialog();
            0
        }
        WM_DESTROY => {
            // Never call PostQuitMessage(0) here — it would poison After Effects' host message loop!
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostMessageW(ptr::null_mut(), WM_NULL, 0, 0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn show_output_options_dialog(initial: ArsOutputOptions) -> Option<ArsOutputOptions> {
    REG_DLG.call_once(|| unsafe {
        let mut hmod = ptr::null_mut();
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            show_output_options_dialog as *const u16,
            &mut hmod,
        );
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(dlg_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hmod,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: DLG_CLASS.as_ptr(),
        };
        RegisterClassW(&wc);
    });

    let mut hmod = ptr::null_mut();
    unsafe {
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            show_output_options_dialog as *const u16,
            &mut hmod,
        );
    }
    DIALOG_OPEN.store(true, Ordering::Release);
    let _open_guard = DialogOpenGuard;

    let owner = unsafe { GetActiveWindow() };
    let dpi = window_dpi_scale(owner);
    let w = (432.0 * dpi).round() as i32;
    let h = (384.0 * dpi).round() as i32;
    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = ((sx - w) / 2).max(40);
    let y = ((sy - h) / 2).max(40);
    let title: Vec<u16> = "Ars Render\0".encode_utf16().collect();

    if !owner.is_null() && unsafe { IsWindow(owner) } != 0 {
        unsafe { EnableWindow(owner, 0) };
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            DLG_CLASS.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            owner,
            ptr::null_mut(),
            hmod,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        if !owner.is_null() && unsafe { IsWindow(owner) } != 0 {
            unsafe { EnableWindow(owner, 1) };
        }
        return None;
    }

    unsafe { enable_dark_titlebar(hwnd) };

    let ctx = Context::default();
    crate::ae_ui::install_native_fonts(&ctx);
    let hw = cached_hw_encoders();
    let mut state = Box::new(DlgState {
        hwnd,
        owner,
        ctx,
        software: EguiSoftwareRender::new(ColorFieldOrder::Bgra),
        dib: DibBackbuffer::new(),
        dpi: window_dpi_scale(hwnd),
        started: Instant::now(),
        events: Vec::new(),
        opts: initial.sanitized(),
        hw,
        cursor: CursorIcon::Default,
        result: None,
        done: false,
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut DlgState) as isize);
        ShowWindow(hwnd, SW_SHOW);
        InvalidateRect(hwnd, ptr::null(), 0);
        let mut msg = std::mem::zeroed::<MSG>();
        while !state.done && IsWindow(hwnd) != 0 && GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0
        {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !owner.is_null() && IsWindow(owner) != 0 {
            EnableWindow(owner, 1);
            SetForegroundWindow(owner);
        }
    }
    state.result
}

#[cfg(test)]
mod visual_tests {
    use super::*;
    use crate::aeio_out::GpuVendor;
    use std::path::PathBuf;

    #[test]
    #[ignore]
    fn render_ae_output_options_audit() {
        let dir = PathBuf::from(
            r"C:\Users\fathi\.gemini\antigravity\brain\a3fb79bf-2fc6-4ec2-8b1a-5b13b3fd1b21\scratch\ae_native_audit_v2",
        );
        let _ = std::fs::create_dir_all(&dir);
        let ctx = Context::default();
        crate::ae_ui::install_native_fonts(&ctx);
        apply_dlg_visuals(&ctx);

        let hw = Some(HwEncoders {
            h264_gpu: Some(GpuVendor::Nvenc),
            h265_gpu: Some(GpuVendor::Nvenc),
            av1_gpu: None,
            av1_has_svt: true,
        });
        let mut sw = EguiSoftwareRender::new(ColorFieldOrder::Rgba);
        let (w, h) = (416usize, 362usize);

        for (name, mut opts) in [
            ("05_output_mp4.png", ArsOutputOptions::default()),
            (
                "05_output_mov_prores.png",
                ArsOutputOptions {
                    container: CONT_MOV,
                    codec: CODEC_PRORES_4444,
                    audio_codec: AUD_PCM,
                    ..Default::default()
                },
            ),
        ] {
            let mut pixels = vec![[0u8; 4]; w * h];
            for _ in 0..3 {
                pixels.fill([BG.r(), BG.g(), BG.b(), 255]);
                let mut raw = RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(w as f32, h as f32),
                    )),
                    focused: true,
                    ..Default::default()
                };
                raw.viewports
                    .entry(ViewportId::ROOT)
                    .or_default()
                    .native_pixels_per_point = Some(1.0);
                let full = ctx.run(raw, |c| {
                    let _ = render_output_options_ui(c, &mut opts, hw);
                });
                let clipped = ctx.tessellate(full.shapes, full.pixels_per_point);
                let mut buf = BufferMutRef::new(&mut pixels, w, h);
                sw.render(
                    &mut buf,
                    &clipped,
                    &full.textures_delta,
                    full.pixels_per_point,
                );
            }
            let flat: Vec<u8> = pixels.into_iter().flatten().collect();
            image::RgbaImage::from_raw(w as u32, h as u32, flat)
                .unwrap()
                .save(dir.join(name))
                .unwrap();
        }
    }
}
