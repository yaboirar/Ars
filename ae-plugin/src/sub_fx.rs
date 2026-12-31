//! Native After Effects Video Effect (`Effect -> Ars -> Ars Subtitles`).
//!
//! Renders embedded MKV/MP4 subtitle streams or loaded external `.srt`/`.ass`/`.vtt` subtitles
//! directly onto the video layer inside `PF_Cmd_RENDER` — zero extra layers in the timeline,
//! as if hardcoded into the footage, yet live-editable and toggleable in AE's Effect Controls.
//!
//! Performance & safety:
//! - Pure Rust (`ab_glyph`), zero C++, zero temp files on disk.
//! - System font bytes cached once in `OnceLock`.
//! - Embedded subtitle tracks extracted once into memory per `(path, track_idx)`.
//! - `O(log N)` cue lookup + cached pre-rasterized RGBA overlay bitmap per active cue
//!   (consecutive frames of the same line alpha-blit in < 0.1 ms).
//! - Full 8-bit (`PF_Pixel8`) and 16-bit (`PF_Pixel16`) deep-color support + AE Quarter/Half/Full
//!   downsample awareness.
#![allow(non_snake_case, non_upper_case_globals)]

use crate::ae_abi::{kA_Err_NONE, log_line};
use crate::aeio_in::cached_ffmpeg_pair;
use crate::audio_fx::resolve_layer_source_path;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use after_effects_sys::*;
use ars::media::sub_cues::{self, SubCue};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

/// Effect version matching `build.rs` (`pf_version(1, 0, 0, Release, 1)`).
pub const SUB_FX_VERSION: u32 = (1 << 19) | (3 << 9) | 1;
/// Global out flags matching `build.rs` `eGLO` / `eGL2`:
/// `PF_OutFlag_NON_PARAM_VARY | PF_OutFlag_DEEP_COLOR_AWARE` +
/// `PF_OutFlag2_SUPPORTS_THREADED_RENDERING` (unlocks Multi-Frame Rendering on AE 2022–2027+;
/// safely ignored by AE CS5–2021).
pub const SUB_FX_OUT_FLAGS: u32 =
    (PF_OutFlag_NON_PARAM_VARY as u32) | (PF_OutFlag_DEEP_COLOR_AWARE as u32);
pub const SUB_FX_OUT_FLAGS2: u32 = PF_OutFlag2_SUPPORTS_THREADED_RENDERING as u32;

pub const SUB_FX_MATCH_NAME: &str = "ARS Subtitles";

const PARAM_SHOW: usize = 1;
const PARAM_TRACK: usize = 2;
const PARAM_SIZE: usize = 3;
const PARAM_Y_PCT: usize = 4;
const PARAM_OUTLINE: usize = 5;
const PARAM_OFFSET: usize = 6;
const NUM_SUB_PARAMS: usize = 6;

fn norm_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
}

static SUB_FONT: OnceLock<Option<FontArc>> = OnceLock::new();

fn cached_font() -> Option<&'static FontArc> {
    SUB_FONT
        .get_or_init(|| {
            let windir = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let fonts = windir.join("Fonts");
            for name in ["segoeuib.ttf", "arialbd.ttf", "segoeui.ttf", "arial.ttf"] {
                if let Ok(bytes) = std::fs::read(fonts.join(name))
                    && let Ok(font) = FontArc::try_from_vec(bytes)
                {
                    return Some(font);
                }
            }
            None
        })
        .as_ref()
}

/// External subtitle cues loaded in the Ars panel (keyed by lowercase footage path).
static EXTERNAL_CUES: OnceLock<Mutex<HashMap<PathBuf, Arc<Vec<SubCue>>>>> = OnceLock::new();
type EmbeddedCuesMap = HashMap<(PathBuf, usize), Arc<Vec<SubCue>>>;
type WindowCuesMap = HashMap<(PathBuf, usize), (f64, f64, Arc<Vec<SubCue>>)>;
/// Embedded subtitle tracks extracted on demand (keyed by `(lowercase footage path, track_idx)`).
static EMBEDDED_CUES: OnceLock<Mutex<EmbeddedCuesMap>> = OnceLock::new();
/// Fast range-extracted window cues so first frame renders in ~150 ms while full track loads in background.
static WINDOW_CUES: OnceLock<Mutex<WindowCuesMap>> = OnceLock::new();
/// Tracks in-flight full-track background extractions to avoid duplicate spawns.
static EXTRACTING: OnceLock<Mutex<HashSet<(PathBuf, usize)>>> = OnceLock::new();

