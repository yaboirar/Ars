//! Purpose-built After Effects native panel UI (`Window -> Ars`).
//!
//! Styled to blend natively with After Effects CC / 2020–2026 panels (Segoe UI typography,
//! `#232323` surface, `#2D8CEB` AE blue scrub values & accents, flat hairline rows, zero
//! boxed-card soup, zero giant CTA slabs, zero nested toolbars).
use crate::ae_abi::log_line;
use crate::ae_native::{
    AeAction, AeNativeBridge, AeSnapshot, CropFocusPayload, clip_cues_to_layer,
};
use crate::aeio_in::{self, AudioTrackSelection, cached_ffmpeg_pair};
use ars::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, FontTweak, Id, Layout, Pos2, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};
use ars::media::crop::{self, CropBox, CropMode};
use ars::media::sub_cues::{self, SubCue};
use ars::media::{MediaProbe, StreamKind};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

// Authentic After Effects CC / 2020–2026 Dark + Figma Tonal Palette
const BG: Color32 = Color32::from_rgb(0x23, 0x23, 0x23);
const BG_TOP: Color32 = Color32::from_rgb(0x1C, 0x1C, 0x1C);
const CARD: Color32 = Color32::from_rgb(0x2B, 0x2B, 0x2B);
const CARD_HOV: Color32 = Color32::from_rgb(0x32, 0x32, 0x32);
const CHIP: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1E);
const TRACK_WELL: Color32 = Color32::from_rgb(0x1B, 0x1B, 0x1B);
const HOVER: Color32 = Color32::from_rgb(0x2D, 0x2D, 0x2D);
const FIELD: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
const HAIRLINE: Color32 = Color32::from_rgb(0x2E, 0x2E, 0x2E);
const BORDER: Color32 = Color32::from_rgb(0x3A, 0x3A, 0x3A);
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEC, 0xEC);
const MUTED: Color32 = Color32::from_rgb(0x86, 0x86, 0x86);
const DIM: Color32 = Color32::from_rgb(0x60, 0x60, 0x60);
const AE_BLUE: Color32 = Color32::from_rgb(0x2D, 0x8C, 0xEB);
const AE_BLUE_HOV: Color32 = Color32::from_rgb(0x46, 0x9E, 0xF5);
const DANGER: Color32 = Color32::from_rgb(0xE0, 0x5C, 0x5C);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AeTab {
    Audio,
    Subtitles,
    Crop,
}

enum BgJob {
    Probed {
        path: PathBuf,
        probe: Option<MediaProbe>,
    },
    CropDetected {
        target_key: String,
        result: Result<CropBox, String>,
    },
    SubExtracted {
        path: PathBuf,
        stream_idx: usize,
        window_range: Option<(f64, f64)>,
        label: String,
        result: Result<Vec<SubCue>, String>,
    },
}

struct CropTarget {
    key: String,
    label: String,
    layer_index: Option<i32>,
    path: Option<PathBuf>,
    width: u32,
    height: u32,
    is_comp: bool,
}

type SubCacheEntry = (Option<(f64, f64)>, Result<Vec<SubCue>, String>);
type ScopedSubSig = (
    Option<PathBuf>,
    usize,
    String,
    bool,
    Option<i32>,
    i64,
    i64,
    i64,
    i64,
);

pub struct AePanelApp {
    bridge: Arc<AeNativeBridge>,
    pub tab: AeTab,
    pub snap: AeSnapshot,
    probes: HashMap<PathBuf, Option<MediaProbe>>,
    probing_path: Option<PathBuf>,
    active_audio: HashMap<PathBuf, AudioTrackSelection>,
    audio_checked: HashMap<PathBuf, Vec<usize>>,
    busy_since: Option<Instant>,

    // Subtitles
    selected_sub_stream: usize,
    /// `true` = Embedded (native `Ars Subtitles` Effect on layer, zero timeline layers);
    /// `false` = Single keyframed editable AE Text Layer.
    sub_embedded_mode: bool,
    sub_mode_chosen: bool,
    sub_word_mode: bool,
    /// Chosen PostScript font name (`""` = keep current layer / AE Character default).
    sub_font_ps: String,
    sub_font_query: String,
    sub_font_open: bool,
    sub_font_focus_search: bool,
    sub_font_size: f32,
    sub_y_percent: f32,
    sub_outline: f32,
    /// Max visual columns per subtitle line in `Text layer -> Lines` mode (`0` = Off).
    sub_wrap_chars: u32,
    sub_wrap_customized: bool,
    /// Bitmask of pending style fields edited during an active drag/text-entry
    /// (`1=size, 2=y, 4=outline, 8=wrap`). Committed to AE once on release so scrubbing is 1 undo.
    sub_style_dirty: u8,
    /// Cached extracted subtitle cues per `(path, stream_idx)`: `(covered_range_or_None_for_full, result)`.
    sub_cache: HashMap<(PathBuf, usize), SubCacheEntry>,
    extracting_sub_key: Option<(PathBuf, usize)>,
    loaded_cues: Vec<SubCue>,
    loaded_cues_label: String,
    loaded_cues_from_file: bool,
    /// Memoized clip-trimmed cues + word count so hover/scrub frames do zero per-frame cloning.
    scoped_sub_sig: Option<ScopedSubSig>,
    scoped_cues: Vec<SubCue>,
    scoped_word_count: usize,
    /// Inline editable text buffers keyed by `(layer_index, key_index)`.
    sub_drafts: HashMap<(i32, i32), String>,
    /// Per-cue font size buffers (`px`) keyed by `(layer_index, key_index)`.
    sub_cue_sizes: HashMap<(i32, i32), f32>,
    sub_cue_size_dirty: HashMap<(i32, i32), f32>,
    /// Cue explicitly unlocked for inline editing via the pencil button (`None` = safe read-only).
    editing_sub_cue: Option<(i32, i32)>,
    focus_edit_once: bool,
    last_edit_commit_at: Option<Instant>,

    // Crop
    crop_box: Option<CropBox>,
    crop_target_key: Option<String>,
    crop_mode: CropMode,
    detecting_crop: bool,

    // Async worker
    bg_tx: mpsc::Sender<BgJob>,
    bg_rx: mpsc::Receiver<BgJob>,

    // Transient feedback toast (shown only when active)
    toast_msg: String,
    toast_err: bool,
    toast_at: Option<Instant>,
}

impl AePanelApp {
    pub fn new(ctx: &Context, bridge: Arc<AeNativeBridge>) -> Self {
        install_native_fonts(ctx);
        apply_ae_visuals(ctx);
        let (bg_tx, bg_rx) = mpsc::channel();
        Self {
            bridge,
            tab: AeTab::Audio,
            snap: AeSnapshot::default(),
            probes: HashMap::new(),
            probing_path: None,
            active_audio: HashMap::new(),
            audio_checked: HashMap::new(),
            busy_since: None,
            selected_sub_stream: 0,
            sub_embedded_mode: false,
            sub_mode_chosen: false,
            sub_word_mode: false,
            sub_font_ps: String::new(),
            sub_font_query: String::new(),
            sub_font_open: false,
            sub_font_focus_search: false,
            sub_font_size: 48.0,
            sub_y_percent: 86.0,
            sub_outline: 3.0,
            sub_wrap_chars: 42,
            sub_wrap_customized: false,
            sub_style_dirty: 0,
            sub_cache: HashMap::new(),
            extracting_sub_key: None,
            loaded_cues: Vec::new(),
            loaded_cues_label: String::new(),
            loaded_cues_from_file: false,
            scoped_sub_sig: None,
            scoped_cues: Vec::new(),
            scoped_word_count: 0,
            sub_drafts: HashMap::new(),
            sub_cue_sizes: HashMap::new(),
            sub_cue_size_dirty: HashMap::new(),
            editing_sub_cue: None,
            focus_edit_once: false,
            last_edit_commit_at: None,
            crop_box: None,
            crop_target_key: None,
            crop_mode: CropMode::Fill,
            detecting_crop: false,
            bg_tx,
            bg_rx,
            toast_msg: String::new(),
            toast_err: false,
            toast_at: None,
        }
    }

    pub fn bg_rgba(&self) -> [u8; 4] {
        [BG.r(), BG.g(), BG.b(), 255]
    }

    fn toast(&mut self, msg: impl Into<String>, err: bool) {
        self.toast_msg = msg.into();
        self.toast_err = err;
        self.toast_at = Some(Instant::now());
    }

    fn active_crop_target(&self) -> Option<CropTarget> {
        if let Some(l) = self.snap.selected_layers.first() {
            let w = if l.width > 0 {
                l.width
            } else {
                self.snap.comp_width
            }
            .max(2);
            let h = if l.height > 0 {
                l.height
            } else {
                self.snap.comp_height
            }
            .max(2);
            return Some(CropTarget {
                key: format!("L:{}:{}:{w}x{h}", l.index, l.item_id),
                label: l.name.clone(),
                layer_index: Some(l.index),
                path: l.source_path.clone(),
                width: w,
                height: h,
                is_comp: l.is_comp,
            });
        }
        if let Some(af) = &self.snap.active_footage {
            let w = if af.width > 0 {
                af.width
            } else {
                self.snap.comp_width
            }
            .max(2);
            let h = if af.height > 0 {
                af.height
            } else {
                self.snap.comp_height
            }
            .max(2);
            return Some(CropTarget {
                key: format!("F:{}:{}", af.item_id, af.path.display()),
                label: af.label.clone(),
                layer_index: af.layer_index,
                path: Some(af.path.clone()),
                width: w,
                height: h,
                is_comp: false,
            });
        }
        if let Some(l) = &self.snap.primary_layer {
            let w = if l.width > 0 {
                l.width
            } else {
                self.snap.comp_width
            }
            .max(2);
            let h = if l.height > 0 {
                l.height
            } else {
                self.snap.comp_height
            }
            .max(2);
            return Some(CropTarget {
                key: format!("P:{}:{}:{w}x{h}", l.index, l.item_id),
                label: l.name.clone(),
                layer_index: Some(l.index),
                path: l.source_path.clone(),
                width: w,
                height: h,
                is_comp: l.is_comp,
            });
        }
        None
    }

    fn poll_all(&mut self) {
        let fresh = self.bridge.snapshot();
        if fresh != self.snap {
            let prev_path = self.snap.active_footage.as_ref().map(|f| f.path.clone());
            let next_path = fresh.active_footage.as_ref().map(|f| f.path.clone());
            self.snap = fresh;

            // Keep inline subtitle drafts synced with AE comp cues (including Undo / key shifts)
            // whenever that row's TextEdit does not currently hold keyboard focus.
            let valid: std::collections::HashSet<(i32, i32)> = self
                .snap
                .sub_layers
                .iter()
                .map(|s| (s.layer_index, s.key_index))
                .collect();
            self.sub_drafts.retain(|k, _| valid.contains(k));
            self.sub_cue_sizes.retain(|k, _| valid.contains(k));
            self.sub_cue_size_dirty.retain(|k, _| valid.contains(k));
            if self.editing_sub_cue.is_some_and(|k| !valid.contains(&k)) {
                self.editing_sub_cue = None;
                self.focus_edit_once = false;
            }
            for s in &self.snap.sub_layers {
                let k = (s.layer_index, s.key_index);
                if self.editing_sub_cue != Some(k) {
                    self.sub_drafts.insert(k, s.text.clone());
                } else {
                    self.sub_drafts.entry(k).or_insert_with(|| s.text.clone());
                }
                if !self.sub_cue_size_dirty.contains_key(&k) && s.font_size > 0.0 {
                    self.sub_cue_sizes.insert(k, s.font_size);
                }
            }

            if let Some(af) = &self.snap.active_footage
                && let Some((_, sel)) = self
                    .snap
                    .linked_main_audio
                    .iter()
                    .find(|(iid, _)| *iid == af.item_id)
            {
                if self.active_audio.len() >= 64 && !self.active_audio.contains_key(&af.path) {
                    self.active_audio.clear();
                }
                self.active_audio.insert(af.path.clone(), sel.clone());
            }

            if prev_path != next_path {
                self.selected_sub_stream = 0;
                if !self.loaded_cues_from_file {
                    self.loaded_cues.clear();
                    self.loaded_cues_label.clear();
                }
                if let Some(af) = &self.snap.active_footage {
                    if let Some(Some(p)) = self.probes.get(&af.path) {
                        self.selected_sub_stream = pick_default_sub_track(p);
                    }
                    self.ensure_probed(af.path.clone());
                }
            }
            if let Some(ct) = self.active_crop_target()
                && self.crop_target_key.as_ref() != Some(&ct.key)
            {
                self.crop_target_key = Some(ct.key);
                self.crop_box = Some(CropBox::full(ct.width, ct.height));
            }
        }

        for fb in self.bridge.poll_feedback() {
            if let Some((p, sel)) = fb.active_audio {
                if self.audio_checked.len() >= 64 && !self.audio_checked.contains_key(&p) {
                    self.audio_checked.clear();
                }
                if self.active_audio.len() >= 64 && !self.active_audio.contains_key(&p) {
                    self.active_audio.clear();
                }
                self.audio_checked.insert(p.clone(), sel.to_indices());
                self.active_audio.insert(p, sel);
            }
            if let Some(payload) = fb.crop_focus {
                if let Some((ffmpeg, _)) = cached_ffmpeg_pair() {
                    let ffmpeg = ffmpeg.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || match payload {
                        CropFocusPayload::CompFrame {
                            target_key,
                            png_path,
                            src_w,
                            src_h,
                        } => {
                            let result = crop::detect_black_bars_from_image(
                                &ffmpeg, &png_path, src_w, src_h,
                            );
                            let _ = std::fs::remove_file(&png_path);
                            match &result {
                                Ok(b) => log_line(&format!(
                                    "Auto-Detect comp frame: {}x{} (T={} B={} L={} R={})",
                                    b.w,
                                    b.h,
                                    b.top(),
                                    b.bottom(),
                                    b.left(),
                                    b.right()
                                )),
                                Err(e) => log_line(&format!("Auto-Detect comp frame err: {e}")),
                            }
                            let _ = tx.send(BgJob::CropDetected { target_key, result });
                        }
                        CropFocusPayload::VideoFile {
                            target_key,
                            path,
                            duration_secs,
                            src_w,
                            src_h,
                            focus_secs,
                        } => {
                            let result = crop::detect_black_bars_at(
                                &ffmpeg,
                                &path,
                                duration_secs,
                                src_w,
                                src_h,
                                focus_secs,
                            );
                            match &result {
                                Ok(b) => log_line(&format!(
                                    "Auto-Detect video (t={focus_secs:?}): {}x{} (T={} B={} L={} R={}) on {}",
                                    b.w,
                                    b.h,
                                    b.top(),
                                    b.bottom(),
                                    b.left(),
                                    b.right(),
                                    path.display()
                                )),
                                Err(e) => log_line(&format!("Auto-Detect video err: {e}")),
                            }
                            let _ = tx.send(BgJob::CropDetected { target_key, result });
                        }
                    });
                } else {
                    if let CropFocusPayload::CompFrame { png_path, .. } = payload {
                        let _ = std::fs::remove_file(&png_path);
                    }
                    self.detecting_crop = false;
                    self.toast("FFmpeg not found", true);
                }
            } else if fb.is_error && self.detecting_crop {
                self.detecting_crop = false;
            }
            if !fb.message.is_empty() {
                self.toast(fb.message, fb.is_error);
            }
        }

