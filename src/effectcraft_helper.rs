//! Pure-Rust native EffectCraft External Effect Helper (Protocol v1).
//!
//! Invoked via `Ars.exe --effectcraft-helper` (or hardlinked/copied as
//! `effectcraft-helper-ars.exe --effectcraft-helper`).
//!
//! Protocol contract (`storytold/effectcraft` `crates/helper-host/src/protocol.rs`):
//! - Stdin: one JSON `Request` per line (capped at 256 MiB).
//! - Stdout: every `Reply` line MUST start with `@ec-helper ` followed by compact JSON and `\n`,
//!   flushed immediately. Nothing else is ever written to stdout.
//! - Pixel buffers live in the shared frame exchange file opened during `hello`: tightly packed
//!   premultiplied RGBA `f32` in native byte order (16 bytes/pixel, row 0 on top).
//! - `destroy` and `shutdown` send no reply; `shutdown` or EOF exits cleanly with code 0.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use serde::{Deserialize, Serialize};

use crate::media::crop::{self, CropBox};
use crate::media::sub_cues::{self, SubCue};

/// EffectCraft external helper protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// EffectCraft plug-in API version advertised in manifests.
pub const PLUGIN_API_VERSION: u32 = 2;

/// Mandatory prefix on every stdout protocol reply line.
pub const MAGIC: &str = "@ec-helper ";

/// CLI argument EffectCraft passes when launching helpers.
pub const HELPER_ARG: &str = "--effectcraft-helper";

/// Maximum accepted JSON request line length (4 MiB).
pub const MAX_LINE: u64 = 4 << 20;

/// Maximum pixel count per image (16384 x 16384).
pub const MAX_PIXELS: u64 = 1 << 28;

/// Bytes per pixel in the frame exchange file: premultiplied RGBA `f32`, native byte order.
pub const PIXEL_BYTES: u64 = 16;

/// Stable reverse-domain ID for Ars Black Bar Crop.
pub const EFFECT_CROP_ID: &str = "com.yaboirar.ars.crop";

/// Stable reverse-domain ID for Ars Subtitles.
pub const EFFECT_SUBTITLES_ID: &str = "com.yaboirar.ars.subtitles";

const MAX_CACHE_ENTRIES: usize = 32;

fn one() -> f64 {
    1.0
}

fn default_hundred() -> f64 {
    100.0
}

fn default_two() -> u8 {
    2
}

/// An image slice inside the frame exchange file.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub offset: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub origin: [f64; 2],
    #[serde(default = "one")]
    pub scale: f64,
}

impl ImageRef {
    /// Total pixel count if within [`MAX_PIXELS`].
    pub fn pixels(&self) -> Option<usize> {
        let n = u64::from(self.width).checked_mul(u64::from(self.height))?;
        (n <= MAX_PIXELS)
            .then_some(n)
            .and_then(|v| usize::try_from(v).ok())
    }

    /// Total byte length in the frame exchange file.
    pub fn bytes(&self) -> Option<u64> {
        u64::try_from(self.pixels()?).ok()?.checked_mul(PIXEL_BYTES)
    }
}

/// One render request from EffectCraft.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderRequest {
    pub effect: String,
    pub instance: u64,
    pub time: f64,
    pub frame: ImageRef,
    pub layer_size: [f64; 2],
    pub flat: Vec<f64>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub key_times: BTreeMap<String, Vec<f64>>,
    pub frame_rate: f64,
    #[serde(default)]
    pub frame_range: Option<(f64, f64)>,
}

/// EffectCraft -> helper request messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello {
        version: u32,
        frames: String,
    },
    Describe,
    Load {
        path: String,
    },
    Padding {
        effect: String,
        instance: u64,
        time: f64,
        scale: f64,
        layer_size: [f64; 2],
        flat: Vec<f64>,
        #[serde(default)]
        texts: Vec<String>,
    },
    Render(RenderRequest),
    Image {
        image: Option<ImageRef>,
    },
    Params {
        values: Option<(Vec<f64>, Vec<String>)>,
    },
    Destroy {
        instance: u64,
    },
    Ping,
    Shutdown,
}

/// Plug-in API 2 parameter kind (`effectcraft-effects::plugin::PluginParamKind`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PluginParamKind {
    Slider {
        default: f64,
        #[serde(default)]
        min: f64,
        #[serde(default = "default_hundred")]
        max: f64,
        #[serde(default, rename = "sliderMin", skip_serializing_if = "Option::is_none")]
        slider_min: Option<f64>,
        #[serde(default, rename = "sliderMax", skip_serializing_if = "Option::is_none")]
        slider_max: Option<f64>,
        #[serde(default = "default_two")]
        decimals: u8,
        #[serde(default)]
        integer: bool,
    },
    Checkbox {
        #[serde(default)]
        default: bool,
    },
    Popup {
        options: Vec<String>,
        #[serde(default)]
        default: u32,
    },
    Text {
        #[serde(default)]
        default: String,
    },
}

impl PluginParamKind {
    fn flat_width(&self) -> usize {
        match self {
            Self::Text { .. } => 0,
            Self::Slider { .. } | Self::Checkbox { .. } | Self::Popup { .. } => 1,
        }
    }

    fn is_text(&self) -> bool {
        matches!(self, Self::Text { .. })
    }

    fn default_f64(&self) -> f64 {
        match self {
            Self::Slider { default, .. } => *default,
            Self::Checkbox { default } => {
                if *default {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Popup { default, .. } => f64::from(*default),
            Self::Text { .. } => 0.0,
        }
    }

    fn default_text(&self) -> &str {
        match self {
            Self::Text { default } => default.as_str(),
            _ => "",
        }
    }
}

/// Plug-in API 2 parameter descriptor (`effectcraft-effects::plugin::PluginParam`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginParam {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(flatten)]
    pub kind: PluginParamKind,
}

/// Plug-in API 2 effect manifest (`effectcraft-effects::plugin::PluginManifest`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub api: u32,
    pub id: String,
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<PluginParam>,
}

/// One effect advertised in `Reply::Effects`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteEffect {
    pub manifest: PluginManifest,
    #[serde(default)]
    pub padding: bool,
}

/// Helper -> EffectCraft reply messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Reply {
    Hello {
        version: u32,
        name: String,
        #[serde(default)]
        helper_version: String,
        #[serde(default)]
        loads: Vec<String>,
    },
    Effects {
        effects: Vec<RemoteEffect>,
        #[serde(default)]
        errors: Vec<String>,
    },
    Padding {
        pixels: u32,
    },
    Done,
    Error {
        message: String,
    },
    Pong,
}

/// Formats one protocol reply line with the mandatory `@ec-helper ` prefix and trailing newline.
pub fn format_reply_line(reply: &Reply) -> Result<String, String> {
    serde_json::to_string(reply)
        .map(|json| format!("{MAGIC}{json}\n"))
        .map_err(|e| e.to_string())
}

