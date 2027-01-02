//! Native Adobe Premiere Pro & Media Encoder Video Effect: `Ars Black Bar Crop`
//! (`ARS Pr Black Bar Crop`, category `Ars`, entry point `ArsCropEffectMain`).
//!
//! Provides real-time black-bar removal with three framing modes:
//! - `Crop`: preserves active content 1:1 and blanks black bars cleanly.
//! - `Fill`: bilinearly stretches the active content rectangle to fill the entire frame
//!   without cutting off any content.
//! - `Fit`: scales the active content rectangle uniformly preserving aspect ratio, centered
//!   with clean black letterbox/pillarbox margins.
//!
//! Supports both `PrPixelFormat_BGRA_4444_8u` and `PrPixelFormat_ARGB_4444_8u`, positive and
//! negative `rowbytes`, playback downsampling, and one-click `Auto-Detect` using
//! `ars::media::crop::detect_black_bars_at` on the clip's source file from `PF_UtilitySuite`.

#![allow(non_snake_case, non_upper_case_globals)]

use crate::pipl::{CROP_FX_OUT_FLAGS, CROP_FX_OUT_FLAGS2, CROP_FX_VERSION};
use crate::pixel::{StridedFrame, StridedFrameMut, copy_cstr, copy_world_8u};
use crate::pr_host::{
    alloc_handle_with_bytes, cached_ffmpeg_pair, compute_source_time_secs, dispose_handle,
    downsample_factors, get_clip_source_path, log_line, query_clip_timing, query_pixel_layout,
    read_locked_handle_bytes, register_premiere_pixel_formats, write_locked_handle_in_place,
};
use ars::media::crop::{detect_black_bars_at, probe_display_dims};
use premiere_sys::{
    A_char, A_long, A_short, PF_ChangeFlag_CHANGED_VALUE, PF_Cmd, PF_Cmd_ABOUT,
    PF_Cmd_GET_FLATTENED_SEQUENCE_DATA, PF_Cmd_GLOBAL_SETUP, PF_Cmd_PARAMS_SETUP, PF_Cmd_RENDER,
    PF_Cmd_SEQUENCE_FLATTEN, PF_Cmd_SEQUENCE_RESETUP, PF_Cmd_SEQUENCE_SETDOWN,
    PF_Cmd_SEQUENCE_SETUP, PF_Cmd_USER_CHANGED_PARAM, PF_Err, PF_Err_NONE, PF_InData, PF_LayerDef,
    PF_OutData, PF_OutFlag_FORCE_RERENDER, PF_OutFlag_REFRESH_UI, PF_OutFlags, PF_OutFlags2,
    PF_Param_BUTTON, PF_Param_POPUP, PF_Param_SLIDER, PF_ParamDef, PF_ParamFlag_CANNOT_INTERP,
    PF_ParamFlag_CANNOT_TIME_VARY, PF_ParamFlag_SUPERVISE, PF_UserChangedParamExtra,
};
use std::ffi::c_void;
use std::ptr;

const PARAM_MODE: usize = 1;
const PARAM_TOP: usize = 2;
const PARAM_BOTTOM: usize = 3;
const PARAM_LEFT: usize = 4;
const PARAM_RIGHT: usize = 5;
const PARAM_AUTO_DETECT: usize = 6;
const NUM_CROP_PARAMS: usize = 6;

const MAX_INSET_PX: i32 = 2000;

/// Framing mode corresponding to the 1-based `Mode` popup (`Crop|Fill|Fit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramingMode {
    /// Keep active content 1:1 and blank cropped bars to pure opaque black.
    Crop = 1,
    /// Bilinearly stretch active content to fill the full frame without cutting off content.
    Fill = 2,
    /// Scale active content uniformly preserving aspect ratio, letterboxed/pillarboxed cleanly.
    Fit = 3,
}

impl FramingMode {
    pub fn from_popup(v: i32) -> Self {
        match v {
            2 => Self::Fill,
            3 => Self::Fit,
            _ => Self::Crop,
        }
    }
}

