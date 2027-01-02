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
pub use ars::media::sub_render::{
    RenderedSubBitmap, cached_font_stack, find_active_text, rasterize_subtitle,
};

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

    let by_start = (-dst_y0).max(0) as usize;
    let by_end = (dh as i32 - dst_y0).clamp(0, bmp.height as i32) as usize;
    let bx_start = (-dst_x0).max(0) as usize;
    let bx_end = (dw as i32 - dst_x0).clamp(0, bmp.width as i32) as usize;

    // Pure integer fixed-point 8-bit compositor (zero float conversions per pixel).
    for by in by_start..by_end {
        let dy = (dst_y0 + by as i32) as usize;
        let row = dst.row_mut(dy);
        let brow = by * bmp.width;
        for bx in bx_start..bx_end {
            let p_idx = (brow + bx) * 2;
            let fa = u32::from(bmp.alpha_pairs[p_idx]);
            let sa = u32::from(bmp.alpha_pairs[p_idx + 1]);
            if fa == 0 && sa == 0 {
                continue;
            }
            let off = ((dst_x0 + bx as i32) as usize) * 4;
            if fa == 255 {
                let encoded = layout.write_rgba([255, 255, 255, 255]);
                row[off..off + 4].copy_from_slice(&encoded);
                continue;
            }
            let inv_sf = (255 - sa) * (255 - fa);
            let add_f = fa * 255 * 255;
            let out_a = sa + ((fa * (255 - sa) + 127) / 255);

            let bg = layout.read_rgba([row[off], row[off + 1], row[off + 2], row[off + 3]]);
            let r1 = ((u32::from(bg[0]) * inv_sf + add_f + 32512) / 65025).min(255) as u8;
            let g1 = ((u32::from(bg[1]) * inv_sf + add_f + 32512) / 65025).min(255) as u8;
            let b1 = ((u32::from(bg[2]) * inv_sf + add_f + 32512) / 65025).min(255) as u8;
            let a1 = u32::from(bg[3]).max(out_a).min(255) as u8;

            let encoded = layout.write_rgba([r1, g1, b1, a1]);
            row[off..off + 4].copy_from_slice(&encoded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::PixelLayout;
    use ars::media::sub_cues::SubCue;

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
        if let Some(font) = cached_font_stack() {
            let bmp =
                rasterize_subtitle(font, "Ars subtitles test line", 48.0, 3.0, 900).expect("bmp");
            assert!(bmp.width > 40 && bmp.height > 20);
            assert!(bmp.alpha_pairs.iter().any(|&a| a > 200));
        }
    }
}