/// Builds the manifest for `com.yaboirar.ars.crop`.
pub fn crop_manifest() -> PluginManifest {
    PluginManifest {
        api: PLUGIN_API_VERSION,
        id: EFFECT_CROP_ID.to_owned(),
        name: "Ars Black Bar Crop".to_owned(),
        category: "Ars".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        author: "Ars".to_owned(),
        description: "Remove letterbox or pillarbox black bars using Crop, Fill, or Fit."
            .to_owned(),
        params: vec![
            PluginParam {
                id: "mode".to_owned(),
                name: "Mode".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Popup {
                    options: vec!["Crop".to_owned(), "Fill".to_owned(), "Fit".to_owned()],
                    default: 0,
                },
            },
            PluginParam {
                id: "top".to_owned(),
                name: "Top".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: 0.0,
                    max: 2000.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "bottom".to_owned(),
                name: "Bottom".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: 0.0,
                    max: 2000.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "left".to_owned(),
                name: "Left".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: 0.0,
                    max: 2000.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "right".to_owned(),
                name: "Right".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: 0.0,
                    max: 2000.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "auto_detect".to_owned(),
                name: "Auto Detect".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Checkbox { default: false },
            },
            PluginParam {
                id: "source_file".to_owned(),
                name: "Source File".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Text {
                    default: String::new(),
                },
            },
        ],
    }
}

/// Builds the manifest for `com.yaboirar.ars.subtitles`.
pub fn subtitles_manifest() -> PluginManifest {
    PluginManifest {
        api: PLUGIN_API_VERSION,
        id: EFFECT_SUBTITLES_ID.to_owned(),
        name: "Ars Subtitles".to_owned(),
        category: "Ars".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        author: "Ars".to_owned(),
        description: "Render external SRT, ASS, VTT or embedded MKV and WebM subtitles.".to_owned(),
        params: vec![
            PluginParam {
                id: "source_file".to_owned(),
                name: "Source File".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Text {
                    default: String::new(),
                },
            },
            PluginParam {
                id: "track".to_owned(),
                name: "Track".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: 0.0,
                    max: 16.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "font_size".to_owned(),
                name: "Font Size".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 48.0,
                    min: 16.0,
                    max: 160.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 0,
                    integer: true,
                },
            },
            PluginParam {
                id: "y_pos".to_owned(),
                name: "Vertical Position".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 86.0,
                    min: 5.0,
                    max: 98.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 1,
                    integer: false,
                },
            },
            PluginParam {
                id: "outline".to_owned(),
                name: "Outline".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 3.0,
                    min: 0.0,
                    max: 12.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 1,
                    integer: false,
                },
            },
            PluginParam {
                id: "time_offset".to_owned(),
                name: "Time Offset".to_owned(),
                group: String::new(),
                kind: PluginParamKind::Slider {
                    default: 0.0,
                    min: -60.0,
                    max: 60.0,
                    slider_min: None,
                    slider_max: None,
                    decimals: 2,
                    integer: false,
                },
            },
        ],
    }
}

/// Typed lookup helper matching `effectcraft-effects::plugin::PluginParams`.
struct ParamView<'a> {
    manifest: &'a PluginManifest,
    flat: &'a [f64],
    texts: &'a [String],
}

impl<'a> ParamView<'a> {
    fn f(&self, id: &str) -> f64 {
        let mut at = 0usize;
        for p in &self.manifest.params {
            let w = p.kind.flat_width();
            if p.id == id {
                return self
                    .flat
                    .get(at)
                    .copied()
                    .filter(|v| v.is_finite())
                    .unwrap_or_else(|| p.kind.default_f64());
            }
            at += w;
        }
        0.0
    }

    fn b(&self, id: &str) -> bool {
        self.f(id) != 0.0
    }

    fn text(&self, id: &str) -> &str {
        let mut at = 0usize;
        for p in &self.manifest.params {
            if p.kind.is_text() {
                if p.id == id {
                    return self
                        .texts
                        .get(at)
                        .map(String::as_str)
                        .unwrap_or_else(|| p.kind.default_text());
                }
                at += 1;
            }
        }
        ""
    }
}

/// Bounded read/write view over EffectCraft's shared frame exchange file.
struct FrameExchange {
    file: File,
}

impl FrameExchange {
    fn open(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("cannot open frame exchange file: {e}"))?;
        Ok(Self { file })
    }

    fn checked_bounds(&self, image: &ImageRef) -> Result<(usize, u64), String> {
        let pixels = image
            .pixels()
            .ok_or_else(|| format!("image {}x{} exceeds limit", image.width, image.height))?;
        let byte_len = image
            .bytes()
            .ok_or_else(|| "image byte size overflow".to_owned())?;
        let end = image
            .offset
            .checked_add(byte_len)
            .ok_or_else(|| "frame offset overflow".to_owned())?;
        let file_len = self
            .file
            .metadata()
            .map_err(|e| format!("frame exchange stat failed: {e}"))?
            .len();
        if end > file_len {
            return Err(format!(
                "frame slice [{}..{}] exceeds exchange file size ({file_len})",
                image.offset, end
            ));
        }
        Ok((pixels, byte_len))
    }

    fn read_pixels(&mut self, image: &ImageRef) -> Result<Vec<[f32; 4]>, String> {
        let (pixels, _) = self.checked_bounds(image)?;
        if pixels == 0 {
            return Ok(Vec::new());
        }
        let mut out = vec![[0.0f32; 4]; pixels];
        self.file
            .seek(SeekFrom::Start(image.offset))
            .map_err(|e| format!("frame exchange seek failed: {e}"))?;
        self.file
            .read_exact(bytemuck::cast_slice_mut(&mut out))
            .map_err(|e| format!("frame exchange read failed: {e}"))?;
        Ok(out)
    }

    fn write_pixels(&mut self, image: &ImageRef, pixels: &[[f32; 4]]) -> Result<(), String> {
        let (expected, _) = self.checked_bounds(image)?;
        if expected != pixels.len() {
            return Err(format!(
                "pixel buffer size mismatch: expected {expected}, got {}",
                pixels.len()
            ));
        }
        if expected == 0 {
            return Ok(());
        }
        self.file
            .seek(SeekFrom::Start(image.offset))
            .map_err(|e| format!("frame exchange seek failed: {e}"))?;
        self.file
            .write_all(bytemuck::cast_slice(pixels))
            .map_err(|e| format!("frame exchange write failed: {e}"))?;
        Ok(())
    }
}

fn clean_user_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn file_fingerprint(path: &Path) -> Option<(String, u128, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let norm = path.to_string_lossy().to_ascii_lowercase();
    Some((norm, mtime, meta.len()))
}

// ---------------------------------------------------------------------------
// Effect 1: Ars Black Bar Crop (`com.yaboirar.ars.crop`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CropCacheKey {
    path_lower: String,
    mtime_nanos: u128,
    file_len: u64,
}

static CROP_CACHE: OnceLock<Mutex<HashMap<CropCacheKey, Option<CropBox>>>> = OnceLock::new();