/// Active content rectangle inside a frame after clamping insets safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveRect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl ActiveRect {
    pub fn from_insets(
        width: usize,
        height: usize,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
    ) -> Self {
        let min_span_w = width.min(2);
        let min_span_h = height.min(2);
        let l = left.min(width.saturating_sub(min_span_w));
        let r = right.min(width.saturating_sub(l + min_span_w));
        let t = top.min(height.saturating_sub(min_span_h));
        let b = bottom.min(height.saturating_sub(t + min_span_h));
        Self {
            x0: l,
            y0: t,
            x1: width.saturating_sub(r).max(l + min_span_w).min(width),
            y1: height.saturating_sub(b).max(t + min_span_h).min(height),
        }
    }

    #[inline]
    pub fn width(self) -> usize {
        self.x1.saturating_sub(self.x0)
    }

    #[inline]
    pub fn height(self) -> usize {
        self.y1.saturating_sub(self.y0)
    }

    #[inline]
    pub fn is_full(self, w: usize, h: usize) -> bool {
        self.x0 == 0 && self.y0 == 0 && self.x1 == w && self.y1 == h
    }
}

// ---------------------------------------------------------------------------
// Flattened sequence_data for caching auto-detected crop insets
// ---------------------------------------------------------------------------

const CROP_SEQ_MAGIC: [u8; 4] = *b"ARC1";
const CROP_SEQ_VERSION: u32 = 1;
pub const CROP_SEQ_FLAT_SIZE: usize = 28;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CropSeqData {
    pub has_auto: bool,
    pub auto_top: u32,
    pub auto_bottom: u32,
    pub auto_left: u32,
    pub auto_right: u32,
}

impl CropSeqData {
    pub fn encode_flat(&self) -> [u8; CROP_SEQ_FLAT_SIZE] {
        let mut buf = [0u8; CROP_SEQ_FLAT_SIZE];
        buf[0..4].copy_from_slice(&CROP_SEQ_MAGIC);
        buf[4..8].copy_from_slice(&CROP_SEQ_VERSION.to_le_bytes());
        buf[8] = 1; // is_flat
        buf[9] = u8::from(self.has_auto);
        buf[12..16].copy_from_slice(&self.auto_top.to_le_bytes());
        buf[16..20].copy_from_slice(&self.auto_bottom.to_le_bytes());
        buf[20..24].copy_from_slice(&self.auto_left.to_le_bytes());
        buf[24..28].copy_from_slice(&self.auto_right.to_le_bytes());
        buf
    }

    pub fn decode_flat(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < CROP_SEQ_FLAT_SIZE || bytes[0..4] != CROP_SEQ_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        if ver != CROP_SEQ_VERSION {
            return None;
        }
        Some(Self {
            has_auto: bytes[9] != 0,
            auto_top: u32::from_le_bytes(bytes[12..16].try_into().ok()?),
            auto_bottom: u32::from_le_bytes(bytes[16..20].try_into().ok()?),
            auto_left: u32::from_le_bytes(bytes[20..24].try_into().ok()?),
            auto_right: u32::from_le_bytes(bytes[24..28].try_into().ok()?),
        })
    }
}

// ---------------------------------------------------------------------------
// Real-time BGRA / ARGB Crop, Fill, and Fit pixel transforms
// ---------------------------------------------------------------------------

/// Samples a single pixel from `src` at fractional coordinates `(sx, sy)` clamped within `rect`
/// using integer fixed-point (8.8) bilinear interpolation. Returns `[R, G, B, A]`.
#[inline]
fn sample_bilinear_clamped(src: &StridedFrame<'_>, rect: ActiveRect, sx: f32, sy: f32) -> [u8; 4] {
    let min_x = rect.x0 as f32;
    let max_x = (rect.x1.saturating_sub(1)) as f32;
    let min_y = rect.y0 as f32;
    let max_y = (rect.y1.saturating_sub(1)) as f32;

    let cx = sx.clamp(min_x, max_x);
    let cy = sy.clamp(min_y, max_y);

    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(rect.x1 - 1);
    let y1 = (y0 + 1).min(rect.y1 - 1);

    let fx = ((cx - x0 as f32) * 256.0).round() as u32;
    let fy = ((cy - y0 as f32) * 256.0).round() as u32;
    let inv_fx = 256 - fx;
    let inv_fy = 256 - fy;

    let w00 = inv_fx * inv_fy;
    let w10 = fx * inv_fy;
    let w01 = inv_fx * fy;
    let w11 = fx * fy;

    let p00 = src.get_rgba(x0, y0);
    let p10 = src.get_rgba(x1, y0);
    let p01 = src.get_rgba(x0, y1);
    let p11 = src.get_rgba(x1, y1);

    [
        ((u32::from(p00[0]) * w00
            + u32::from(p10[0]) * w10
            + u32::from(p01[0]) * w01
            + u32::from(p11[0]) * w11
            + 32768)
            >> 16) as u8,
        ((u32::from(p00[1]) * w00
            + u32::from(p10[1]) * w10
            + u32::from(p01[1]) * w01
            + u32::from(p11[1]) * w11
            + 32768)
            >> 16) as u8,
        ((u32::from(p00[2]) * w00
            + u32::from(p10[2]) * w10
            + u32::from(p01[2]) * w01
            + u32::from(p11[2]) * w11
            + 32768)
            >> 16) as u8,
        ((u32::from(p00[3]) * w00
            + u32::from(p10[3]) * w10
            + u32::from(p01[3]) * w01
            + u32::from(p11[3]) * w11
            + 32768)
            >> 16) as u8,
    ]
}