        while let Ok(job) = self.bg_rx.try_recv() {
            match job {
                BgJob::Probed { path, probe } => {
                    if self.probing_path.as_ref() == Some(&path) {
                        self.probing_path = None;
                    }
                    if let Some(p) = &probe {
                        if self
                            .snap
                            .active_footage
                            .as_ref()
                            .is_some_and(|af| af.path == path)
                        {
                            self.selected_sub_stream = pick_default_sub_track(p);
                        }
                        if let Some(ct) = self.active_crop_target()
                            && !ct.is_comp
                            && ct.path.as_ref() == Some(&path)
                            && let Some((w, h)) = p.streams.iter().find_map(|s| {
                                (s.kind == StreamKind::Video)
                                    .then(|| s.width.zip(s.height))
                                    .flatten()
                            })
                            && self.crop_box.is_none_or(|c| c.src_w <= 2 || c.src_h <= 2)
                        {
                            self.crop_box = Some(CropBox::full(w, h));
                        }
                    }
                    if self.probes.len() >= 32 && !self.probes.contains_key(&path) {
                        let keep = self.snap.active_footage.as_ref().map(|f| f.path.clone());
                        self.probes.retain(|k, _| keep.as_ref() == Some(k));
                    }
                    self.probes.insert(path, probe);
                }
                BgJob::CropDetected { target_key, result } => {
                    self.detecting_crop = false;
                    if self.crop_target_key.as_ref() == Some(&target_key) {
                        match result {
                            Ok(box_) => {
                                let msg = box_.bar_summary();
                                self.crop_box = Some(box_);
                                self.toast(msg, false);
                            }
                            Err(e) => self.toast(e, true),
                        }
                    }
                }
                BgJob::SubExtracted {
                    path,
                    stream_idx,
                    window_range,
                    label,
                    result,
                } => {
                    if self.extracting_sub_key.as_ref() == Some(&(path.clone(), stream_idx)) {
                        self.extracting_sub_key = None;
                    }
                    match result {
                        Ok(cues) => {
                            let is_current = self
                                .snap
                                .active_footage
                                .as_ref()
                                .is_some_and(|af| af.path == path)
                                && self.selected_sub_stream == stream_idx
                                && !self.loaded_cues_from_file;
                            if is_current {
                                self.loaded_cues = cues.clone();
                                self.loaded_cues_label = label;
                            }
                            if self.sub_cache.len() >= 24
                                && !self.sub_cache.contains_key(&(path.clone(), stream_idx))
                            {
                                let keep =
                                    self.snap.active_footage.as_ref().map(|f| f.path.clone());
                                self.sub_cache.retain(|(k, _), _| keep.as_ref() == Some(k));
                            }
                            self.sub_cache
                                .insert((path, stream_idx), (window_range, Ok(cues)));
                        }
                        Err(e) => {
                            if self.sub_cache.len() >= 24
                                && !self.sub_cache.contains_key(&(path.clone(), stream_idx))
                            {
                                let keep =
                                    self.snap.active_footage.as_ref().map(|f| f.path.clone());
                                self.sub_cache.retain(|(k, _), _| keep.as_ref() == Some(k));
                            }
                            self.sub_cache
                                .insert((path, stream_idx), (window_range, Err(e.clone())));
                            self.toast(e, true);
                        }
                    }
                }
            }
        }
    }

    fn ensure_probed(&mut self, path: PathBuf) {
        if self.probes.contains_key(&path) || self.probing_path.as_ref() == Some(&path) {
            return;
        }
        self.probing_path = Some(path.clone());
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let probe = ars::probe_media_file(&path);
            let _ = tx.send(BgJob::Probed { path, probe });
        });
    }

    fn active_probe(&self) -> Option<&MediaProbe> {
        let p = &self.snap.active_footage.as_ref()?.path;
        self.probes.get(p)?.as_ref()
    }

    fn busy_label(&self) -> Option<&'static str> {
        if self.detecting_crop {
            Some("Detecting black bars…")
        } else if self.extracting_sub_key.is_some() {
            Some("Reading subtitle track…")
        } else if self.probing_path.is_some() {
            Some("Reading media tracks…")
        } else {
            None
        }
    }

    fn active_toast(&self) -> Option<(&str, bool)> {
        if !self.toast_msg.is_empty()
            && self.toast_at.is_some_and(|t| {
                t.elapsed() < Duration::from_secs(if self.toast_err { 7 } else { 4 })
            })
        {
            return Some((self.toast_msg.as_str(), self.toast_err));
        }
        None
    }

    pub fn update(&mut self, ctx: &Context) {
        let want_subs = self.tab == AeTab::Subtitles;
        if self.bridge.set_want_subtitles(want_subs) && want_subs {
            self.bridge.submit(AeAction::Refresh);
        }
        self.poll_all();
        self.ensure_visible_fonts(ctx);

        let busy = self.busy_label();
        if busy.is_some() {
            if self.busy_since.is_none() {
                self.busy_since = Some(Instant::now());
            }
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            self.busy_since = None;
        }

        // Single 28px AE-native tab strip
        egui::TopBottomPanel::top("ae_tabs")
            .exact_height(28.0)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(BG_TOP))
            .show(ctx, |ui| {
                self.paint_tabs(ui);
            });

        // Visible AE-blue animated loading bar when background work is running
        if let Some(label) = busy {
            let phase = self
                .busy_since
                .map(|t| t.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            egui::TopBottomPanel::bottom("ae_progress")
                .exact_height(34.0)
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
                    paint_clipped(
                        ui,
                        Pos2::new(r.left() + 10.0, r.top() + 11.0),
                        r.width() - 20.0,
                        label,
                        FontId::proportional(10.5),
                        TEXT,
                    );
                    let bar_r = Rect::from_min_max(
                        Pos2::new(r.left() + 10.0, r.top() + 22.0),
                        Pos2::new(r.right() - 10.0, r.top() + 27.0),
                    );
                    ui.painter()
                        .rect_filled(bar_r, CornerRadius::same(3), TRACK_WELL);
                    // Smooth oscillating AE-blue indeterminate pill
                    let cycle = (phase * 1.15) % 2.0;
                    let u = if cycle <= 1.0 { cycle } else { 2.0 - cycle };
                    let eased = u * u * (3.0 - 2.0 * u);
                    let inner = bar_r.shrink(0.5);
                    let pill_w = (inner.width() * 0.34).max(24.0);
                    let x0 = inner.left() + (inner.width() - pill_w) * eased;
                    let pill = Rect::from_min_size(
                        Pos2::new(x0, inner.top()),
                        Vec2::new(pill_w, inner.height()),
                    );
                    ui.painter()
                        .rect_filled(pill, CornerRadius::same(3), AE_BLUE);
                });
        } else if let Some((msg, err)) = self.active_toast().map(|(s, e)| (s.to_owned(), e)) {
            egui::TopBottomPanel::bottom("ae_toast")
                .exact_height(22.0)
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
                    paint_clipped(
                        ui,
                        Pos2::new(r.left() + 10.0, r.center().y),
                        r.width() - 20.0,
                        &msg,
                        FontId::proportional(11.0),
                        if err { DANGER } else { MUTED },
                    );
                });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG).inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 8,
                bottom: 8,
            }))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                self.paint_context_line(ui);
                match self.tab {
                    AeTab::Audio => self.audio_tab(ui),
                    AeTab::Subtitles => self.subtitles_tab(ui),
                    AeTab::Crop => self.crop_tab(ui),
                }
            });
    }

    fn ensure_visible_fonts(&self, ctx: &Context) {
        let mut keys = Vec::new();
        let mut scan = |s: &str| {
            if s.is_empty() || s.chars().all(|c| c < '\u{0530}') {
                return;
            }
            for k in scripts_in(s) {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        };
        if let Some(cn) = &self.snap.comp_name {
            scan(cn);
        }
        if let Some(af) = &self.snap.active_footage {
            scan(&af.label);
            if let Some(Some(probe)) = self.probes.get(&af.path) {
                for st in &probe.streams {
                    if let Some(t) = &st.title {
                        scan(t);
                    }
                    if let Some(l) = &st.language {
                        scan(l);
                    }
                }
            }
        }
        for l in &self.snap.selected_layers {
            scan(&l.name);
        }
        for s in &self.snap.sub_layers {
            scan(&s.name);
            scan(&s.text);
        }
        scan(&self.loaded_cues_label);
        for c in &self.loaded_cues {
            scan(&c.text);
        }
        for d in self.sub_drafts.values() {
            scan(d);
        }
        scan(&self.toast_msg);
        ensure_script_fonts_for_keys(ctx, &keys);
    }

    fn paint_tabs(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect();
        const TABS: [(AeTab, &str); 3] = [
            (AeTab::Audio, "Audio"),
            (AeTab::Subtitles, "Subtitles"),
            (AeTab::Crop, "Crop"),
        ];
        let tab_w = rect.width() / TABS.len() as f32;
        let font = FontId::proportional(11.5);
        for (i, (tab, label)) in TABS.iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(rect.left() + i as f32 * tab_w, rect.top()),
                Vec2::new(tab_w, rect.height()),
            );
            let resp = ui.interact(r, Id::new(("ae_t", i)), Sense::click());
            let active = self.tab == *tab;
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
            ui.painter()
                .text(r.center(), Align2::CENTER_CENTER, *label, font.clone(), col);
            if resp.clicked() {
                self.tab = *tab;
            }
        }
        let by = rect.bottom() - 0.5;
        ui.painter().line_segment(
            [Pos2::new(rect.left(), by), Pos2::new(rect.right(), by)],
            Stroke::new(1.0_f32, HAIRLINE),
        );
    }

    /// Quiet single-line active target readout (no boxed chrome, no extra bar).
    fn paint_context_line(&mut self, ui: &mut Ui) {
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::hover());

        let (title, meta, active) = if self.tab == AeTab::Crop
            && let Some(ct) = self.active_crop_target()
        {
            let dims = if ct.width > 0 && ct.height > 0 {
                format!("{}×{}", ct.width, ct.height)
            } else {
                String::new()
            };
            (ct.label, dims, true)
        } else if let Some(af) = &self.snap.active_footage {
            let dims = if af.width > 0 && af.height > 0 {
                format!("{}×{}", af.width, af.height)
            } else {
                String::new()
            };
            (af.label.clone(), dims, true)
        } else if let Some(l) = self.snap.selected_layers.first() {
            let dims = if l.width > 0 && l.height > 0 {
                format!("{}×{}", l.width, l.height)
            } else {
                String::new()
            };
            (l.name.clone(), dims, true)
        } else if let Some(cn) = &self.snap.comp_name {
            (
                cn.clone(),
                format!("{}×{}", self.snap.comp_width, self.snap.comp_height),
                false,
            )
        } else {
            ("No selection".into(), String::new(), false)
        };

        let meta_w = if meta.is_empty() {
            0.0
        } else {
            let g = ui
                .painter()
                .layout_no_wrap(meta, FontId::proportional(10.0), DIM);
            let mw = g.size().x;
            ui.painter().galley(
                Pos2::new(r.right() - mw, r.center().y - g.size().y * 0.5),
                g,
                DIM,
            );
            mw + 8.0
        };
        paint_clipped(
            ui,
            Pos2::new(r.left(), r.center().y),
            (r.width() - meta_w).max(40.0),
            &title,
            FontId::proportional(11.0),
            if active {
                Color32::from_rgb(0xBC, 0xBC, 0xBC)
            } else {
                DIM
            },
        );
        hairline(ui);
    }

    // -----------------------------------------------------------------------
    // Tab 1: Audio — Multi-track selection, zero-copy Mix all, & explicit Apply / + Layers
    // -----------------------------------------------------------------------
    fn audio_tab(&mut self, ui: &mut Ui) {
        let Some(af) = self.snap.active_footage.clone() else {
            quiet_empty(ui, "Select a video layer or footage item in After Effects.");
            return;
        };
        self.ensure_probed(af.path.clone());
        let Some(probe) = self.active_probe().cloned() else {
            quiet_empty(ui, "Reading audio tracks…");
            return;
        };
        let audio_streams: Vec<_> = probe
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
            .collect();
        if audio_streams.is_empty() {
            quiet_empty(ui, "No audio tracks in this footage.");
            return;
        }
        let total = audio_streams.len();
        let duration_secs = probe.duration_secs.unwrap_or(0.0);

        let current_active = self
            .active_audio
            .get(&af.path)
            .cloned()
            .unwrap_or_else(|| aeio_in::get_audio_selection(&af.path));
        let active_indices = current_active.to_indices();

        // Initialize checked tracks from current active state on first visit to this footage
        let checked = self
            .audio_checked
            .entry(af.path.clone())
            .or_insert_with(|| {
                let mut v: Vec<usize> = active_indices
                    .iter()
                    .copied()
                    .filter(|&i| i < total)
                    .collect();
                if v.is_empty() {
                    v.push(0);
                }
                v
            })
            .clone();
        let mut next_checked = checked;

        // Compact header bar: track count / active status + quick Mix all toggle
        ui.horizontal(|ui| {
            let status_txt = format!("{total} tracks · {} active", current_active.short_label());
            ui.label(RichText::new(status_txt).size(10.5).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if total >= 2 {
                    let all_checked = next_checked.len() == total;
                    if ghost_link(
                        ui,
                        if all_checked {
                            "Track 1 only"
                        } else {
                            "Select all"
                        },
                        AE_BLUE_HOV,
                    ) {
                        if all_checked {
                            next_checked = vec![0];
                        } else {
                            next_checked = (0..total).collect();
                        }
                    }
                }
            });
        });

        // Exact vertical budget: avail_h + 6px + 1px hairline + 6px + 24px footer = available_height()
        let avail_h = (ui.available_height() - 37.0).max(56.0);
        ui.allocate_ui(Vec2::new(ui.available_width(), avail_h), |ui| {
            ui.set_min_height(avail_h);
            dark_scroll_area(ui, "ae_audio_rows", avail_h, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, s) in audio_streams.iter().enumerate() {
                    let is_checked = next_checked.contains(&i);
                    let is_active = active_indices.contains(&i);
                    let lang = s
                        .language
                        .as_deref()
                        .filter(|l| !l.is_empty() && *l != "und")
                        .map(str::to_uppercase);
                    let title = s.title.as_deref().filter(|t| !t.is_empty());
                    let label = match (title, lang.as_deref()) {
                        (Some(t), Some(l)) => format!("{t} ({l})"),
                        (Some(t), None) => t.to_owned(),
                        (None, Some(l)) => format!("Track {} · {l}", i + 1),
                        (None, None) => format!("Track {}", i + 1),
                    };
                    let ch = match s.channels {
                        Some(1) => "Mono".to_owned(),
                        Some(2) => "Stereo".to_owned(),
                        Some(6) => "5.1".to_owned(),
                        Some(n) => format!("{n}ch"),
                        None => String::new(),
                    };
                    let sr = s
                        .sample_rate
                        .map(|r| format!("{} kHz", r / 1000))
                        .unwrap_or_default();
                    let meta = [s.codec.to_uppercase(), ch, sr]
                        .into_iter()
                        .filter(|x| !x.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");

                    let w = ui.available_width();
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 40.0), Sense::click());
                    let hovered = resp.hovered();
                    if hovered {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        ui.painter().rect_filled(r, 2.0, HOVER);
                    }
                    if resp.clicked() {
                        if is_checked {
                            next_checked.retain(|&x| x != i);
                        } else {
                            next_checked.push(i);
                            next_checked.sort_unstable();
                            next_checked.dedup();
                        }
                    }

                    // Crisp 13x13 AE checkbox
                    let cb = Rect::from_center_size(
                        Pos2::new(r.left() + 8.5, r.center().y),
                        Vec2::new(13.0, 13.0),
                    );
                    if is_checked {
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
                                if hovered {
                                    Color32::from_rgb(0x52, 0x52, 0x52)
                                } else {
                                    BORDER
                                },
                            ),
                            StrokeKind::Inside,
                        );
                    }

                    let badge_w = if is_active { 42.0 } else { 0.0 };
                    let text_w = (r.width() - 26.0 - badge_w).max(40.0);
                    paint_clipped(
                        ui,
                        Pos2::new(r.left() + 23.0, r.top() + 13.0),
                        text_w,
                        &label,
                        FontId::proportional(11.5),
                        if is_checked {
                            TEXT
                        } else {
                            Color32::from_rgb(0xB4, 0xB4, 0xB4)
                        },
                    );
                    paint_clipped(
                        ui,
                        Pos2::new(r.left() + 23.0, r.top() + 27.0),
                        text_w,
                        &meta,
                        FontId::proportional(10.0),
                        MUTED,
                    );

                    if is_active {
                        ui.painter().text(
                            Pos2::new(r.right() - 2.0, r.center().y),
                            Align2::RIGHT_CENTER,
                            "Active",
                            FontId::proportional(10.0),
                            AE_BLUE_HOV,
                        );
                    }

                    ui.painter().line_segment(
                        [
                            Pos2::new(r.left(), r.bottom() - 0.5),
                            Pos2::new(r.right(), r.bottom() - 0.5),
                        ],
                        Stroke::new(1.0_f32, HAIRLINE),
                    );
                }
            });
        });

        if self.audio_checked.len() >= 64 && !self.audio_checked.contains_key(&af.path) {
            self.audio_checked.retain(|k, _| *k == af.path);
        }
        self.audio_checked
            .insert(af.path.clone(), next_checked.clone());

        hairline(ui);

        // Explicit bottom action bar
        let n_sel = next_checked.len();
        let can_apply = n_sel > 0;
        let can_layers = n_sel > 0 && self.snap.comp_name.is_some();
        let primary_lbl = if n_sel >= 2 && n_sel == total {
            format!("Mix all ({n_sel})")
        } else if n_sel >= 2 {
            format!("Mix ({n_sel})")
        } else {
            "Apply".to_owned()
        };
        let layer_lbl = if n_sel >= 2 {
            format!("+ Layers ({n_sel})")
        } else {
            "+ Layer".to_owned()
        };

        let (foot_r, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
        let mut foot_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(foot_r)
                .layout(Layout::left_to_right(Align::Center)),
        );
        foot_ui.add_enabled_ui(can_layers, |ui| {
            if quiet_btn(ui, &layer_lbl, false) {
                self.bridge.submit(AeAction::AddAudioLayers {
                    source_path: af.path.clone(),
                    item_id: af.item_id,
                    tracks: next_checked.clone(),
                    duration_secs,
                    layer_index: af.layer_index,
                });
            }
        });
        foot_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if accent_btn(ui, &primary_lbl, can_apply) {
                let selection = AudioTrackSelection::from_indices(next_checked.clone());
                let scale = if af.layer_stretch.abs() > 0.01 {
                    100.0 / af.layer_stretch
                } else {
                    1.0
                };
                let prewarm_secs = ((af.layer_in_point - af.layer_start_time) * scale).max(0.0);
                self.bridge.submit(AeAction::ApplyAudioSelection {
                    source_path: af.path.clone(),
                    item_id: af.item_id,
                    selection,
                    duration_secs,
                    layer_index: af.layer_index,
                    prewarm_secs,
                });
            }
        });
    }

    // -----------------------------------------------------------------------
    // Tab 2: Subtitles — Clean AE Effect-Controls inspector
    // 1) Embedded (zero timeline layers, native Effect Controls)
    // 2) Text layer (single keyframed AE Text Layer + virtualized cue editor)
    // -----------------------------------------------------------------------
    fn subtitles_tab(&mut self, ui: &mut Ui) {
        let active_footage = self.snap.active_footage.clone();
        if let Some(af) = &active_footage {
            self.ensure_probed(af.path.clone());
        }
        let embedded_subs: Vec<(usize, String)> = self
            .active_probe()
            .map(|p| {
                p.streams
                    .iter()
                    .filter(|s| s.kind == StreamKind::Subtitle)
                    .enumerate()
                    .map(|(i, s)| {
                        let lang = s
                            .language
                            .as_deref()
                            .filter(|l| !l.is_empty() && *l != "und")
                            .map(str::to_uppercase);
                        let title = s.title.as_deref().filter(|t| !t.is_empty());
                        let codec = match s.codec.as_str() {
                            "subrip" => "SRT".to_owned(),
                            other => other.to_uppercase(),
                        };
                        let name = match (lang.as_deref(), title) {
                            (Some(l), Some(t)) => format!("{l} · {t} ({codec})"),
                            (Some(l), None) => format!("{l} ({codec})"),
                            (None, Some(t)) => format!("{t} ({codec})"),
                            (None, None) => format!("Track {} ({codec})", i + 1),
                        };
                        (i, name)
                    })
                    .collect()
            })
            .unwrap_or_default();

        if !embedded_subs.is_empty() && self.selected_sub_stream >= embedded_subs.len() {
            self.selected_sub_stream = 0;
        }

        let total_dur = self
            .active_probe()
            .and_then(|p| p.duration_secs)
            .unwrap_or(0.0);
        let desired_src_window: Option<(f64, f64)> = active_footage.as_ref().and_then(|af| {
            if af.layer_index.is_none() || af.layer_out_point <= af.layer_in_point + 0.01 {
                return None;
            }
            let inv_scale = if af.layer_stretch.is_finite() && af.layer_stretch.abs() > 0.01 {
                100.0 / af.layer_stretch
            } else {
                1.0
            };
            let s0 = (af.layer_in_point - af.layer_start_time) * inv_scale;
            let s1 = (af.layer_out_point - af.layer_start_time) * inv_scale;
            let lo = s0.min(s1).max(0.0);
            let hi = s0.max(s1).max(lo + 0.1);
            if total_dur > 20.0 && (hi - lo) < total_dur * 0.65 {
                let pad_lo = (lo - 12.0).max(0.0);
                let pad_hi = (hi + 12.0).min(total_dur + 1.0);
                Some((pad_lo, pad_hi))
            } else {
                None
            }
        });
        let covers_window = |cached_range: Option<(f64, f64)>| -> bool {
            match (cached_range, desired_src_window) {
                (None, _) => true,
                (Some((cl, ch)), Some((dl, dh))) => cl <= dl + 1.0 && ch >= dh - 1.0,
                (Some(_), None) => false,
            }
        };

        let mut sub_extract_err: Option<String> = None;
        if !self.loaded_cues_from_file
            && !embedded_subs.is_empty()
            && let Some(af) = &active_footage
        {
            let idx = self.selected_sub_stream;
            let key = (af.path.clone(), idx);
            match self.sub_cache.get(&key) {
                Some((rng, Ok(cached))) if covers_window(*rng) => {
                    if self.loaded_cues_label != embedded_subs[idx].1 || self.loaded_cues.is_empty()
                    {
                        self.loaded_cues = cached.clone();
                        self.loaded_cues_label = embedded_subs[idx].1.clone();
                    }
                }
                Some((_, Err(err))) => {
                    sub_extract_err = Some(err.clone());
                }
                _ => {
                    if self.extracting_sub_key.as_ref() != Some(&key) {
                        self.start_extract_sub(
                            af.path.clone(),
                            idx,
                            desired_src_window,
                            embedded_subs[idx].1.clone(),
                        );
                    }
                }
            }
        }

        // Memoize clip-trimmed cues + word count.
        let has_live_layer = !self.snap.sub_layers.is_empty();
        let next_sig: ScopedSubSig = (
            active_footage.as_ref().map(|af| af.path.clone()),
            self.loaded_cues.len(),
            self.loaded_cues_label.clone(),
            self.loaded_cues_from_file,
            active_footage.as_ref().and_then(|af| af.layer_index),
            active_footage
                .as_ref()
                .map_or(0, |af| (af.layer_start_time * 1000.0).round() as i64),
            active_footage
                .as_ref()
                .map_or(0, |af| (af.layer_in_point * 1000.0).round() as i64),
            active_footage
                .as_ref()
                .map_or(0, |af| (af.layer_out_point * 1000.0).round() as i64),
            active_footage
                .as_ref()
                .map_or(10000, |af| (af.layer_stretch * 100.0).round() as i64),
        );
        if self.scoped_sub_sig.as_ref() != Some(&next_sig) {
            self.scoped_cues = if self.loaded_cues.is_empty() {
                Vec::new()
            } else if let Some(af) = &active_footage
                && af.layer_index.is_some()
                && af.layer_out_point > af.layer_in_point + 0.01
            {
                clip_cues_to_layer(
                    &self.loaded_cues,
                    af.layer_start_time,
                    af.layer_in_point,
                    af.layer_out_point,
                    af.layer_stretch,
                )
            } else {
                self.loaded_cues.clone()
            };
            self.scoped_word_count = if self.scoped_cues.is_empty() {
                0
            } else {
                sub_cues::split_cues_into_words(&self.scoped_cues).len()
            };
            self.scoped_sub_sig = Some(next_sig);
        }
        let ready_count = if self.scoped_cues.is_empty() {
            0
        } else if self.sub_word_mode {
            self.scoped_word_count
        } else {
            self.scoped_cues.len()
        };
        let is_embedded_active = active_footage
            .as_ref()
            .is_some_and(|af| self.snap.embedded_sub_items.contains(&af.item_id));
        let has_any_content = has_live_layer
            || is_embedded_active
            || !self.scoped_cues.is_empty()
            || !embedded_subs.is_empty();

        let card_bg = Color32::from_rgb(0x2B, 0x2B, 0x2B);
        let card_hov = Color32::from_rgb(0x32, 0x32, 0x32);
        let chip_bg = Color32::from_rgb(0x1E, 0x1E, 0x1E);
        let track_bg = Color32::from_rgb(0x1B, 0x1B, 0x1B);

        let mut pick_file_clicked = false;
        let mut track_changed_to: Option<usize> = None;

        // ── Calm Centered Empty State ──
        if !has_any_content && self.extracting_sub_key.is_none() {
            if active_footage.is_none() && self.snap.comp_name.is_none() {
                quiet_empty(ui, "Select a video layer or footage item in After Effects.");
                return;
            }
            let h = ui.available_height();
            let w = ui.available_width();
            ui.allocate_ui_with_layout(Vec2::new(w, h), Layout::top_down(Align::Center), |ui| {
                ui.add_space((h * 0.32).max(36.0));
                ui.label(
                    RichText::new("No subtitles on this clip")
                        .size(12.0)
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Import an .SRT or .ASS file to add captions.")
                        .size(10.5)
                        .color(MUTED),
                );
                ui.add_space(14.0);
                if accent_btn(ui, "+ Import .SRT / .ASS", true) {
                    pick_file_clicked = true;
                }
            });
            if pick_file_clicked && let Some(file) = ars::pick_subtitle_file() {
                match sub_cues::parse_subtitle_file(&file) {
                    Ok(cues) => {
                        let n = cues.len();
                        self.loaded_cues = cues;
                        self.loaded_cues_label = file
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.loaded_cues_from_file = true;
                        self.toast(format!("Loaded {n} cues"), false);
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            return;
        }

        // ── Top Source Row (soft tonal chips, zero harsh border clutter) ──
        ui.spacing_mut().item_spacing.y = 6.0;
        {
            let w = ui.available_width();
            let (bar_r, _) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::hover());
            let import_w = 60.0;
            let imp_r =
                Rect::from_min_max(Pos2::new(bar_r.right() - import_w, bar_r.top()), bar_r.max);
            let imp_resp = ui.interact(imp_r, Id::new("ae_sub_imp_btn"), Sense::click());
            if imp_resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            ui.painter().rect_filled(
                imp_r,
                3.0,
                if imp_resp.hovered() {
                    card_hov
                } else {
                    card_bg
                },
            );
            ui.painter().text(
                imp_r.center(),
                Align2::CENTER_CENTER,
                "+ Import",
                FontId::proportional(10.5),
                if self.loaded_cues_from_file {
                    AE_BLUE_HOV
                } else {
                    TEXT
                },
            );
            if imp_resp.clicked() {
                pick_file_clicked = true;
            }

            let left_r = Rect::from_min_max(
                bar_r.min,
                Pos2::new(
                    (imp_r.left() - 6.0).max(bar_r.left() + 40.0),
                    bar_r.bottom(),
                ),
            );
            let mut lui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(left_r)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            if !embedded_subs.is_empty() {
                let cur_lbl = if self.loaded_cues_from_file && !self.loaded_cues_label.is_empty() {
                    self.loaded_cues_label.as_str()
                } else {
                    embedded_subs
                        .get(self.selected_sub_stream)
                        .map(|(_, l)| l.as_str())
                        .unwrap_or("Track")
                };
                lui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = 24.0;
                    ui.spacing_mut().button_padding = Vec2::new(8.0, 4.0);
                    ui.visuals_mut().widgets.inactive.bg_fill = card_bg;
                    ui.visuals_mut().widgets.inactive.weak_bg_fill = card_bg;
                    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                    ui.visuals_mut().widgets.hovered.bg_fill = card_hov;
                    ui.visuals_mut().widgets.hovered.weak_bg_fill = card_hov;
                    ui.visuals_mut().widgets.hovered.bg_stroke =
                        Stroke::new(1.0_f32, Color32::from_rgb(0x42, 0x42, 0x42));
                    ui.visuals_mut().widgets.open.bg_fill = card_hov;
                    ui.visuals_mut().widgets.open.weak_bg_fill = card_hov;
                    ui.visuals_mut().widgets.open.bg_stroke = Stroke::new(1.0_f32, AE_BLUE);
                    ui.visuals_mut().widgets.inactive.corner_radius = CornerRadius::same(3);
                    ui.visuals_mut().widgets.hovered.corner_radius = CornerRadius::same(3);
                    ui.visuals_mut().widgets.open.corner_radius = CornerRadius::same(3);
                    egui::ComboBox::from_id_salt("ae_sub_src_combo")
                        .width(left_r.width())
                        .truncate()
                        .selected_text(RichText::new(cur_lbl).size(10.5).color(TEXT))
                        .show_ui(ui, |ui| {
                            ui.set_min_width(176.0);
                            for (idx, lbl) in &embedded_subs {
                                let sel =
                                    !self.loaded_cues_from_file && self.selected_sub_stream == *idx;
                                if ui
                                    .selectable_label(sel, RichText::new(lbl).size(11.0))
                                    .clicked()
                                {
                                    track_changed_to = Some(*idx);
                                }
                            }
                        });
                });
            } else if self.loaded_cues_from_file && !self.loaded_cues_label.is_empty() {
                ui.painter().rect_filled(left_r, 5.0, card_bg);
                paint_clipped(
                    &lui,
                    Pos2::new(left_r.left() + 8.0, left_r.center().y),
                    (left_r.width() - 14.0).max(20.0),
                    &self.loaded_cues_label,
                    FontId::proportional(10.5),
                    TEXT,
                );
            } else {
                let heading = if has_live_layer {
                    format!("{} cues", self.snap.sub_layers.len())
                } else if is_embedded_active {
                    "Embedded active".to_owned()
                } else {
                    "Subtitles".to_owned()
                };
                lui.label(RichText::new(heading).size(11.0).color(MUTED));
            }
        }

        if let Some(new_idx) = track_changed_to {
            self.selected_sub_stream = new_idx;
            self.loaded_cues_from_file = false;
            if let Some(af) = &active_footage {
                let key = (af.path.clone(), new_idx);
                match self.sub_cache.get(&key) {
                    Some((rng, Ok(cached))) if covers_window(*rng) => {
                        self.loaded_cues = cached.clone();
                        self.loaded_cues_label = embedded_subs[new_idx].1.clone();
                    }
                    Some((_, Err(_))) => {
                        self.loaded_cues.clear();
                        self.loaded_cues_label.clear();
                    }
                    _ => {
                        self.loaded_cues.clear();
                        self.loaded_cues_label.clear();
                        self.start_extract_sub(
                            af.path.clone(),
                            new_idx,
                            desired_src_window,
                            embedded_subs[new_idx].1.clone(),
                        );
                    }
                }
            }
        }

        if pick_file_clicked && let Some(file) = ars::pick_subtitle_file() {
            match sub_cues::parse_subtitle_file(&file) {
                Ok(cues) => {
                    let n = cues.len();
                    self.loaded_cues = cues;
                    self.loaded_cues_label = file
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.loaded_cues_from_file = true;
                    self.toast(format!("Loaded {n} cues"), false);
                }
                Err(e) => self.toast(e, true),
            }
        }

        const STYLE_DIRTY_SIZE: u8 = 1 << 0;
        const STYLE_DIRTY_Y: u8 = 1 << 1;
        const STYLE_DIRTY_OUTLINE: u8 = 1 << 2;
        const STYLE_DIRTY_WRAP: u8 = 1 << 3;

        let show_wrap = !self.sub_embedded_mode && !self.sub_word_mode;
        let show_split = !self.sub_embedded_mode && !self.loaded_cues.is_empty();
        let show_font = !self.sub_embedded_mode;
        // Reflect active live layer font automatically unless user explicitly picked one.
        if has_live_layer
            && let Some(live_font) = self
                .snap
                .sub_layers
                .iter()
                .find(|s| !s.font.is_empty())
                .map(|s| s.font.as_str())
            && self.sub_font_ps.is_empty()
        {
            self.sub_font_ps = live_font.to_owned();
        }
        // Flat Figma inspector section: Mode (+ Split) (+ Font) + 2x2 scrubs
        let insp_h =
            78.0 + if show_split { 26.0 } else { 0.0 } + if show_font { 26.0 } else { 0.0 };
        let footer_h = 24.0;
        // Exact vertical budget: list_h + 6px + 1px hairline + 6px + insp_h + 6px + 1px hairline + 6px + 24px footer
        let list_h = (ui.available_height() - insp_h - footer_h - 26.0).max(60.0);

        let mut dirty_text_edits: Vec<(i32, i32, String)> = Vec::new();
        let mut dirty_size_edits: Vec<(i32, i32, f32)> = Vec::new();
        let mut pending_commit_text: Option<(i32, i32, String)> = None;
        let mut pending_commit_size: Option<(i32, i32, f32)> = None;
        let mut cancel_edit = false;
        let mut toggle_edit_cue: Option<(i32, i32, String)> = None;

        // ── Elevated Cue Cards (crisp 3px tonal surfaces, zero nested pills) ──
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.allocate_ui(Vec2::new(ui.available_width(), list_h), |ui| {
            ui.set_min_height(list_h);
            if has_live_layer && !self.sub_embedded_mode {
                let layers = self.snap.sub_layers.clone();
                dark_scroll_area(ui, "ae_sub_live_cards", list_h, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for sub in &layers {
                        let cue_key = (sub.layer_index, sub.key_index);
                        let is_editing = self.editing_sub_cue == Some(cue_key);
                        let draft = self
                            .sub_drafts
                            .entry(cue_key)
                            .or_insert_with(|| sub.text.clone());
                        let base_fs = if sub.font_size > 0.0 {
                            sub.font_size
                        } else {
                            self.sub_font_size
                        };
                        let cue_fs = self.sub_cue_sizes.entry(cue_key).or_insert(base_fs);
                        let has_custom_fs = (base_fs - self.sub_font_size).abs() >= 0.5;
                        let w = ui.available_width();

                        if is_editing {
                            let edit_id = Id::new(("sub_edit", cue_key));
                            let esc_pressed = ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                            });
                            let enter_pressed =
                                ui.memory(|m| m.has_focus(edit_id)) && consume_plain_enter(ui);
                            let inner_w = (w - 20.0).max(60.0);
                            let wrap_job = egui::text::LayoutJob::simple(
                                draft.clone(),
                                FontId::proportional(11.5),
                                TEXT,
                                inner_w - 16.0,
                            );
                            let wrapped_galley = ui.fonts_mut(|f| f.layout_job(wrap_job));
                            let edit_box_h = (wrapped_galley.size().y + 11.0).max(26.0);
                            let row_h = 8.0 + 22.0 + 6.0 + edit_box_h + 6.0 + 22.0 + 8.0;
                            let (cr, _) =
                                ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
                            ui.painter().rect(
                                cr,
                                3.0,
                                card_hov,
                                Stroke::new(1.0_f32, Color32::from_rgb(0x44, 0x44, 0x44)),
                                StrokeKind::Inside,
                            );

                            let top_r = Rect::from_min_size(
                                Pos2::new(cr.left() + 10.0, cr.top() + 8.0),
                                Vec2::new(inner_w, 22.0),
                            );
                            ui.painter().text(
                                Pos2::new(top_r.left(), top_r.center().y),
                                Align2::LEFT_CENTER,
                                sub_cues::format_cue_time(sub.in_point),
                                FontId::proportional(9.5),
                                Color32::from_rgb(0x70, 0xB2, 0xF5),
                            );
                            let sz_chip = Rect::from_min_size(
                                Pos2::new(top_r.right() - 80.0, top_r.top()),
                                Vec2::new(80.0, 22.0),
                            );
                            let sr_sz = figma_scrub_cell(
                                ui,
                                sz_chip,
                                ("sub_sz", cue_key),
                                "Size",
                                cue_fs,
                                14.0..=160.0,
                                "px",
                                TRACK_WELL,
                            );
                            if sr_sz.changed {
                                self.sub_cue_size_dirty.insert(cue_key, *cue_fs);
                            }
                            if sr_sz.commit
                                && let Some(new_fs) = self.sub_cue_size_dirty.remove(&cue_key)
                                && (new_fs - base_fs).abs() >= 0.25
                            {
                                pending_commit_size =
                                    Some((sub.layer_index, sub.key_index, new_fs));
                            }

                            let box_r = Rect::from_min_size(
                                Pos2::new(cr.left() + 10.0, top_r.bottom() + 6.0),
                                Vec2::new(inner_w, edit_box_h),
                            );
                            ui.painter().rect(
                                box_r,
                                2.0,
                                FIELD,
                                Stroke::new(1.0_f32, AE_BLUE),
                                StrokeKind::Inside,
                            );
                            let text_r = box_r.shrink2(Vec2::new(8.0, 5.5));
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_r));
                            let te = child
                                .add(
                                    egui::TextEdit::multiline(draft)
                                        .id(edit_id)
                                        .frame(false)
                                        .margin(egui::Margin::ZERO)
                                        .return_key(Some(egui::KeyboardShortcut::new(
                                            egui::Modifiers::SHIFT,
                                            egui::Key::Enter,
                                        )))
                                        .desired_rows(1)
                                        .desired_width(text_r.width())
                                        .font(FontId::proportional(11.5))
                                        .text_color(TEXT),
                                )
                                .on_hover_text(
                                    "Enter: Save · Shift+Enter: New line · Esc: Cancel",
                                );
                            if self.focus_edit_once {
                                te.request_focus();
                                self.focus_edit_once = false;
                            }

                            let bot_r = Rect::from_min_size(
                                Pos2::new(cr.left() + 10.0, box_r.bottom() + 6.0),
                                Vec2::new(inner_w, 22.0),
                            );
                            let mut bot_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(bot_r)
                                    .layout(Layout::right_to_left(Align::Center)),
                            );
                            bot_ui.spacing_mut().item_spacing.x = 10.0;
                            let save_clicked = {
                                let (br, resp) = bot_ui
                                    .allocate_exact_size(Vec2::new(48.0, 22.0), Sense::click());
                                let resp = resp.on_hover_text("Save (Enter)");
                                if resp.hovered() {
                                    bot_ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                }
                                bot_ui.painter().rect_filled(
                                    br,
                                    3.0,
                                    if resp.hovered() { AE_BLUE_HOV } else { AE_BLUE },
                                );
                                bot_ui.painter().text(
                                    br.center(),
                                    Align2::CENTER_CENTER,
                                    "Save",
                                    FontId::proportional(10.5),
                                    Color32::WHITE,
                                );
                                resp.clicked()
                            };
                            let cancel_clicked = ghost_link(&mut bot_ui, "Cancel", MUTED);

                            if esc_pressed || cancel_clicked {
                                te.surrender_focus();
                                cancel_edit = true;
                            } else if enter_pressed || save_clicked {
                                te.surrender_focus();
                                pending_commit_text =
                                    Some((sub.layer_index, sub.key_index, draft.clone()));
                                self.editing_sub_cue = None;
                            }
                            if *draft != sub.text && !esc_pressed && !cancel_clicked {
                                dirty_text_edits.push((
                                    sub.layer_index,
                                    sub.key_index,
                                    draft.clone(),
                                ));
                            }
                            if let Some(&dirty_fs) = self.sub_cue_size_dirty.get(&cue_key)
                                && (dirty_fs - base_fs).abs() >= 0.25
                            {
                                dirty_size_edits.push((sub.layer_index, sub.key_index, dirty_fs));
                            }
                        } else {
                            let inner_w = (w - 18.0).max(60.0);
                            let wrap_job = egui::text::LayoutJob::simple(
                                sub.text.clone(),
                                FontId::proportional(11.5),
                                Color32::from_rgb(0xEC, 0xEC, 0xEC),
                                inner_w,
                            );
                            let wrapped_galley = ui.fonts_mut(|f| f.layout_job(wrap_job));
                            let card_row_h = 7.0 + 14.0 + 2.5 + wrapped_galley.size().y + 7.5;
                            let (rr, rresp) =
                                ui.allocate_exact_size(Vec2::new(w, card_row_h), Sense::click());
                            let hovered = rresp.hovered();
                            ui.painter().rect_filled(
                                rr,
                                3.0,
                                if hovered { card_hov } else { card_bg },
                            );

                            // Card meta row: clickable timecode + plain custom size readout + quiet actions
                            let ts_str = sub_cues::format_cue_time(sub.in_point);
                            let ts_g = ui.painter().layout_no_wrap(
                                ts_str,
                                FontId::proportional(9.5),
                                Color32::from_rgb(0x70, 0xB2, 0xF5),
                            );
                            let ts_r = Rect::from_min_size(
                                Pos2::new(rr.left() + 10.0, rr.top() + 5.5),
                                Vec2::new(ts_g.size().x + 2.0, 14.0),
                            );
                            let ts_resp = ui
                                .interact(ts_r, Id::new(("sub_ts", cue_key)), Sense::click())
                                .on_hover_text("Jump playhead");
                            if ts_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            ui.painter().galley(
                                Pos2::new(ts_r.left(), ts_r.center().y - ts_g.size().y * 0.5),
                                ts_g,
                                if ts_resp.hovered() {
                                    Color32::from_rgb(0x98, 0xCD, 0xFF)
                                } else {
                                    Color32::from_rgb(0x6E, 0xAE, 0xF0)
                                },
                            );
                            if has_custom_fs {
                                ui.painter().text(
                                    Pos2::new(ts_r.right() + 5.0, ts_r.center().y),
                                    Align2::LEFT_CENTER,
                                    format!("· {:.0}px", base_fs),
                                    FontId::proportional(9.5),
                                    MUTED,
                                );
                            }

                            let del_r = Rect::from_center_size(
                                Pos2::new(rr.right() - 16.0, ts_r.center().y),
                                Vec2::new(17.0, 17.0),
                            );
                            let ed_r = Rect::from_center_size(
                                Pos2::new(del_r.left() - 11.5, ts_r.center().y),
                                Vec2::new(17.0, 17.0),
                            );
                            let ed_resp = ui
                                .interact(ed_r, Id::new(("sub_ed_btn", cue_key)), Sense::click())
                                .on_hover_text("Edit cue");
                            if ed_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                ui.painter().rect_filled(
                                    ed_r,
                                    2.0,
                                    Color32::from_rgb(0x3E, 0x3E, 0x3E),
                                );
                            }
                            let del_resp = ui
                                .interact(del_r, Id::new(("sub_del", cue_key)), Sense::click())
                                .on_hover_text("Delete cue");
                            if del_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                ui.painter().rect_filled(
                                    del_r,
                                    2.0,
                                    Color32::from_rgb(0x3D, 0x26, 0x26),
                                );
                            }
                            let row_hot = hovered || ed_resp.hovered() || del_resp.hovered();
                            paint_pencil_icon(
                                ui.painter(),
                                ed_r.center(),
                                if ed_resp.hovered() {
                                    Color32::WHITE
                                } else if row_hot {
                                    Color32::from_rgb(0xC2, 0xC2, 0xC2)
                                } else {
                                    Color32::from_rgb(0x78, 0x78, 0x78)
                                },
                            );
                            paint_close_icon(
                                ui.painter(),
                                del_r.center(),
                                if del_resp.hovered() {
                                    DANGER
                                } else if row_hot {
                                    Color32::from_rgb(0xB2, 0xB2, 0xB2)
                                } else {
                                    Color32::from_rgb(0x6E, 0x6E, 0x6E)
                                },
                            );

                            if del_resp.clicked() {
                                self.bridge.submit(AeAction::DeleteSubtitle {
                                    layer_index: sub.layer_index,
                                    key_index: sub.key_index,
                                });
                            }
                            if ed_resp.clicked()
                                || (rresp.clicked() && !ts_resp.hovered() && !del_resp.hovered())
                            {
                                toggle_edit_cue =
                                    Some((sub.layer_index, sub.key_index, sub.text.clone()));
                            }
                            if ts_resp.clicked() {
                                self.bridge
                                    .submit(AeAction::JumpToTime { secs: sub.in_point });
                            }

                            let body_r = Rect::from_min_max(
                                Pos2::new(rr.left() + 10.0, rr.top() + 22.0),
                                Pos2::new(rr.right() - 10.0, rr.bottom() - 6.5),
                            );
                            ui.painter().with_clip_rect(body_r).galley(
                                body_r.min,
                                wrapped_galley,
                                TEXT,
                            );
                        }
                    }
                });
            } else if !self.scoped_cues.is_empty() {
                let emb_live = self.sub_embedded_mode && is_embedded_active;
                dark_scroll_area(ui, "ae_sub_preview_cards", list_h, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (ci_idx, c) in self.scoped_cues.iter().enumerate() {
                        let w = ui.available_width();
                        let inner_w = (w - 20.0).max(60.0);
                        let txt_col = if emb_live {
                            Color32::from_rgb(0xDE, 0xDE, 0xDE)
                        } else {
                            Color32::from_rgb(0xBA, 0xBA, 0xBA)
                        };
                        let job = egui::text::LayoutJob::simple(
                            c.text.replace('\n', " "),
                            FontId::proportional(11.0),
                            txt_col,
                            inner_w,
                        );
                        let g = ui.fonts_mut(|f| f.layout_job(job));
                        let row_h = 7.0 + 13.0 + 2.5 + g.size().y + 6.5;
                        let (rr, rresp) =
                            ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
                        ui.painter().rect_filled(
                            rr,
                            3.0,
                            if rresp.hovered() { card_hov } else { card_bg },
                        );
                        let ts_str = sub_cues::format_cue_time(c.start_secs);
                        let ts_col = if emb_live {
                            Color32::from_rgb(0x6E, 0xAE, 0xF0)
                        } else {
                            MUTED
                        };
                        let ts_g =
                            ui.painter()
                                .layout_no_wrap(ts_str, FontId::proportional(9.5), ts_col);
                        let ts_r = Rect::from_min_size(
                            Pos2::new(rr.left() + 10.0, rr.top() + 5.5),
                            Vec2::new(ts_g.size().x + 2.0, 14.0),
                        );
                        let ts_resp = ui
                            .interact(ts_r, Id::new(("sub_pts", ci_idx)), Sense::click())
                            .on_hover_text("Jump playhead");
                        if ts_resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        ui.painter().galley(
                            Pos2::new(ts_r.left(), ts_r.center().y - ts_g.size().y * 0.5),
                            ts_g,
                            if ts_resp.hovered() {
                                Color32::from_rgb(0x98, 0xCD, 0xFF)
                            } else {
                                ts_col
                            },
                        );
                        if ts_resp.clicked() {
                            self.bridge.submit(AeAction::JumpToTime {
                                secs: c.start_secs,
                            });
                        }
                        let body_r = Rect::from_min_max(
                            Pos2::new(rr.left() + 10.0, rr.top() + 21.5),
                            Pos2::new(rr.right() - 10.0, rr.bottom() - 5.5),
                        );
                        ui.painter()
                            .with_clip_rect(body_r)
                            .galley(body_r.min, g, txt_col);
                    }
                });
            } else if self.extracting_sub_key.is_some() {
                quiet_empty(ui, "Reading subtitle track…");
            } else if sub_extract_err.is_some() {
                quiet_empty(
                    ui,
                    "This track is image-based (PGS). Pick another track or import .SRT / .ASS.",
                );
            } else if self.sub_embedded_mode && is_embedded_active {
                quiet_empty(
                    ui,
                    "Embedded subtitles are active on this video layer (no extra timeline layers).",
                );
            } else if self.sub_embedded_mode {
                quiet_empty(
                    ui,
                    "Embedded mode renders directly on the video layer. Pick a track or import .SRT / .ASS.",
                );
            } else {
                quiet_empty(ui, "No dialogue inside this trimmed clip range.");
            }
        });

        hairline(ui);

        // ── Flat Figma Inspector Section (no card-inside-card wrapper, crisp 2px recessed cells) ──
        let mut style_commit = false;
        let sec_w = ui.available_width();
        let (ci, _) = ui.allocate_exact_size(Vec2::new(sec_w, insp_h), Sense::hover());
        let gap = 6.0;
        let tile_w = ((ci.width() - gap) * 0.5).max(80.0);
        let sw_w = (ci.width() - 58.0).clamp(136.0, 180.0);

        // Row 1: Output Mode
        let mode_y = ci.top();
        ui.painter().text(
            Pos2::new(ci.left(), mode_y + 11.0),
            Align2::LEFT_CENTER,
            "Mode",
            FontId::proportional(10.5),
            MUTED,
        );
        let mode_r =
            Rect::from_min_size(Pos2::new(ci.right() - sw_w, mode_y), Vec2::new(sw_w, 22.0));
        let mut mui = ui.new_child(egui::UiBuilder::new().max_rect(mode_r));
        if let Some(emb) = pill_switch(
            &mut mui,
            "ae_sub_mode",
            &[(false, "Text layer"), (true, "Embedded")],
            self.sub_embedded_mode,
            sw_w,
            track_bg,
        ) {
            self.sub_embedded_mode = emb;
            self.sub_mode_chosen = true;
        }

        // Row 2 (Text layer mode only): Cue Split
        let mut cursor_y = mode_y + 22.0;
        if show_split {
            let split_y = cursor_y + 4.0;
            ui.painter().text(
                Pos2::new(ci.left(), split_y + 11.0),
                Align2::LEFT_CENTER,
                "Split",
                FontId::proportional(10.5),
                MUTED,
            );
            let split_r =
                Rect::from_min_size(Pos2::new(ci.right() - sw_w, split_y), Vec2::new(sw_w, 22.0));
            let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(split_r));
            if let Some(w) = pill_switch(
                &mut sui,
                "ae_sub_split",
                &[(false, "Lines"), (true, "Words")],
                self.sub_word_mode,
                sw_w,
                track_bg,
            ) {
                self.sub_word_mode = w;
            }
            cursor_y = split_y + 22.0;
        }

        // Row 3 (Text layer mode only): Full-width Font dropdown aligned flush with Mode/Split
        let mut font_anchor_rect: Option<Rect> = None;
        if show_font {
            let font_y = cursor_y + 4.0;
            ui.painter().text(
                Pos2::new(ci.left(), font_y + 11.0),
                Align2::LEFT_CENTER,
                "Font",
                FontId::proportional(10.5),
                MUTED,
            );
            let dd_r =
                Rect::from_min_size(Pos2::new(ci.right() - sw_w, font_y), Vec2::new(sw_w, 22.0));
            font_anchor_rect = Some(dd_r);
            let dd_resp = ui
                .interact(dd_r, Id::new("ae_sub_font_btn"), Sense::click())
                .on_hover_text("Apply font to all subtitle cues");
            if dd_resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let dd_fill = if dd_resp.hovered() || self.sub_font_open {
                card_hov
            } else {
                chip_bg
            };
            let dd_stroke = if self.sub_font_open {
                Stroke::new(1.0_f32, AE_BLUE)
            } else if dd_resp.hovered() {
                Stroke::new(1.0_f32, Color32::from_rgb(0x4C, 0x4C, 0x4C))
            } else {
                Stroke::new(1.0_f32, Color32::from_rgb(0x34, 0x34, 0x34))
            };
            ui.painter()
                .rect(dd_r, 3.0, dd_fill, dd_stroke, StrokeKind::Inside);
            let font_label = crate::sys_fonts::display_name_for_ps(&self.sub_font_ps);
            let font_col = if self.sub_font_ps.is_empty() {
                MUTED
            } else {
                TEXT
            };
            let max_lbl_w = (dd_r.width() - 24.0).max(32.0);
            let mut job = egui::text::LayoutJob::simple_singleline(
                font_label,
                FontId::proportional(10.5),
                font_col,
            );
            job.wrap = egui::text::TextWrapping {
                max_width: max_lbl_w,
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let g = ui.fonts_mut(|f| f.layout_job(job));
            ui.painter().galley(
                Pos2::new(dd_r.left() + 8.0, dd_r.center().y - g.size().y * 0.5),
                g,
                font_col,
            );
            let cx = dd_r.right() - 10.0;
            let cy = dd_r.center().y;
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(cx - 3.0, cy - 1.5),
                    Pos2::new(cx + 3.0, cy - 1.5),
                    Pos2::new(cx, cy + 2.0),
                ],
                MUTED,
                Stroke::NONE,
            ));
            if dd_resp.clicked() {
                self.sub_font_open = !self.sub_font_open;
                if self.sub_font_open {
                    self.sub_font_query.clear();
                    self.sub_font_focus_search = true;
                }
            }
            cursor_y = font_y + 22.0;
        }

        if self.sub_font_open
            && let Some(anchor) = font_anchor_rect
        {
            let pop_w = anchor.width().max(180.0);
            let pop_h = 216.0;
            let pop_pos = Pos2::new(
                (anchor.right() - pop_w).max(6.0),
                (anchor.top() - pop_h - 4.0).max(8.0),
            );
            let mut close_pop = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let area_resp = egui::Area::new(Id::new("ae_sub_font_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(pop_pos)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(0x26, 0x26, 0x26))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(0x46, 0x46, 0x46)))
                        .corner_radius(3.0)
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(pop_w - 12.0);
                            ui.set_height(pop_h - 12.0);
                            let te = ui.add(
                                egui::TextEdit::singleline(&mut self.sub_font_query)
                                    .id(Id::new("ae_sub_font_search"))
                                    .hint_text("Search fonts...")
                                    .desired_width(f32::INFINITY)
                                    .font(FontId::proportional(10.5)),
                            );
                            if self.sub_font_focus_search {
                                te.request_focus();
                                self.sub_font_focus_search = false;
                            }
                            ui.add_space(4.0);
                            let q = self.sub_font_query.trim().to_ascii_lowercase();
                            let fonts = crate::sys_fonts::installed_fonts();
                            let filtered: Vec<&crate::sys_fonts::SysFontEntry> = if q.is_empty() {
                                fonts.iter().collect()
                            } else {
                                fonts
                                    .iter()
                                    .filter(|f| {
                                        f.display.to_ascii_lowercase().contains(&q)
                                            || f.postscript.to_ascii_lowercase().contains(&q)
                                    })
                                    .collect()
                            };
                            let scroll_h = ui.available_height().max(80.0);
                            ui.scope(|ui| {
                                let sv = &mut ui.style_mut().spacing.scroll;
                                sv.floating = true;
                                sv.bar_width = 3.5;
                                sv.handle_min_length = 22.0;
                                sv.bar_inner_margin = 2.0;
                                sv.bar_outer_margin = 1.0;
                                let v = ui.visuals_mut();
                                v.widgets.inactive.bg_fill = Color32::from_rgb(0x46, 0x46, 0x46);
                                v.widgets.hovered.bg_fill = Color32::from_rgb(0x5E, 0x5E, 0x5E);
                                v.widgets.active.bg_fill = Color32::from_rgb(0x74, 0x74, 0x74);
                                v.extreme_bg_color = Color32::TRANSPARENT;
                                if filtered.is_empty() {
                                    ui.label(
                                        RichText::new("No matching fonts").size(10.0).color(MUTED),
                                    );
                                } else {
                                    ScrollArea::vertical()
                                        .id_salt("ae_sub_font_list")
                                        .max_height(scroll_h)
                                        .auto_shrink([false, false])
                                        .show_rows(ui, 20.0, filtered.len(), |ui, row_range| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            for f in &filtered[row_range] {
                                                let sel = self
                                                    .sub_font_ps
                                                    .eq_ignore_ascii_case(&f.postscript);
                                                let (rr, resp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 20.0),
                                                    Sense::click(),
                                                );
                                                if resp.hovered() {
                                                    ui.ctx()
                                                        .set_cursor_icon(CursorIcon::PointingHand);
                                                }
                                                if sel || resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        rr,
                                                        2.0,
                                                        if sel {
                                                            Color32::from_rgb(0x1E, 0x3A, 0x56)
                                                        } else {
                                                            card_hov
                                                        },
                                                    );
                                                }
                                                let max_w = (rr.width() - 12.0).max(40.0);
                                                let col = if sel { Color32::WHITE } else { TEXT };
                                                let mut job =
                                                    egui::text::LayoutJob::simple_singleline(
                                                        f.display.clone(),
                                                        FontId::proportional(10.5),
                                                        col,
                                                    );
                                                job.wrap = egui::text::TextWrapping {
                                                    max_width: max_w,
                                                    max_rows: 1,
                                                    break_anywhere: true,
                                                    overflow_character: Some('…'),
                                                };
                                                let g = ui.fonts_mut(|fm| fm.layout_job(job));
                                                ui.painter().galley(
                                                    Pos2::new(
                                                        rr.left() + 6.0,
                                                        rr.center().y - g.size().y * 0.5,
                                                    ),
                                                    g,
                                                    col,
                                                );
                                                if resp.clicked() {
                                                    self.sub_font_ps = f.postscript.clone();
                                                    close_pop = true;
                                                    if has_live_layer {
                                                        self.bridge.submit(
                                                            AeAction::UpdateSubtitleFont {
                                                                font: f.postscript.clone(),
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        });
                                }
                            });
                        });
                });
            if ui.input(|i| i.pointer.any_click())
                && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
                && !area_resp.response.rect.contains(pos)
                && !anchor.contains(pos)
            {
                close_pop = true;
            }
            if close_pop {
                self.sub_font_open = false;
            }
        }

        // Rows 4 & 5: 2x2 borderless Figma scrub grid
        let r1_y = cursor_y + 7.0;
        let r2_y = r1_y + 27.0;

        let s1 = figma_scrub_cell(
            ui,
            Rect::from_min_size(Pos2::new(ci.left(), r1_y), Vec2::new(tile_w, 22.0)),
            "ae_fg_sz",
            "Size",
            &mut self.sub_font_size,
            14.0..=160.0,
            "px",
            chip_bg,
        );
        if s1.changed {
            self.sub_style_dirty |= STYLE_DIRTY_SIZE;
        }
        style_commit |= s1.commit;

        let s2 = figma_scrub_cell(
            ui,
            Rect::from_min_size(
                Pos2::new(ci.left() + tile_w + gap, r1_y),
                Vec2::new(tile_w, 22.0),
            ),
            "ae_fg_y",
            "Pos Y",
            &mut self.sub_y_percent,
            10.0..=98.0,
            "%",
            chip_bg,
        );
        if s2.changed {
            self.sub_style_dirty |= STYLE_DIRTY_Y;
        }
        style_commit |= s2.commit;

        let s3 = figma_scrub_cell(
            ui,
            Rect::from_min_size(Pos2::new(ci.left(), r2_y), Vec2::new(tile_w, 22.0)),
            "ae_fg_st",
            "Stroke",
            &mut self.sub_outline,
            0.0..=12.0,
            "px",
            chip_bg,
        );
        if s3.changed {
            self.sub_style_dirty |= STYLE_DIRTY_OUTLINE;
        }
        style_commit |= s3.commit;

        let wrap_r = Rect::from_min_size(
            Pos2::new(ci.left() + tile_w + gap, r2_y),
            Vec2::new(tile_w, 22.0),
        );
        if show_wrap {
            let s4 = figma_scrub_wrap_cell(ui, wrap_r, &mut self.sub_wrap_chars, chip_bg);
            if s4.changed {
                self.sub_wrap_customized = true;
                self.sub_style_dirty |= STYLE_DIRTY_WRAP;
            }
            style_commit |= s4.commit;
        } else {
            let hint_val = if self.sub_embedded_mode {
                "Auto"
            } else {
                "Off"
            };
            figma_scrub_readonly_cell(ui, wrap_r, "Wrap", hint_val);
        }

        if style_commit && self.sub_style_dirty != 0 {
            let dirty = self.sub_style_dirty;
            self.sub_style_dirty = 0;
            if has_live_layer || is_embedded_active {
                self.bridge.submit(AeAction::UpdateSubtitleStyle {
                    font_size: self.sub_font_size,
                    y_percent: self.sub_y_percent,
                    outline: self.sub_outline,
                    wrap_chars: if self.sub_word_mode {
                        0
                    } else {
                        self.sub_wrap_chars
                    },
                    update_size: (dirty & STYLE_DIRTY_SIZE) != 0,
                    update_y: (dirty & STYLE_DIRTY_Y) != 0,
                    update_outline: (dirty & STYLE_DIRTY_OUTLINE) != 0,
                    update_wrap: (dirty & STYLE_DIRTY_WRAP) != 0 && !self.sub_word_mode,
                });
            }
        }

        if cancel_edit && let Some(k) = self.editing_sub_cue.take() {
            self.focus_edit_once = false;
            if let Some(orig) = self
                .snap
                .sub_layers
                .iter()
                .find(|s| (s.layer_index, s.key_index) == k)
            {
                self.sub_drafts.insert(k, orig.text.clone());
            }
            dirty_text_edits.retain(|(l, ki, _)| (*l, *ki) != k);
        }
        if let Some((li, ki, orig_txt)) = toggle_edit_cue {
            let k = (li, ki);
            if self.editing_sub_cue == Some(k) {
                self.editing_sub_cue = None;
                self.focus_edit_once = false;
                self.sub_drafts.insert(k, orig_txt);
                dirty_text_edits.retain(|(l, cki, _)| (*l, *cki) != k);
            } else {
                self.editing_sub_cue = Some(k);
                self.focus_edit_once = true;
                self.sub_drafts.insert(k, orig_txt);
            }
        }
        if let Some((li, ki, txt)) = pending_commit_text {
            self.last_edit_commit_at = Some(Instant::now());
            self.bridge.submit(AeAction::UpdateSubtitleText {
                layer_index: li,
                key_index: ki,
                new_text: txt,
            });
            dirty_text_edits.retain(|(l, k, _)| !(*l == li && *k == ki));
        }
        if let Some((li, ki, fs)) = pending_commit_size {
            self.last_edit_commit_at = Some(Instant::now());
            self.bridge.submit(AeAction::UpdateSubtitleCueSize {
                layer_index: li,
                key_index: ki,
                font_size: fs,
            });
            dirty_size_edits.retain(|(l, k, _)| !(*l == li && *k == ki));
        }
        let has_dirty_edits = !dirty_text_edits.is_empty() || !dirty_size_edits.is_empty();
        let edit_just_committed = self
            .last_edit_commit_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(350));

        hairline(ui);

        // ── Clean Bottom Action Bar (exact 24px row, flush-left plain link, flush-right primary) ──
        let (foot_r, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), footer_h), Sense::hover());
        let mut foot_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(foot_r)
                .layout(Layout::left_to_right(Align::Center)),
        );
        if self.sub_embedded_mode {
            if let Some(af) = &active_footage
                && is_embedded_active
                && ghost_link(&mut foot_ui, "Remove", DANGER)
            {
                self.bridge.submit(AeAction::RemoveEmbeddedSubtitles {
                    source_path: af.path.clone(),
                    item_id: af.item_id,
                    layer_index: af.layer_index,
                });
            }
        } else if has_live_layer && ghost_link(&mut foot_ui, "Clear", DANGER) {
            self.bridge.submit(AeAction::DeleteAllSubtitles);
        }
        foot_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if has_dirty_edits && self.editing_sub_cue.is_none() {
                if accent_btn(ui, "Save", true) {
                    self.last_edit_commit_at = Some(Instant::now());
                    if !dirty_text_edits.is_empty() {
                        self.bridge.submit(AeAction::UpdateSubtitleTexts {
                            edits: dirty_text_edits,
                        });
                    }
                    for (li, ki, fs) in dirty_size_edits {
                        self.sub_cue_size_dirty.remove(&(li, ki));
                        self.bridge.submit(AeAction::UpdateSubtitleCueSize {
                            layer_index: li,
                            key_index: ki,
                            font_size: fs,
                        });
                    }
                    self.editing_sub_cue = None;
                    self.focus_edit_once = false;
                }
            } else if self.sub_embedded_mode {
                let has_src = !embedded_subs.is_empty() || !self.loaded_cues.is_empty();
                let can = active_footage.is_some() && has_src && self.snap.comp_name.is_some();
                if can {
                    let lbl = if is_embedded_active {
                        "Update"
                    } else {
                        "Apply"
                    };
                    if accent_btn(ui, lbl, true)
                        && let Some(af) = &active_footage
                    {
                        let (track_1based, external_cues, primed_embedded_cues) = if self
                            .loaded_cues_from_file
                        {
                            (0, Some(self.loaded_cues.clone()), None)
                        } else {
                            let idx = self.selected_sub_stream;
                            let cached = self.sub_cache.get(&(af.path.clone(), idx));
                            let primed = match cached {
                                Some((None, Ok(cues))) => Some(cues.clone()),
                                Some((Some((lo, hi)), Ok(cues)))
                                    if covers_window(Some((*lo, *hi))) =>
                                {
                                    crate::sub_fx::prime_embedded_window(
                                        &af.path,
                                        idx,
                                        *lo,
                                        *hi,
                                        cues.clone(),
                                    );
                                    if let Some((ffmpeg, _)) = cached_ffmpeg_pair() {
                                        let ffmpeg = ffmpeg.clone();
                                        let path = af.path.clone();
                                        std::thread::spawn(move || {
                                            if let Ok(full_cues) =
                                                sub_cues::extract_embedded_cues(&ffmpeg, &path, idx)
                                            {
                                                crate::sub_fx::prime_embedded_cues(
                                                    &path, idx, full_cues,
                                                );
                                            }
                                        });
                                    }
                                    None
                                }
                                _ => None,
                            };
                            ((idx + 1) as i32, None, primed)
                        };
                        self.bridge.submit(AeAction::ApplyEmbeddedSubtitles {
                            source_path: af.path.clone(),
                            item_id: af.item_id,
                            layer_index: af.layer_index,
                            track_1based,
                            external_cues,
                            primed_embedded_cues,
                            font_size: self.sub_font_size,
                            y_percent: self.sub_y_percent,
                            outline: self.sub_outline,
                        });
                    }
                }
            } else if ready_count > 0 {
                let can = self.snap.comp_name.is_some() && self.editing_sub_cue.is_none();
                let btn_lbl = if has_live_layer {
                    format!("Replace ({ready_count})")
                } else {
                    format!("Apply ({ready_count})")
                };
                if accent_btn(ui, &btn_lbl, can) && !edit_just_committed {
                    let cues = if self.sub_word_mode {
                        sub_cues::split_cues_into_words(&self.scoped_cues)
                    } else {
                        self.scoped_cues.clone()
                    };
                    let clip_in = active_footage
                        .as_ref()
                        .filter(|af| af.layer_index.is_some())
                        .map(|af| af.layer_in_point)
                        .unwrap_or(0.0);
                    self.bridge.submit(AeAction::AddSubtitles {
                        cues,
                        font: self.sub_font_ps.clone(),
                        font_size: self.sub_font_size,
                        y_percent: self.sub_y_percent,
                        outline: self.sub_outline,
                        wrap_chars: if self.sub_word_mode {
                            0
                        } else {
                            self.sub_wrap_chars
                        },
                        offset_secs: 0.0,
                        clip_in_point: clip_in,
                    });
                }
                if has_live_layer && can {
                    ui.add_space(10.0);
                    if ghost_link(ui, "Sync style", MUTED) {
                        self.sub_font_ps.clear();
                        self.bridge.submit(AeAction::SyncSubtitleFontFromPlayhead);
                    }
                }
            }
        });
    }

    fn start_extract_sub(
        &mut self,
        path: PathBuf,
        sub_idx: usize,
        window_range: Option<(f64, f64)>,
        label: String,
    ) {
        let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
            self.toast("FFmpeg not found", true);
            return;
        };
        self.extracting_sub_key = Some((path.clone(), sub_idx));
        let ffmpeg = ffmpeg.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result =
                sub_cues::extract_embedded_cues_range(&ffmpeg, &path, sub_idx, window_range);
            let _ = tx.send(BgJob::SubExtracted {
                path,
                stream_idx: sub_idx,
                window_range,
                label,
                result,
            });
        });
    }

    // -----------------------------------------------------------------------
    // Tab 3: Crop — AE Effect-Controls style Black-Bar Remover (Fill / Fit / Comp)
    // Works on both Footage layers AND Composition / Pre-Comp layers.
    // -----------------------------------------------------------------------
    fn crop_tab(&mut self, ui: &mut Ui) {
        let Some(ct) = self.active_crop_target() else {
            quiet_empty(
                ui,
                "Select a video or composition layer in your Comp to detect and remove black bars.",
            );
            return;
        };
        if let Some(p) = &ct.path {
            self.ensure_probed(p.clone());
        }
        let probed = ct
            .path
            .as_ref()
            .and_then(|p| self.probes.get(p))
            .and_then(|p| p.as_ref());
        let (src_w, src_h, dur) = if ct.is_comp {
            (
                ct.width.max(16),
                ct.height.max(16),
                probed.and_then(|p| p.duration_secs).unwrap_or(5.0),
            )
        } else if let Some(p) = probed {
            let (w, h) = p
                .streams
                .iter()
                .find_map(|s| {
                    (s.kind == StreamKind::Video)
                        .then(|| s.width.zip(s.height))
                        .flatten()
                })
                .unwrap_or((ct.width.max(16), ct.height.max(16)));
            (w, h, p.duration_secs.unwrap_or(5.0))
        } else {
            (ct.width.max(16), ct.height.max(16), 5.0)
        };

        if self.crop_target_key.as_ref() != Some(&ct.key) {
            self.crop_target_key = Some(ct.key.clone());
            self.crop_box = Some(CropBox::full(src_w, src_h));
        }
        let crop = *self
            .crop_box
            .get_or_insert_with(|| CropBox::full(src_w, src_h));
        let w = ui.available_width();
        // Exact vertical budget: body_h + 6px + 1px hairline + 6px + 24px footer = available_height()
        let body_h = (ui.available_height() - 37.0).max(168.0);

        ui.allocate_ui(Vec2::new(w, body_h), |ui| {
            ui.set_min_height(body_h);

            // Crisp aspect stage (zero nested pills)
            let stage_h = (w * (crop.src_h as f32 / crop.src_w.max(1) as f32)).clamp(84.0, 120.0);
            let (slot, _) = ui.allocate_exact_size(Vec2::new(w, stage_h), Sense::hover());
            ui.painter().rect(
                slot,
                2.0,
                BG_TOP,
                Stroke::new(1.0_f32, HAIRLINE),
                StrokeKind::Inside,
            );
            let inner = slot.shrink(6.0);
            let ar = (crop.src_w as f32 / crop.src_h.max(1) as f32).clamp(0.4, 3.0);
            let (fw, fh) = if inner.width() / inner.height().max(1.0) > ar {
                (inner.height() * ar, inner.height())
            } else {
                (inner.width(), inner.width() / ar)
            };
            let frame_r = Rect::from_center_size(inner.center(), Vec2::new(fw, fh));
            ui.painter().rect(
                frame_r,
                1.0,
                Color32::from_rgb(0x11, 0x11, 0x11),
                Stroke::new(1.0_f32, Color32::from_rgb(0x34, 0x34, 0x34)),
                StrokeKind::Inside,
            );
            let sx = fw / crop.src_w.max(1) as f32;
            let sy = fh / crop.src_h.max(1) as f32;
            let active_r = Rect::from_min_size(
                Pos2::new(
                    frame_r.left() + crop.x as f32 * sx,
                    frame_r.top() + crop.y as f32 * sy,
                ),
                Vec2::new((crop.w as f32 * sx).max(4.0), (crop.h as f32 * sy).max(4.0)),
            );
            ui.painter().rect(
                active_r,
                0.0,
                Color32::from_rgb(0x23, 0x2B, 0x34),
                Stroke::new(1.0_f32, AE_BLUE),
                StrokeKind::Inside,
            );
            ui.painter().text(
                active_r.center(),
                Align2::CENTER_CENTER,
                format!("{} × {}", crop.w, crop.h),
                FontId::proportional(11.0),
                TEXT,
            );

            ui.add_space(4.0);

            // Flat Figma Inspector section (zero outer card shell)
            let insp_h = 88.0;
            let (ci, _) = ui.allocate_exact_size(Vec2::new(w, insp_h), Sense::hover());
            let gap = 6.0;
            let tile_w = ((ci.width() - gap) * 0.5).max(80.0);
            let sw_w = (ci.width() - 58.0).clamp(136.0, 180.0);

            // Row 1: Framing label + right-anchored segmented control
            ui.painter().text(
                Pos2::new(ci.left(), ci.top() + 11.5),
                Align2::LEFT_CENTER,
                "Framing",
                FontId::proportional(10.5),
                MUTED,
            );
            let sw_r = Rect::from_min_size(
                Pos2::new(ci.right() - sw_w, ci.top()),
                Vec2::new(sw_w, 23.0),
            );
            let mut f_ui = ui.new_child(egui::UiBuilder::new().max_rect(sw_r));
            if let Some(m) = pill_switch(
                &mut f_ui,
                "ae_crop_m",
                &[
                    (CropMode::Fill, "Fill"),
                    (CropMode::Fit, "Fit"),
                    (CropMode::Exact, "Comp"),
                ],
                self.crop_mode,
                sw_w,
                TRACK_WELL,
            ) {
                self.crop_mode = m;
            }

            // Rows 2 & 3: 2x2 flat Figma scrub tiles for Top / Bottom / Left / Right
            let mut top = crop.top();
            let mut bottom = crop.bottom();
            let mut left = crop.left();
            let mut right = crop.right();
            let mut changed = false;

            let r1_y = ci.top() + 33.0;
            let r2_y = r1_y + 30.0;
            let max_v = src_h.saturating_sub(32);
            let max_h = src_w.saturating_sub(32);

            changed |= figma_scrub_u32_cell(
                ui,
                Rect::from_min_size(Pos2::new(ci.left(), r1_y), Vec2::new(tile_w, 24.0)),
                "ae_cr_top",
                "Top",
                &mut top,
                0..=max_v,
                "px",
                CHIP,
            );
            changed |= figma_scrub_u32_cell(
                ui,
                Rect::from_min_size(
                    Pos2::new(ci.left() + tile_w + gap, r1_y),
                    Vec2::new(tile_w, 24.0),
                ),
                "ae_cr_bot",
                "Bottom",
                &mut bottom,
                0..=max_v,
                "px",
                CHIP,
            );
            changed |= figma_scrub_u32_cell(
                ui,
                Rect::from_min_size(Pos2::new(ci.left(), r2_y), Vec2::new(tile_w, 24.0)),
                "ae_cr_left",
                "Left",
                &mut left,
                0..=max_h,
                "px",
                CHIP,
            );
            changed |= figma_scrub_u32_cell(
                ui,
                Rect::from_min_size(
                    Pos2::new(ci.left() + tile_w + gap, r2_y),
                    Vec2::new(tile_w, 24.0),
                ),
                "ae_cr_right",
                "Right",
                &mut right,
                0..=max_h,
                "px",
                CHIP,
            );
            if changed {
                self.crop_box = Some(CropBox::from_insets(src_w, src_h, top, bottom, left, right));
            }

            ui.add_space(4.0);
            let mode_hint = match self.crop_mode {
                CropMode::Fill => "Removes bars and stretches content to fill the frame.",
                CropMode::Fit => "Removes bars and fits content inside the frame.",
                CropMode::Exact => "Removes bars and resizes the composition to match.",
            };
            ui.label(RichText::new(mode_hint).size(10.0).color(MUTED));
        });

        hairline(ui);

        // Clean bottom action bar matching Audio & Subtitles
        let can_apply = !self.snap.selected_layers.is_empty() || ct.layer_index.is_some();
        let (foot_r, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
        let mut foot_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(foot_r)
                .layout(Layout::left_to_right(Align::Center)),
        );
        if quiet_btn(
            &mut foot_ui,
            if self.detecting_crop {
                "Detecting…"
            } else {
                "Auto-Detect"
            },
            false,
        ) && !self.detecting_crop
        {
            if cached_ffmpeg_pair().is_some() {
                self.detecting_crop = true;
                self.crop_target_key = Some(ct.key.clone());
                self.bridge.submit(AeAction::QueryCropFocus {
                    target_key: ct.key.clone(),
                    layer_index: ct.layer_index,
                    fallback_path: ct.path.clone(),
                    duration_secs: dur,
                    src_w,
                    src_h,
                });
            } else {
                self.toast("FFmpeg not found", true);
            }
        }
        foot_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if accent_btn(ui, "Apply", can_apply)
                && let Some(c) = self.crop_box
            {
                self.bridge.submit(AeAction::ApplyCrop {
                    crop: c,
                    mode: self.crop_mode,
                    resize_comp: self.crop_mode == CropMode::Exact,
                    fallback_layer_index: ct.layer_index,
                });
            }
            if can_apply && ghost_link(ui, "Reset", MUTED) {
                self.crop_box = Some(CropBox::full(src_w, src_h));
                self.bridge.submit(AeAction::ResetCrop {
                    fallback_layer_index: ct.layer_index,
                });
            }
        });
    }
}

