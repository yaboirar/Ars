//! Auto black-bar detection (`cropdetect`) and Crop / Fit / Fill geometry shared between
//! desktop Ars 0.0.3 and native video-editor plugins (After Effects, etc.).
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = super::vram_cache::BACKGROUND_PROCESS_FLAGS;

/// Detected or user-adjusted active content rectangle inside a video frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub src_w: u32,
    pub src_h: u32,
}

impl CropBox {
    pub fn full(src_w: u32, src_h: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            w: src_w.max(2),
            h: src_h.max(2),
            src_w: src_w.max(2),
            src_h: src_h.max(2),
        }
    }

    pub fn from_insets(
        src_w: u32,
        src_h: u32,
        top: u32,
        bottom: u32,
        left: u32,
        right: u32,
    ) -> Self {
        let sw = src_w.max(2);
        let sh = src_h.max(2);
        let l = left.min(sw.saturating_sub(16));
        let r = right.min(sw.saturating_sub(l + 16));
        let t = top.min(sh.saturating_sub(16));
        let b = bottom.min(sh.saturating_sub(t + 16));
        let w = (sw - l - r).max(16);
        let h = (sh - t - b).max(16);
        Self {
            x: l,
            y: t,
            w: w.max(2),
            h: h.max(2),
            src_w: sw,
            src_h: sh,
        }
    }

    pub fn top(&self) -> u32 {
        self.y
    }

    pub fn bottom(&self) -> u32 {
        self.src_h.saturating_sub(self.y.saturating_add(self.h))
    }

    pub fn left(&self) -> u32 {
        self.x
    }

    pub fn right(&self) -> u32 {
        self.src_w.saturating_sub(self.x.saturating_add(self.w))
    }

    pub fn has_bars(&self) -> bool {
        self.top() >= 4 || self.bottom() >= 4 || self.left() >= 4 || self.right() >= 4
    }

    pub fn bar_summary(&self) -> String {
        let v = self.top() + self.bottom();
        let h = self.left() + self.right();
        match (v >= 4, h >= 4) {
            (true, true) => format!("Letterbox + Pillarbox ({}×{})", self.w, self.h),
            (true, false) => format!("Horizontal bars ({}px / {}px)", self.top(), self.bottom()),
            (false, true) => format!("Vertical bars ({}px / {}px)", self.left(), self.right()),
            (false, false) => "No black bars detected".into(),
        }
    }
}

/// How the cropped content fills the output frame / composition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CropMode {
    /// Remove black bars and output/resize to the exact cropped content dimensions.
    #[default]
    Exact,
    /// Remove black bars and scale uniformly to fill the full frame (no bars left).
    Fill,
    /// Remove black bars and fit cleanly inside the original/target frame.
    Fit,
}