/// Applies `Crop`, `Fill`, or `Fit` from `src` into `dst` supporting both `BGRA_4444_8u` and
/// `ARGB_4444_8u`, positive/negative `rowbytes`, and arbitrary scanline padding.
pub fn apply_crop_transform(
    src: &StridedFrame<'_>,
    dst: &mut StridedFrameMut<'_>,
    mode: FramingMode,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
) {
    let sw = src.width;
    let sh = src.height;
    let dw = dst.width;
    let dh = dst.height;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }

    let rect = ActiveRect::from_insets(sw, sh, top, bottom, left, right);
    let black = dst.layout.opaque_black();
    let dst_layout = dst.layout;

    match mode {
        FramingMode::Crop => {
            let copy_w = sw.min(dw);
            let copy_h = sh.min(dh);
            let same_layout = src.layout == dst_layout;
            for y in 0..dh {
                let drow = dst.row_mut(y);
                if y < rect.y0 || y >= rect.y1 || y >= copy_h {
                    for x in 0..dw {
                        drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                    }
                    continue;
                }
                let x_start = rect.x0.min(dw);
                let x_end = rect.x1.min(copy_w);
                for x in 0..x_start {
                    drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                }
                if x_end > x_start {
                    let srow = src.row(y);
                    if same_layout {
                        drow[x_start * 4..x_end * 4].copy_from_slice(&srow[x_start * 4..x_end * 4]);
                    } else {
                        for x in x_start..x_end {
                            let rgba = src.layout.read_rgba([
                                srow[x * 4],
                                srow[x * 4 + 1],
                                srow[x * 4 + 2],
                                srow[x * 4 + 3],
                            ]);
                            drow[x * 4..x * 4 + 4].copy_from_slice(&dst_layout.write_rgba(rgba));
                        }
                    }
                }
                for x in x_end..dw {
                    drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                }
            }
        }
        FramingMode::Fill => {
            let cw = rect.width() as f32;
            let ch = rect.height() as f32;
            let inv_dw = 1.0 / (dw as f32);
            let inv_dh = 1.0 / (dh as f32);
            // Precompute x source coordinates once for the entire frame.
            let sx_lut: Vec<f32> = (0..dw)
                .map(|dx| rect.x0 as f32 + ((dx as f32 + 0.5) * cw * inv_dw) - 0.5)
                .collect();
            for dy in 0..dh {
                let sy = rect.y0 as f32 + ((dy as f32 + 0.5) * ch * inv_dh) - 0.5;
                let drow = dst.row_mut(dy);
                for (dx, &sx) in sx_lut.iter().enumerate() {
                    let rgba = sample_bilinear_clamped(src, rect, sx, sy);
                    let enc = dst_layout.write_rgba(rgba);
                    drow[dx * 4..dx * 4 + 4].copy_from_slice(&enc);
                }
            }
        }
        FramingMode::Fit => {
            let cw = rect.width() as f64;
            let ch = rect.height() as f64;
            let scale = (dw as f64 / cw).min(dh as f64 / ch);
            let fit_w = (cw * scale).round().clamp(1.0, dw as f64) as usize;
            let fit_h = (ch * scale).round().clamp(1.0, dh as f64) as usize;
            let off_x = (dw - fit_w) / 2;
            let off_y = (dh - fit_h) / 2;
            let end_x = off_x + fit_w;
            let end_y = off_y + fit_h;

            let inv_fit_w = 1.0 / (fit_w as f32);
            let inv_fit_h = 1.0 / (fit_h as f32);
            let cw_f = cw as f32;
            let ch_f = ch as f32;
            let sx_lut: Vec<f32> = (0..fit_w)
                .map(|fx| rect.x0 as f32 + ((fx as f32 + 0.5) * cw_f * inv_fit_w) - 0.5)
                .collect();

            for dy in 0..dh {
                let drow = dst.row_mut(dy);
                if dy < off_y || dy >= end_y {
                    for x in 0..dw {
                        drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                    }
                    continue;
                }
                let fy = dy - off_y;
                let sy = rect.y0 as f32 + ((fy as f32 + 0.5) * ch_f * inv_fit_h) - 0.5;
                for x in 0..off_x {
                    drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                }
                for (fx, &sx) in sx_lut.iter().enumerate() {
                    let dx = off_x + fx;
                    let rgba = sample_bilinear_clamped(src, rect, sx, sy);
                    let enc = dst_layout.write_rgba(rgba);
                    drow[dx * 4..dx * 4 + 4].copy_from_slice(&enc);
                }
                for x in end_x..dw {
                    drow[x * 4..x * 4 + 4].copy_from_slice(&black);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Effect Command Handlers
// ---------------------------------------------------------------------------

unsafe fn read_seq_data(in_data: *const PF_InData) -> CropSeqData {
    if !in_data.is_null()
        && let Some(bytes) = unsafe { read_locked_handle_bytes(in_data, (*in_data).sequence_data) }
        && let Some(decoded) = CropSeqData::decode_flat(&bytes)
    {
        return decoded;
    }
    CropSeqData::default()
}

unsafe fn params_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let Some(add_param) = (unsafe { (*in_data).inter.add_param }) else {
        return 1;
    };

    // 1. Mode Popup (Crop | Fill | Fit)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_POPUP;
        def.uu.id = PARAM_MODE as A_long;
        def.flags = PF_ParamFlag_CANNOT_INTERP;
        copy_cstr(&mut def.name_do_not_use_directly, "Mode");
        def.u.pd.num_choices = 3 as A_short;
        def.u.pd.dephault = 1 as A_short;
        def.u.pd.value = 1;
        def.u.pd.u.namesptr = c"Crop|Fill|Fit".as_ptr() as *const A_char;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 2..5. Top / Bottom / Left / Right pixel sliders (0..2000)
    for (id, label) in [
        (PARAM_TOP, "Top (px)"),
        (PARAM_BOTTOM, "Bottom (px)"),
        (PARAM_LEFT, "Left (px)"),
        (PARAM_RIGHT, "Right (px)"),
    ] {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_SLIDER;
        def.uu.id = id as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, label);
        def.u.sd.valid_min = 0;
        def.u.sd.valid_max = MAX_INSET_PX;
        def.u.sd.slider_min = 0;
        def.u.sd.slider_max = 600;
        def.u.sd.dephault = 0;
        def.u.sd.value = 0;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    // 6. Auto-Detect Button
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_BUTTON;
        def.uu.id = PARAM_AUTO_DETECT as A_long;
        def.flags = PF_ParamFlag_SUPERVISE | PF_ParamFlag_CANNOT_TIME_VARY;
        copy_cstr(&mut def.name_do_not_use_directly, "Auto-Detect");
        def.u.button_d.u.namesptr = c"Detect Black Bars".as_ptr() as *const A_char;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != PF_Err_NONE {
            return err;
        }
    }

    unsafe {
        (*out_data).num_params = (1 + NUM_CROP_PARAMS) as A_long;
    }
    PF_Err_NONE
}

unsafe fn sequence_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let flat = CropSeqData::default().encode_flat();
    let h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    unsafe {
        (*out_data).sequence_data = h;
    }
    PF_Err_NONE
}

unsafe fn sequence_resetup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let seq = unsafe { read_seq_data(in_data) };
    let flat = seq.encode_flat();
    let new_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    if !new_h.is_null() {
        let old_h = unsafe { (*in_data).sequence_data };
        if !old_h.is_null() {
            unsafe { dispose_handle(in_data, old_h) };
        }
        unsafe {
            (*out_data).sequence_data = new_h;
        }
    } else {
        unsafe {
            (*out_data).sequence_data = (*in_data).sequence_data;
        }
    }
    PF_Err_NONE
}