fn detect_cached_source_crop(path: &Path, fallback_w: u32, fallback_h: u32) -> Option<CropBox> {
    let (path_lower, mtime_nanos, file_len) = file_fingerprint(path)?;
    let key = CropCacheKey {
        path_lower,
        mtime_nanos,
        file_len,
    };

    let cache = CROP_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
    {
        return hit;
    }

    let detected = (|| -> Option<CropBox> {
        let (ffmpeg, ffprobe) = crate::discover_ffmpeg_pair()?;
        let (src_w, src_h) =
            crop::probe_display_dims(&ffprobe, path).unwrap_or((fallback_w, fallback_h));
        let duration = crate::probe_media_file(path)
            .and_then(|p| p.duration_secs)
            .unwrap_or(10.0);
        crop::detect_black_bars(&ffmpeg, path, duration, src_w, src_h).ok()
    })();

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, detected);
    detected
}

fn detect_frame_black_bars(pixels: &[[f32; 4]], width: u32, height: u32) -> Option<CropBox> {
    let w = width as usize;
    let h = height as usize;
    if w < 16 || h < 16 || pixels.len() != w * h {
        return None;
    }
    let mut gray = Vec::with_capacity(w * h);
    for &[r, g, b, _a] in pixels {
        // Premultiplied RGB already approaches 0 on transparent or black bars.
        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
        gray.push((luma * 255.0).round() as u8);
    }
    let (x, y, r, b) = crop::scan_gray_frame_bars(&gray, w, h, width, height)?;
    let top = y;
    let left = x;
    let bottom = height.saturating_sub(b);
    let right = width.saturating_sub(r);
    Some(CropBox::from_insets(
        width, height, top, bottom, left, right,
    ))
}

#[derive(Clone, Copy)]
struct SampleBounds {
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
}

#[inline]
fn sample_bilinear_clamped(
    src: &[[f32; 4]],
    stride: usize,
    sx: f64,
    sy: f64,
    bounds: SampleBounds,
) -> [f32; 4] {
    let cx = sx.clamp(bounds.min_x as f64, bounds.max_x as f64);
    let cy = sy.clamp(bounds.min_y as f64, bounds.max_y as f64);
    let x0 = (cx.floor() as usize).clamp(bounds.min_x, bounds.max_x);
    let y0 = (cy.floor() as usize).clamp(bounds.min_y, bounds.max_y);
    let x1 = (x0 + 1).min(bounds.max_x);
    let y1 = (y0 + 1).min(bounds.max_y);
    let wx = (cx - x0 as f64) as f32;
    let wy = (cy - y0 as f64) as f32;
    let w00 = (1.0 - wx) * (1.0 - wy);
    let w10 = wx * (1.0 - wy);
    let w01 = (1.0 - wx) * wy;
    let w11 = wx * wy;

    let p00 = src[y0 * stride + x0];
    let p10 = src[y0 * stride + x1];
    let p01 = src[y1 * stride + x0];
    let p11 = src[y1 * stride + x1];

    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
        p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11,
    ]
}

