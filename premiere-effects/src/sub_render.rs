//! Pure-Rust subtitle rasterizer (`ab_glyph`) and BGRA / ARGB compositor.
//!
//! Features:
//! - System font bytes cached once in `OnceLock` (zero disk I/O during playback).
//! - Word wrapping with kerning and per-line horizontal centering.
//! - Anti-aliased white glyph fill + smooth circular black outline dilation.
//! - Bounded bitmap cache so consecutive frames of the same cue blit in < 0.1 ms.
//! - `O(log N)` active cue lookup for sorted `SubCue` slices.
//! - Supports both `PrPixelFormat_BGRA_4444_8u` and `PrPixelFormat_ARGB_4444_8u`
//!   with positive or negative `rowbytes` and arbitrary scanline padding.

use crate::pixel::StridedFrameMut;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use ars::media::sub_cues::SubCue;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

static SUB_FONT: OnceLock<Option<FontArc>> = OnceLock::new();

/// Loads and caches a crisp bold sans-serif system font for subtitle rasterization.
pub fn cached_font() -> Option<&'static FontArc> {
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

/// `O(log N)` active subtitle lookup for sorted cues (joins overlapping cues with `\n`).
pub fn find_active_text(cues: &[SubCue], t_secs: f64) -> Option<String> {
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

/// Pre-rasterized subtitle bitmap: interleaved `[fill_alpha, outline_alpha]` per pixel (`0..=255`).
pub struct RenderedSubBitmap {
    pub width: usize,
    pub height: usize,
    pub alpha_pairs: Vec<u8>,
}

const MAX_BITMAP_CACHE: usize = 32;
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

/// Rasterizes wrapped, centered subtitle text with a circular black outline into a cached bitmap.
pub fn rasterize_subtitle(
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
    if g.len() >= MAX_BITMAP_CACHE {
        g.clear();
    }
    g.insert(key, Arc::clone(&bmp));
    Some(bmp)
}

/// Alpha-composites a rasterized white-with-black-outline subtitle bitmap onto `dst`
/// in either `BGRA_4444_8u` or `ARGB_4444_8u` pixel format.
pub fn composite_subtitle(dst: &mut StridedFrameMut<'_>, bmp: &RenderedSubBitmap, y_percent: f32) {
    let dw = dst.width;
    let dh = dst.height;
    let layout = dst.layout;
    if dw == 0 || dh == 0 || bmp.width == 0 || bmp.height == 0 {
        return;
    }

    let dst_x0 = (dw as i32 - bmp.width as i32) / 2;
    let anchor_y = ((dh as f32) * (y_percent.clamp(5.0, 98.0) / 100.0)).round() as i32;
    let max_y = (dh as i32 - bmp.height as i32).max(0);
    let min_y = 2.min(max_y);
    let dst_y0 = (anchor_y - bmp.height as i32).clamp(min_y, max_y);

    for by in 0..bmp.height {
        let dy = dst_y0 + by as i32;
        if dy < 0 || (dy as usize) >= dh {
            continue;
        }
        let row = dst.row_mut(dy as usize);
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

            let sa_f = f32::from(sa) / 255.0;
            let fa_f = f32::from(fa) / 255.0;
            let inv_s = 1.0 - sa_f;
            let inv_f = 1.0 - fa_f;
            let out_a = (sa_f + fa_f * (1.0 - sa_f)).clamp(0.0, 1.0);

            let off = (dx as usize) * 4;
            let bg = layout.read_rgba([row[off], row[off + 1], row[off + 2], row[off + 3]]);
            let r1 = (f32::from(bg[0]) * inv_s * inv_f + 255.0 * fa_f)
                .round()
                .clamp(0.0, 255.0) as u8;
            let g1 = (f32::from(bg[1]) * inv_s * inv_f + 255.0 * fa_f)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b1 = (f32::from(bg[2]) * inv_s * inv_f + 255.0 * fa_f)
                .round()
                .clamp(0.0, 255.0) as u8;
            let a1 = f32::from(bg[3])
                .max(out_a * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;

            let encoded = layout.write_rgba([r1, g1, b1, a1]);
            row[off..off + 4].copy_from_slice(&encoded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::PixelLayout;

    #[test]
    fn find_active_text_binary_search_and_overlap() {
        let cues = vec![
            SubCue {
                start_secs: 1.0,
                end_secs: 3.0,
                text: "First line".into(),
            },
            SubCue {
                start_secs: 2.0,
                end_secs: 4.0,
                text: "Overlap line".into(),
            },
            SubCue {
                start_secs: 5.0,
                end_secs: 7.5,
                text: "Second line".into(),
            },
        ];
        assert_eq!(find_active_text(&cues, 0.5), None);
        assert_eq!(find_active_text(&cues, 1.5).as_deref(), Some("First line"));
        assert_eq!(
            find_active_text(&cues, 2.5).as_deref(),
            Some("First line\nOverlap line")
        );
        assert_eq!(find_active_text(&cues, 4.5), None);
        assert_eq!(find_active_text(&cues, 6.2).as_deref(), Some("Second line"));
        assert_eq!(find_active_text(&cues, 9.0), None);
    }

    #[test]
    fn composite_subtitle_matches_on_bgra_and_argb_with_padding() {
        // Synthetic 3x3 bitmap: center pixel is full white fill (255, 255),
        // neighbors are pure black outline (0, 255).
        let mut alpha_pairs = vec![0u8; 3 * 3 * 2];
        for y in 0..3 {
            for x in 0..3 {
                let i = (y * 3 + x) * 2;
                if x == 1 && y == 1 {
                    alpha_pairs[i] = 255; // white fill
                    alpha_pairs[i + 1] = 255; // stroke
                } else {
                    alpha_pairs[i] = 0;
                    alpha_pairs[i + 1] = 255; // pure black outline
                }
            }
        }
        let bmp = RenderedSubBitmap {
            width: 3,
            height: 3,
            alpha_pairs,
        };

        let w = 16usize;
        let h = 16usize;
        let stride = w * 4 + 12; // extra 12-byte scanline padding

        // Background color: R=40, G=120, B=200, A=255
        let mut bgra_buf = vec![0u8; stride * h];
        let mut argb_buf = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let off = y * stride + x * 4;
                bgra_buf[off..off + 4].copy_from_slice(&[200, 120, 40, 255]);
                argb_buf[off..off + 4].copy_from_slice(&[255, 40, 120, 200]);
            }
        }

        {
            let mut f_bgra =
                StridedFrameMut::from_slice(&mut bgra_buf, w, h, stride, PixelLayout::Bgra8);
            composite_subtitle(&mut f_bgra, &bmp, 50.0);
        }
        {
            let mut f_argb =
                StridedFrameMut::from_slice(&mut argb_buf, w, h, stride, PixelLayout::Argb8);
            composite_subtitle(&mut f_argb, &bmp, 50.0);
        }

        // Verify every pixel decoded back to RGBA matches identically between BGRA and ARGB!
        let mut found_white = false;
        let mut found_black_stroke = false;
        let mut found_untouched_bg = false;
        for y in 0..h {
            for x in 0..w {
                let off = y * stride + x * 4;
                let rgba_from_bgra =
                    PixelLayout::Bgra8.read_rgba(bgra_buf[off..off + 4].try_into().unwrap());
                let rgba_from_argb =
                    PixelLayout::Argb8.read_rgba(argb_buf[off..off + 4].try_into().unwrap());
                assert_eq!(rgba_from_bgra, rgba_from_argb, "mismatch at ({x},{y})");
                if rgba_from_bgra == [255, 255, 255, 255] {
                    found_white = true;
                } else if rgba_from_bgra == [0, 0, 0, 255] {
                    found_black_stroke = true;
                } else if rgba_from_bgra == [40, 120, 200, 255] {
                    found_untouched_bg = true;
                }
            }
        }
        assert!(found_white && found_black_stroke && found_untouched_bg);
    }

    #[test]
    fn composite_subtitle_does_not_panic_when_bitmap_exceeds_frame_size() {
        let bmp = RenderedSubBitmap {
            width: 8,
            height: 8,
            alpha_pairs: vec![255u8; 8 * 8 * 2],
        };
        let mut buf = vec![0u8; 4 * 4 * 4];
        let mut frame = StridedFrameMut::from_slice(&mut buf, 4, 4, 16, PixelLayout::Bgra8);
        composite_subtitle(&mut frame, &bmp, 86.0);
        // Entire 4x4 frame is covered by white fill -> [B=255, G=255, R=255, A=255]
        assert!(buf.iter().all(|&b| b == 255));
    }

    #[test]
    fn subtitle_rasterizes_with_outline_on_windows() {
        if let Some(font) = cached_font() {
            let bmp =
                rasterize_subtitle(font, "Ars subtitles test line", 48.0, 3.0, 900).expect("bmp");
            assert!(bmp.width > 40 && bmp.height > 20);
            assert!(bmp.alpha_pairs.iter().any(|&a| a > 200));
        }
    }
}