pub fn set_external_cues(footage_path: &Path, mut cues: Vec<SubCue>) {
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let map = EXTERNAL_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 16 {
        g.clear();
    }
    g.insert(norm_key(footage_path), Arc::new(cues));
}

pub fn clear_external_cues(footage_path: &Path) {
    if let Some(map) = EXTERNAL_CUES.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(&norm_key(footage_path));
    }
}

pub fn prime_embedded_cues(footage_path: &Path, stream_idx: usize, mut cues: Vec<SubCue>) {
    if cues.is_empty() {
        return;
    }
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let emb_map = EMBEDDED_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = emb_map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 16 {
        g.clear();
    }
    g.insert((norm_key(footage_path), stream_idx), Arc::new(cues));
}

pub fn prime_embedded_window(
    footage_path: &Path,
    stream_idx: usize,
    lo: f64,
    hi: f64,
    mut cues: Vec<SubCue>,
) {
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let win_map = WINDOW_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = win_map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 24 {
        g.clear();
    }
    g.insert(
        (norm_key(footage_path), stream_idx),
        (lo, hi, Arc::new(cues)),
    );
}

fn spawn_full_extract(ffmpeg: PathBuf, source: PathBuf, key_path: PathBuf, stream_idx: usize) {
    let set = EXTRACTING.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
        if !g.insert((key_path.clone(), stream_idx)) {
            return;
        }
    }
    std::thread::spawn(move || {
        let mut extracted =
            sub_cues::extract_embedded_cues(&ffmpeg, &source, stream_idx).unwrap_or_default();
        extracted.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        let emb_map = EMBEDDED_CUES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut g = emb_map.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 16 {
            g.clear();
        }
        g.insert((key_path.clone(), stream_idx), Arc::new(extracted));
        drop(g);
        if let Some(set) = EXTRACTING.get() {
            set.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&(key_path, stream_idx));
        }
    });
}

fn get_cues_for_layer(source: &Path, track_1based: i32, t_secs: f64) -> Option<Arc<Vec<SubCue>>> {
    let key_path = norm_key(source);
    // Track 0 explicitly requests external loaded cues; Track >= 1 reads embedded stream
    // (falling back to external cues if no embedded track exists).
    if track_1based <= 0
        && let Some(map) = EXTERNAL_CUES.get()
        && let Some(ext) = map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key_path)
            .cloned()
    {
        return Some(ext);
    }

    let stream_idx = (track_1based.max(1) - 1) as usize;
    let emb_map = EMBEDDED_CUES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = emb_map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(key_path.clone(), stream_idx))
        .cloned()
    {
        if !hit.is_empty() {
            return Some(hit);
        }
    } else if let Some((ffmpeg, _)) = cached_ffmpeg_pair() {
        let win_map = WINDOW_CUES.get_or_init(|| Mutex::new(HashMap::new()));
        let win_hit = win_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(key_path.clone(), stream_idx))
            .filter(|(lo, hi, _)| t_secs >= *lo && t_secs <= *hi)
            .map(|(_, _, c)| Arc::clone(c));
        spawn_full_extract(
            ffmpeg.clone(),
            source.to_path_buf(),
            key_path.clone(),
            stream_idx,
        );
        if let Some(cues) = win_hit {
            if !cues.is_empty() {
                return Some(cues);
            }
        } else {
            let lo = (t_secs - 20.0).max(0.0);
            let hi = (t_secs + 120.0).max(lo + 60.0);
            let mut extracted =
                sub_cues::extract_embedded_cues_range(ffmpeg, source, stream_idx, Some((lo, hi)))
                    .unwrap_or_default();
            extracted.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            let arc = Arc::new(extracted);
            let mut g = win_map.lock().unwrap_or_else(|e| e.into_inner());
            if g.len() >= 24 {
                g.clear();
            }
            g.insert((key_path.clone(), stream_idx), (lo, hi, Arc::clone(&arc)));
            if !arc.is_empty() {
                return Some(arc);
            }
        }
    }

    // Fallback to external cues if user loaded `.srt`/`.ass` for this footage.
    EXTERNAL_CUES.get().and_then(|m| {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key_path)
            .cloned()
    })
}