unsafe fn sequence_flatten(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let seq = unsafe { read_seq_data(in_data) };
    let flat = seq.encode_flat();
    let new_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    if !new_h.is_null() {
        let old_h = unsafe { (*in_data).sequence_data };
        if !old_h.is_null() {
            unsafe { dispose_handle(in_data, old_h) };
        }
        unsafe {
            (*out_data).sequence_data = new_h;
        }
    }
    PF_Err_NONE
}

unsafe fn get_flattened_sequence_data(
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
) -> PF_Err {
    let seq = unsafe { read_seq_data(in_data) };
    let flat = seq.encode_flat();
    let copy_h = unsafe { alloc_handle_with_bytes(in_data, &flat) };
    unsafe {
        (*out_data).sequence_data = copy_h;
    }
    PF_Err_NONE
}

unsafe fn sequence_setdown(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let h = unsafe { (*in_data).sequence_data };
    if !h.is_null() {
        unsafe { dispose_handle(in_data, h) };
    }
    unsafe {
        (*out_data).sequence_data = ptr::null_mut();
    }
    PF_Err_NONE
}

unsafe fn user_changed_param(
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    extra: *mut c_void,
) -> PF_Err {
    if extra.is_null() {
        return PF_Err_NONE;
    }
    let changed = unsafe { &*(extra as *const PF_UserChangedParamExtra) };
    if changed.param_index != PARAM_AUTO_DETECT as A_long {
        return PF_Err_NONE;
    }

    let Some(source) = (unsafe { get_clip_source_path(in_data) }) else {
        copy_cstr(
            &mut unsafe { &mut *out_data }.return_msg,
            "Auto-Detect could not read the clip source file path.",
        );
        return PF_Err_NONE;
    };
    let Some((ffmpeg, ffprobe)) = cached_ffmpeg_pair() else {
        copy_cstr(
            &mut unsafe { &mut *out_data }.return_msg,
            "Auto-Detect requires FFmpeg (install or open Ars once).",
        );
        return PF_Err_NONE;
    };

    let layer_w = unsafe { (*in_data).width.max(0) as u32 };
    let layer_h = unsafe { (*in_data).height.max(0) as u32 };
    let (src_w, src_h) = probe_display_dims(ffprobe, &source).unwrap_or((layer_w, layer_h));
    if src_w < 16 || src_h < 16 {
        copy_cstr(
            &mut unsafe { &mut *out_data }.return_msg,
            "Auto-Detect could not determine clip video dimensions.",
        );
        return PF_Err_NONE;
    }

    let timing = unsafe { query_clip_timing(in_data) };
    let focus_secs = compute_source_time_secs(
        unsafe { (*in_data).current_time },
        unsafe { (*in_data).time_step },
        unsafe { (*in_data).time_scale },
        unsafe { (*in_data).total_time },
        timing,
        0.0,
    );
    let duration_secs = ars::probe_media_file(&source)
        .and_then(|p| p.duration_secs)
        .unwrap_or_else(|| {
            let scale = unsafe { (*in_data).time_scale };
            let total = unsafe { (*in_data).total_time };
            if scale > 0 && total > 0 {
                f64::from(total) / f64::from(scale)
            } else {
                30.0
            }
        });

    let Ok(crop_box) = detect_black_bars_at(
        ffmpeg,
        &source,
        duration_secs,
        src_w,
        src_h,
        Some(focus_secs.max(0.0)),
    ) else {
        copy_cstr(
            &mut unsafe { &mut *out_data }.return_msg,
            "Auto-Detect failed to scan the clip for black bars.",
        );
        return PF_Err_NONE;
    };

    // Map detected insets into the effect layer's full-resolution coordinate space.
    let (sx, sy) = if layer_w >= 16 && layer_h >= 16 {
        (
            f64::from(layer_w) / f64::from(src_w),
            f64::from(layer_h) / f64::from(src_h),
        )
    } else {
        (1.0, 1.0)
    };
    let top = ((f64::from(crop_box.top()) * sy).round() as i32).clamp(0, MAX_INSET_PX);
    let bottom = ((f64::from(crop_box.bottom()) * sy).round() as i32).clamp(0, MAX_INSET_PX);
    let left = ((f64::from(crop_box.left()) * sx).round() as i32).clamp(0, MAX_INSET_PX);
    let right = ((f64::from(crop_box.right()) * sx).round() as i32).clamp(0, MAX_INSET_PX);

    if !params.is_null() {
        for (idx, val) in [
            (PARAM_TOP, top),
            (PARAM_BOTTOM, bottom),
            (PARAM_LEFT, left),
            (PARAM_RIGHT, right),
        ] {
            let p = unsafe { *params.add(idx) };
            if !p.is_null() {
                unsafe {
                    (*p).u.sd.value = val;
                    (*p).uu.change_flags |= PF_ChangeFlag_CHANGED_VALUE;
                }
            }
        }
    }

    let seq = CropSeqData {
        has_auto: true,
        auto_top: top as u32,
        auto_bottom: bottom as u32,
        auto_left: left as u32,
        auto_right: right as u32,
    };
    let flat = seq.encode_flat();
    let _ = unsafe { write_locked_handle_in_place(in_data, (*in_data).sequence_data, &flat) };

    unsafe {
        (*out_data).out_flags |= PF_OutFlag_FORCE_RERENDER | PF_OutFlag_REFRESH_UI;
    }
    log_line(&format!(
        "Black Bar Crop auto-detected: top={top} bottom={bottom} left={left} right={right} ({})",
        source.display()
    ));
    PF_Err_NONE
}