/// Parses FFmpeg `cropdetect` stderr lines (`crop=W:H:X:Y`) using per-frame consensus
/// buckets so occasional full-frame outliers (Alt-Tab desktop, 16:9 menus, overlays) never
/// wipe out real letterbox, pillarbox, or asymmetric single-side black bars.
pub fn parse_cropdetect_output(stderr: &str, src_w: u32, src_h: u32) -> Option<CropBox> {
    if src_w < 16 || src_h < 16 {
        return None;
    }
    let mut samples: Vec<(u32, u32, u32, u32)> = Vec::new();

    for line in stderr.lines() {
        let Some(pos) = line.rfind("crop=") else {
            continue;
        };
        let rest = &line[pos + 5..];
        let token = rest.split_whitespace().next().unwrap_or("");
        let mut parts = token.split(':');
        let (Some(ws), Some(hs), Some(xs), Some(ys)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(w), Ok(h), Ok(x), Ok(y)) = (
            ws.parse::<i32>(),
            hs.parse::<i32>(),
            xs.parse::<i32>(),
            ys.parse::<i32>(),
        ) else {
            continue;
        };
        if w < 32 || h < 32 || x < 0 || y < 0 {
            continue;
        }
        let (w, h, x, y) = (w as u32, h as u32, x as u32, y as u32);
        if x + w > src_w + 2 || y + h > src_h + 2 {
            continue;
        }
        // Ignore nearly-black transition/fade frames (< 15% of frame area).
        if (w as u64 * h as u64) * 100 < (src_w as u64 * src_h as u64) * 15 {
            continue;
        }
        let r = (x + w).min(src_w);
        let b = (y + h).min(src_h);
        if r <= x + 15 || b <= y + 15 {
            continue;
        }
        // Snap tiny < 6px edge noise to full frame per sample before voting.
        let sx = if x < 6 { 0 } else { x & !1 };
        let sy = if y < 6 { 0 } else { y & !1 };
        let sr = if src_w.saturating_sub(r) < 6 {
            src_w
        } else {
            r & !1
        };
        let sb = if src_h.saturating_sub(b) < 6 {
            src_h
        } else {
            b & !1
        };
        if sr > sx + 15 && sb > sy + 15 {
            samples.push((sx, sy, sr, sb));
        }
    }

    if samples.is_empty() {
        return None;
    }

    // Group samples by 8px-quantized edges so minor 2-4px compression jitter votes together.
    type CropRect = (u32, u32, u32, u32);
    let mut buckets: std::collections::HashMap<CropRect, Vec<CropRect>> =
        std::collections::HashMap::new();
    for &s in &samples {
        let key = (s.0 / 8, s.1 / 8, s.2 / 8, s.3 / 8);
        buckets.entry(key).or_default().push(s);
    }

    let total = samples.len();
    // Prefer the strongest cropped consensus bucket if >= 35% of valid frames agree on it.
    let best_cropped = buckets
        .values()
        .filter(|v| {
            v.iter()
                .any(|&(x, y, r, b)| x > 0 || y > 0 || r < src_w || b < src_h)
        })
        .max_by_key(|v| v.len());

    let chosen = if let Some(group) = best_cropped
        && group.len() * 100 >= total * 35
    {
        group.as_slice()
    } else {
        samples.as_slice()
    };

    // Take the outer envelope of the winning consensus bucket so bright edges are never clipped.
    let mut min_x = src_w;
    let mut min_y = src_h;
    let mut max_r = 0u32;
    let mut max_b = 0u32;
    for &(x, y, r, b) in chosen {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_r = max_r.max(r);
        max_b = max_b.max(b);
    }

    let x = min_x & !1;
    let y = min_y & !1;
    let r = max_r.min(src_w) & !1;
    let b = max_b.min(src_h) & !1;
    if r <= x + 15 || b <= y + 15 {
        return None;
    }

    let top = if y < 6 { 0 } else { y };
    let left = if x < 6 { 0 } else { x };
    let bottom = src_h.saturating_sub(b);
    let right = src_w.saturating_sub(r);
    let bottom = if bottom < 6 { 0 } else { bottom };
    let right = if right < 6 { 0 } else { right };

    Some(CropBox::from_insets(src_w, src_h, top, bottom, left, right))
}

/// Pixel-accurate 8-bit grayscale black-bar scanner (`gray.len() == w * h`).
///
/// A column/row is treated as black bar when >= 98.5% of its pixels have luma <= 26,
/// so tiny FPS counters, cursors, watermarks, or compression speckles inside a black bar
/// never break detection (unlike FFmpeg `cropdetect`, which stops at a single bright pixel).
pub fn scan_gray_frame_bars(
    gray: &[u8],
    w: usize,
    h: usize,
    src_w: u32,
    src_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    const LUMA_BLACK: u8 = 26;
    if w < 16 || h < 16 || gray.len() < w * h {
        return None;
    }

    // Allow up to 1.5% non-black pixels per bar line (ignores corner FPS counters / speckles).
    let max_bright_col = ((h as f32) * 0.015).ceil() as usize;
    let max_bright_row = ((w as f32) * 0.015).ceil() as usize;

    let is_black_col = |x: usize| -> bool {
        let mut bright = 0usize;
        for y in 0..h {
            if gray[y * w + x] > LUMA_BLACK {
                bright += 1;
                if bright > max_bright_col {
                    return false;
                }
            }
        }
        true
    };

    let is_black_row = |y: usize| -> bool {
        let row = &gray[y * w..(y + 1) * w];
        let mut bright = 0usize;
        for &px in row {
            if px > LUMA_BLACK {
                bright += 1;
                if bright > max_bright_row {
                    return false;
                }
            }
        }
        true
    };

    // Scan inward until 2 consecutive content lines are found (ignores isolated 1px border lines).
    let mut left = 0usize;
    while left + 2 < w && (is_black_col(left) || is_black_col(left + 1)) {
        left += 1;
    }
    let mut right = w;
    while right > left + 16 && (is_black_col(right - 1) || is_black_col(right - 2)) {
        right -= 1;
    }
    let mut top = 0usize;
    while top + 2 < h && (is_black_row(top) || is_black_row(top + 1)) {
        top += 1;
    }
    let mut bottom = h;
    while bottom > top + 16 && (is_black_row(bottom - 1) || is_black_row(bottom - 2)) {
        bottom -= 1;
    }

    let cw = right.saturating_sub(left);
    let ch = bottom.saturating_sub(top);
    // Ignore nearly-black transition/fade frames (< 15% of frame area).
    if (cw as u64 * ch as u64) * 100 < (w as u64 * h as u64) * 15 {
        return None;
    }

    let scale_x = |v: usize| -> u32 {
        (((v as u64) * (src_w as u64) + (w as u64 / 2)) / (w as u64)).min(src_w as u64) as u32
    };
    let scale_y = |v: usize| -> u32 {
        (((v as u64) * (src_h as u64) + (h as u64 / 2)) / (h as u64)).min(src_h as u64) as u32
    };

    let sx = scale_x(left);
    let sy = scale_y(top);
    let sr = scale_x(right);
    let sb = scale_y(bottom);
    let sx = if sx < 6 { 0 } else { sx & !1 };
    let sy = if sy < 6 { 0 } else { sy & !1 };
    let sr = if src_w.saturating_sub(sr) < 6 {
        src_w
    } else {
        sr & !1
    };
    let sb = if src_h.saturating_sub(sb) < 6 {
        src_h
    } else {
        sb & !1
    };
    if sr > sx + 15 && sb > sy + 15 {
        Some((sx, sy, sr, sb))
    } else {
        None
    }
}