/// Picks the best default subtitle track index (prefers English default -> English -> default -> 0).
fn pick_default_sub_track(probe: &MediaProbe) -> usize {
    let subs: Vec<_> = probe
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Subtitle)
        .collect();
    if subs.is_empty() {
        return 0;
    }
    let is_eng = |s: &&ars::media::StreamInfo| {
        s.language
            .as_deref()
            .is_some_and(|l| matches!(l.to_ascii_lowercase().as_str(), "eng" | "en"))
    };
    subs.iter()
        .position(|s| s.is_default && is_eng(s))
        .or_else(|| subs.iter().position(is_eng))
        .or_else(|| subs.iter().position(|s| s.is_default))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Authentic Windows / After Effects Typography & Micro-Primitives
// ---------------------------------------------------------------------------

enum ScriptFontState {
    Loading,
    Ready(Arc<FontData>),
    Missing,
}

static NATIVE_FONT: OnceLock<Option<Arc<FontData>>> = OnceLock::new();
static SCRIPT_FONTS: OnceLock<Mutex<Vec<(&'static str, ScriptFontState)>>> = OnceLock::new();

fn script_fonts_store() -> &'static Mutex<Vec<(&'static str, ScriptFontState)>> {
    SCRIPT_FONTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("Fonts")
}

