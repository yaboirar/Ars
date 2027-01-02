//! Shared pure-Rust subtitle rasterizer with per-glyph CJK/Unicode font fallback and CJK wrapping.
//!
//! Used uniformly by After Effects (`Ars Subtitles`), Premiere Pro (`Ars Subtitles`), and
//! EffectCraft (`com.yaboirar.ars.subtitles`) so English, Japanese, Korean, Chinese, Cyrillic,
//! and symbol subtitles all render crisply without missing glyph boxes (`□`) or single-line overflow.
use crate::media::sub_cues::SubCue;
use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Ordered stack of cached system fonts: primary Latin bold font followed by CJK/Unicode fallbacks.
pub struct SubtitleFontStack {
    fonts: Vec<FontArc>,
}

impl SubtitleFontStack {
    pub fn primary(&self) -> &FontArc {
        &self.fonts[0]
    }

    /// Resolves `(font_index, glyph_id)` using the first font in the stack that actually contains `ch`.
    #[inline]
    fn resolve(&self, ch: char) -> (usize, GlyphId) {
        for (idx, font) in self.fonts.iter().enumerate() {
            let gid = font.glyph_id(ch);
            if gid.0 != 0 {
                return (idx, gid);
            }
        }
        (0, self.fonts[0].glyph_id(ch))
    }

    #[inline]
    fn char_advance(&self, scale: PxScale, ch: char) -> f32 {
        let (fi, gid) = self.resolve(ch);
        self.fonts[fi].as_scaled(scale).h_advance(gid)
    }

    fn measure_str(&self, scale: PxScale, s: &str) -> f32 {
        let mut w = 0.0f32;
        let mut prev: Option<(usize, GlyphId)> = None;
        for ch in s.chars() {
            let (fi, gid) = self.resolve(ch);
            let sf = self.fonts[fi].as_scaled(scale);
            if let Some((pfi, pgid)) = prev
                && pfi == fi
            {
                w += sf.kern(pgid, gid);
            }
            w += sf.h_advance(gid);
            prev = Some((fi, gid));
        }
        w
    }
}

static FONT_STACK: OnceLock<Option<SubtitleFontStack>> = OnceLock::new();

fn load_font_candidates(paths: &[PathBuf]) -> Option<FontArc> {
    for path in paths {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(font) = FontArc::try_from_vec(bytes)
        {
            return Some(font);
        }
    }
    None
}

