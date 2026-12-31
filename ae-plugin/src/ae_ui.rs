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
    FontFamily, FontId, Id, Layout, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};
use ars::media::crop::{self, CropBox, CropMode};
use ars::media::sub_cues::{self, SubCue};
use ars::media::{MediaProbe, StreamKind};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

// Authentic After Effects CC / 2020–2026 Dark Palette
const BG: Color32 = Color32::from_rgb(0x23, 0x23, 0x23);
const BG_TOP: Color32 = Color32::from_rgb(0x1D, 0x1D, 0x1D);
const HOVER: Color32 = Color32::from_rgb(0x2D, 0x2D, 0x2D);
const FIELD: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
const HAIRLINE: Color32 = Color32::from_rgb(0x30, 0x30, 0x30);
const BORDER: Color32 = Color32::from_rgb(0x3C, 0x3C, 0x3C);
const TEXT: Color32 = Color32::from_rgb(0xD8, 0xD8, 0xD8);
const MUTED: Color32 = Color32::from_rgb(0x84, 0x84, 0x84);
const DIM: Color32 = Color32::from_rgb(0x5E, 0x5E, 0x5E);
const AE_BLUE: Color32 = Color32::from_rgb(0x2D, 0x8C, 0xEB);
const AE_BLUE_HOV: Color32 = Color32::from_rgb(0x46, 0x9E, 0xF5);
const DANGER: Color32 = Color32::from_rgb(0xD9, 0x5C, 0x5C);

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
    sub_word_mode: bool,
    sub_font_size: f32,
    sub_y_percent: f32,
    sub_outline: f32,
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
    focused_sub_cue: Option<(i32, i32)>,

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
            sub_embedded_mode: true,
            sub_word_mode: false,
            sub_font_size: 48.0,
            sub_y_percent: 86.0,
            sub_outline: 3.0,
            sub_cache: HashMap::new(),
            extracting_sub_key: None,
            loaded_cues: Vec::new(),
            loaded_cues_label: String::new(),
            loaded_cues_from_file: false,
            scoped_sub_sig: None,
            scoped_cues: Vec::new(),
            scoped_word_count: 0,
            sub_drafts: HashMap::new(),
            focused_sub_cue: None,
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
            for s in &self.snap.sub_layers {
                let k = (s.layer_index, s.key_index);
                if self.focused_sub_cue != Some(k) {
                    self.sub_drafts.insert(k, s.text.clone());
                } else {
                    self.sub_drafts.entry(k).or_insert_with(|| s.text.clone());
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

        let busy = self.busy_label();
        if busy.is_some() {
            if self.busy_since.is_none() {
                self.busy_since = Some(Instant::now());
            }
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            self.busy_since = None;
        }

        // Single 26px AE-native tab strip
        egui::TopBottomPanel::top("ae_tabs")
            .exact_height(26.0)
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
                        FontId::proportional(11.0),
                        TEXT,
                    );
                    let bar_r = Rect::from_min_max(
                        Pos2::new(r.left() + 10.0, r.top() + 22.0),
                        Pos2::new(r.right() - 10.0, r.top() + 27.0),
                    );
                    ui.painter().rect(
                        bar_r,
                        CornerRadius::same(2),
                        FIELD,
                        Stroke::new(1.0_f32, BORDER),
                        StrokeKind::Inside,
                    );
                    // Smooth oscillating AE-blue indeterminate pill
                    let cycle = (phase * 1.15) % 2.0;
                    let u = if cycle <= 1.0 { cycle } else { 2.0 - cycle };
                    let eased = u * u * (3.0 - 2.0 * u);
                    let inner = bar_r.shrink(1.0);
                    let pill_w = (inner.width() * 0.34).max(24.0);
                    let x0 = inner.left() + (inner.width() - pill_w) * eased;
                    let pill = Rect::from_min_size(
                        Pos2::new(x0, inner.top()),
                        Vec2::new(pill_w, inner.height()),
                    );
                    ui.painter()
                        .rect_filled(pill, CornerRadius::same(1), AE_BLUE);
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
                .layout_no_wrap(meta, FontId::proportional(10.5), DIM);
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
            if active { MUTED } else { DIM },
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
                        AE_BLUE,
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

        let avail_h = (ui.available_height() - 34.0).max(56.0);
        ScrollArea::vertical()
            .id_salt("ae_audio_rows")
            .max_height(avail_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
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
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
                    if resp.hovered() {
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

                    // AE-style crisp 13x13 checkbox
                    let cb = Rect::from_center_size(
                        Pos2::new(r.left() + 9.0, r.center().y),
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
                            Stroke::new(1.0_f32, BORDER),
                            StrokeKind::Inside,
                        );
                    }

                    let badge_w = if is_active { 42.0 } else { 0.0 };
                    let text_w = (r.width() - 26.0 - badge_w).max(40.0);
                    paint_clipped(
                        ui,
                        Pos2::new(r.left() + 23.0, r.top() + 12.0),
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
                        Pos2::new(r.left() + 23.0, r.top() + 26.0),
                        text_w,
                        &meta,
                        FontId::proportional(10.0),
                        MUTED,
                    );

                    if is_active {
                        ui.painter().text(
                            Pos2::new(r.right() - 4.0, r.center().y),
                            Align2::RIGHT_CENTER,
                            "Active",
                            FontId::proportional(10.0),
                            AE_BLUE,
                        );
                    }

                    // Subtle bottom hairline
                    ui.painter().line_segment(
                        [
                            Pos2::new(r.left(), r.bottom() - 0.5),
                            Pos2::new(r.right(), r.bottom() - 0.5),
                        ],
                        Stroke::new(1.0_f32, HAIRLINE),
                    );
                }
            });

        if self.audio_checked.len() >= 64 && !self.audio_checked.contains_key(&af.path) {
            self.audio_checked.retain(|k, _| *k == af.path);
        }
        self.audio_checked
            .insert(af.path.clone(), next_checked.clone());

        hairline(ui);

        // Explicit bottom action bar: zero accidental triggers, clear Mix / Apply / + Layers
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

        ui.horizontal(|ui| {
            ui.add_enabled_ui(can_layers, |ui| {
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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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

        // Compute the active clip's source time window so extraction only seeks & reads
        // that cut (e.g. ~3 MB / ~60 ms instead of scanning a whole 1 GB MKV episode!).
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

        // Auto-sync / auto-extract the selected embedded track in both Embedded and Text layer modes.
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

        // ── Aligned AE Effect-Controls Property Block (shared 68px label axis) ──
        let mut pick_file_clicked = false;
        let mut track_changed_to: Option<usize> = None;
        let selected_label = if self.loaded_cues_from_file && !self.loaded_cues_label.is_empty() {
            self.loaded_cues_label.clone()
        } else if let Some((_, lbl)) = embedded_subs.get(self.selected_sub_stream) {
            lbl.clone()
        } else {
            "No embedded track".to_owned()
        };

        prop_row(ui, "Source", |ui| {
            let file_btn_w = 48.0;
            let combo_w = (ui.available_width() - file_btn_w - 6.0).max(76.0);
            ui.scope(|ui| {
                ui.spacing_mut().button_padding = Vec2::new(6.0, 2.0);
                ui.visuals_mut().widgets.inactive.bg_fill = FIELD;
                ui.visuals_mut().widgets.inactive.weak_bg_fill = FIELD;
                ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
                egui::ComboBox::from_id_salt("ae_sub_src_combo")
                    .width(combo_w)
                    .truncate()
                    .selected_text(RichText::new(&selected_label).size(11.0).color(
                        if !embedded_subs.is_empty() || self.loaded_cues_from_file {
                            TEXT
                        } else {
                            DIM
                        },
                    ))
                    .show_ui(ui, |ui| {
                        ui.set_min_width(combo_w.max(150.0));
                        if embedded_subs.is_empty() {
                            ui.label(
                                RichText::new("No embedded subtitle tracks")
                                    .size(11.0)
                                    .color(MUTED),
                            );
                        } else {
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
                        }
                        if self.loaded_cues_from_file && !self.loaded_cues_label.is_empty() {
                            ui.separator();
                            let _ = ui.selectable_label(
                                true,
                                RichText::new(&self.loaded_cues_label)
                                    .size(11.0)
                                    .color(AE_BLUE),
                            );
                        }
                    });
            });
            if quiet_btn(ui, "File…", self.loaded_cues_from_file) {
                pick_file_clicked = true;
            }
        });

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

        prop_row(ui, "Output", |ui| {
            if let Some(emb) = inline_toggle(
                ui,
                "ae_sub_mode",
                &[(true, "Embedded"), (false, "Text layer")],
                self.sub_embedded_mode,
            ) {
                self.sub_embedded_mode = emb;
            }
        });

        if !self.sub_embedded_mode {
            prop_row(ui, "Split", |ui| {
                if let Some(w) = inline_toggle(
                    ui,
                    "ae_sub_split",
                    &[(false, "Lines"), (true, "Words")],
                    self.sub_word_mode,
                ) {
                    self.sub_word_mode = w;
                }
            });
        }

        let mut style_changed = false;
        prop_row(ui, "Size / Y", |ui| {
            style_changed |= ae_scrub(ui, &mut self.sub_font_size, 14.0..=160.0, "px");
            ui.label(RichText::new("/").size(10.5).color(DIM));
            style_changed |= ae_scrub(ui, &mut self.sub_y_percent, 10.0..=98.0, "%");
            ui.add_space(10.0);
            ui.label(RichText::new("Outline").size(11.0).color(MUTED));
            style_changed |= ae_scrub(ui, &mut self.sub_outline, 0.0..=12.0, "px");
        });
        if style_changed
            && (!self.snap.sub_layers.is_empty() || !self.snap.embedded_sub_items.is_empty())
        {
            self.bridge.submit(AeAction::UpdateSubtitleStyle {
                font_size: self.sub_font_size,
                y_percent: self.sub_y_percent,
                outline: self.sub_outline,
            });
        }

        // Anchored full-width proportional preview stage
        {
            let comp_w = active_footage
                .as_ref()
                .map(|af| af.width)
                .filter(|&v| v > 16)
                .unwrap_or(self.snap.comp_width.max(1920)) as f32;
            let comp_h = active_footage
                .as_ref()
                .map(|af| af.height)
                .filter(|&v| v > 16)
                .unwrap_or(self.snap.comp_height.max(1080)) as f32;
            let sample_line = self
                .snap
                .sub_layers
                .first()
                .map(|s| s.text.as_str())
                .or_else(|| self.loaded_cues.first().map(|c| c.text.as_str()))
                .unwrap_or("Sample subtitle preview")
                .lines()
                .next()
                .unwrap_or("Sample subtitle preview");

            let avail_w = ui.available_width();
            let stage_h = (avail_w * (comp_h / comp_w.max(1.0))).clamp(64.0, 96.0);
            let (slot, _) = ui.allocate_exact_size(Vec2::new(avail_w, stage_h), Sense::hover());
            ui.painter().rect(
                slot,
                2.0,
                BG_TOP,
                Stroke::new(1.0_f32, HAIRLINE),
                StrokeKind::Inside,
            );
            let inner = slot.shrink(4.0);
            let ar = (comp_w / comp_h.max(1.0)).clamp(0.45, 2.8);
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
                Stroke::new(1.0_f32, BORDER),
                StrokeKind::Inside,
            );
            let y_line = frame_r.top() + fh * (self.sub_y_percent / 100.0).clamp(0.1, 0.98);
            ui.painter().line_segment(
                [
                    Pos2::new(frame_r.left() + 1.0, y_line),
                    Pos2::new(frame_r.left() + 6.0, y_line),
                ],
                Stroke::new(1.0_f32, AE_BLUE),
            );
            ui.painter().line_segment(
                [
                    Pos2::new(frame_r.right() - 6.0, y_line),
                    Pos2::new(frame_r.right() - 1.0, y_line),
                ],
                Stroke::new(1.0_f32, AE_BLUE),
            );
            let scale_y = fh / comp_h.max(1.0);
            let preview_px = (self.sub_font_size * scale_y).clamp(6.5, fh * 0.48);
            let font = FontId::proportional(preview_px);
            let clipped_painter = ui.painter().with_clip_rect(frame_r.shrink(2.0));
            let pos = Pos2::new(frame_r.center().x, y_line);
            if self.sub_outline > 0.05 {
                let off = (self.sub_outline * scale_y).clamp(0.6, 2.2);
                for (dx, dy) in [(-off, 0.0), (off, 0.0), (0.0, -off), (0.0, off)] {
                    clipped_painter.text(
                        Pos2::new(pos.x + dx, pos.y + dy),
                        Align2::CENTER_BOTTOM,
                        sample_line,
                        font.clone(),
                        Color32::BLACK,
                    );
                }
            }
            clipped_painter.text(
                pos,
                Align2::CENTER_BOTTOM,
                sample_line,
                font,
                Color32::WHITE,
            );
        }

        hairline(ui);

        // ── Middle Body (fills remaining space above anchored footer) ──
        let footer_h = 32.0;
        let body_h = (ui.available_height() - footer_h).max(48.0);

        if self.sub_embedded_mode {
            let is_active = active_footage
                .as_ref()
                .is_some_and(|af| self.snap.embedded_sub_items.contains(&af.item_id));
            let has_source = !embedded_subs.is_empty() || !self.loaded_cues.is_empty();

            ui.allocate_ui(Vec2::new(ui.available_width(), body_h), |ui| {
                ui.set_min_height(body_h);
                ui.add_space(6.0);
                if active_footage.is_none() {
                    ui.label(
                        RichText::new(
                            "Select a video layer in your Comp to render subtitles directly on the footage.",
                        )
                        .size(11.0)
                        .color(MUTED),
                    );
                } else if !has_source {
                    ui.label(
                        RichText::new(
                            "No embedded subtitle track in this clip. Click File… to load .SRT or .ASS.",
                        )
                        .size(11.0)
                        .color(MUTED),
                    );
                } else {
                    if is_active {
                        ui.horizontal(|ui| {
                            let (dr, _) = ui.allocate_exact_size(Vec2::new(8.0, 12.0), Sense::hover());
                            ui.painter().circle_filled(dr.center(), 3.0, AE_BLUE);
                            ui.label(
                                RichText::new("Active in Effect Controls")
                                    .size(11.0)
                                    .color(TEXT),
                            );
                        });
                    }
                    ui.label(
                        RichText::new(
                            "Renders directly onto the video layer with zero extra timeline layers.",
                        )
                        .size(10.5)
                        .color(MUTED),
                    );
                }
            });

            hairline(ui);
            ui.horizontal(|ui| {
                if let Some(af) = &active_footage
                    && is_active
                    && ghost_link(ui, "Remove", DANGER)
                {
                    self.bridge.submit(AeAction::RemoveEmbeddedSubtitles {
                        source_path: af.path.clone(),
                        item_id: af.item_id,
                        layer_index: af.layer_index,
                    });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can =
                        active_footage.is_some() && has_source && self.snap.comp_name.is_some();
                    let btn_lbl = if is_active { "Update" } else { "Apply" };
                    if accent_btn(ui, btn_lbl, can)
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
                });
            });
            return;
        }

        // Mode 2: Single Marker-driven Editable AE Text Layer + Virtualized Cue List / Preview
        // Memoize clip-cut trimming & word splitting so idle/hover/scrub frames allocate nothing.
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

        ui.allocate_ui(Vec2::new(ui.available_width(), body_h), |ui| {
            ui.set_min_height(body_h);
            if has_live_layer {
                let layers = self.snap.sub_layers.clone();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Timeline · {} cues", layers.len()))
                            .size(10.5)
                            .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("Click time to jump").size(10.0).color(DIM));
                    });
                });

                let list_h = (ui.available_height() - 2.0).max(32.0);
                ScrollArea::vertical()
                    .id_salt("ae_sub_live_rows")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show_rows(ui, 24.0, layers.len(), |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for idx in range {
                            let sub = &layers[idx];
                            let cue_key = (sub.layer_index, sub.key_index);
                            let draft = self
                                .sub_drafts
                                .entry(cue_key)
                                .or_insert_with(|| sub.text.clone());
                            let w = ui.available_width();
                            let (row_r, _) =
                                ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::hover());

                            // Clickable timecode (left 44px)
                            let ts_r =
                                Rect::from_min_size(row_r.min, Vec2::new(44.0, row_r.height()));
                            let ts_resp = ui
                                .interact(ts_r, Id::new(("sub_ts", cue_key)), Sense::click())
                                .on_hover_text("Jump playhead");
                            if ts_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            ui.painter().text(
                                Pos2::new(ts_r.left(), ts_r.center().y),
                                Align2::LEFT_CENTER,
                                sub_cues::format_cue_time(sub.in_point),
                                FontId::proportional(10.5),
                                if ts_resp.hovered() {
                                    AE_BLUE_HOV
                                } else {
                                    AE_BLUE
                                },
                            );
                            if ts_resp.clicked() {
                                self.bridge
                                    .submit(AeAction::JumpToTime { secs: sub.in_point });
                            }

                            // Quiet delete × (right 18px)
                            let del_r = Rect::from_min_size(
                                Pos2::new(row_r.right() - 18.0, row_r.center().y - 9.0),
                                Vec2::new(18.0, 18.0),
                            );
                            let del_resp = ui
                                .interact(del_r, Id::new(("sub_del", cue_key)), Sense::click())
                                .on_hover_text("Delete cue");
                            if del_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                ui.painter().rect_filled(del_r, 2.0, HOVER);
                            }
                            ui.painter().text(
                                del_r.center(),
                                Align2::CENTER_CENTER,
                                "×",
                                FontId::proportional(12.0),
                                if del_resp.hovered() { DANGER } else { DIM },
                            );
                            if del_resp.clicked() {
                                self.bridge.submit(AeAction::DeleteSubtitle {
                                    layer_index: sub.layer_index,
                                    key_index: sub.key_index,
                                });
                            }

                            // Direct inline frameless text editor
                            let edit_r = Rect::from_min_max(
                                Pos2::new(ts_r.right() + 4.0, row_r.top() + 2.0),
                                Pos2::new(del_r.left() - 4.0, row_r.bottom() - 2.0),
                            );
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(edit_r));
                            let te = child.add(
                                egui::TextEdit::singleline(draft)
                                    .id(Id::new(("sub_edit", cue_key)))
                                    .frame(false)
                                    .desired_width(edit_r.width())
                                    .font(FontId::proportional(11.0))
                                    .text_color(TEXT),
                            );
                            if te.has_focus() {
                                self.focused_sub_cue = Some(cue_key);
                            } else if self.focused_sub_cue == Some(cue_key) {
                                self.focused_sub_cue = None;
                            }
                            if te.lost_focus() && *draft != sub.text {
                                self.bridge.submit(AeAction::UpdateSubtitleText {
                                    layer_index: sub.layer_index,
                                    key_index: sub.key_index,
                                    new_text: draft.clone(),
                                });
                            }

                            ui.painter().line_segment(
                                [
                                    Pos2::new(row_r.left(), row_r.bottom() - 0.5),
                                    Pos2::new(row_r.right(), row_r.bottom() - 0.5),
                                ],
                                Stroke::new(1.0_f32, HAIRLINE),
                            );
                        }
                    });
            } else if !self.scoped_cues.is_empty() {
                let unit_lbl = if self.sub_word_mode { "words" } else { "lines" };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Preview · {ready_count} {unit_lbl}"))
                            .size(10.5)
                            .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("Synced to clip cut").size(10.0).color(DIM));
                    });
                });

                let list_h = (ui.available_height() - 2.0).max(32.0);
                let total_preview = self.scoped_cues.len();
                ScrollArea::vertical()
                    .id_salt("ae_sub_preview_rows")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show_rows(ui, 21.0, total_preview, |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for idx in range {
                            let c = &self.scoped_cues[idx];
                            let (row_r, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 21.0),
                                Sense::hover(),
                            );
                            ui.painter().text(
                                Pos2::new(row_r.left(), row_r.center().y),
                                Align2::LEFT_CENTER,
                                sub_cues::format_cue_time(c.start_secs),
                                FontId::proportional(10.0),
                                DIM,
                            );
                            let line_txt = c.text.replace('\n', " ");
                            paint_clipped(
                                ui,
                                Pos2::new(row_r.left() + 46.0, row_r.center().y),
                                (row_r.width() - 48.0).max(20.0),
                                &line_txt,
                                FontId::proportional(11.0),
                                MUTED,
                            );
                            ui.painter().line_segment(
                                [
                                    Pos2::new(row_r.left(), row_r.bottom() - 0.5),
                                    Pos2::new(row_r.right(), row_r.bottom() - 0.5),
                                ],
                                Stroke::new(1.0_f32, HAIRLINE),
                            );
                        }
                    });
            } else if !self.loaded_cues.is_empty() {
                quiet_empty(
                    ui,
                    "No subtitle lines inside this trimmed clip range. Extend the layer or move to a dialogue section.",
                );
            } else if self.extracting_sub_key.is_some() {
                quiet_empty(ui, "Reading subtitle track…");
            } else if sub_extract_err.is_some() {
                quiet_empty(
                    ui,
                    "This track cannot be converted to text (image/PGS subtitles). Choose another track or click File… (.SRT / .ASS).",
                );
            } else {
                quiet_empty(
                    ui,
                    "Choose a subtitle track above or click File… (.SRT / .ASS).",
                );
            }
        });

        hairline(ui);
        ui.horizontal(|ui| {
            if has_live_layer && ghost_link(ui, "Clear", DANGER) {
                self.bridge.submit(AeAction::DeleteAllSubtitles);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can = ready_count > 0 && self.snap.comp_name.is_some();
                let btn_lbl = if ready_count == 0 {
                    "Apply".to_owned()
                } else if has_live_layer {
                    format!("Replace ({ready_count})")
                } else {
                    format!("Apply ({ready_count})")
                };
                if accent_btn(ui, &btn_lbl, can) {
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
                        font_size: self.sub_font_size,
                        y_percent: self.sub_y_percent,
                        outline: self.sub_outline,
                        offset_secs: 0.0,
                        clip_in_point: clip_in,
                    });
                }
            });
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
        let footer_h = 34.0;
        let body_h = (ui.available_height() - footer_h).max(160.0);

        ui.allocate_ui(Vec2::new(w, body_h), |ui| {
            ui.set_min_height(body_h);

            // Anchored full-width aspect stage (consistent with Subtitles preview)
            let stage_h = (w * (crop.src_h as f32 / crop.src_w.max(1) as f32)).clamp(76.0, 114.0);
            let (slot, _) = ui.allocate_exact_size(Vec2::new(w, stage_h), Sense::hover());
            ui.painter().rect(
                slot,
                2.0,
                BG_TOP,
                Stroke::new(1.0_f32, HAIRLINE),
                StrokeKind::Inside,
            );
            let inner = slot.shrink(5.0);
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
                Stroke::new(1.0_f32, BORDER),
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
                Color32::from_rgb(0x28, 0x2D, 0x33),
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

            ui.add_space(6.0);

            // Aligned 2-column Effect-Controls property rows (frameless AE-blue scrubs)
            let mut top = crop.top();
            let mut bottom = crop.bottom();
            let mut left = crop.left();
            let mut right = crop.right();
            let mut changed = false;

            prop_row(ui, "Top / Bot", |ui| {
                changed |= ae_scrub_u32(ui, &mut top, 0..=src_h.saturating_sub(32), "px");
                ui.label(RichText::new("/").size(10.5).color(DIM));
                changed |= ae_scrub_u32(ui, &mut bottom, 0..=src_h.saturating_sub(32), "px");
            });
            prop_row(ui, "Left / Right", |ui| {
                changed |= ae_scrub_u32(ui, &mut left, 0..=src_w.saturating_sub(32), "px");
                ui.label(RichText::new("/").size(10.5).color(DIM));
                changed |= ae_scrub_u32(ui, &mut right, 0..=src_w.saturating_sub(32), "px");
            });
            if changed {
                self.crop_box = Some(CropBox::from_insets(src_w, src_h, top, bottom, left, right));
            }

            prop_row(ui, "Framing", |ui| {
                if let Some(m) = inline_toggle(
                    ui,
                    "ae_crop_m",
                    &[
                        (CropMode::Fill, "Fill"),
                        (CropMode::Fit, "Fit"),
                        (CropMode::Exact, "Comp"),
                    ],
                    self.crop_mode,
                ) {
                    self.crop_mode = m;
                }
            });

            ui.add_space(4.0);
            let mode_hint = match self.crop_mode {
                CropMode::Fill => "Removes bars and stretches content to fill the frame.",
                CropMode::Fit => "Removes bars and fits content inside the frame.",
                CropMode::Exact => "Removes bars and resizes the composition to match.",
            };
            ui.label(RichText::new(mode_hint).size(10.5).color(MUTED));
        });

        hairline(ui);

        // Pinned AE-native footer matching Audio and Subtitles tabs
        let can_apply = !self.snap.selected_layers.is_empty() || ct.layer_index.is_some();
        ui.horizontal(|ui| {
            if quiet_btn(
                ui,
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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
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

static NATIVE_FONT: OnceLock<Option<Arc<FontData>>> = OnceLock::new();

pub(crate) fn install_native_fonts(ctx: &Context) {
    let font = NATIVE_FONT.get_or_init(|| {
        for p in [
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\arial.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(p) {
                return Some(Arc::new(FontData::from_owned(bytes)));
            }
        }
        None
    });
    if let Some(data) = font {
        let mut defs = FontDefinitions::default();
        defs.font_data.insert("ae_ui".into(), data.clone());
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ae_ui".into());
        ctx.set_fonts(defs);
    }
}

fn apply_ae_visuals(ctx: &Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = FIELD;
    v.faint_bg_color = HOVER;
    v.widgets.noninteractive.bg_fill = BG;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(2);
    v.widgets.inactive.bg_fill = FIELD;
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x2A, 0x2A, 0x2A);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.corner_radius = CornerRadius::same(2);
    v.widgets.hovered.bg_fill = HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x52, 0x52, 0x52));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.corner_radius = CornerRadius::same(2);
    v.widgets.active.bg_fill = Color32::from_rgb(0x36, 0x36, 0x36);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, AE_BLUE);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.active.corner_radius = CornerRadius::same(2);
    v.selection.bg_fill = Color32::from_rgb(0x1E, 0x45, 0x6E);
    v.selection.stroke = Stroke::new(1.0_f32, AE_BLUE);
    ctx.set_visuals(v);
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