/// Scripts in `text` whose glyphs are missing from `segoeui.ttf` / `arial.ttf`.
fn scripts_in(text: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut has_kana = false;
    for c in text.chars() {
        let key = match c {
            '\u{0530}'..='\u{08FF}' | '\u{10A0}'..='\u{10FF}' | '\u{FB13}'..='\u{FEFC}' => "ar",
            '\u{0900}'..='\u{0DFF}' => "hi",
            '\u{0E00}'..='\u{0E7F}' => "th",
            '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' => {
                has_kana = true;
                "ja"
            }
            '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}' => "ko",
            '\u{2E80}'..='\u{303F}'
            | '\u{3200}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FFEF}' => "zh-Hans",
            _ => continue,
        };
        if !found.contains(&key) {
            found.push(key);
        }
    }
    // Prefer Japanese glyphs (including CJK symbols like 【】「」) whenever kana is present.
    if has_kana {
        found.retain(|k| *k != "zh-Hans");
    }
    found
}

fn load_script_font(key: &'static str) -> Option<Arc<FontData>> {
    let tweak = match key {
        "zh-Hans" => FontTweak {
            scale: 1.03,
            y_offset_factor: -0.01,
            y_offset: 0.0,
        },
        "ja" | "ko" | "hi" | "ar" => FontTweak {
            scale: 1.05,
            y_offset_factor: -0.02,
            y_offset: 0.0,
        },
        _ => FontTweak::default(),
    };
    let cands: &[(&str, u32)] = match key {
        "ja" => &[("YuGothM.ttc", 1), ("meiryo.ttc", 0), ("YuGothR.ttc", 0)],
        "ko" => &[("malgun.ttf", 0)],
        "zh-Hans" => &[("msyh.ttc", 1), ("msyh.ttc", 0)],
        "hi" => &[("Nirmala.ttc", 0), ("mangal.ttf", 0)],
        "th" => &[("leelawui.ttf", 0)],
        "ar" => &[("segoeui.ttf", 0), ("arial.ttf", 0)],
        _ => &[],
    };
    let root = fonts_dir();
    cands.iter().find_map(|(name, index)| {
        let bytes = std::fs::read(root.join(name)).ok()?;
        let mut data = FontData::from_owned(bytes);
        data.index = *index;
        data.tweak = tweak;
        Some(Arc::new(data))
    })
}