unsafe fn render_frame(
    in_data: *mut PF_InData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
) -> PF_Err {
    if in_data.is_null() || params.is_null() || output.is_null() {
        return PF_Err_NONE;
    }
    let src_param = unsafe { *params.add(0) };
    if src_param.is_null() {
        return PF_Err_NONE;
    }
    let src_world = unsafe { &(*src_param).u.ld as *const PF_LayerDef };

    let mode = FramingMode::from_popup(unsafe {
        let p = *params.add(PARAM_MODE);
        if p.is_null() { 1 } else { (*p).u.pd.value }
    });
    let mut top = unsafe {
        let p = *params.add(PARAM_TOP);
        if p.is_null() {
            0
        } else {
            (*p).u.sd.value.max(0)
        }
    };
    let mut bottom = unsafe {
        let p = *params.add(PARAM_BOTTOM);
        if p.is_null() {
            0
        } else {
            (*p).u.sd.value.max(0)
        }
    };
    let mut left = unsafe {
        let p = *params.add(PARAM_LEFT);
        if p.is_null() {
            0
        } else {
            (*p).u.sd.value.max(0)
        }
    };
    let mut right = unsafe {
        let p = *params.add(PARAM_RIGHT);
        if p.is_null() {
            0
        } else {
            (*p).u.sd.value.max(0)
        }
    };

    // Fast path: if all insets are zero, copy source directly to output.
    if top == 0 && bottom == 0 && left == 0 && right == 0 {
        unsafe { copy_world_8u(src_world, output) };
        return PF_Err_NONE;
    }

    // Scale insets cleanly when rendering at half/quarter/eighth preview resolution.
    let (ds_x, ds_y) = unsafe { downsample_factors(in_data) };
    top = ((top as f32) * ds_y).round().max(0.0) as i32;
    bottom = ((bottom as f32) * ds_y).round().max(0.0) as i32;
    left = ((left as f32) * ds_x).round().max(0.0) as i32;
    right = ((right as f32) * ds_x).round().max(0.0) as i32;

    let layout = unsafe { query_pixel_layout(in_data, output) };
    let (Some(src), Some(mut dst)) = (unsafe {
        (
            StridedFrame::from_world(src_world, layout),
            StridedFrameMut::from_world(output, layout),
        )
    }) else {
        unsafe { copy_world_8u(src_world, output) };
        return PF_Err_NONE;
    };

    let rect = ActiveRect::from_insets(
        src.width,
        src.height,
        top as usize,
        bottom as usize,
        left as usize,
        right as usize,
    );
    if rect.is_full(src.width, src.height) && src.width == dst.width && src.height == dst.height {
        unsafe { copy_world_8u(src_world, output) };
        return PF_Err_NONE;
    }

    apply_crop_transform(
        &src,
        &mut dst,
        mode,
        top as usize,
        bottom as usize,
        left as usize,
        right as usize,
    );
    PF_Err_NONE
}