fn render_crop(
    manifest: &PluginManifest,
    req: &RenderRequest,
    pixels: &mut [[f32; 4]],
) -> Result<(), String> {
    let w = req.frame.width as usize;
    let h = req.frame.height as usize;
    if w == 0 || h == 0 || pixels.is_empty() {
        return Ok(());
    }

    let params = ParamView {
        manifest,
        flat: &req.flat,
        texts: &req.texts,
    };

    let mode = params.f("mode").round().clamp(0.0, 2.0) as u32;
    let auto_detect = params.b("auto_detect");
    let scale = if req.frame.scale.is_finite() && req.frame.scale > 0.0 {
        req.frame.scale
    } else {
        1.0
    };

    let (top, bottom, left, right) = if auto_detect {
        let fallback_w = if req.layer_size[0].is_finite() && req.layer_size[0] >= 16.0 {
            req.layer_size[0].round() as u32
        } else {
            req.frame.width
        };
        let fallback_h = if req.layer_size[1].is_finite() && req.layer_size[1] >= 16.0 {
            req.layer_size[1].round() as u32
        } else {
            req.frame.height
        };
        let detected = clean_user_path(params.text("source_file"))
            .and_then(|p| detect_cached_source_crop(&p, fallback_w, fallback_h))
            .or_else(|| detect_frame_black_bars(pixels, req.frame.width, req.frame.height));

        if let Some(cb) = detected {
            let sx = w as f64 / cb.src_w.max(1) as f64;
            let sy = h as f64 / cb.src_h.max(1) as f64;
            (
                (cb.top() as f64 * sy).round() as usize,
                (cb.bottom() as f64 * sy).round() as usize,
                (cb.left() as f64 * sx).round() as usize,
                (cb.right() as f64 * sx).round() as usize,
            )
        } else {
            (0, 0, 0, 0)
        }
    } else {
        (
            (params.f("top").clamp(0.0, 2000.0) * scale).round() as usize,
            (params.f("bottom").clamp(0.0, 2000.0) * scale).round() as usize,
            (params.f("left").clamp(0.0, 2000.0) * scale).round() as usize,
            (params.f("right").clamp(0.0, 2000.0) * scale).round() as usize,
        )
    };

    if top == 0 && bottom == 0 && left == 0 && right == 0 {
        return Ok(());
    }

    let l = left.min(w.saturating_sub(1));
    let r = right.min(w.saturating_sub(l + 1));
    let t = top.min(h.saturating_sub(1));
    let b = bottom.min(h.saturating_sub(t + 1));
    let cw = w.saturating_sub(l + r).max(1);
    let ch = h.saturating_sub(t + b).max(1);
    let max_x = l + cw - 1;
    let max_y = t + ch - 1;
    let bounds = SampleBounds {
        min_x: l,
        max_x,
        min_y: t,
        max_y,
    };

    match mode {
        // Mode 0: Crop - blank the cropped bar regions cleanly to premultiplied transparent black.
        0 => {
            for y in 0..h {
                let row = &mut pixels[y * w..(y + 1) * w];
                if y < t || y > max_y {
                    row.fill([0.0, 0.0, 0.0, 0.0]);
                } else {
                    if l > 0 {
                        row[..l].fill([0.0, 0.0, 0.0, 0.0]);
                    }
                    if max_x + 1 < w {
                        row[max_x + 1..].fill([0.0, 0.0, 0.0, 0.0]);
                    }
                }
            }
        }
        // Mode 1: Fill - stretch the active content cleanly across the full frame without cutting off content.
        1 => {
            let src = pixels.to_vec();
            let cw_f = cw as f64;
            let ch_f = ch as f64;
            let w_f = w as f64;
            let h_f = h as f64;
            let l_f = l as f64;
            let t_f = t as f64;
            for y in 0..h {
                let sy = t_f + ((y as f64 + 0.5) / h_f) * ch_f - 0.5;
                let row_off = y * w;
                for x in 0..w {
                    let sx = l_f + ((x as f64 + 0.5) / w_f) * cw_f - 0.5;
                    pixels[row_off + x] = sample_bilinear_clamped(&src, w, sx, sy, bounds);
                }
            }
        }
        // Mode 2: Fit - scale uniformly preserving cropped content aspect ratio, centered in frame.
        _ => {
            let src = pixels.to_vec();
            let cw_f = cw as f64;
            let ch_f = ch as f64;
            let w_f = w as f64;
            let h_f = h as f64;
            let fit_scale = (w_f / cw_f).min(h_f / ch_f);
            let fit_w = cw_f * fit_scale;
            let fit_h = ch_f * fit_scale;
            let off_x = (w_f - fit_w) * 0.5;
            let off_y = (h_f - fit_h) * 0.5;
            let l_f = l as f64;
            let t_f = t as f64;

            for y in 0..h {
                let fy = (y as f64 + 0.5) - off_y;
                let row_off = y * w;
                if fy < 0.0 || fy >= fit_h {
                    pixels[row_off..row_off + w].fill([0.0, 0.0, 0.0, 0.0]);
                    continue;
                }
                let sy = t_f + (fy / fit_h) * ch_f - 0.5;
                for x in 0..w {
                    let fx = (x as f64 + 0.5) - off_x;
                    if fx < 0.0 || fx >= fit_w {
                        pixels[row_off + x] = [0.0, 0.0, 0.0, 0.0];
                    } else {
                        let sx = l_f + (fx / fit_w) * cw_f - 0.5;
                        pixels[row_off + x] = sample_bilinear_clamped(&src, w, sx, sy, bounds);
                    }
                }
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Effect 2: Ars Subtitles (`com.yaboirar.ars.subtitles`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SubCacheKey {
    path_lower: String,
    mtime_nanos: u128,
    file_len: u64,
    track: usize,
}

static SUB_CUE_CACHE: OnceLock<Mutex<HashMap<SubCacheKey, Arc<Vec<SubCue>>>>> = OnceLock::new();
static SUB_FONT: OnceLock<Option<FontArc>> = OnceLock::new();

fn cached_font() -> Option<&'static FontArc> {
    SUB_FONT
        .get_or_init(|| {
            let mut candidates: Vec<PathBuf> = Vec::new();
            #[cfg(windows)]
            {
                let windir = std::env::var_os("WINDIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
                let fonts = windir.join("Fonts");
                for name in [
                    "segoeuib.ttf",
                    "arialbd.ttf",
                    "segoeui.ttf",
                    "arial.ttf",
                    "tahoma.ttf",
                    "calibri.ttf",
                ] {
                    candidates.push(fonts.join(name));
                }
            }
            #[cfg(not(windows))]
            {
                for p in [
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
                    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
                    "/System/Library/Fonts/Helvetica.ttc",
                ] {
                    candidates.push(PathBuf::from(p));
                }
            }
            for path in candidates {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok(font) = FontArc::try_from_vec(bytes)
                {
                    return Some(font);
                }
            }
            None
        })
        .as_ref()
}

fn is_text_subtitle_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("srt" | "ass" | "ssa" | "vtt")
    )
}

fn load_cached_cues(path: &Path, track: usize) -> Option<Arc<Vec<SubCue>>> {
    let (path_lower, mtime_nanos, file_len) = file_fingerprint(path)?;
    let key = SubCacheKey {
        path_lower,
        mtime_nanos,
        file_len,
        track,
    };

    let cache = SUB_CUE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Some(hit);
    }

    let mut cues = if is_text_subtitle_ext(path) {
        sub_cues::parse_subtitle_file(path).unwrap_or_default()
    } else if let Some((ffmpeg, _)) = crate::discover_ffmpeg_pair() {
        sub_cues::extract_embedded_cues(&ffmpeg, path, track).unwrap_or_default()
    } else {
        Vec::new()
    };
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let arc = Arc::new(cues);

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, Arc::clone(&arc));
    Some(arc)
}

/// O(log N) lookup for active cues at `t_secs` (joins overlapping cues with `\n`).
fn find_active_cue_text(cues: &[SubCue], t_secs: f64) -> Option<String> {
    if cues.is_empty() || !t_secs.is_finite() {
        return None;
    }
    let idx = cues.partition_point(|c| c.start_secs <= t_secs);
    if idx == 0 {
        return None;
    }
    let mut lines: Vec<&str> = Vec::new();
    for cue in &cues[..idx] {
        if cue.start_secs <= t_secs && t_secs < cue.end_secs && !cue.text.trim().is_empty() {
            lines.push(cue.text.trim());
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

struct RenderedSubBitmap {
    width: usize,
    height: usize,
    /// Interleaved `[fill_alpha, outline_alpha]` pairs (`0..=255`).
    alpha_pairs: Vec<u8>,
}

static BITMAP_CACHE: OnceLock<Mutex<HashMap<BitmapKey, Arc<RenderedSubBitmap>>>> = OnceLock::new();

fn wrap_lines(font: &FontArc, scale: PxScale, text: &str, max_width: f32) -> Vec<String> {
    let sf = font.as_scaled(scale);
    let space_w = sf.h_advance(font.glyph_id(' '));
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

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, Arc::clone(&bmp));
    Some(bmp)
}

fn composite_subtitle_premul_f32(
    pixels: &mut [[f32; 4]],
    dw: usize,
    dh: usize,
    bmp: &RenderedSubBitmap,
    y_percent: f32,
) {
    if dw == 0 || dh == 0 || bmp.width == 0 || bmp.height == 0 || pixels.len() != dw * dh {
        return;
    }
    let dst_x0 = (dw as i32 - bmp.width as i32) / 2;
    let anchor_y = ((dh as f32) * (y_percent / 100.0)).round() as i32;
    let max_y = (dh as i32 - bmp.height as i32).max(0);
    let min_y = 4.min(max_y);
    let dst_y0 = (anchor_y - bmp.height as i32).clamp(min_y, max_y);

    for by in 0..bmp.height {
        let dy = dst_y0 + by as i32;
        if dy < 0 || (dy as usize) >= dh {
            continue;
        }
        let dst_row = (dy as usize) * dw;
        let bmp_row = by * bmp.width;
        for bx in 0..bmp.width {
            let dx = dst_x0 + bx as i32;
            if dx < 0 || (dx as usize) >= dw {
                continue;
            }
            let p_idx = (bmp_row + bx) * 2;
            let fa = bmp.alpha_pairs[p_idx];
            let sa = bmp.alpha_pairs[p_idx + 1];
            if fa == 0 && sa == 0 {
                continue;
            }
            // White fill (rgb=1) composited over black outline (rgb=0) -> premultiplied sub pixel.
            let fill_a = f32::from(fa) / 255.0;
            let stroke_a = f32::from(sa) / 255.0;
            let sub_a = (fill_a + stroke_a * (1.0 - fill_a)).clamp(0.0, 1.0);
            let sub_rgb_premul = fill_a;
            let inv_a = 1.0 - sub_a;

            let dst = &mut pixels[dst_row + (dx as usize)];
            dst[0] = sub_rgb_premul + dst[0] * inv_a;
            dst[1] = sub_rgb_premul + dst[1] * inv_a;
            dst[2] = sub_rgb_premul + dst[2] * inv_a;
            dst[3] = sub_a + dst[3] * inv_a;
        }
    }
}

fn render_subtitles(
    manifest: &PluginManifest,
    req: &RenderRequest,
    pixels: &mut [[f32; 4]],
) -> Result<(), String> {
    let w = req.frame.width as usize;
    let h = req.frame.height as usize;
    if w == 0 || h == 0 || pixels.is_empty() {
        return Ok(());
    }

    let params = ParamView {
        manifest,
        flat: &req.flat,
        texts: &req.texts,
    };

    let Some(source_path) = clean_user_path(params.text("source_file")) else {
        return Ok(());
    };
    let track_param = params.f("track").round().clamp(0.0, 16.0) as i32;
    let embedded_track = if track_param <= 0 {
        0usize
    } else {
        (track_param - 1) as usize
    };
    let font_size = params.f("font_size").clamp(16.0, 160.0);
    let y_pos = params.f("y_pos").clamp(5.0, 98.0) as f32;
    let outline = params.f("outline").clamp(0.0, 12.0);
    let time_offset = params.f("time_offset").clamp(-60.0, 60.0);

    let Some(cues) = load_cached_cues(&source_path, embedded_track) else {
        return Ok(());
    };
    let cue_time = req.time + time_offset;
    let Some(active_text) = find_active_cue_text(&cues, cue_time) else {
        return Ok(());
    };
    let Some(font) = cached_font() else {
        return Err("no system font available for subtitle rendering".to_owned());
    };

    let scale = if req.frame.scale.is_finite() && req.frame.scale > 0.0 {
        req.frame.scale
    } else {
        1.0
    };
    let font_px = (font_size * scale) as f32;
    let outline_px = (outline * scale) as f32;
    let max_width = ((w as f64) * 0.90).round().max(32.0) as usize;

    if let Some(bmp) = rasterize_subtitle(font, &active_text, font_px, outline_px, max_width) {
        composite_subtitle_premul_f32(pixels, w, h, &bmp, y_pos);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Stdio Protocol Server
// ---------------------------------------------------------------------------

struct HelperSession {
    exchange: Option<FrameExchange>,
    crop_manifest: PluginManifest,
    subtitles_manifest: PluginManifest,
    instances: HashSet<u64>,
}

impl HelperSession {
    fn new() -> Self {
        Self {
            exchange: None,
            crop_manifest: crop_manifest(),
            subtitles_manifest: subtitles_manifest(),
            instances: HashSet::new(),
        }
    }

    fn known_effect(&self, id: &str) -> bool {
        id == EFFECT_CROP_ID || id == EFFECT_SUBTITLES_ID
    }

    fn handle_request(&mut self, req: Request) -> Option<Reply> {
        match req {
            Request::Hello { version, frames } => {
                if version != PROTOCOL_VERSION {
                    return Some(Reply::Error {
                        message: format!(
                            "Ars helper speaks protocol {PROTOCOL_VERSION}, not {version}"
                        ),
                    });
                }
                match FrameExchange::open(Path::new(&frames)) {
                    Ok(ex) => {
                        self.exchange = Some(ex);
                        Some(Reply::Hello {
                            version: PROTOCOL_VERSION,
                            name: "Ars".to_owned(),
                            helper_version: env!("CARGO_PKG_VERSION").to_owned(),
                            loads: Vec::new(),
                        })
                    }
                    Err(message) => Some(Reply::Error { message }),
                }
            }
            Request::Describe => Some(Reply::Effects {
                effects: vec![
                    RemoteEffect {
                        manifest: self.crop_manifest.clone(),
                        padding: false,
                    },
                    RemoteEffect {
                        manifest: self.subtitles_manifest.clone(),
                        padding: false,
                    },
                ],
                errors: Vec::new(),
            }),
            Request::Load { .. } => Some(Reply::Error {
                message: "Ars helper does not load external plug-in files".to_owned(),
            }),
            Request::Padding { effect, .. } => {
                if self.known_effect(&effect) {
                    Some(Reply::Padding { pixels: 0 })
                } else {
                    Some(Reply::Error {
                        message: format!("unknown effect `{effect}`"),
                    })
                }
            }
            Request::Render(render_req) => match self.handle_render(&render_req) {
                Ok(()) => Some(Reply::Done),
                Err(message) => Some(Reply::Error { message }),
            },
            Request::Destroy { instance } => {
                self.instances.remove(&instance);
                None
            }
            Request::Ping => Some(Reply::Pong),
            Request::Image { .. } | Request::Params { .. } => Some(Reply::Error {
                message: "no callback is waiting for an answer".to_owned(),
            }),
            Request::Shutdown => None,
        }
    }

    fn handle_render(&mut self, req: &RenderRequest) -> Result<(), String> {
        if !self.known_effect(&req.effect) {
            return Err(format!("unknown effect `{}`", req.effect));
        }
        self.instances.insert(req.instance);
        let exchange = self
            .exchange
            .as_mut()
            .ok_or_else(|| "no frame exchange file (send hello first)".to_owned())?;
        let mut pixels = exchange.read_pixels(&req.frame)?;
        match req.effect.as_str() {
            EFFECT_CROP_ID => render_crop(&self.crop_manifest, req, &mut pixels)?,
            EFFECT_SUBTITLES_ID => render_subtitles(&self.subtitles_manifest, req, &mut pixels)?,
            other => return Err(format!("unknown effect `{other}`")),
        }
        exchange.write_pixels(&req.frame, &pixels)
    }
}

fn write_reply(output: &mut impl Write, reply: &Reply) -> Result<(), String> {
    let line = format_reply_line(reply)?;
    output
        .write_all(line.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|e| e.to_string())
}

/// Runs the EffectCraft helper protocol loop over arbitrary buffered input and output streams.
pub fn run_loop<R: BufRead, W: Write>(mut input: R, mut output: W) -> Result<(), String> {
    let mut session = HelperSession::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = (&mut input)
            .take(MAX_LINE)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        if buf.len() as u64 >= MAX_LINE && !buf.ends_with(b"\n") {
            write_reply(
                &mut output,
                &Reply::Error {
                    message: "request line exceeds maximum length".to_owned(),
                },
            )?;
            continue;
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req = match serde_json::from_str::<Request>(trimmed) {
            Ok(req) => req,
            Err(e) => {
                write_reply(
                    &mut output,
                    &Reply::Error {
                        message: format!("bad request: {e}"),
                    },
                )?;
                continue;
            }
        };
        if matches!(req, Request::Shutdown) {
            return Ok(());
        }
        if let Some(reply) = session.handle_request(req) {
            write_reply(&mut output, &reply)?;
        }
    }
}

/// Entrypoint called immediately from `main()` when `--effectcraft-helper` is passed.
/// Returns process exit code (`0` on clean shutdown or EOF, `1` on unrecoverable I/O error).
pub fn run_stdio_loop() -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();
    match run_loop(reader, writer) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn temp_file_path(tag: &str, ext: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid = std::process::id();
        std::env::temp_dir().join(format!("ars-ec-helper-test-{pid}-{n}-{tag}.{ext}"))
    }

    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn create_exchange_file(tag: &str, pixels: &[[f32; 4]], offset: u64) -> TempFileGuard {
        let path = temp_file_path(tag, "frames");
        let mut f = File::create(&path).expect("create exchange file");
        if offset > 0 {
            f.write_all(&vec![0u8; offset as usize])
                .expect("write leading padding");
        }
        f.write_all(bytemuck::cast_slice(pixels))
            .expect("write pixels");
        f.flush().expect("flush exchange file");
        TempFileGuard(path)
    }

    fn read_exchange_pixels(path: &Path, offset: u64, count: usize) -> Vec<[f32; 4]> {
        let mut f = File::open(path).expect("open exchange file");
        f.seek(SeekFrom::Start(offset)).expect("seek exchange file");
        let mut out = vec![[0.0f32; 4]; count];
        f.read_exact(bytemuck::cast_slice_mut(&mut out))
            .expect("read exchange pixels");
        out
    }

    fn validate_manifest_against_ec_rules(m: &PluginManifest) {
        assert_eq!(m.api, 2);
        assert!(!m.id.is_empty() && !m.id.starts_with("ec."));
        assert!(
            m.id.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        );
        assert!(!m.name.trim().is_empty());
        assert!(!m.category.trim().is_empty());
        // No em/en dashes in user-facing text.
        for s in [&m.name, &m.category, &m.description, &m.author] {
            assert!(!s.contains('—') && !s.contains('–'), "dash found in {s}");
        }
        let mut seen = HashSet::new();
        for p in &m.params {
            assert!(!p.id.is_empty());
            assert!(p.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            assert!(seen.insert(p.id.as_str()), "duplicate param {}", p.id);
            assert!(!p.name.contains('—') && !p.name.contains('–'));
            match &p.kind {
                PluginParamKind::Popup { options, default } => {
                    assert!(!options.is_empty());
                    assert!((*default as usize) < options.len());
                    for opt in options {
                        assert!(!opt.contains('—') && !opt.contains('–'));
                    }
                }
                PluginParamKind::Slider {
                    default,
                    min,
                    max,
                    slider_min,
                    slider_max,
                    ..
                } => {
                    let lo = slider_min.unwrap_or(*min);
                    let hi = slider_max.unwrap_or(*max);
                    assert!(min <= max && lo <= hi && default >= min && default <= max);
                }
                PluginParamKind::Checkbox { .. } | PluginParamKind::Text { .. } => {}
            }
        }
    }

    fn parse_replies(raw: &[u8]) -> Vec<Reply> {
        let text = String::from_utf8(raw.to_vec()).expect("utf8 stdout");
        let mut replies = Vec::new();
        for line in text.lines() {
            assert!(
                line.starts_with(MAGIC),
                "every stdout line must start with `{MAGIC}`, got: {line}"
            );
            let json = &line[MAGIC.len()..];
            let reply: Reply = serde_json::from_str(json).expect("valid reply json");
            replies.push(reply);
        }
        replies
    }

    #[test]
    fn protocol_handshake_describe_ping_render_destroy_shutdown() {
        let pixels = vec![[0.5f32, 0.25, 0.75, 1.0]; 16 * 16];
        let ex = create_exchange_file("handshake", &pixels, 64);

        let requests = vec![
            Request::Hello {
                version: PROTOCOL_VERSION,
                frames: ex.0.to_string_lossy().into_owned(),
            },
            Request::Describe,
            Request::Ping,
            Request::Padding {
                effect: EFFECT_CROP_ID.to_owned(),
                instance: 42,
                time: 0.0,
                scale: 1.0,
                layer_size: [16.0, 16.0],
                flat: vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                texts: vec![String::new()],
            },
            Request::Render(RenderRequest {
                effect: EFFECT_CROP_ID.to_owned(),
                instance: 42,
                time: 0.0,
                frame: ImageRef {
                    offset: 64,
                    width: 16,
                    height: 16,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                },
                layer_size: [16.0, 16.0],
                flat: vec![0.0, 2.0, 2.0, 0.0, 0.0, 0.0],
                texts: vec![String::new()],
                key_times: BTreeMap::new(),
                frame_rate: 30.0,
                frame_range: Some((0.0, 10.0)),
            }),
            Request::Destroy { instance: 42 },
            Request::Shutdown,
        ];

        let mut input = String::new();
        for r in &requests {
            input.push_str(&serde_json::to_string(r).expect("serialize req"));
            input.push('\n');
        }
        let mut out = Vec::new();
        run_loop(Cursor::new(input.as_bytes()), &mut out).expect("run_loop ok");

        let replies = parse_replies(&out);
        // Destroy and Shutdown emit no reply: expect Hello, Effects, Pong, Padding, Done (5 replies).
        assert_eq!(replies.len(), 5);
        match &replies[0] {
            Reply::Hello {
                version,
                name,
                loads,
                ..
            } => {
                assert_eq!(*version, PROTOCOL_VERSION);
                assert_eq!(name, "Ars");
                assert!(loads.is_empty());
            }
            other => panic!("expected Hello reply, got {other:?}"),
        }
        match &replies[1] {
            Reply::Effects { effects, errors } => {
                assert!(errors.is_empty());
                assert_eq!(effects.len(), 2);
                assert_eq!(effects[0].manifest.id, EFFECT_CROP_ID);
                assert_eq!(effects[1].manifest.id, EFFECT_SUBTITLES_ID);
                assert!(!effects[0].padding);
                assert!(!effects[1].padding);
                validate_manifest_against_ec_rules(&effects[0].manifest);
                validate_manifest_against_ec_rules(&effects[1].manifest);
            }
            other => panic!("expected Effects reply, got {other:?}"),
        }
        assert_eq!(replies[2], Reply::Pong);
        assert_eq!(replies[3], Reply::Padding { pixels: 0 });
        assert_eq!(replies[4], Reply::Done);

        // Verify top and bottom 2 rows were blanked while center remained intact.
        let after = read_exchange_pixels(&ex.0, 64, 16 * 16);
        assert_eq!(after[0], [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(after[15 * 16], [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(after[8 * 16 + 8], [0.5, 0.25, 0.75, 1.0]);
    }

    #[test]
    fn crop_modes_crop_fill_and_fit_render_accurately() {
        let w = 20u32;
        let h = 20u32;
        let make_letterboxed = || {
            let mut px = vec![[0.0f32, 0.0, 0.0, 1.0]; (w * h) as usize];
            for y in 4..16 {
                for x in 0..w as usize {
                    // Distinct red/green content inside rows 4..16.
                    px[y * w as usize + x] = [0.8, 0.2, 0.1, 1.0];
                }
            }
            px
        };

        // 1. Crop mode: top=4, bottom=4 blanks rows 0..4 and 16..20 to transparent black.
        {
            let ex = create_exchange_file("crop-mode", &make_letterboxed(), 0);
            let mut session = HelperSession::new();
            assert!(matches!(
                session.handle_request(Request::Hello {
                    version: 1,
                    frames: ex.0.to_string_lossy().into_owned()
                }),
                Some(Reply::Hello { .. })
            ));
            let res = session.handle_request(Request::Render(RenderRequest {
                effect: EFFECT_CROP_ID.to_owned(),
                instance: 1,
                time: 0.0,
                frame: ImageRef {
                    offset: 0,
                    width: w,
                    height: h,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                },
                layer_size: [w as f64, h as f64],
                flat: vec![0.0, 4.0, 4.0, 0.0, 0.0, 0.0],
                texts: vec![String::new()],
                key_times: BTreeMap::new(),
                frame_rate: 30.0,
                frame_range: None,
            }));
            assert_eq!(res, Some(Reply::Done));
            let out = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
            assert_eq!(out[0], [0.0, 0.0, 0.0, 0.0]);
            assert_eq!(out[19 * w as usize], [0.0, 0.0, 0.0, 0.0]);
            assert_eq!(out[10 * w as usize + 10], [0.8, 0.2, 0.1, 1.0]);
        }

        // 2. Fill mode: stretches rows 4..16 to fill all rows 0..20 without black bars.
        {
            let ex = create_exchange_file("fill-mode", &make_letterboxed(), 0);
            let mut session = HelperSession::new();
            session.handle_request(Request::Hello {
                version: 1,
                frames: ex.0.to_string_lossy().into_owned(),
            });
            let res = session.handle_request(Request::Render(RenderRequest {
                effect: EFFECT_CROP_ID.to_owned(),
                instance: 2,
                time: 0.0,
                frame: ImageRef {
                    offset: 0,
                    width: w,
                    height: h,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                },
                layer_size: [w as f64, h as f64],
                flat: vec![1.0, 4.0, 4.0, 0.0, 0.0, 0.0],
                texts: vec![String::new()],
                key_times: BTreeMap::new(),
                frame_rate: 30.0,
                frame_range: None,
            }));
            assert_eq!(res, Some(Reply::Done));
            let out = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
            // Every row including row 0 and row 19 should now have the stretched content color.
            assert!((out[0][0] - 0.8).abs() < 1e-4);
            assert!((out[19 * w as usize + 10][0] - 0.8).abs() < 1e-4);
        }

        // 3. Fit mode: crops 4px left + 4px right on 20x20 -> 12x20 active content,
        // fits uniformly centered inside 20x20 preserving 12:20 aspect ratio.
        {
            let mut px = vec![[0.0f32, 0.0, 0.0, 1.0]; (w * h) as usize];
            for y in 0..h as usize {
                for x in 4..16 {
                    px[y * w as usize + x] = [0.2, 0.7, 0.3, 1.0];
                }
            }
            let ex = create_exchange_file("fit-mode", &px, 0);
            let mut session = HelperSession::new();
            session.handle_request(Request::Hello {
                version: 1,
                frames: ex.0.to_string_lossy().into_owned(),
            });
            let res = session.handle_request(Request::Render(RenderRequest {
                effect: EFFECT_CROP_ID.to_owned(),
                instance: 3,
                time: 0.0,
                frame: ImageRef {
                    offset: 0,
                    width: w,
                    height: h,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                },
                layer_size: [w as f64, h as f64],
                flat: vec![2.0, 0.0, 0.0, 4.0, 4.0, 0.0],
                texts: vec![String::new()],
                key_times: BTreeMap::new(),
                frame_rate: 30.0,
                frame_range: None,
            }));
            assert_eq!(res, Some(Reply::Done));
            let out = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
            // Pillar margins remain transparent, center has green content.
            assert_eq!(out[10 * w as usize], [0.0, 0.0, 0.0, 0.0]);
            assert!((out[10 * w as usize + 10][1] - 0.7).abs() < 1e-4);
            assert_eq!(out[10 * w as usize + 19], [0.0, 0.0, 0.0, 0.0]);
        }
    }

    #[test]
    fn subtitles_render_at_active_cue_and_skip_outside_cue() {
        let srt_path = temp_file_path("subs", "srt");
        let _srt_guard = TempFileGuard(srt_path.clone());
        std::fs::write(
            &srt_path,
            "1\n00:00:01,000 --> 00:00:03,000\nHello EffectCraft\n",
        )
        .expect("write temp srt");

        let w = 640u32;
        let h = 360u32;
        let bg_pixel = [0.1f32, 0.2, 0.3, 1.0];
        let base_pixels = vec![bg_pixel; (w * h) as usize];

        let ex = create_exchange_file("subtitles", &base_pixels, 0);
        let mut session = HelperSession::new();
        assert!(matches!(
            session.handle_request(Request::Hello {
                version: 1,
                frames: ex.0.to_string_lossy().into_owned(),
            }),
            Some(Reply::Hello { .. })
        ));

        // Outside cue time (t = 0.2s): pixels must remain completely untouched.
        let outside_res = session.handle_request(Request::Render(RenderRequest {
            effect: EFFECT_SUBTITLES_ID.to_owned(),
            instance: 10,
            time: 0.2,
            frame: ImageRef {
                offset: 0,
                width: w,
                height: h,
                origin: [0.0, 0.0],
                scale: 1.0,
            },
            layer_size: [w as f64, h as f64],
            flat: vec![0.0, 40.0, 86.0, 3.0, 0.0],
            texts: vec![srt_path.to_string_lossy().into_owned()],
            key_times: BTreeMap::new(),
            frame_rate: 30.0,
            frame_range: Some((0.0, 5.0)),
        }));
        assert_eq!(outside_res, Some(Reply::Done));
        let out_outside = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
        assert!(
            out_outside.iter().all(|&p| p == bg_pixel),
            "pixels must be untouched outside active cue time"
        );

        // Inside cue time (t = 2.0s): subtitle pixels must be rendered onto the frame.
        let active_res = session.handle_request(Request::Render(RenderRequest {
            effect: EFFECT_SUBTITLES_ID.to_owned(),
            instance: 10,
            time: 2.0,
            frame: ImageRef {
                offset: 0,
                width: w,
                height: h,
                origin: [0.0, 0.0],
                scale: 1.0,
            },
            layer_size: [w as f64, h as f64],
            flat: vec![0.0, 40.0, 86.0, 3.0, 0.0],
            texts: vec![srt_path.to_string_lossy().into_owned()],
            key_times: BTreeMap::new(),
            frame_rate: 30.0,
            frame_range: Some((0.0, 5.0)),
        }));
        assert_eq!(active_res, Some(Reply::Done));
        let out_active = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
        let changed = out_active.iter().filter(|&&p| p != bg_pixel).count();
        let bright_white = out_active
            .iter()
            .filter(|&&p| p[0] > 0.85 && p[1] > 0.85 && p[2] > 0.85 && p[3] >= 0.99)
            .count();
        let dark_outline = out_active
            .iter()
            .filter(|&&p| p[0] < 0.05 && p[1] < 0.05 && p[2] < 0.05 && p[3] >= 0.99)
            .count();
        assert!(
            changed > 100,
            "expected rendered subtitle pixels, got {changed}"
        );
        assert!(
            bright_white > 50,
            "expected white subtitle glyph fill pixels, got {bright_white}"
        );
        assert!(
            dark_outline > 50,
            "expected black subtitle outline pixels, got {dark_outline}"
        );
    }

    #[test]
    fn rejects_out_of_bounds_frame_exchange_slice() {
        let ex = create_exchange_file("oob", &[[0.0; 4]; 4], 0);
        let mut session = HelperSession::new();
        session.handle_request(Request::Hello {
            version: 1,
            frames: ex.0.to_string_lossy().into_owned(),
        });
        let res = session.handle_request(Request::Render(RenderRequest {
            effect: EFFECT_CROP_ID.to_owned(),
            instance: 99,
            time: 0.0,
            frame: ImageRef {
                offset: 0,
                width: 10,
                height: 10,
                origin: [0.0, 0.0],
                scale: 1.0,
            },
            layer_size: [10.0, 10.0],
            flat: vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            texts: vec![String::new()],
            key_times: BTreeMap::new(),
            frame_rate: 30.0,
            frame_range: None,
        }));
        assert!(matches!(res, Some(Reply::Error { .. })));
    }

    #[test]
    fn crop_auto_detect_frame_bars_when_source_file_empty() {
        let w = 64u32;
        let h = 64u32;
        let mut px = vec![[0.0f32, 0.0, 0.0, 1.0]; (w * h) as usize];
        for y in 16..48 {
            for x in 0..w as usize {
                px[y * w as usize + x] = [0.75, 0.4, 0.2, 1.0];
            }
        }
        let ex = create_exchange_file("auto-detect-frame", &px, 0);
        let mut session = HelperSession::new();
        session.handle_request(Request::Hello {
            version: 1,
            frames: ex.0.to_string_lossy().into_owned(),
        });
        // mode=1 (Fill), manual insets=0, auto_detect=1, source_file=""
        let res = session.handle_request(Request::Render(RenderRequest {
            effect: EFFECT_CROP_ID.to_owned(),
            instance: 55,
            time: 0.0,
            frame: ImageRef {
                offset: 0,
                width: w,
                height: h,
                origin: [0.0, 0.0],
                scale: 1.0,
            },
            layer_size: [w as f64, h as f64],
            flat: vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            texts: vec![String::new()],
            key_times: BTreeMap::new(),
            frame_rate: 30.0,
            frame_range: None,
        }));
        assert_eq!(res, Some(Reply::Done));
        let out = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
        assert!((out[0][0] - 0.75).abs() < 1e-3);
        assert!((out[(h as usize - 1) * w as usize + 32][0] - 0.75).abs() < 1e-3);
    }

    #[test]
    fn subtitles_time_offset_and_bad_json_recovery() {
        let srt_path = temp_file_path("offset-subs", "srt");
        let _srt_guard = TempFileGuard(srt_path.clone());
        std::fs::write(&srt_path, "1\n00:00:05,000 --> 00:00:07,000\nShifted Cue\n")
            .expect("write temp srt");

        let w = 320u32;
        let h = 180u32;
        let bg = [0.2f32, 0.2, 0.2, 1.0];
        let ex = create_exchange_file("offset", &vec![bg; (w * h) as usize], 0);

        let reqs = [
            serde_json::to_string(&Request::Hello {
                version: 1,
                frames: ex.0.to_string_lossy().into_owned(),
            })
            .expect("hello"),
            "{not valid json".to_owned(),
            serde_json::to_string(&Request::Ping).expect("ping"),
            // t=1.0 with time_offset=+5.0 -> cue_time=6.0 (inside 5..7s cue)
            serde_json::to_string(&Request::Render(RenderRequest {
                effect: EFFECT_SUBTITLES_ID.to_owned(),
                instance: 77,
                time: 1.0,
                frame: ImageRef {
                    offset: 0,
                    width: w,
                    height: h,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                },
                layer_size: [w as f64, h as f64],
                flat: vec![0.0, 32.0, 86.0, 2.0, 5.0],
                texts: vec![srt_path.to_string_lossy().into_owned()],
                key_times: BTreeMap::new(),
                frame_rate: 30.0,
                frame_range: None,
            }))
            .expect("render"),
            serde_json::to_string(&Request::Shutdown).expect("shutdown"),
        ];
        let input = format!("{}\n", reqs.join("\n"));
        let mut out = Vec::new();
        run_loop(Cursor::new(input.as_bytes()), &mut out).expect("run_loop ok");
        let replies = parse_replies(&out);
        assert_eq!(replies.len(), 4);
        assert!(matches!(replies[0], Reply::Hello { .. }));
        assert!(matches!(replies[1], Reply::Error { .. }));
        assert_eq!(replies[2], Reply::Pong);
        assert_eq!(replies[3], Reply::Done);

        let after = read_exchange_pixels(&ex.0, 0, (w * h) as usize);
        let changed = after.iter().filter(|&&p| p != bg).count();
        assert!(changed > 50, "expected shifted subtitle cue to render");
    }

    #[test]
    fn subtitles_small_frame_large_font_does_not_panic() {
        let srt_path = temp_file_path("small-frame-subs", "srt");
        let _srt_guard = TempFileGuard(srt_path.clone());
        std::fs::write(
            &srt_path,
            "1\n00:00:00,000 --> 00:00:10,000\nLine One\nLine Two\nLine Three\n",
        )
        .expect("write temp srt");

        let w = 64u32;
        let h = 32u32;
        let ex = create_exchange_file("small-frame", &vec![[0.0; 4]; (w * h) as usize], 0);
        let mut session = HelperSession::new();
        assert!(matches!(
            session.handle_request(Request::Hello {
                version: 1,
                frames: ex.0.to_string_lossy().into_owned(),
            }),
            Some(Reply::Hello { .. })
        ));
        let res = session.handle_request(Request::Render(RenderRequest {
            effect: EFFECT_SUBTITLES_ID.to_owned(),
            instance: 88,
            time: 1.0,
            frame: ImageRef {
                offset: 0,
                width: w,
                height: h,
                origin: [0.0, 0.0],
                scale: 1.0,
            },
            layer_size: [w as f64, h as f64],
            flat: vec![0.0, 160.0, 86.0, 12.0, 0.0],
            texts: vec![srt_path.to_string_lossy().into_owned()],
            key_times: BTreeMap::new(),
            frame_rate: 30.0,
            frame_range: None,
        }));
        assert_eq!(res, Some(Reply::Done));
    }
}