fn build_font_definitions(base: Option<&Arc<FontData>>) -> (FontDefinitions, usize) {
    let mut defs = FontDefinitions::default();
    if let Some(data) = base {
        defs.font_data.insert("ae_ui".into(), data.clone());
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ae_ui".into());
    }
    let store = script_fonts_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut ready = 0usize;
    for (key, state) in store.iter() {
        let ScriptFontState::Ready(data) = state else {
            continue;
        };
        ready += 1;
        let name = format!("ae_script_{key}");
        defs.font_data.insert(name.clone(), Arc::clone(data));
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .push(name.clone());
        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .push(name);
    }
    (defs, ready)
}

fn native_base_font() -> Option<&'static Arc<FontData>> {
    NATIVE_FONT
        .get_or_init(|| {
            let root = fonts_dir();
            for p in ["segoeui.ttf", "arial.ttf"] {
                if let Ok(bytes) = std::fs::read(root.join(p)) {
                    let mut data = FontData::from_owned(bytes);
                    // Segoe UI's OS/2 WinAscent (2210 vs -514 descent) adds ~0.06em of diacritic
                    // headroom above caps; -0.055 optically centers cap-height inside tight pills.
                    data.tweak = FontTweak {
                        scale: 1.0,
                        y_offset_factor: -0.055,
                        y_offset: 0.0,
                    };
                    return Some(Arc::new(data));
                }
            }
            None
        })
        .as_ref()
}