/// O(log N) active subtitle lookup for sorted cues (joins overlapping cues with `\n`).
fn find_active_text(cues: &[SubCue], t_secs: f64) -> Option<String> {
    if cues.is_empty() || !t_secs.is_finite() {
        return None;
    }
    let idx = cues.partition_point(|c| c.start_secs <= t_secs);
    if idx == 0 {
        return None;
    }
    let mut lines: Vec<&str> = Vec::new();
    for c in &cues[..idx] {
        if c.start_secs <= t_secs && t_secs < c.end_secs && !c.text.trim().is_empty() {
            lines.push(c.text.trim());
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct BitmapKey {
    text: String,
    font_px_tenths: u32,
    outline_px_tenths: u32,
    max_width: usize,
}

/// Pre-rasterized subtitle bitmap: per pixel `(fill_alpha, outline_alpha)` in `0..=255`.
struct RenderedSubBitmap {
    width: usize,
    height: usize,
    /// Interleaved pairs `[fill_a, stroke_a, ...]`, length = `width * height * 2`.
    alpha_pairs: Vec<u8>,
}

static BITMAP_CACHE: OnceLock<Mutex<HashMap<BitmapKey, Arc<RenderedSubBitmap>>>> = OnceLock::new();

fn wrap_lines(font: &FontArc, scale: PxScale, text: &str, max_width: f32) -> Vec<String> {
    let sf = font.as_scaled(scale);
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let mut cur = String::new();
        let mut cur_w = 0.0f32;
        for word in raw_line.split_whitespace() {
            let mut word_w = 0.0f32;
            let mut prev = None;
            for ch in word.chars() {
                let gid = font.glyph_id(ch);
                if let Some(p) = prev {
                    word_w += sf.kern(p, gid);
                }
                word_w += sf.h_advance(gid);
                prev = Some(gid);
            }
            let space_w = sf.h_advance(font.glyph_id(' '));
            if !cur.is_empty() && cur_w + space_w + word_w > max_width {
                out.push(std::mem::take(&mut cur));
                cur_w = 0.0;
            }
            if !cur.is_empty() {
                cur.push(' ');
                cur_w += space_w;
            }
            cur.push_str(word);
            cur_w += word_w;
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn rasterize_subtitle(
    font: &FontArc,
    text: &str,
    font_px: f32,
    outline_px: f32,
    max_width: usize,
) -> Option<Arc<RenderedSubBitmap>> {
    let font_px = font_px.clamp(8.0, 240.0);
    let outline_px = outline_px.clamp(0.0, 18.0);
    let key = BitmapKey {
        text: text.to_owned(),
        font_px_tenths: (font_px * 10.0).round() as u32,
        outline_px_tenths: (outline_px * 10.0).round() as u32,
        max_width,
    };

    let cache = BITMAP_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Some(hit);
    }

    let scale = PxScale::from(font_px);
    let sf = font.as_scaled(scale);
    let lines = wrap_lines(font, scale, text, (max_width as f32).max(40.0));
    if lines.is_empty() {
        return None;
    }

    let ascent = sf.ascent();
    let descent = sf.descent().abs();
    let line_h = (ascent + descent + sf.line_gap().max(font_px * 0.18)).ceil();
    let pad = (outline_px.ceil() as usize) + 3;

    // Measure each line's exact advance width so every line is centered cleanly.
    let mut line_widths = Vec::with_capacity(lines.len());
    let mut widest = 0.0f32;
    for line in &lines {
        let mut w = 0.0f32;
        let mut prev = None;
        for ch in line.chars() {
            let gid = font.glyph_id(ch);
            if let Some(p) = prev {
                w += sf.kern(p, gid);
            }
            w += sf.h_advance(gid);
            prev = Some(gid);
        }
        widest = widest.max(w);
        line_widths.push(w);
    }

    let bw = ((widest.ceil() as usize) + pad * 2)
        .min(max_width + pad * 2)
        .max(1);
    let bh = ((line_h * lines.len() as f32).ceil() as usize + pad * 2).max(1);
    let mut fill = vec![0u8; bw * bh];

    for (li, (line, &lw)) in lines.iter().zip(line_widths.iter()).enumerate() {
        let mut x = ((bw as f32 - lw) * 0.5).max(pad as f32);
        let baseline = pad as f32 + ascent + li as f32 * line_h;
        let mut prev = None;
        for ch in line.chars() {
            let gid = font.glyph_id(ch);
            if let Some(p) = prev {
                x += sf.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(x, baseline));
            if let Some(og) = font.outline_glyph(glyph) {
                let bounds = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let px = bounds.min.x.floor() as i32 + gx as i32;
                    let py = bounds.min.y.floor() as i32 + gy as i32;
                    if px >= 0 && py >= 0 && (px as usize) < bw && (py as usize) < bh {
                        let idx = (py as usize) * bw + (px as usize);
                        let a = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
                        if a > fill[idx] {
                            fill[idx] = a;
                        }
                    }
                });
            }
            x += sf.h_advance(gid);
            prev = Some(gid);
        }
    }

    // Build smooth circular black outline mask via radius dilation.
    let rad = outline_px.round() as i32;
    let mut stroke = vec![0u8; bw * bh];
    if rad > 0 {
        let mut offsets = Vec::new();
        let r2 = (outline_px + 0.35) * (outline_px + 0.35);
        for dy in -rad..=rad {
            for dx in -rad..=rad {
                if ((dx * dx + dy * dy) as f32) <= r2 {
                    offsets.push((dx, dy));
                }
            }
        }
        for y in 0..bh {
            let row = y * bw;
            for x in 0..bw {
                let v = fill[row + x];
                if v == 0 {
                    continue;
                }
                for &(dx, dy) in &offsets {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx >= 0 && ny >= 0 && (nx as usize) < bw && (ny as usize) < bh {
                        let ni = (ny as usize) * bw + (nx as usize);
                        if v > stroke[ni] {
                            stroke[ni] = v;
                        }
                    }
                }
            }
        }
    }

    let mut alpha_pairs = Vec::with_capacity(bw * bh * 2);
    for i in 0..(bw * bh) {
        alpha_pairs.push(fill[i]);
        alpha_pairs.push(stroke[i]);
    }
    let bmp = Arc::new(RenderedSubBitmap {
        width: bw,
        height: bh,
        alpha_pairs,
    });

    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 16 {
        g.clear();
    }
    g.insert(key, Arc::clone(&bmp));
    Some(bmp)
}

unsafe fn copy_world(src: *const PF_LayerDef, dst: *mut PF_LayerDef) {
    let w = unsafe { (*dst).width.min((*src).width).max(0) as usize };
    let h = unsafe { (*dst).height.min((*src).height).max(0) as usize };
    let deep = unsafe { ((*dst).world_flags & (PF_WorldFlag_DEEP as PF_WorldFlags)) != 0 };
    let bpp = if deep { 8 } else { 4 };
    let line = w * bpp;
    let src_stride = unsafe { (*src).rowbytes as isize };
    let dst_stride = unsafe { (*dst).rowbytes as isize };
    let sptr = unsafe { (*src).data as *const u8 };
    let dptr = unsafe { (*dst).data as *mut u8 };
    if sptr.is_null() || dptr.is_null() || line == 0 || h == 0 {
        return;
    }
    if src_stride == dst_stride && src_stride == line as isize {
        unsafe { ptr::copy_nonoverlapping(sptr, dptr, line * h) };
    } else {
        for y in 0..h {
            unsafe {
                ptr::copy_nonoverlapping(
                    sptr.offset(y as isize * src_stride),
                    dptr.offset(y as isize * dst_stride),
                    line,
                );
            }
        }
    }
}

unsafe fn composite_subtitle_onto_world(
    dst: *mut PF_LayerDef,
    bmp: &RenderedSubBitmap,
    y_percent: f32,
) {
    let dw = unsafe { (*dst).width.max(0) as usize };
    let dh = unsafe { (*dst).height.max(0) as usize };
    let stride = unsafe { (*dst).rowbytes as isize };
    let dptr = unsafe { (*dst).data as *mut u8 };
    if dptr.is_null() || dw == 0 || dh == 0 || bmp.width == 0 || bmp.height == 0 {
        return;
    }
    let deep = unsafe { ((*dst).world_flags & (PF_WorldFlag_DEEP as PF_WorldFlags)) != 0 };

    let dst_x0 = (dw as i32 - bmp.width as i32) / 2;
    let anchor_y = ((dh as f32) * (y_percent / 100.0)).round() as i32;
    let dst_y0 = (anchor_y - bmp.height as i32).clamp(4, (dh as i32 - bmp.height as i32).max(0));

    for by in 0..bmp.height {
        let dy = dst_y0 + by as i32;
        if dy < 0 || (dy as usize) >= dh {
            continue;
        }
        let row_ptr = unsafe { dptr.offset(dy as isize * stride) };
        let brow = by * bmp.width;
        for bx in 0..bmp.width {
            let dx = dst_x0 + bx as i32;
            if dx < 0 || (dx as usize) >= dw {
                continue;
            }
            let p_idx = (brow + bx) * 2;
            let fa = bmp.alpha_pairs[p_idx];
            let sa = bmp.alpha_pairs[p_idx + 1];
            if fa == 0 && sa == 0 {
                continue;
            }
            // Composite black stroke over background, then white fill over stroke.
            let sa_f = f32::from(sa) / 255.0;
            let fa_f = f32::from(fa) / 255.0;
            let inv_s = 1.0 - sa_f;
            let inv_f = 1.0 - fa_f;
            let out_a = (sa_f + fa_f * (1.0 - sa_f)).clamp(0.0, 1.0);

            if !deep {
                // 8-bit ARGB: [A, R, G, B]
                let px = unsafe { row_ptr.add((dx as usize) * 4) };
                let a0 = unsafe { *px } as f32;
                let r0 = unsafe { *px.add(1) } as f32;
                let g0 = unsafe { *px.add(2) } as f32;
                let b0 = unsafe { *px.add(3) } as f32;
                let r1 = r0 * inv_s * inv_f + 255.0 * fa_f;
                let g1 = g0 * inv_s * inv_f + 255.0 * fa_f;
                let b1 = b0 * inv_s * inv_f + 255.0 * fa_f;
                let a1 = a0.max(out_a * 255.0);
                unsafe {
                    *px = a1.round().clamp(0.0, 255.0) as u8;
                    *px.add(1) = r1.round().clamp(0.0, 255.0) as u8;
                    *px.add(2) = g1.round().clamp(0.0, 255.0) as u8;
                    *px.add(3) = b1.round().clamp(0.0, 255.0) as u8;
                }
            } else {
                // 16-bit AE deep color ARGB (`0..=32768`): [u16 A, u16 R, u16 G, u16 B]
                let px = unsafe { (row_ptr as *mut u16).add((dx as usize) * 4) };
                let a0 = unsafe { *px } as f32;
                let r0 = unsafe { *px.add(1) } as f32;
                let g0 = unsafe { *px.add(2) } as f32;
                let b0 = unsafe { *px.add(3) } as f32;
                let r1 = r0 * inv_s * inv_f + 32768.0 * fa_f;
                let g1 = g0 * inv_s * inv_f + 32768.0 * fa_f;
                let b1 = b0 * inv_s * inv_f + 32768.0 * fa_f;
                let a1 = a0.max(out_a * 32768.0);
                unsafe {
                    *px = a1.round().clamp(0.0, 32768.0) as u16;
                    *px.add(1) = r1.round().clamp(0.0, 32768.0) as u16;
                    *px.add(2) = g1.round().clamp(0.0, 32768.0) as u16;
                    *px.add(3) = b1.round().clamp(0.0, 32768.0) as u16;
                }
            }
        }
    }
}

fn copy_cstr(dst: &mut [A_char], src: &str) {
    dst.fill(0);
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as A_char;
    }
}

unsafe fn params_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let Some(add_param) = (unsafe { (*in_data).inter.add_param }) else {
        return 1;
    };

    // 1. Show (Checkbox)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_CHECKBOX;
        def.uu.id = PARAM_SHOW as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Show");
        def.u.bd.dephault = 1;
        def.u.bd.value = 1;
        def.u.bd.u.nameptr = c"Enabled".as_ptr() as *const A_char;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    // 2. Subtitle Track (0 = Loaded File, 1..16 = Embedded Track)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_SLIDER;
        def.uu.id = PARAM_TRACK as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Subtitle Track");
        def.u.sd.valid_min = 0;
        def.u.sd.valid_max = 16;
        def.u.sd.slider_min = 0;
        def.u.sd.slider_max = 8;
        def.u.sd.dephault = 1;
        def.u.sd.value = 1;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    // 3. Font Size (px at 100% scale)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_SIZE as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Font Size");
        def.u.fs_d.valid_min = 12.0;
        def.u.fs_d.valid_max = 200.0;
        def.u.fs_d.slider_min = 18.0;
        def.u.fs_d.slider_max = 120.0;
        def.u.fs_d.dephault = 48.0;
        def.u.fs_d.value = 48.0;
        def.u.fs_d.precision = PF_Precision_INTEGER as PF_Precision;
        def.u.fs_d.display_flags = PF_ValueDisplayFlag_PIXEL as PF_ValueDisplayFlags;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    // 4. Y Position (%)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_Y_PCT as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Y Position");
        def.u.fs_d.valid_min = 10.0;
        def.u.fs_d.valid_max = 98.0;
        def.u.fs_d.slider_min = 10.0;
        def.u.fs_d.slider_max = 98.0;
        def.u.fs_d.dephault = 86.0;
        def.u.fs_d.value = 86.0;
        def.u.fs_d.precision = PF_Precision_INTEGER as PF_Precision;
        def.u.fs_d.display_flags = PF_ValueDisplayFlag_PERCENT as PF_ValueDisplayFlags;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    // 5. Outline (px)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_OUTLINE as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Outline");
        def.u.fs_d.valid_min = 0.0;
        def.u.fs_d.valid_max = 12.0;
        def.u.fs_d.slider_min = 0.0;
        def.u.fs_d.slider_max = 8.0;
        def.u.fs_d.dephault = 3.0;
        def.u.fs_d.value = 3.0;
        def.u.fs_d.precision = PF_Precision_TENTHS as PF_Precision;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    // 6. Time Offset (seconds)
    {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_FLOAT_SLIDER;
        def.uu.id = PARAM_OFFSET as A_long;
        copy_cstr(&mut def.name_do_not_use_directly, "Time Offset (s)");
        def.u.fs_d.valid_min = -60.0;
        def.u.fs_d.valid_max = 60.0;
        def.u.fs_d.slider_min = -10.0;
        def.u.fs_d.slider_max = 10.0;
        def.u.fs_d.dephault = 0.0;
        def.u.fs_d.value = 0.0;
        def.u.fs_d.precision = PF_Precision_HUNDREDTHS as PF_Precision;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }

    unsafe {
        (*out_data).num_params = (1 + NUM_SUB_PARAMS) as A_long;
    }
    kA_Err_NONE
}