fn resolve_crop_samples(
    samples: &[(u32, u32, u32, u32)],
    focus_sample: Option<(u32, u32, u32, u32)>,
    src_w: u32,
    src_h: u32,
) -> Option<CropBox> {
    if samples.is_empty() && focus_sample.is_none() {
        return None;
    }
    let is_cropped =
        |&(x, y, r, b): &(u32, u32, u32, u32)| x > 0 || y > 0 || r < src_w || b < src_h;

    // If the user's current playhead frame has clean black bars, prefer the consensus bucket
    // matching that playhead frame (so a 4:3 clip with 16:9 menus elsewhere still detects 4:3!).
    let mut all: Vec<(u32, u32, u32, u32)> = samples.to_vec();
    if let Some(fs) = focus_sample {
        all.push(fs);
        if is_cropped(&fs) {
            let fkey = (fs.0 / 8, fs.1 / 8, fs.2 / 8, fs.3 / 8);
            let mut matched: Vec<(u32, u32, u32, u32)> = all
                .iter()
                .copied()
                .filter(|s| (s.0 / 8, s.1 / 8, s.2 / 8, s.3 / 8) == fkey)
                .collect();
            if matched.is_empty() {
                matched.push(fs);
            }
            return envelope_to_cropbox(&matched, src_w, src_h);
        }
    }

    type CropRect = (u32, u32, u32, u32);
    let mut buckets: std::collections::HashMap<CropRect, Vec<CropRect>> =
        std::collections::HashMap::new();
    for &s in &all {
        let key = (s.0 / 8, s.1 / 8, s.2 / 8, s.3 / 8);
        buckets.entry(key).or_default().push(s);
    }

    let total = all.len();
    let best_cropped = buckets
        .values()
        .filter(|v| v.iter().any(is_cropped))
        .max_by_key(|v| v.len());

    let chosen = if let Some(group) = best_cropped
        && group.len() * 100 >= total * 30
    {
        group.as_slice()
    } else {
        all.as_slice()
    };
    envelope_to_cropbox(chosen, src_w, src_h)
}

fn envelope_to_cropbox(chosen: &[(u32, u32, u32, u32)], src_w: u32, src_h: u32) -> Option<CropBox> {
    if chosen.is_empty() {
        return None;
    }
    let mut min_x = src_w;
    let mut min_y = src_h;
    let mut max_r = 0u32;
    let mut max_b = 0u32;
    for &(x, y, r, b) in chosen {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_r = max_r.max(r);
        max_b = max_b.max(b);
    }
    let x = min_x & !1;
    let y = min_y & !1;
    let r = max_r.min(src_w) & !1;
    let b = max_b.min(src_h) & !1;
    if r <= x + 15 || b <= y + 15 {
        return None;
    }
    let top = if y < 6 { 0 } else { y };
    let left = if x < 6 { 0 } else { x };
    let bottom = src_h.saturating_sub(b);
    let right = src_w.saturating_sub(r);
    let bottom = if bottom < 6 { 0 } else { bottom };
    let right = if right < 6 { 0 } else { right };
    Some(CropBox::from_insets(src_w, src_h, top, bottom, left, right))
}