pub(crate) fn install_native_fonts(ctx: &Context) {
    let (defs, ready) = build_font_definitions(native_base_font());
    ctx.set_fonts(defs);
    ctx.data_mut(|d| d.insert_temp(Id::new("ae_script_fonts"), ready));
}

fn ensure_script_fonts_for_keys(ctx: &Context, keys: &[&'static str]) {
    let (ready, loading) = {
        let mut store = script_fonts_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &key in keys {
            if store.iter().any(|(known, _)| *known == key) {
                continue;
            }
            store.push((key, ScriptFontState::Loading));
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let loaded =
                    load_script_font(key).map_or(ScriptFontState::Missing, ScriptFontState::Ready);
                let mut store = script_fonts_store()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(slot) = store.iter_mut().find(|(known, _)| *known == key) {
                    slot.1 = loaded;
                }
                drop(store);
                ctx.request_repaint();
            });
        }
        let ready = store
            .iter()
            .filter(|(_, f)| matches!(f, ScriptFontState::Ready(_)))
            .count();
        let loading = keys.iter().any(|k| {
            store
                .iter()
                .find(|(known, _)| known == k)
                .is_some_and(|(_, f)| matches!(f, ScriptFontState::Loading))
        });
        (ready, loading)
    };
    let installed = ctx.data(|d| d.get_temp::<usize>(Id::new("ae_script_fonts")));
    if ready != installed.unwrap_or(0) {
        let (defs, count) = build_font_definitions(native_base_font());
        ctx.set_fonts(defs);
        ctx.data_mut(|d| d.insert_temp(Id::new("ae_script_fonts"), count));
    }
    if loading {
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

fn apply_ae_visuals(ctx: &Context) {
    let mut s = (*ctx.style()).clone();
    s.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(10.0, FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(11.0, FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(11.0, FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(11.0, FontFamily::Proportional),
    );
    s.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::new(12.5, FontFamily::Proportional),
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
    v.widgets.inactive.bg_fill = FIELD;
    v.widgets.inactive.weak_bg_fill = CARD;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.corner_radius = CornerRadius::same(3);
    v.widgets.hovered.bg_fill = CARD_HOV;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x4C, 0x4C, 0x4C));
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

fn quiet_empty(ui: &mut Ui, body: &str) {
    ui.add_space(16.0);
    ui.label(RichText::new(body).size(11.5).color(MUTED));
}

fn paint_pencil_icon(painter: &egui::Painter, center: Pos2, color: Color32) {
    let s = Stroke::new(1.25_f32, color);
    let tip = Pos2::new(center.x - 3.6, center.y + 3.6);
    let body_b = Pos2::new(center.x - 1.7, center.y + 3.2);
    let body_l = Pos2::new(center.x - 3.2, center.y + 1.7);
    let top_r = Pos2::new(center.x + 2.3, center.y - 3.8);
    let top_b = Pos2::new(center.x + 3.8, center.y - 2.3);
    painter.line_segment([body_l, top_r], s);
    painter.line_segment([body_b, top_b], s);
    painter.line_segment([top_r, top_b], s);
    painter.line_segment([body_l, tip], s);
    painter.line_segment([body_b, tip], s);
}

fn paint_close_icon(painter: &egui::Painter, center: Pos2, color: Color32) {
    let s = Stroke::new(1.3_f32, color);
    let d = 3.1;
    painter.line_segment(
        [
            Pos2::new(center.x - d, center.y - d),
            Pos2::new(center.x + d, center.y + d),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + d, center.y - d),
            Pos2::new(center.x - d, center.y + d),
        ],
        s,
    );
}

fn paint_clipped(ui: &Ui, left_center: Pos2, max_w: f32, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(font, color),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(
        Pos2::new(left_center.x, left_center.y - g.size().y * 0.5),
        g,
        color,
    );
}

/// Compact AE-blue primary button with crisp 3px corners.
fn accent_btn(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), TEXT);
    let w = (g.size().x + 20.0).max(58.0);
    let (r, resp) = ui.allocate_exact_size(
        Vec2::new(w, 24.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fill = if !enabled {
        CARD
    } else if resp.hovered() {
        AE_BLUE_HOV
    } else {
        AE_BLUE
    };
    let fg = if enabled { Color32::WHITE } else { DIM };
    ui.painter().rect_filled(r, 3.0, fill);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.0),
        fg,
    );
    enabled && resp.clicked()
}