/// Consistent 2-column AE Effect-Controls row: fixed left label (`68px`), all controls start
/// on the exact same vertical axis so rows never stair-step.
fn prop_row(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui)) {
    const LABEL_W: f32 = 68.0;
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::hover());
    ui.painter().text(
        Pos2::new(r.left(), r.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.5),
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

/// Compact AE-blue primary button (sized cleanly to its label — never a loud full-width brick).
fn accent_btn(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.5), TEXT);
    let w = (g.size().x + 20.0).max(58.0);
    let (r, resp) = ui.allocate_exact_size(
        Vec2::new(w, 23.0),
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
        Color32::from_rgb(0x2B, 0x2B, 0x2B)
    } else if resp.hovered() {
        AE_BLUE_HOV
    } else {
        AE_BLUE
    };
    let fg = if enabled { Color32::WHITE } else { DIM };
    ui.painter().rect(
        r,
        2.0,
        fill,
        Stroke::new(1.0_f32, if enabled { fill } else { BORDER }),
        StrokeKind::Inside,
    );
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.5),
        fg,
    );
    enabled && resp.clicked()
}

fn quiet_btn(ui: &mut Ui, label: &str, active: bool) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), TEXT);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 14.0, 22.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fill = if active {
        Color32::from_rgb(0x36, 0x36, 0x36)
    } else if resp.hovered() {
        HOVER
    } else {
        Color32::from_rgb(0x28, 0x28, 0x28)
    };
    ui.painter().rect(
        r,
        2.0,
        fill,
        Stroke::new(1.0_f32, if active { AE_BLUE } else { BORDER }),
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
            Color32::from_rgb(0xBE, 0xBE, 0xBE)
        },
    );
    resp.clicked()
}