/// Samples up to 6 timestamps (plus an optional `focus_secs` playhead timestamp) in parallel
/// using our pixel-accurate 8-bit grayscale scanner (immune to 10-bit/HDR/corner-overlay quirks).
pub fn detect_black_bars_at(
    ffmpeg: &Path,
    video: &Path,
    duration_secs: f64,
    src_w: u32,
    src_h: u32,
    focus_secs: Option<f64>,
) -> Result<CropBox, String> {
    if src_w < 16 || src_h < 16 {
        return Err("Video dimensions unavailable.".into());
    }
    let dur = duration_secs.max(0.5);
    let scan_w = (src_w.min(1920) & !1).max(16) as usize;
    let scan_h =
        (((src_h as u64 * scan_w as u64) / src_w.max(1) as u64) as u32 & !1).max(16) as usize;
    let frame_bytes = scan_w * scan_h;
    let vf = format!("scale={scan_w}:{scan_h}:flags=fast_bilinear,format=gray");

    let mut timestamps: Vec<(bool, f64)> = Vec::new();
    if let Some(ft) = focus_secs
        && ft.is_finite()
    {
        timestamps.push((true, ft.clamp(0.0, (dur - 0.05).max(0.0))));
    }
    let fractions: &[f64] = if dur <= 3.0 {
        &[0.05, 0.45, 0.80]
    } else {
        &[0.01, 0.14, 0.32, 0.52, 0.72, 0.90]
    };
    for &frac in fractions {
        timestamps.push((false, (dur * frac).clamp(0.0, (dur - 0.1).max(0.0))));
    }

    type FocusRectResult = (bool, Option<(u32, u32, u32, u32)>);
    let results: Vec<FocusRectResult> = std::thread::scope(|scope| {
        let handles: Vec<_> = timestamps
            .iter()
            .map(|&(is_focus, ts)| {
                let vf_ref = vf.as_str();
                scope.spawn(move || {
                    let mut cmd = Command::new(ffmpeg);
                    #[cfg(windows)]
                    cmd.creation_flags(CREATE_NO_WINDOW);
                    cmd.args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-threads",
                        "1",
                        "-protocol_whitelist",
                        "file,pipe",
                    ]);
                    if ts > 0.01 {
                        cmd.args(["-ss", &format!("{ts:.3}")]);
                    }
                    cmd.arg("-i")
                        .arg(super::ffmpeg::ffmpeg_file_arg(video))
                        .args([
                            "-frames:v",
                            "1",
                            "-vf",
                            vf_ref,
                            "-an",
                            "-sn",
                            "-dn",
                            "-f",
                            "rawvideo",
                            "-pix_fmt",
                            "gray",
                            "pipe:1",
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    let sample = cmd
                        .output()
                        .ok()
                        .filter(|o| o.stdout.len() >= frame_bytes)
                        .and_then(|o| {
                            scan_gray_frame_bars(
                                &o.stdout[..frame_bytes],
                                scan_w,
                                scan_h,
                                src_w,
                                src_h,
                            )
                        });
                    (is_focus, sample)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or((false, None)))
            .collect()
    });

    let mut focus_sample = None;
    let mut samples = Vec::new();
    for (is_focus, s) in results {
        if let Some(box4) = s {
            if is_focus {
                focus_sample = Some(box4);
            } else {
                samples.push(box4);
            }
        }
    }

    if let Some(found) = resolve_crop_samples(&samples, focus_sample, src_w, src_h) {
        return Ok(found);
    }
    Ok(CropBox::full(src_w, src_h))
}

/// Queries `ffprobe` for display-oriented video dimensions (swapping width/height when a phone
/// clip carries a 90° or 270° rotation tag or Display Matrix side data).
pub fn probe_display_dims(ffprobe: &Path, video: &Path) -> Option<(u32, u32)> {
    let mut cmd = Command::new(ffprobe);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-protocol_whitelist",
        "file,pipe",
        "-show_entries",
        "stream=width,height:stream_tags=rotate:stream_side_data=rotation",
        "-of",
        "compact=p=0:nk=0",
    ])
    .arg(super::ffmpeg::ffmpeg_file_arg(video))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut width = 0u32;
    let mut height = 0u32;
    let mut rot_deg = 0i32;
    for line in text.lines() {
        for part in line.split('|') {
            if let Some((k, v)) = part.split_once('=') {
                match k.trim() {
                    "width" if width == 0 => width = v.trim().parse().unwrap_or(0),
                    "height" if height == 0 => height = v.trim().parse().unwrap_or(0),
                    "tag:rotate" | "rotation" => {
                        if let Ok(r) = v.trim().parse::<f64>() {
                            rot_deg = (r.round() as i32).rem_euclid(360);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    if rot_deg == 90 || rot_deg == 270 {
        std::mem::swap(&mut width, &mut height);
    }
    Some((width, height))
}

/// Samples across the video using our pixel-accurate grayscale bar scanner to detect
/// horizontal, vertical, or asymmetric single-side black bars.
pub fn detect_black_bars(
    ffmpeg: &Path,
    video: &Path,
    duration_secs: f64,
    src_w: u32,
    src_h: u32,
) -> Result<CropBox, String> {
    detect_black_bars_at(ffmpeg, video, duration_secs, src_w, src_h, None)
}

/// Scans a single rendered still frame (e.g. an After Effects Composition frame exported via
/// `saveFrameToPng`) using our pixel-accurate 8-bit grayscale black-bar scanner.
pub fn detect_black_bars_from_image(
    ffmpeg: &Path,
    image: &Path,
    src_w: u32,
    src_h: u32,
) -> Result<CropBox, String> {
    if src_w < 16 || src_h < 16 {
        return Err("Layer dimensions unavailable.".into());
    }
    let scan_w = (src_w.min(1920) & !1).max(16) as usize;
    let scan_h =
        (((src_h as u64 * scan_w as u64) / src_w.max(1) as u64) as u32 & !1).max(16) as usize;
    let frame_bytes = scan_w * scan_h;
    let vf = format!("scale={scan_w}:{scan_h}:flags=fast_bilinear,format=gray");

    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
    ])
    .arg(super::ffmpeg::ffmpeg_file_arg(image))
    .args([
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "gray",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let out = cmd
        .output()
        .map_err(|e| format!("Failed to scan composition frame: {e}"))?;
    if out.stdout.len() < frame_bytes {
        return Err("Could not decode composition frame for black-bar detection.".into());
    }
    if let Some(sample) =
        scan_gray_frame_bars(&out.stdout[..frame_bytes], scan_w, scan_h, src_w, src_h)
        && let Some(found) = envelope_to_cropbox(&[sample], src_w, src_h)
    {
        return Ok(found);
    }
    Ok(CropBox::full(src_w, src_h))
}

/// Builds the FFmpeg `-vf` filter string for the given `CropBox` and `CropMode`.
pub fn build_crop_vf(crop: CropBox, mode: CropMode) -> String {
    let cw = (crop.w & !1).max(2);
    let ch = (crop.h & !1).max(2);
    let base = format!("crop={cw}:{ch}:{}:{}", crop.x, crop.y);
    let sw = (crop.src_w & !1).max(2);
    let sh = (crop.src_h & !1).max(2);
    match mode {
        CropMode::Exact => base,
        // Stretch the cropped region cleanly to fill the full frame without cutting off any HUD/edges.
        CropMode::Fill => format!("{base},scale={sw}:{sh}:flags=lanczos,setsar=1"),
        CropMode::Fit => format!(
            "{base},scale={sw}:{sh}:force_original_aspect_ratio=decrease:flags=lanczos,pad={sw}:{sh}:(ow-iw)/2:(oh-ih)/2:black"
        ),
    }
}

/// Computes the final output dimensions `(w, h)` produced by `build_crop_vf`.
pub fn output_dimensions(crop: CropBox, mode: CropMode) -> (u32, u32) {
    match mode {
        CropMode::Exact => ((crop.w & !1).max(2), (crop.h & !1).max(2)),
        CropMode::Fill | CropMode::Fit => ((crop.src_w & !1).max(2), (crop.src_h & !1).max(2)),
    }
}

/// Builds a non-colliding sibling output path (`<stem> (cropped).<ext>`).
pub fn crop_output_path(input: &Path) -> std::path::PathBuf {
    let ext = crop_target_ext(input);
    super::fs_safe::non_colliding_output_path(input, ext, "cropped")
        .unwrap_or_else(|_| input.with_file_name(format!("cropped.{ext}")))
}

fn crop_target_ext(input: &Path) -> &'static str {
    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mkv" => "mkv",
        "mov" => "mov",
        "webm" => "webm",
        _ => "mp4",
    }
}

fn audio_can_copy(codec: &str, out_ext: &str) -> bool {
    let c = codec.to_ascii_lowercase();
    match out_ext {
        "mkv" => true,
        "webm" => matches!(c.as_str(), "opus" | "vorbis"),
        "mov" => matches!(
            c.as_str(),
            "aac"
                | "mp3"
                | "ac3"
                | "eac3"
                | "alac"
                | "pcm_s16le"
                | "pcm_s24le"
                | "pcm_s32le"
                | "pcm_f32le"
        ),
        _ => matches!(
            c.as_str(),
            "aac" | "mp3" | "ac3" | "eac3" | "opus" | "flac" | "alac"
        ),
    }
}

/// Runs FFmpeg to crop/remove black bars and apply Exact / Fill / Fit framing, using Ars's
/// crash-safe `.ars-tmp-<pid>` guard, Job Object / PDEATHSIG orphan protection, encoder
/// probing (GPU hardware acceleration with automatic CPU fallback), container-compatible audio
/// handling, free-space check, `ffprobe` stream verification, and atomic Recycle-Bin replacement
/// when `replace_original` is enabled.
#[allow(clippy::too_many_arguments)]
pub fn run_crop_file(
    paths: &super::install::FfmpegPaths,
    input: &Path,
    crop: CropBox,
    mode: CropMode,
    accel: super::compress::EncodeAccel,
    cached_caps: Option<&super::compress::EncoderCaps>,
    replace_original: bool,
    duration_secs: f64,
    cancel: &std::sync::atomic::AtomicBool,
    mut on_progress: impl FnMut(f32),
) -> Result<super::SavedFile, String> {
    use super::{
        MediaError, StreamKind,
        compress::{AudioEncoder, VideoCodec, VideoEncoder, probe_encoders},
        ffmpeg::{FfmpegBackend, base_args, ffmpeg_file_arg, push, push_input},
        fs_safe,
        process::{ProcessError, run_command_cancelable},
    };
    use std::ffi::OsString;

    let (dir, src_bytes) = fs_safe::folder_and_size(input).map_err(|e| e.message().to_owned())?;
    fs_safe::sweep_stale_temps_in_dir(dir);
    fs_safe::check_free_space(dir, fs_safe::required_space_for(src_bytes))?;

    let backend = FfmpegBackend::new(paths.clone());
    let src_probe = backend
        .probe_with_cancel(input, cancel)
        .map_err(|e| match e {
            MediaError::Canceled => "Canceled.".to_owned(),
            other => other.message().to_owned(),
        })?;
    let audio_streams: Vec<_> = src_probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .collect();

    let out_ext = crop_target_ext(input);
    let src_same_ext = input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(out_ext));
    let final_target = if replace_original && src_same_ext {
        input.to_path_buf()
    } else if replace_original {
        input.with_extension(out_ext)
    } else {
        fs_safe::non_colliding_output_path(input, out_ext, "cropped")?
    };

    let probed_caps;
    let caps = match cached_caps {
        Some(c) => c,
        None => {
            probed_caps = probe_encoders(&paths.ffmpeg)?;
            &probed_caps
        }
    };
    let v_enc = caps.pick_video_for(out_ext, VideoCodec::H264, accel)?;
    let can_copy_audio = audio_streams
        .iter()
        .all(|s| audio_can_copy(&s.codec, out_ext));
    let a_enc = if !audio_streams.is_empty() && !can_copy_audio {
        Some(caps.pick_audio(out_ext)?)
    } else {
        None
    };

    let guard = fs_safe::TempFileGuard::new(dir, out_ext).map_err(|e| e.message().to_owned())?;
    let vf = build_crop_vf(crop, mode);
    let eff_dur = src_probe.duration_secs.unwrap_or(duration_secs);

    let build_args = |enc: VideoEncoder| -> Vec<OsString> {
        let mut args: Vec<OsString> = base_args();
        if enc.is_vaapi() {
            push_input(
                &mut args,
                &["-vaapi_device", "/dev/dri/renderD128"],
                "",
                input,
            );
            let vaapi_vf = format!("{vf},format=nv12,hwupload");
            push(&mut args, &["-vf", &vaapi_vf, "-map", "0:v:0"]);
        } else {
            push_input(&mut args, &[], "", input);
            push(&mut args, &["-vf", &vf, "-map", "0:v:0"]);
        }
        if !audio_streams.is_empty() {
            push(&mut args, &["-map", "0:a?"]);
        }
        if enc.is_hardware() {
            push(&mut args, &["-filter_threads", "2", "-threads", "2"]);
        } else {
            let enc_threads = super::vram_cache::recommended_encode_threads().to_string();
            push(
                &mut args,
                &["-filter_threads", "2", "-threads", &enc_threads],
            );
        }
        push(&mut args, &["-c:v", enc.ffmpeg_name()]);
        match enc {
            VideoEncoder::H264Nvenc => {
                push(
                    &mut args,
                    &[
                        "-rc",
                        "vbr",
                        "-cq",
                        "19",
                        "-b:v",
                        "0",
                        "-preset",
                        "p5",
                        "-spatial-aq",
                        "1",
                        "-temporal-aq",
                        "1",
                        "-pix_fmt",
                        "yuv420p",
                    ],
                );
            }
            VideoEncoder::H264Qsv => {
                push(
                    &mut args,
                    &[
                        "-global_quality",
                        "19",
                        "-preset",
                        "medium",
                        "-pix_fmt",
                        "nv12",
                    ],
                );
            }
            VideoEncoder::H264Amf => {
                push(
                    &mut args,
                    &[
                        "-quality", "quality", "-rc", "cqp", "-qp_i", "19", "-qp_p", "19",
                        "-pix_fmt", "yuv420p",
                    ],
                );
            }
            VideoEncoder::H264Mf => {
                push(
                    &mut args,
                    &[
                        "-rate_control",
                        "quality",
                        "-quality",
                        "85",
                        "-pix_fmt",
                        "nv12",
                    ],
                );
            }
            VideoEncoder::H264Vaapi => {
                push(&mut args, &["-rc_mode", "CQP", "-qp", "19"]);
            }
            VideoEncoder::LibX264 => {
                push(
                    &mut args,
                    &["-crf", "18", "-preset", "medium", "-pix_fmt", "yuv420p"],
                );
            }
            VideoEncoder::LibOpenH264 => {
                push(&mut args, &["-pix_fmt", "yuv420p", "-b:v", "6000k"]);
            }
            VideoEncoder::Mpeg4 => {
                push(&mut args, &["-pix_fmt", "yuv420p", "-q:v", "3"]);
            }
            VideoEncoder::LibVpxVp9 => {
                push(&mut args, &["-crf", "24", "-b:v", "0", "-cpu-used", "4"]);
            }
            VideoEncoder::LibVpx => {
                push(&mut args, &["-crf", "10", "-b:v", "4M"]);
            }
            _ => {
                push(&mut args, &["-pix_fmt", "yuv420p"]);
            }
        }
        push(
            &mut args,
            &[
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
            ],
        );
        if !audio_streams.is_empty() {
            if let Some(ae) = a_enc {
                let kbps = match ae {
                    AudioEncoder::Aac => "192k",
                    AudioEncoder::LibOpus => "160k",
                    AudioEncoder::LibVorbis => "192k",
                };
                push(&mut args, &["-c:a", ae.ffmpeg_name(), "-b:a", kbps]);
            } else {
                push(&mut args, &["-c:a", "copy"]);
            }
        }
        if out_ext == "mp4" || out_ext == "mov" {
            push(&mut args, &["-movflags", "+faststart"]);
        }
        args.push(ffmpeg_file_arg(&guard.0));
        args
    };

    let mut run_enc = |enc: VideoEncoder| {
        let args = build_args(enc);
        let mut cb = |line: &str| {
            if let Some(us_str) = line.strip_prefix("out_time_us=")
                && let Ok(us) = us_str.trim().parse::<f64>()
                && eff_dur > 0.05
            {
                let frac = ((us / 1_000_000.0) / eff_dur).clamp(0.0, 0.99);
                on_progress(frac as f32);
            }
        };
        run_command_cancelable(&paths.ffmpeg, &args, cancel, Some(&mut cb)).map_err(|e| match e {
            ProcessError::Canceled => "Canceled.".to_owned(),
            ProcessError::Io(msg) => format!("Failed to start FFmpeg: {msg}"),
        })
    };

    let mut proc_out = run_enc(v_enc)?;
    if !proc_out.success
        && v_enc.is_hardware()
        && !cancel.load(std::sync::atomic::Ordering::Relaxed)
        && let Ok(cpu_enc) = caps.pick_video(out_ext)
        && cpu_enc != v_enc
    {
        proc_out = run_enc(cpu_enc)?;
    }

    if !proc_out.success {
        let detail = proc_out
            .stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("FFmpeg crop failed.");
        return Err(format!("FFmpeg crop failed: {detail}"));
    }

    let expect_audio = !audio_streams.is_empty();
    let saved = fs_safe::place(
        &guard.0,
        input,
        &final_target,
        replace_original,
        cancel,
        |temp| {
            let probe = backend
                .probe_with_cancel(temp, cancel)
                .map_err(|e| match e {
                    MediaError::Canceled => "Canceled.".to_owned(),
                    other => other.message().to_owned(),
                })?;
            let has_video = probe.streams.iter().any(|s| s.kind == StreamKind::Video);
            if !has_video {
                return Err("Output contains no video stream.".into());
            }
            if expect_audio && !probe.streams.iter().any(|s| s.kind == StreamKind::Audio) {
                return Err("Output lost its audio stream.".into());
            }
            Ok(())
        },
    )
    .map_err(|e| match e {
        MediaError::Canceled => "Canceled.".to_owned(),
        other => other.message().to_owned(),
    })?;

    on_progress(1.0);
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_letterbox_union_without_overcropping() {
        let log = "\
[Parsed_cropdetect_0 @ 000] x1:0 x2:1919 y1:140 y2:939 w:1920 h:800 x:0 y:140 pts:1 crop=1920:800:0:140
[Parsed_cropdetect_0 @ 000] x1:0 x2:1919 y1:138 y2:941 w:1920 h:804 x:0 y:138 pts:2 crop=1920:804:0:138
[Parsed_cropdetect_0 @ 000] x1:0 x2:1919 y1:400 y2:600 w:1920 h:200 x:0 y:400 pts:3 crop=1920:200:0:400
";
        let c = parse_cropdetect_output(log, 1920, 1080).unwrap();
        assert_eq!(c.x, 0);
        assert_eq!(c.y, 138);
        assert_eq!(c.w, 1920);
        assert_eq!(c.h, 804);
        assert_eq!(c.top(), 138);
        assert_eq!(c.bottom(), 138);
        assert!(c.has_bars());
    }

    #[test]
    fn parses_pillarbox_and_builds_filters() {
        let log = "[cropdetect] crop=1440:1080:240:0\n";
        let c = parse_cropdetect_output(log, 1920, 1080).unwrap();
        assert_eq!((c.left(), c.right(), c.w, c.h), (240, 240, 1440, 1080));
        assert_eq!(build_crop_vf(c, CropMode::Exact), "crop=1440:1080:240:0");
        assert_eq!(
            build_crop_vf(c, CropMode::Fill),
            "crop=1440:1080:240:0,scale=1920:1080:flags=lanczos,setsar=1"
        );
        assert!(build_crop_vf(c, CropMode::Fit).contains("force_original_aspect_ratio=decrease"));
    }

    #[test]
    fn detects_asymmetric_single_side_bar_despite_16x9_outlier_frames() {
        // 4:3 left-aligned OBS recording (1440x1080) with a 16:9 Alt-Tab outlier timestamp.
        let log = "\
[cropdetect] crop=1440:1080:0:0
[cropdetect] crop=1440:1080:0:0
[cropdetect] crop=1440:1080:0:0
[cropdetect] crop=1440:1080:0:0
[cropdetect] crop=1920:1080:0:0
";
        let c = parse_cropdetect_output(log, 1920, 1080).unwrap();
        assert_eq!((c.left(), c.right(), c.top(), c.bottom()), (0, 480, 0, 0));
        assert_eq!((c.w, c.h), (1440, 1080));
    }

    #[test]
    fn gray_scanner_detects_4x3_bar_even_with_corner_overlay_and_focus_priority() {
        // 1920x1080 grayscale frame: bright Valorant gameplay on [0..1440), pitch black on [1440..1920),
        // PLUS a bright 40x10 FPS overlay inside the black bar at x=1860..1900, y=8..18!
        let (w, h) = (1920usize, 1080usize);
        let mut frame = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..1440 {
                frame[y * w + x] = 140;
            }
        }
        // Inject FPS overlay inside right black bar (would break ffmpeg cropdetect!)
        for y in 8..18 {
            for x in 1860..1900 {
                frame[y * w + x] = 250;
            }
        }
        let detected = scan_gray_frame_bars(&frame, w, h, 1920, 1080).unwrap();
        assert_eq!(detected, (0, 0, 1440, 1080));

        // Even if 5 other timestamps were full 16:9 desktop, focus_sample at current playhead wins!
        let other = vec![(0, 0, 1920, 1080); 5];
        let c = resolve_crop_samples(&other, Some(detected), 1920, 1080).unwrap();
        assert_eq!((c.left(), c.right(), c.w, c.h), (0, 480, 1440, 1080));
    }

    #[test]
    fn odd_inset_scrub_stays_smooth_while_output_stays_even() {
        let c = CropBox::from_insets(1920, 1080, 0, 0, 0, 239);
        assert_eq!(c.right(), 239);
        assert_eq!(output_dimensions(c, CropMode::Exact), (1680, 1080));
        assert_eq!(build_crop_vf(c, CropMode::Exact), "crop=1680:1080:0:0");
    }
}