fn quiet_btn(ui: &mut Ui, label: &str, active: bool) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), TEXT);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 16.0, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fill = if active {
        Color32::from_rgb(0x38, 0x38, 0x38)
    } else if resp.hovered() {
        CARD_HOV
    } else {
        CARD
    };
    ui.painter().rect(
        r,
        3.0,
        fill,
        Stroke::new(
            1.0_f32,
            if active {
                AE_BLUE
            } else if resp.hovered() {
                Color32::from_rgb(0x4A, 0x4A, 0x4A)
            } else {
                BORDER
            },
        ),
        StrokeKind::Inside,
    );
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.0),
        if active || resp.hovered() {
            TEXT
        } else {
            Color32::from_rgb(0xC8, 0xC8, 0xC8)
        },
    );
    resp.clicked()
}

fn ghost_link(ui: &mut Ui, label: &str, col: Color32) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), col);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x, 22.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fg = if resp.hovered() {
        if col == DANGER {
            Color32::from_rgb(0xF5, 0x76, 0x76)
        } else {
            TEXT
        }
    } else {
        col
    };
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.0),
        fg,
    );
    resp.clicked()
}

struct ScrubResult {
    changed: bool,
    commit: bool,
}

/// Consumes only plain `Enter` (no Shift/Ctrl/Alt). `egui::InputState::consume_key`
/// uses `matches_logically`, which ignores extra `Shift` and swallows `Shift+Enter`.
fn consume_plain_enter(ui: &mut Ui) -> bool {
    ui.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|ev| {
            if let egui::Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                modifiers,
                ..
            } = ev
                && modifiers.matches_exact(egui::Modifiers::NONE)
            {
                hit = true;
                false
            } else {
                true
            }
        });
        hit
    })
}

fn dark_scroll_area(ui: &mut Ui, id_salt: &str, max_h: f32, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        let sv = &mut ui.visuals_mut().widgets;
        sv.inactive.bg_fill = Color32::from_rgb(0x4A, 0x4A, 0x4A);
        sv.hovered.bg_fill = Color32::from_rgb(0x62, 0x62, 0x62);
        sv.active.bg_fill = Color32::from_rgb(0x76, 0x76, 0x76);
        sv.inactive.bg_stroke = Stroke::NONE;
        sv.hovered.bg_stroke = Stroke::NONE;
        sv.active.bg_stroke = Stroke::NONE;
        ScrollArea::vertical()
            .id_salt(id_salt)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
            .max_height(max_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                *ui.visuals_mut() = ui.ctx().style().visuals.clone();
                add(ui);
            });
    });
}

fn pill_switch<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    opts: &[(T, &str)],
    current: T,
    total_w: f32,
    track_bg: Color32,
) -> Option<T> {
    let n = opts.len().max(1) as f32;
    let h = 23.0;
    let (track_r, _) = ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
    ui.painter().rect_filled(track_r, 3.0, track_bg);
    let inner = track_r.shrink(2.0);
    let seg_w = inner.width() / n;
    let mut picked = None;
    for (i, (val, label)) in opts.iter().enumerate() {
        let seg_r = Rect::from_min_size(
            Pos2::new(inner.left() + seg_w * i as f32, inner.top()),
            Vec2::new(seg_w, inner.height()),
        );
        let resp = ui.interact(seg_r, Id::new((id_salt, i)), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let active = *val == current;
        if active {
            ui.painter()
                .rect_filled(seg_r, 2.0, Color32::from_rgb(0x3A, 0x3A, 0x3A));
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(seg_r, 2.0, Color32::from_rgb(0x26, 0x26, 0x26));
        }
        ui.painter().text(
            seg_r.center(),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(10.0),
            if active {
                Color32::from_rgb(0xF2, 0xF2, 0xF2)
            } else {
                MUTED
            },
        );
        if resp.clicked() && !active {
            picked = Some(*val);
        }
    }
    picked
}

fn figma_scrub_readonly_cell(ui: &mut Ui, rect: Rect, label: &str, value_text: &str) {
    ui.painter()
        .rect_filled(rect, 2.0, Color32::from_rgb(0x1E, 0x1E, 0x1E));
    ui.painter().text(
        Pos2::new(rect.left() + 7.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(10.5),
        Color32::from_rgb(0x5E, 0x5E, 0x5E),
    );
    ui.painter().text(
        Pos2::new(rect.right() - 7.0, rect.center().y),
        Align2::RIGHT_CENTER,
        value_text,
        FontId::proportional(10.5),
        Color32::from_rgb(0x6E, 0x6E, 0x6E),
    );
}

#[allow(clippy::too_many_arguments)]
fn figma_scrub_cell(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl std::hash::Hash,
    label: &str,
    val: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
    bg: Color32,
) -> ScrubResult {
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect(
        rect,
        2.0,
        if hovered {
            Color32::from_rgb(0x27, 0x27, 0x27)
        } else {
            bg
        },
        if hovered {
            Stroke::new(1.0_f32, Color32::from_rgb(0x45, 0x45, 0x45))
        } else {
            Stroke::NONE
        },
        StrokeKind::Inside,
    );
    let lbl_col = Color32::from_rgb(0x8A, 0x8A, 0x8A);
    let lbl_g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(10.5), lbl_col);
    let lbl_w = lbl_g.size().x;
    ui.painter().galley(
        Pos2::new(rect.left() + 7.0, rect.center().y - lbl_g.size().y * 0.5),
        lbl_g,
        lbl_col,
    );
    let val_left = (rect.left() + 7.0 + lbl_w + 4.0).min(rect.right() - 24.0);
    let val_r =
        Rect::from_min_max(Pos2::new(val_left, rect.top()), rect.max).shrink2(Vec2::new(6.0, 0.0));
    let mut vui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(val_r)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let resp = vui
        .push_id(id_salt, |ui| {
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
                    .speed(0.5)
                    .fixed_decimals(0)
                    .suffix(suffix),
            )
        })
        .inner;
    ScrubResult {
        changed: resp.changed(),
        commit: resp.drag_stopped() || resp.lost_focus(),
    }
}