/// Loads and caches the primary bold sans-serif font plus CJK/Unicode fallback fonts once.
pub fn cached_font_stack() -> Option<&'static SubtitleFontStack> {
    FONT_STACK
        .get_or_init(|| {
            let mut fonts: Vec<FontArc> = Vec::new();
            #[cfg(windows)]
            {
                let windir = std::env::var_os("WINDIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
                let fdir = windir.join("Fonts");
                let primary_list: Vec<PathBuf> = [
                    "segoeuib.ttf",
                    "arialbd.ttf",
                    "segoeui.ttf",
                    "arial.ttf",
                    "tahoma.ttf",
                    "calibri.ttf",
                ]
                .into_iter()
                .map(|n| fdir.join(n))
                .collect();
                if let Some(f) = load_font_candidates(&primary_list) {
                    fonts.push(f);
                }
                // CJK (Japanese / Korean / Simplified & Traditional Chinese) + Unicode Symbols
                let fallback_groups: [&[&str]; 4] = [
                    &["YuGothB.ttc", "meiryob.ttc", "msgothic.ttc", "YuGothR.ttc"],
                    &["malgunbd.ttf", "malgun.ttf"],
                    &["msyhbd.ttc", "msjhbd.ttc", "msyh.ttc", "simhei.ttf"],
                    &["seguisym.ttf", "seguiemj.ttf"],
                ];
                for group in fallback_groups {
                    let paths: Vec<PathBuf> = group.iter().map(|n| fdir.join(n)).collect();
                    if let Some(f) = load_font_candidates(&paths) {
                        fonts.push(f);
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let primary_list: Vec<PathBuf> = [
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
                    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
                    "/System/Library/Fonts/Helvetica.ttc",
                ]
                .into_iter()
                .map(PathBuf::from)
                .collect();
                if let Some(f) = load_font_candidates(&primary_list) {
                    fonts.push(f);
                }
                let cjk_list: Vec<PathBuf> = [
                    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
                    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
                    "/System/Library/Fonts/Hiragino Sans GB.ttc",
                ]
                .into_iter()
                .map(PathBuf::from)
                .collect();
                if let Some(f) = load_font_candidates(&cjk_list) {
                    fonts.push(f);
                }
            }
            if fonts.is_empty() {
                None
            } else {
                Some(SubtitleFontStack { fonts })
            }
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

const MAX_BITMAP_CACHE: usize = 24;

struct BitmapLru {
    map: HashMap<BitmapKey, Arc<RenderedSubBitmap>>,
    order: VecDeque<BitmapKey>,
}

static BITMAP_CACHE: OnceLock<Mutex<BitmapLru>> = OnceLock::new();

fn bitmap_cache() -> &'static Mutex<BitmapLru> {
    BITMAP_CACHE.get_or_init(|| {
        Mutex::new(BitmapLru {
            map: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

fn is_cjk_breakable(ch: char) -> bool {
    matches!(
        ch,
        '\u{2E80}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

fn split_long_token(
    stack: &SubtitleFontStack,
    scale: PxScale,
    token: &str,
    max_width: f32,
    out: &mut Vec<String>,
) {
    let mut cur = String::new();
    let mut cur_w = 0.0f32;
    for ch in token.chars() {
        let cw = stack.char_advance(scale, ch);
        if !cur.is_empty() && cur_w + cw > max_width {
            out.push(std::mem::take(&mut cur));
            cur_w = 0.0;
        }
        cur.push(ch);
        cur_w += cw;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
}

fn wrap_lines(
    stack: &SubtitleFontStack,
    scale: PxScale,
    text: &str,
    max_width: f32,
) -> Vec<String> {
    let space_w = stack.char_advance(scale, ' ');
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let has_spaces = trimmed.contains(char::is_whitespace);
        if !has_spaces && trimmed.chars().any(is_cjk_breakable) {
            split_long_token(stack, scale, trimmed, max_width, &mut out);
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0.0f32;
        for word in trimmed.split_whitespace() {
            let word_w = stack.measure_str(scale, word);
            if word_w > max_width && word.chars().any(is_cjk_breakable) {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0.0;
                }
                split_long_token(stack, scale, word, max_width, &mut out);
                continue;
            }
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

/// Rasterizes wrapped, centered subtitle text with a circular black outline and per-glyph
/// CJK/Unicode font fallback into an LRU-cached alpha-pair bitmap.
pub fn rasterize_subtitle(
    stack: &SubtitleFontStack,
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

    {
        let mut g = bitmap_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = g.map.get(&key).cloned() {
            if g.order.back() != Some(&key) {
                g.order.retain(|k| k != &key);
                g.order.push_back(key);
            }
            return Some(hit);
        }
    }

    let scale = PxScale::from(font_px);
    let primary_sf = stack.primary().as_scaled(scale);
    let lines = wrap_lines(stack, scale, text, (max_width as f32).max(40.0));
    if lines.is_empty() {
        return None;
    }

    let ascent = primary_sf.ascent();
    let descent = primary_sf.descent().abs();
    let line_h = (ascent + descent + primary_sf.line_gap().max(font_px * 0.18)).ceil();
    let pad = (outline_px.ceil() as usize) + 3;

    let mut line_widths = Vec::with_capacity(lines.len());
    let mut widest = 0.0f32;
    for line in &lines {
        let w = stack.measure_str(scale, line);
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
        let mut prev: Option<(usize, GlyphId)> = None;
        for ch in line.chars() {
            let (fi, gid) = stack.resolve(ch);
            let font = &stack.fonts[fi];
            let sf = font.as_scaled(scale);
            if let Some((pfi, pgid)) = prev
                && pfi == fi
            {
                x += sf.kern(pgid, gid);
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
            prev = Some((fi, gid));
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
                // Interior solid pixels surrounded by 255 on all 4 sides cannot raise any
                // neighbor's stroke above 255; copy directly and skip radius dilation!
                if v == 255
                    && x > 0
                    && x + 1 < bw
                    && y > 0
                    && y + 1 < bh
                    && fill[row + x - 1] == 255
                    && fill[row + x + 1] == 255
                    && fill[row - bw + x] == 255
                    && fill[row + bw + x] == 255
                {
                    stroke[row + x] = 255;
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

    let mut g = bitmap_cache().lock().unwrap_or_else(|e| e.into_inner());
    while g.map.len() >= MAX_BITMAP_CACHE {
        if let Some(old) = g.order.pop_front() {
            g.map.remove(&old);
        } else {
            break;
        }
    }
    g.map.insert(key.clone(), Arc::clone(&bmp));
    g.order.push_back(key);
    Some(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizer_renders_latin_and_cjk_with_wrapping_on_windows() {
        let Some(stack) = cached_font_stack() else {
            return;
        };
        let en = rasterize_subtitle(stack, "Hello After Effects & Premiere", 42.0, 3.0, 800)
            .expect("latin bmp");
        assert!(en.width > 40 && en.height > 20);
        assert!(en.alpha_pairs.as_chunks::<2>().0.iter().any(|p| p[0] > 180));

        // Japanese CJK sentence without spaces must wrap into multiple lines and emit non-empty fill.
        let jp = rasterize_subtitle(
            stack,
            "これは日本語の字幕テストです長い文章でも自動的に折り返されます",
            42.0,
            3.0,
            320,
        )
        .expect("cjk bmp");
        assert!(jp.width <= 320 + 20);
        assert!(jp.height > en.height, "long CJK line should wrap cleanly");
        assert!(jp.alpha_pairs.as_chunks::<2>().0.iter().any(|p| p[0] > 180));
    }
}