/// Exported entry point for `16001 PiPL` (`Ars Black Bar Crop`).
///
/// # Safety
/// Called directly by Adobe Premiere Pro, Adobe Media Encoder, or After Effects via the `eFKT` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ArsCropEffectMain(
    cmd: PF_Cmd,
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
    extra: *mut c_void,
) -> PF_Err {
    std::panic::catch_unwind(|| unsafe {
        if in_data.is_null() || out_data.is_null() {
            return PF_Err_NONE;
        }
        match cmd {
            PF_Cmd_ABOUT => {
                copy_cstr(
                    &mut (*out_data).return_msg,
                    "Ars Black Bar Crop: Real-time black bar removal with Crop, Fill, Fit, and Auto-Detect.",
                );
                PF_Err_NONE
            }
            PF_Cmd_GLOBAL_SETUP => {
                (*out_data).my_version = CROP_FX_VERSION;
                (*out_data).out_flags = CROP_FX_OUT_FLAGS as PF_OutFlags;
                (*out_data).out_flags2 = CROP_FX_OUT_FLAGS2 as PF_OutFlags2;
                register_premiere_pixel_formats(in_data);
                log_line("Ars Black Bar Crop effect initialized");
                PF_Err_NONE
            }
            PF_Cmd_PARAMS_SETUP => params_setup(in_data, out_data),
            PF_Cmd_SEQUENCE_SETUP => sequence_setup(in_data, out_data),
            PF_Cmd_SEQUENCE_RESETUP => sequence_resetup(in_data, out_data),
            PF_Cmd_SEQUENCE_FLATTEN => sequence_flatten(in_data, out_data),
            PF_Cmd_GET_FLATTENED_SEQUENCE_DATA => get_flattened_sequence_data(in_data, out_data),
            PF_Cmd_SEQUENCE_SETDOWN => sequence_setdown(in_data, out_data),
            PF_Cmd_USER_CHANGED_PARAM => user_changed_param(in_data, out_data, params, extra),
            PF_Cmd_RENDER => render_frame(in_data, params, output),
            _ => PF_Err_NONE,
        }
    })
    .unwrap_or(PF_Err_NONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::PixelLayout;

    /// Builds a 20x10 test image with noisy gray bars (top=2, bottom=2, left=4, right=4)
    /// and a solid bright red-green-blue active content box in `[4..16, 2..8]` (12x6, 2:1 aspect).
    fn make_letterboxed_frame(layout: PixelLayout, stride_pad: usize) -> (Vec<u8>, usize) {
        let w = 20usize;
        let h = 10usize;
        let stride = w * 4 + stride_pad;
        let mut buf = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let rgba = if (4..16).contains(&x) && (2..8).contains(&y) {
                    [220, 140, 60, 255]
                } else {
                    [12, 12, 12, 255] // dirty dark gray bar
                };
                let off = y * stride + x * 4;
                buf[off..off + 4].copy_from_slice(&layout.write_rgba(rgba));
            }
        }
        (buf, stride)
    }

    #[test]
    fn crop_mode_blanks_bars_and_preserves_content_bgra_and_argb() {
        for layout in [PixelLayout::Bgra8, PixelLayout::Argb8] {
            let (src_buf, stride) = make_letterboxed_frame(layout, 8);
            let mut dst_buf = vec![0xAAu8; stride * 10];
            let src = StridedFrame::from_slice(&src_buf, 20, 10, stride, layout);
            let mut dst = StridedFrameMut::from_slice(&mut dst_buf, 20, 10, stride, layout);

            apply_crop_transform(&src, &mut dst, FramingMode::Crop, 2, 2, 4, 4);

            for y in 0..10 {
                for x in 0..20 {
                    let off = y * stride + x * 4;
                    let px = layout.read_rgba(dst_buf[off..off + 4].try_into().unwrap());
                    if (4..16).contains(&x) && (2..8).contains(&y) {
                        assert_eq!(px, [220, 140, 60, 255], "content at ({x},{y})");
                    } else {
                        assert_eq!(px, [0, 0, 0, 255], "blanked bar at ({x},{y})");
                    }
                }
            }
        }
    }

    #[test]
    fn fill_mode_stretches_active_rect_to_entire_frame_without_bar_bleed() {
        for layout in [PixelLayout::Bgra8, PixelLayout::Argb8] {
            let (src_buf, stride) = make_letterboxed_frame(layout, 16);
            let mut dst_buf = vec![0u8; stride * 10];
            let src = StridedFrame::from_slice(&src_buf, 20, 10, stride, layout);
            let mut dst = StridedFrameMut::from_slice(&mut dst_buf, 20, 10, stride, layout);

            apply_crop_transform(&src, &mut dst, FramingMode::Fill, 2, 2, 4, 4);

            // Every single pixel in the output must equal the active content color with zero bar bleed.
            for y in 0..10 {
                for x in 0..20 {
                    let off = y * stride + x * 4;
                    let px = layout.read_rgba(dst_buf[off..off + 4].try_into().unwrap());
                    assert_eq!(px, [220, 140, 60, 255], "Fill mismatch at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn fit_mode_preserves_aspect_ratio_and_handles_negative_rowbytes() {
        // 20x20 frame with active 16x8 region (top=6, bottom=6, left=2, right=2) -> 2:1 aspect.
        // Fit into 20x20 must produce a centered 20x10 band (y in 5..15) with black bars at y < 5 and y >= 15.
        let layout = PixelLayout::Bgra8;
        let w = 20usize;
        let h = 20usize;
        let stride = w * 4 + 4;
        let mut src_buf = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let rgba = if (2..18).contains(&x) && (6..14).contains(&y) {
                    [50, 200, 100, 255]
                } else {
                    [18, 18, 18, 255]
                };
                let off = y * stride + x * 4;
                src_buf[off..off + 4].copy_from_slice(&layout.write_rgba(rgba));
            }
        }

        // Write into a bottom-up (negative rowbytes) destination buffer!
        let mut dst_buf = vec![0xFFu8; stride * h];
        let src = StridedFrame::from_slice(&src_buf, w, h, stride, layout);
        {
            let mut dst = StridedFrameMut::from_bottom_up_slice(&mut dst_buf, w, h, stride, layout);
            apply_crop_transform(&src, &mut dst, FramingMode::Fit, 6, 6, 2, 2);
        }

        // In bottom-up memory, scanline y lives at memory row (h - 1 - y).
        for y in 0..h {
            let mem_row = (h - 1 - y) * stride;
            for x in 0..w {
                let px = layout.read_rgba(
                    dst_buf[mem_row + x * 4..mem_row + x * 4 + 4]
                        .try_into()
                        .unwrap(),
                );
                if (5..15).contains(&y) {
                    assert_eq!(px, [50, 200, 100, 255], "Fit content at ({x},{y})");
                } else {
                    assert_eq!(px, [0, 0, 0, 255], "Fit letterbox at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn crop_seq_data_flatten_unflatten_roundtrip() {
        let orig = CropSeqData {
            has_auto: true,
            auto_top: 140,
            auto_bottom: 140,
            auto_left: 0,
            auto_right: 0,
        };
        let flat = orig.encode_flat();
        assert_eq!(flat.len(), CROP_SEQ_FLAT_SIZE);
        assert_eq!(CropSeqData::decode_flat(&flat), Some(orig));

        let mut bad = flat;
        bad[3] = b'9';
        assert_eq!(CropSeqData::decode_flat(&bad), None);
    }

    #[test]
    fn crop_effect_handles_extreme_insets_and_global_setup_cleanly() {
        let layout = PixelLayout::Argb8;
        let (src_buf, stride) = make_letterboxed_frame(layout, 4);
        let mut dst_buf = vec![0u8; stride * 10];
        let src = StridedFrame::from_slice(&src_buf, 20, 10, stride, layout);
        let mut dst = StridedFrameMut::from_slice(&mut dst_buf, 20, 10, stride, layout);
        // Oversized insets must clamp safely without panicking or dividing by zero.
        apply_crop_transform(&src, &mut dst, FramingMode::Fill, 2000, 2000, 2000, 2000);
        apply_crop_transform(&src, &mut dst, FramingMode::Fit, 2000, 2000, 2000, 2000);

        let mut in_data: PF_InData = unsafe { std::mem::zeroed() };
        let mut out_data: PF_OutData = unsafe { std::mem::zeroed() };
        in_data.appl_id = crate::pr_host::APPL_ID_AFTER_EFFECTS;

        let err = unsafe {
            ArsCropEffectMain(
                PF_Cmd_GLOBAL_SETUP,
                &mut in_data,
                &mut out_data,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(err, PF_Err_NONE);
        assert_eq!(out_data.my_version, CROP_FX_VERSION);
        assert_eq!(out_data.out_flags as u32, CROP_FX_OUT_FLAGS);
        assert_eq!(out_data.out_flags2 as u32, CROP_FX_OUT_FLAGS2);

        let err = unsafe {
            ArsCropEffectMain(
                PF_Cmd_ABOUT,
                &mut in_data,
                &mut out_data,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(err, PF_Err_NONE);
        let msg_bytes: Vec<u8> = out_data
            .return_msg
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        let msg = String::from_utf8(msg_bytes).expect("utf8 about msg");
        assert!(msg.contains("Ars Black Bar Crop"));
        assert!(!msg.contains('—') && !msg.contains('–'));
    }
}