fn figma_scrub_wrap_cell(ui: &mut Ui, rect: Rect, val: &mut u32, bg: Color32) -> ScrubResult {
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect(
        rect,
        2.0,
        if hovered {
            Color32::from_rgb(0x27, 0x27, 0x27)
        } else {
            bg
        },
        if hovered {
            Stroke::new(1.0_f32, Color32::from_rgb(0x45, 0x45, 0x45))
        } else {
            Stroke::NONE
        },
        StrokeKind::Inside,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 7.0, rect.center().y),
        Align2::LEFT_CENTER,
        "Wrap",
        FontId::proportional(10.5),
        Color32::from_rgb(0x8A, 0x8A, 0x8A),
    );
    let val_r = Rect::from_min_max(Pos2::new(rect.left() + 38.0, rect.top()), rect.max)
        .shrink2(Vec2::new(6.0, 0.0));
    let mut vui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(val_r)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let resp = vui
        .push_id("ae_fg_wrap", |ui| {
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
                    .range(0..=80)
                    .speed(0.5)
                    .custom_formatter(|v, _| {
                        let n = v.round() as u32;
                        if n == 0 {
                            "Off".to_owned()
                        } else {
                            format!("{n}ch")
                        }
                    })
                    .custom_parser(|s| {
                        let t = s.trim().to_ascii_lowercase();
                        if t == "off" || t == "0" {
                            Some(0.0)
                        } else {
                            t.trim_end_matches("ch").trim().parse::<f64>().ok()
                        }
                    }),
            )
        })
        .inner;
    ScrubResult {
        changed: resp.changed(),
        commit: resp.drag_stopped() || resp.lost_focus(),
    }
}

#[allow(clippy::too_many_arguments)]
fn figma_scrub_u32_cell(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl std::hash::Hash,
    label: &str,
    val: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    suffix: &str,
    bg: Color32,
) -> bool {
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect(
        rect,
        2.0,
        if hovered {
            Color32::from_rgb(0x27, 0x27, 0x27)
        } else {
            bg
        },
        if hovered {
            Stroke::new(1.0_f32, Color32::from_rgb(0x45, 0x45, 0x45))
        } else {
            Stroke::NONE
        },
        StrokeKind::Inside,
    );
    let lbl_col = Color32::from_rgb(0x8A, 0x8A, 0x8A);
    let lbl_g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(10.5), lbl_col);
    let lbl_w = lbl_g.size().x;
    ui.painter().galley(
        Pos2::new(rect.left() + 7.0, rect.center().y - lbl_g.size().y * 0.5),
        lbl_g,
        lbl_col,
    );
    let val_left = (rect.left() + 7.0 + lbl_w + 4.0).min(rect.right() - 24.0);
    let val_r =
        Rect::from_min_max(Pos2::new(val_left, rect.top()), rect.max).shrink2(Vec2::new(6.0, 0.0));
    let mut vui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(val_r)
            .layout(Layout::right_to_left(Align::Center)),
    );
    vui.push_id(id_salt, |ui| {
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
        ui.add(egui::DragValue::new(val).range(range).suffix(suffix))
            .changed()
    })
    .inner
}

#[cfg(test)]
mod visual_tests {
    use super::*;
    use crate::ae_native::{ActiveFootage, AeLayerInfo, AeSubLayer};
    use ars::egui::{RawInput, ViewportId};
    use ars::egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
    use ars::media::StreamInfo;

    fn render_ae_png(
        app: &mut AePanelApp,
        ctx: &Context,
        sw: &mut EguiSoftwareRender,
        w: usize,
        h: usize,
        out: &std::path::Path,
    ) {
        let mut pixels = vec![[0u8; 4]; w * h];
        for _ in 0..3 {
            let bg = app.bg_rgba();
            pixels.fill([bg[0], bg[1], bg[2], 255]);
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
            let full = ctx.run(raw, |c| app.update(c));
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
        let img = image::RgbaImage::from_raw(w as u32, h as u32, flat).unwrap();
        img.save(out).unwrap();
    }

    #[test]
    #[ignore]
    fn render_ae_native_panel_audit() {
        let dir = PathBuf::from(
            r"C:\Users\fathi\.gemini\antigravity\brain\a3fb79bf-2fc6-4ec2-8b1a-5b13b3fd1b21\scratch\ae_native_audit_v2",
        );
        let _ = std::fs::create_dir_all(&dir);
        let ctx = Context::default();
        let bridge = AeNativeBridge::new();
        let p = PathBuf::from(r"D:\Footage\Promare_DualAudio.mkv");
        bridge.update_snapshot(AeSnapshot {
            comp_name: Some("Main Edit".into()),
            comp_width: 1920,
            comp_height: 1080,
            comp_fps: 23.976,
            selected_layers: vec![
                AeLayerInfo {
                    index: 1,
                    name: "Promare_DualAudio.mkv".into(),
                    source_path: Some(p.clone()),
                    item_id: 10,
                    width: 1920,
                    height: 1080,
                    start_time: 0.0,
                    in_point: 0.0,
                    out_point: 45.0,
                    stretch: 100.0,
                    is_comp: false,
                },
                AeLayerInfo {
                    index: 2,
                    name: "VFX_Overlay_02.mov".into(),
                    source_path: None,
                    item_id: 11,
                    width: 1920,
                    height: 1080,
                    start_time: 2.0,
                    in_point: 2.0,
                    out_point: 14.0,
                    stretch: 100.0,
                    is_comp: true,
                },
                AeLayerInfo {
                    index: 3,
                    name: "Glow_Pass_Final.mov".into(),
                    source_path: None,
                    item_id: 12,
                    width: 1920,
                    height: 1080,
                    start_time: 4.0,
                    in_point: 4.0,
                    out_point: 20.0,
                    stretch: 100.0,
                    is_comp: false,
                },
            ],
            selected_items: vec![],
            sub_layers: vec![
                AeSubLayer {
                    layer_index: 4,
                    key_index: 1,
                    name: "Ars Subtitles".into(),
                    text: "Burnish flare is rising!".into(),
                    in_point: 1.2,
                    out_point: 3.8,
                    font_size: 48.0,
                    font: "CenturyGothic-Bold".into(),
                },
                AeSubLayer {
                    layer_index: 4,
                    key_index: 3,
                    name: "Ars Subtitles".into(),
                    text: "Let's put it out together.".into(),
                    in_point: 4.1,
                    out_point: 6.5,
                    font_size: 42.0,
                    font: "CenturyGothic-Bold".into(),
                },
            ],
            sub_sig: (4, 4),
            active_footage: Some(ActiveFootage {
                path: p.clone(),
                label: "Promare_DualAudio.mkv".into(),
                item_id: 10,
                width: 1920,
                height: 1080,
                layer_index: Some(1),
                layer_start_time: 0.0,
                layer_in_point: 0.0,
                layer_out_point: 45.0,
                layer_stretch: 100.0,
            }),
            primary_layer: None,
            linked_main_audio: vec![],
            embedded_sub_items: vec![10],
        });

        let mut app = AePanelApp::new(&ctx, bridge);
        app.probes.insert(
            p.clone(),
            Some(MediaProbe {
                path: p.clone(),
                format_name: "matroska".into(),
                duration_secs: Some(45.0),
                size_bytes: 210_000_000,
                start_time_secs: Some(0.0),
                streams: vec![
                    StreamInfo {
                        index: 0,
                        kind: StreamKind::Video,
                        codec: "h264".into(),
                        language: None,
                        title: None,
                        width: Some(1920),
                        height: Some(1080),
                        channels: None,
                        fps: Some((24, 1)),
                        pix_fmt: Some("yuv420p".into()),
                        sample_rate: None,
                        bit_rate: None,
                        is_attached_pic: false,
                        is_default: true,
                        is_forced: false,
                    },
                    StreamInfo {
                        index: 1,
                        kind: StreamKind::Audio,
                        codec: "aac".into(),
                        language: Some("jpn".into()),
                        title: Some("Japanese Original".into()),
                        width: None,
                        height: None,
                        channels: Some(2),
                        fps: None,
                        pix_fmt: None,
                        sample_rate: Some(48000),
                        bit_rate: None,
                        is_attached_pic: false,
                        is_default: true,
                        is_forced: false,
                    },
                    StreamInfo {
                        index: 2,
                        kind: StreamKind::Audio,
                        codec: "aac".into(),
                        language: Some("eng".into()),
                        title: Some("English Dub".into()),
                        width: None,
                        height: None,
                        channels: Some(6),
                        fps: None,
                        pix_fmt: None,
                        sample_rate: Some(48000),
                        bit_rate: None,
                        is_attached_pic: false,
                        is_default: false,
                        is_forced: false,
                    },
                    StreamInfo {
                        index: 3,
                        kind: StreamKind::Audio,
                        codec: "ac3".into(),
                        language: Some("eng".into()),
                        title: Some("Director Commentary".into()),
                        width: None,
                        height: None,
                        channels: Some(2),
                        fps: None,
                        pix_fmt: None,
                        sample_rate: Some(48000),
                        bit_rate: None,
                        is_attached_pic: false,
                        is_default: false,
                        is_forced: false,
                    },
                    StreamInfo {
                        index: 4,
                        kind: StreamKind::Subtitle,
                        codec: "ass".into(),
                        language: Some("eng".into()),
                        title: Some("Full Dialogue".into()),
                        width: None,
                        height: None,
                        channels: None,
                        fps: None,
                        pix_fmt: None,
                        sample_rate: None,
                        bit_rate: None,
                        is_attached_pic: false,
                        is_default: true,
                        is_forced: false,
                    },
                ],
                mp4_faststart: None,
            }),
        );
        let sample_cues = vec![
            SubCue {
                start_secs: 1.2,
                end_secs: 3.8,
                text: "Burnish flare is rising!".into(),
            },
            SubCue {
                start_secs: 4.1,
                end_secs: 6.5,
                text: "Let's put it out together.".into(),
            },
        ];
        app.loaded_cues = sample_cues.clone();
        app.loaded_cues_label = "ENG · Full Dialogue (ASS)".into();
        app.sub_cache
            .insert((p.clone(), 0), (None, Ok(sample_cues)));
        app.crop_box = Some(CropBox::from_insets(1920, 1080, 138, 138, 0, 0));
        app.crop_target_key = Some("L:1:10:1920x1080".into());

        let mut sw = EguiSoftwareRender::new(ColorFieldOrder::Rgba);

        app.tab = AeTab::Audio;
        app.audio_checked.insert(p, vec![0, 1]);
        render_ae_png(&mut app, &ctx, &mut sw, 280, 420, &dir.join("01_audio.png"));

        app.detecting_crop = true;
        app.busy_since = Some(Instant::now() - Duration::from_millis(450));
        render_ae_png(
            &mut app,
            &ctx,
            &mut sw,
            280,
            420,
            &dir.join("01_audio_loading.png"),
        );
        app.detecting_crop = false;
        app.busy_since = None;

        app.tab = AeTab::Subtitles;
        app.sub_embedded_mode = true;
        render_ae_png(
            &mut app,
            &ctx,
            &mut sw,
            280,
            420,
            &dir.join("02_subs_embedded.png"),
        );
        app.sub_embedded_mode = false;
        render_ae_png(&mut app, &ctx, &mut sw, 280, 420, &dir.join("02_subs.png"));

        app.editing_sub_cue = Some((4, 1));
        render_ae_png(
            &mut app,
            &ctx,
            &mut sw,
            280,
            420,
            &dir.join("02_subs_editing.png"),
        );
        app.editing_sub_cue = None;

        app.tab = AeTab::Crop;
        render_ae_png(&mut app, &ctx, &mut sw, 280, 420, &dir.join("03_crop.png"));

        // Empty state Subtitles audit (selected clip with zero embedded subtitle tracks)
        let empty_bridge = AeNativeBridge::new();
        let clean_p = PathBuf::from(r"D:\Footage\Opening_Clean.mp4");
        empty_bridge.update_snapshot(AeSnapshot {
            comp_name: Some("Main Edit".into()),
            comp_width: 1920,
            comp_height: 1080,
            comp_fps: 23.976,
            active_footage: Some(ActiveFootage {
                path: clean_p.clone(),
                label: "Opening_Clean.mp4".into(),
                item_id: 20,
                width: 1920,
                height: 1080,
                layer_index: Some(1),
                layer_start_time: 0.0,
                layer_in_point: 0.0,
                layer_out_point: 30.0,
                layer_stretch: 100.0,
            }),
            ..Default::default()
        });
        let mut empty_app = AePanelApp::new(&ctx, empty_bridge);
        empty_app.probes.insert(
            clean_p.clone(),
            Some(MediaProbe {
                path: clean_p,
                format_name: "mp4".into(),
                duration_secs: Some(30.0),
                size_bytes: 80_000_000,
                start_time_secs: Some(0.0),
                streams: vec![],
                mp4_faststart: Some(true),
            }),
        );
        empty_app.tab = AeTab::Subtitles;
        render_ae_png(
            &mut empty_app,
            &ctx,
            &mut sw,
            280,
            420,
            &dir.join("02_subs_empty.png"),
        );
    }

    #[test]
    fn scripts_in_detects_japanese_and_covers_all_filename_glyphs() {
        let title = "【原神】ストーリームービー「無垢なる夜明けに捧ぐ」[m2HcJZ9Y9ck].mp4";
        assert_eq!(scripts_in(title), vec!["ja"]);
        assert_eq!(scripts_in("plain_english_clip.mp4"), Vec::<&str>::new());
        assert_eq!(scripts_in("【原神】.mp4"), vec!["zh-Hans"]);
        assert_eq!(scripts_in("한국어 자막"), vec!["ko"]);

        #[cfg(windows)]
        {
            use ab_glyph::{Font, FontRef};
            let ja = load_script_font("ja").expect("expected Windows Japanese fallback font");
            let bytes = match &ja.font {
                std::borrow::Cow::Borrowed(b) => *b,
                std::borrow::Cow::Owned(b) => b.as_slice(),
            };
            let face = FontRef::try_from_slice_and_index(bytes, ja.index)
                .expect("valid Japanese font face");
            for ch in title.chars() {
                assert_ne!(
                    face.glyph_id(ch).0,
                    0,
                    "missing glyph for {:?} (U+{:04X}) in ja fallback font",
                    ch,
                    ch as u32
                );
            }
        }
    }
}