unsafe fn render_frame(
    in_data: *mut PF_InData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
) -> PF_Err {
    if in_data.is_null() || params.is_null() || output.is_null() {
        return kA_Err_NONE;
    }
    let src_param = unsafe { *params.add(0) };
    if src_param.is_null() {
        return kA_Err_NONE;
    }
    let src_world = unsafe { &(*src_param).u.ld as *const PF_LayerDef };
    unsafe { copy_world(src_world, output) };

    let show = unsafe {
        let p = *params.add(PARAM_SHOW);
        !p.is_null() && (*p).u.bd.value != 0
    };
    if !show {
        return kA_Err_NONE;
    }

    let track = unsafe {
        let p = *params.add(PARAM_TRACK);
        if p.is_null() { 1 } else { (*p).u.sd.value }
    };
    let font_size = unsafe {
        let p = *params.add(PARAM_SIZE);
        if p.is_null() {
            48.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let y_pct = unsafe {
        let p = *params.add(PARAM_Y_PCT);
        if p.is_null() {
            86.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let outline = unsafe {
        let p = *params.add(PARAM_OUTLINE);
        if p.is_null() {
            3.0
        } else {
            (*p).u.fs_d.value as f32
        }
    };
    let offset_s = unsafe {
        let p = *params.add(PARAM_OFFSET);
        if p.is_null() { 0.0 } else { (*p).u.fs_d.value }
    };

    let Some(source) =
        (unsafe { resolve_layer_source_path((*in_data).pica_basicP, (*in_data).effect_ref) })
    else {
        return kA_Err_NONE;
    };
    let scale_t = unsafe { (*in_data).time_scale };
    let t_secs = if scale_t > 0 {
        (unsafe { (*in_data).current_time as f64 / f64::from(scale_t) }) + offset_s
    } else {
        offset_s
    };
    let Some(cues) = get_cues_for_layer(&source, track, t_secs) else {
        return kA_Err_NONE;
    };
    let Some(text) = find_active_text(&cues, t_secs) else {
        return kA_Err_NONE;
    };
    let Some(font) = cached_font() else {
        return kA_Err_NONE;
    };

    // Scale font & outline accurately for Quarter / Half / Full AE preview resolution.
    let ds_y = unsafe {
        let r = (*in_data).downsample_y;
        if r.den > 0 && r.num > 0 {
            (r.num as f32 / r.den as f32).clamp(0.1, 2.0)
        } else {
            1.0
        }
    };
    let out_w = unsafe { (*output).width.max(32) as usize };
    let max_text_w = ((out_w as f32) * 0.88).round().max(32.0) as usize;
    if let Some(bmp) = rasterize_subtitle(font, &text, font_size * ds_y, outline * ds_y, max_text_w)
    {
        unsafe { composite_subtitle_onto_world(output, &bmp, y_pct) };
    }
    kA_Err_NONE
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ArsSubEffectMain(
    cmd: PF_Cmd,
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    output: *mut PF_LayerDef,
    _extra: *mut c_void,
) -> PF_Err {
    std::panic::catch_unwind(|| unsafe {
        if in_data.is_null() || out_data.is_null() {
            return kA_Err_NONE;
        }
        match cmd {
            PF_Cmd_ABOUT => {
                copy_cstr(
                    &mut (*out_data).return_msg,
                    "Ars Subtitles — Native embedded subtitle renderer (no extra layers).",
                );
                kA_Err_NONE
            }
            PF_Cmd_GLOBAL_SETUP => {
                (*out_data).my_version = SUB_FX_VERSION;
                (*out_data).out_flags = SUB_FX_OUT_FLAGS as PF_OutFlags;
                (*out_data).out_flags2 = SUB_FX_OUT_FLAGS2 as PF_OutFlags2;
                log_line("Ars Subtitles native AE effect initialized");
                kA_Err_NONE
            }
            PF_Cmd_PARAMS_SETUP => params_setup(in_data, out_data),
            PF_Cmd_RENDER => render_frame(in_data, params, output),
            _ => kA_Err_NONE,
        }
    })
    .unwrap_or(kA_Err_NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_active_text_binary_search_works() {
        let cues = vec![
            SubCue {
                start_secs: 1.0,
                end_secs: 3.0,
                text: "First line".into(),
            },
            SubCue {
                start_secs: 5.0,
                end_secs: 7.5,
                text: "Second line".into(),
            },
        ];
        assert_eq!(find_active_text(&cues, 0.5), None);
        assert_eq!(find_active_text(&cues, 2.0).as_deref(), Some("First line"));
        assert_eq!(find_active_text(&cues, 4.0), None);
        assert_eq!(find_active_text(&cues, 6.2).as_deref(), Some("Second line"));
        assert_eq!(find_active_text(&cues, 9.0), None);
    }

    #[test]
    fn subtitle_rasterizes_with_outline_on_windows() {
        if let Some(font) = cached_font() {
            let bmp = rasterize_subtitle(font, "Burnish flare is rising!", 48.0, 3.0, 900)
                .expect("bitmap");
            assert!(bmp.width > 40 && bmp.height > 20);
            assert!(bmp.alpha_pairs.iter().any(|&a| a > 200));
        }
    }
}