fn ghost_link(ui: &mut Ui, label: &str, col: Color32) -> bool {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), col);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 6.0, 20.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fg = if resp.hovered() {
        if col == DANGER {
            Color32::from_rgb(0xF0, 0x70, 0x70)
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

fn inline_toggle<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    items: &[(T, &str)],
    current: T,
) -> Option<T> {
    let mut picked = None;
    let mut widths = Vec::with_capacity(items.len());
    let mut total = 0.0_f32;
    for &(_, lbl) in items {
        let w = ui
            .painter()
            .layout_no_wrap(lbl.to_owned(), FontId::proportional(11.0), TEXT)
            .size()
            .x
            + 12.0;
        widths.push(w);
        total += w;
    }
    let (outer, _) = ui.allocate_exact_size(Vec2::new(total, 20.0), Sense::hover());
    ui.painter().rect(
        outer,
        2.0,
        FIELD,
        Stroke::new(1.0_f32, BORDER),
        StrokeKind::Inside,
    );
    let mut x = outer.left();
    for (i, (&(val, lbl), &w)) in items.iter().zip(widths.iter()).enumerate() {
        let r = Rect::from_min_size(Pos2::new(x, outer.top()), Vec2::new(w, outer.height()));
        let resp = ui.interact(r, Id::new((id, i)), Sense::click());
        let active = val == current;
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if active {
            ui.painter()
                .rect_filled(r.shrink(1.0), 1.5, Color32::from_rgb(0x3B, 0x3B, 0x3B));
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            lbl,
            FontId::proportional(11.0),
            if active { TEXT } else { MUTED },
        );
        if resp.clicked() {
            picked = Some(val);
        }
        x += w;
    }
    picked
}

/// Frameless AE-blue scrubbable number (exact After Effects Effect Controls feel!).
fn ae_scrub(
    ui: &mut Ui,
    val: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
) -> bool {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
        ui.visuals_mut().widgets.inactive.fg_stroke = Stroke::new(1.0_f32, AE_BLUE);
        ui.visuals_mut().widgets.hovered.bg_fill = FIELD;
        ui.visuals_mut().widgets.hovered.weak_bg_fill = FIELD;
        ui.visuals_mut().widgets.hovered.fg_stroke = Stroke::new(1.0_f32, AE_BLUE_HOV);
        ui.add(
            egui::DragValue::new(val)
                .range(range)
                .speed(0.5)
                .fixed_decimals(0)
                .suffix(suffix),
        )
        .changed()
    })
    .inner
}

fn ae_scrub_u32(
    ui: &mut Ui,
    val: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    suffix: &str,
) -> bool {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
        ui.visuals_mut().widgets.inactive.fg_stroke = Stroke::new(1.0_f32, AE_BLUE);
        ui.visuals_mut().widgets.hovered.bg_fill = FIELD;
        ui.visuals_mut().widgets.hovered.weak_bg_fill = FIELD;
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
                },
                AeSubLayer {
                    layer_index: 4,
                    key_index: 3,
                    name: "Ars Subtitles".into(),
                    text: "Let's put it out together.".into(),
                    in_point: 4.1,
                    out_point: 6.5,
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

        app.tab = AeTab::Crop;
        render_ae_png(&mut app, &ctx, &mut sw, 280, 420, &dir.join("03_crop.png"));
    }
}
