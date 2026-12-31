//! Desktop Ars 0.0.3 — Remove Black Bars (Auto-Crop, Fill, Fit) page.
//!
//! Auto-detects horizontal (letterbox) and vertical (pillarbox) black bars via FFmpeg `cropdetect`,
//! shows a live shaded crop overlay on the video preview, allows pixel-exact manual fine-tuning,
//! and exports with Exact Crop, Fill, or Fit framing.
use super::compress_page::segmented_row_sized;
use super::media_pages::*;
use super::media_parts::*;
use super::media_views::*;
use super::*;
use crate::media::{
    MediaProbe, StreamKind,
    compress::{EncodeAccel, VideoCodec},
    crop::{self, CropBox, CropMode},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

pub(crate) struct CropItem {
    pub path: PathBuf,
    pub ticked: bool,
    pub probe: Option<MediaProbe>,
    pub display_dims: Option<(u32, u32)>,
    pub probe_error: Option<String>,
    pub crop: Option<CropBox>,
    pub detecting: bool,
    pub progress: Option<f32>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    pub output_path: Option<PathBuf>,
    pub original_trashed: bool,
}

impl CropItem {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            ticked: true,
            probe: None,
            display_dims: None,
            probe_error: None,
            crop: None,
            detecting: true,
            progress: None,
            status: String::new(),
            done: false,
            failed: false,
            output_path: None,
            original_trashed: false,
        }
    }

    pub fn now(&self) -> &Path {
        if self.original_trashed
            && let Some(out) = &self.output_path
        {
            out
        } else {
            &self.path
        }
    }

    pub fn dims(&self) -> Option<(u32, u32)> {
        self.display_dims.or_else(|| {
            self.probe.as_ref()?.streams.iter().find_map(|s| {
                (s.kind == StreamKind::Video)
                    .then(|| s.width.zip(s.height))
                    .flatten()
            })
        })
    }

    pub fn duration(&self) -> Option<f64> {
        self.probe.as_ref().and_then(|p| p.duration_secs)
    }

    pub fn runnable(&self) -> bool {
        !self.done
            && !self.detecting
            && self.probe.is_some()
            && self.probe_error.is_none()
            && self.crop.is_some()
    }
}

enum CropEvent {
    Analyzed {
        path: PathBuf,
        probe: Result<MediaProbe, String>,
        display_dims: Option<(u32, u32)>,
        crop: Option<CropBox>,
    },
    Progress {
        idx: usize,
        frac: f32,
    },
    ItemDone {
        idx: usize,
        result: Result<(PathBuf, bool), String>,
    },
    ItemCanceled {
        idx: usize,
    },
    BatchDone {
        ok: usize,
        failed: usize,
        last_output: Option<PathBuf>,
    },
}

pub(crate) struct CropState {
    pub items: Vec<CropItem>,
    pub selected: Option<usize>,
    pub mode: CropMode,
    pub accel: EncodeAccel,
    pub replace: bool,
    pub running: bool,
    pub active_idx: Option<usize>,
    pub done_summary: Option<(usize, usize, Option<PathBuf>)>,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<CropEvent>,
    rx: mpsc::Receiver<CropEvent>,
}

impl Default for CropState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            items: Vec::new(),
            selected: None,
            mode: CropMode::Exact,
            accel: EncodeAccel::Gpu,
            replace: false,
            running: false,
            active_idx: None,
            done_summary: None,
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
        }
    }
}

impl CropState {
    pub fn checking(&self) -> bool {
        self.items.iter().any(|i| i.detecting)
    }

    pub fn cancel_job(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if !self.running {
            for item in &mut self.items {
                item.detecting = false;
            }
        }
    }

    pub fn clear(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.items.clear();
        self.selected = None;
        self.done_summary = None;
    }

    pub fn remove(&mut self, idx: usize) {
        if idx < self.items.len() {
            self.items.remove(idx);
            self.selected = match self.selected {
                Some(s) if s == idx => {
                    (!self.items.is_empty()).then(|| idx.min(self.items.len() - 1))
                }
                Some(s) if s > idx => Some(s - 1),
                other => other,
            };
            self.done_summary = None;
        }
    }

    pub fn poll(&mut self) -> Vec<(PathBuf, PathBuf)> {
        let mut replaced = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                CropEvent::Analyzed {
                    path,
                    probe,
                    display_dims,
                    crop,
                } => {
                    for item in &mut self.items {
                        if item.path == path {
                            item.detecting = false;
                            if display_dims.is_some() {
                                item.display_dims = display_dims;
                            }
                            match &probe {
                                Ok(p) => {
                                    item.probe = Some(p.clone());
                                    item.probe_error = None;
                                    item.crop = crop
                                        .or_else(|| item.dims().map(|(w, h)| CropBox::full(w, h)));
                                }
                                Err(e) => {
                                    item.probe_error = Some(e.clone());
                                    item.failed = true;
                                }
                            }
                        }
                    }
                }
                CropEvent::Progress { idx, frac } => {
                    self.active_idx = Some(idx);
                    if let Some(item) = self.items.get_mut(idx) {
                        item.progress = Some(frac);
                    }
                }
                CropEvent::ItemDone { idx, result } => {
                    if let Some(item) = self.items.get_mut(idx) {
                        item.progress = None;
                        match result {
                            Ok((out, trashed)) => {
                                item.done = true;
                                item.failed = false;
                                if trashed {
                                    replaced.push((item.path.clone(), out.clone()));
                                }
                                item.output_path = Some(out);
                                item.original_trashed = trashed;
                                item.status = "Done".into();
                            }
                            Err(e) => {
                                item.failed = true;
                                item.status = e;
                            }
                        }
                    }
                }
                CropEvent::ItemCanceled { idx } => {
                    if let Some(item) = self.items.get_mut(idx) {
                        item.progress = None;
                        item.failed = false;
                        item.status.clear();
                    }
                }
                CropEvent::BatchDone {
                    ok,
                    failed,
                    last_output,
                } => {
                    self.running = false;
                    self.active_idx = None;
                    if ok > 0 || failed > 0 {
                        self.done_summary = Some((ok, failed, last_output));
                    }
                }
            }
        }
        replaced
    }
}

impl App {
    pub(super) fn finish_collect_crop(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        let mut added = Vec::new();
        for p in paths {
            if !p.is_file() {
                continue;
            }
            if self.media.crop.items.iter().any(|i| i.path == p) {
                continue;
            }
            self.media.crop.items.push(CropItem::new(p.clone()));
            added.push(p);
        }
        if self.media.crop.selected.is_none() && !self.media.crop.items.is_empty() {
            self.media.crop.selected = Some(0);
        }
        self.media.crop.done_summary = None;
        if added.is_empty() {
            return;
        }
        if self.media.ffmpeg_paths.is_none() {
            if !self.media.waiting_tools.contains(&HomeTool::Crop) {
                self.media.waiting_tools.push(HomeTool::Crop);
            }
            return;
        }
        self.spawn_crop_analysis(added, ctx);
    }

    pub(super) fn check_waiting_crop(&mut self, ctx: &Context) {
        let pending: Vec<PathBuf> = self
            .media
            .crop
            .items
            .iter()
            .filter(|i| i.detecting && i.probe.is_none())
            .map(|i| i.path.clone())
            .collect();
        if !pending.is_empty() {
            self.spawn_crop_analysis(pending, ctx);
        }
    }

    fn spawn_crop_analysis(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        let Some(ff) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        if !self.media.crop.running {
            self.media.crop.cancel.store(false, Ordering::Relaxed);
        }
        let cancel = self.media.crop.cancel.clone();
        let tx = self.media.crop.tx.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let backend = crate::media::ffmpeg::FfmpegBackend::new(ff.clone());
            for path in paths {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let probe_res = backend
                    .probe_with_cancel(&path, &cancel)
                    .map_err(|e| e.message().to_owned());
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let disp_dims = if probe_res.is_ok() {
                    crop::probe_display_dims(&ff.ffprobe, &path)
                } else {
                    None
                };
                let dims = disp_dims.or_else(|| {
                    probe_res.as_ref().ok()?.streams.iter().find_map(|s| {
                        (s.kind == StreamKind::Video)
                            .then(|| s.width.zip(s.height))
                            .flatten()
                    })
                });
                let detected = if let (Ok(p), Some((w, h))) = (&probe_res, dims) {
                    let dur = p.duration_secs.unwrap_or(5.0);
                    crop::detect_black_bars(&ff.ffmpeg, &path, dur, w, h).ok()
                } else {
                    None
                };
                let _ = tx.send(CropEvent::Analyzed {
                    path,
                    probe: probe_res,
                    display_dims: disp_dims,
                    crop: detected,
                });
                repaint.request_repaint();
            }
        });
    }

    fn trigger_redetect_crop(&mut self, idx: usize, ctx: &Context) {
        let Some(ff) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        let Some(item) = self.media.crop.items.get_mut(idx) else {
            return;
        };
        let Some((w, h)) = item.dims() else {
            return;
        };
        let dur = item.duration().unwrap_or(5.0);
        let path = item.path.clone();
        let probe = item.probe.clone();
        let display_dims = item.display_dims;
        item.detecting = true;
        let tx = self.media.crop.tx.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let detected = crop::detect_black_bars(&ff.ffmpeg, &path, dur, w, h).ok();
            let _ = tx.send(CropEvent::Analyzed {
                path,
                probe: probe.ok_or_else(|| "Probe missing".into()),
                display_dims,
                crop: detected,
            });
            repaint.request_repaint();
        });
    }

    fn start_crop_batch(&mut self, indices: Vec<usize>, ctx: &Context) {
        let Some(ff) = self.media.ffmpeg_paths.clone() else {
            return;
        };
        if indices.is_empty() || self.media.crop.running {
            return;
        }
        let mode = self.media.crop.mode;
        let accel = self.media.crop.accel;
        let replace = self.media.crop.replace;
        let cached_caps = self.media.encoder_caps.clone();
        let jobs: Vec<(usize, PathBuf, CropBox, f64)> = indices
            .iter()
            .filter_map(|&i| {
                let it = self.media.crop.items.get(i)?;
                let c = it.crop?;
                let dur = it.duration().unwrap_or(5.0);
                Some((i, it.path.clone(), c, dur))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        for &(i, ..) in &jobs {
            if let Some(it) = self.media.crop.items.get_mut(i) {
                it.failed = false;
                it.done = false;
                it.status.clear();
                it.progress = Some(0.0);
            }
        }
        self.media.crop.running = true;
        self.media.crop.done_summary = None;
        self.media.crop.cancel.store(false, Ordering::Relaxed);
        let cancel = self.media.crop.cancel.clone();
        let tx = self.media.crop.tx.clone();
        let repaint = ctx.clone();

        std::thread::spawn(move || {
            let probed_caps =
                cached_caps.or_else(|| crate::media::compress::probe_encoders(&ff.ffmpeg).ok());
            let mut ok = 0usize;
            let mut failed = 0usize;
            let mut last_output: Option<PathBuf> = None;
            for (idx, path, cbox, dur) in jobs {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(CropEvent::ItemCanceled { idx });
                    break;
                }
                let txp = tx.clone();
                let rep = repaint.clone();
                let res = crop::run_crop_file(
                    &ff,
                    &path,
                    cbox,
                    mode,
                    accel,
                    probed_caps.as_ref(),
                    replace,
                    dur,
                    &cancel,
                    |frac| {
                        let _ = txp.send(CropEvent::Progress { idx, frac });
                        rep.request_repaint();
                    },
                );
                match res {
                    Ok(saved) => {
                        if last_output.is_none() {
                            last_output = Some(saved.output_path.clone());
                        }
                        ok += 1;
                        let _ = tx.send(CropEvent::ItemDone {
                            idx,
                            result: Ok((saved.output_path, saved.original_trashed)),
                        });
                    }
                    Err(ref e) if e == "Canceled." || cancel.load(Ordering::Relaxed) => {
                        let _ = tx.send(CropEvent::ItemCanceled { idx });
                    }
                    Err(e) => {
                        failed += 1;
                        let _ = tx.send(CropEvent::ItemDone {
                            idx,
                            result: Err(e),
                        });
                    }
                }
                repaint.request_repaint();
            }
            let _ = tx.send(CropEvent::BatchDone {
                ok,
                failed,
                last_output,
            });
            repaint.request_repaint();
        });
    }

    pub(super) fn crop_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.crop.items.len();
        let page = self.media_page(ui, "crop_split", count, p);
        let busy = self.media.is_busy();
        let allow_thumb = self.smoke.is_none();
        if allow_thumb {
            self.media.ensure_encoders_probed(&ctx);
        }

        let spec = ListSpec {
            id: "crop",
            title: "Videos",
            empty: "Drop video files here",
            icon: icons::crop_tool,
            count,
            selected: self.media.crop.selected,
            busy,
            remove_on_all: false,
            short: page.short,
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.crop_row(&ctx, i, p),
            None,
            p,
        );
        if let Some(i) = ev.select {
            self.media.crop.selected = Some(i);
        }
        if let Some(i) = ev.tick {
            self.media.crop.items[i].ticked = !self.media.crop.items[i].ticked;
            self.media.crop.done_summary = None;
        }
        self.list_events(ui, HomeTool::Crop, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Crop, &page, p);
            return;
        }

        let to_run: Vec<usize> = (0..self.media.crop.items.len())
            .filter(|&i| {
                let it = &self.media.crop.items[i];
                it.ticked && it.runnable()
            })
            .collect();
        let mut replace = self.media.crop.replace;
        let state = if self.media.crop.running {
            let active = self
                .media
                .crop
                .active_idx
                .and_then(|i| self.media.crop.items.get(i));
            let frac = active.and_then(|i| i.progress).unwrap_or(0.0);
            BarState::Running {
                label: tr(&ctx, "Cropping…").into(),
                frac,
                percent: Some((frac * 100.0).round() as u32),
                secs_left: None,
            }
        } else if self.media.crop.checking() {
            BarState::Checking
        } else if let Some((ok, failed, _)) = &self.media.crop.done_summary {
            let title = if *failed == 0 {
                format!("{ok} {}", tr(&ctx, "done"))
            } else {
                format!("{ok} {}, {failed} {}", tr(&ctx, "done"), tr(&ctx, "Error"))
            };
            BarState::Finished {
                title,
                sub: None,
                some_worked: *ok > 0,
                some_failed: *failed > 0,
            }
        } else {
            BarState::Ready {
                replace: Some(&mut replace),
                label: files_label(
                    &ctx,
                    to_run.len(),
                    "Crop",
                    "Crop 1 file",
                    "Crop {count} files",
                ),
                enabled: !busy && !to_run.is_empty() && self.media.ffmpeg_paths.is_some(),
            }
        };

        let width = page.panel.width() - 10.;
        let bar_h = bar_height(ui, &state, None, width, page.short);
        let sel = self
            .media
            .crop
            .selected
            .filter(|&i| i < self.media.crop.items.len());
        let mut redetect_idx: Option<usize> = None;

        let (bar, divider) = panel(ui, "crop", page.panel, bar_h, p, |ui, area| {
            let Some(idx) = sel else {
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Pick a video to detect and remove black bars.");
                inspector_empty_state(ui, h, icons::crop_tool, text, p);
                return false;
            };

            let item_path = self.media.crop.items[idx].now().to_path_buf();
            let item_dur = self.media.crop.items[idx].duration();
            let item_dims = self.media.crop.items[idx].dims();
            let item_crop = self.media.crop.items[idx].crop;
            let item_detecting = self.media.crop.items[idx].detecting;
            let item_err = self.media.crop.items[idx].probe_error.clone();

            // 1. Uncropped aspect-fitted video preview WITH live shaded black-bar overlay
            if !page.short {
                let vid_rect = preview_fitted(
                    ui,
                    &item_path,
                    item_dur,
                    item_dims,
                    &mut self.media,
                    allow_thumb,
                    p,
                );

                if let Some(c) = item_crop
                    && c.has_bars()
                {
                    let sx = vid_rect.width() / c.src_w.max(1) as f32;
                    let sy = vid_rect.height() / c.src_h.max(1) as f32;
                    let active = Rect::from_min_size(
                        Pos2::new(
                            vid_rect.left() + c.x as f32 * sx,
                            vid_rect.top() + c.y as f32 * sy,
                        ),
                        Vec2::new((c.w as f32 * sx).max(4.), (c.h as f32 * sy).max(4.)),
                    )
                    .intersect(vid_rect);
                    let shade = Color32::from_black_alpha(155);
                    if active.top() > vid_rect.top() {
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                vid_rect.min,
                                Pos2::new(vid_rect.right(), active.top()),
                            ),
                            0.,
                            shade,
                        );
                    }
                    if active.bottom() < vid_rect.bottom() {
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(vid_rect.left(), active.bottom()),
                                vid_rect.max,
                            ),
                            0.,
                            shade,
                        );
                    }
                    if active.left() > vid_rect.left() {
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(vid_rect.left(), active.top()),
                                Pos2::new(active.left(), active.bottom()),
                            ),
                            0.,
                            shade,
                        );
                    }
                    if active.right() < vid_rect.right() {
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(active.right(), active.top()),
                                Pos2::new(vid_rect.right(), active.bottom()),
                            ),
                            0.,
                            shade,
                        );
                    }
                    ui.painter().rect_stroke(
                        active,
                        1.0,
                        Stroke::new(1.5_f32, p.accent_ink),
                        egui::StrokeKind::Inside,
                    );
                }
                ui.add_space(12.);
            }

            // 2. Framing mode (Crop / Fill / Fit)
            section_caption(ui, tr(ui.ctx(), "Crop"), p);
            ui.add_space(6.);
            let seg_w = ui.available_width();
            let modes = [
                (CropMode::Exact, "Crop"),
                (CropMode::Fill, "Fill"),
                (CropMode::Fit, "Fit"),
            ];
            if let Some(next) = segmented_row_sized(
                ui,
                "desktop_crop_mode",
                &modes,
                &self.media.crop.mode,
                !busy,
                seg_w,
                30.,
                p,
            ) {
                self.media.crop.mode = next;
                self.media.crop.done_summary = None;
            }
            ui.add_space(12.);

            // 3. Pixel-exact inset adjusters + Auto-detect / Reset
            if let (Some((sw, sh)), Some(c)) = (item_dims, item_crop) {
                let mut top = c.top();
                let mut bottom = c.bottom();
                let mut left = c.left();
                let mut right = c.right();
                let mut changed = false;

                ui.horizontal(|ui| {
                    section_caption(ui, tr(ui.ctx(), "Margins"), p);
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        if c.has_bars()
                            && ghost_action(ui, &"crop_reset", tr(&ctx, "Reset"), !busy, p)
                                .clicked()
                        {
                            self.media.crop.items[idx].crop = Some(CropBox::full(sw, sh));
                            self.media.crop.items[idx].done = false;
                        }
                        let det_lbl = if item_detecting {
                            tr(&ctx, "Checking…")
                        } else {
                            tr(&ctx, "Auto-detect")
                        };
                        if ghost_action(ui, &"crop_redetect", det_lbl, !busy && !item_detecting, p)
                            .clicked()
                        {
                            redetect_idx = Some(idx);
                        }
                    });
                });
                ui.add_space(6.);

                let full_w = ui.available_width().max(140.);
                let gap_x = 8.;
                let gap_y = 8.;
                let cell_w = ((full_w - gap_x) * 0.5).floor();
                let cell_h = if is_compact_ui(ui.ctx()) { 28. } else { 32. };
                let (grid_rect, _) =
                    ui.allocate_exact_size(Vec2::new(full_w, cell_h * 2. + gap_y), Sense::hover());
                let x0 = grid_rect.left();
                let x1 = x0 + cell_w + gap_x;
                let y0 = grid_rect.top();
                let y1 = y0 + cell_h + gap_y;
                let cells = [
                    (
                        Rect::from_min_size(Pos2::new(x0, y0), Vec2::new(cell_w, cell_h)),
                        "crop_top",
                        tr(&ctx, "Top"),
                        &mut top,
                        sh / 2,
                    ),
                    (
                        Rect::from_min_size(Pos2::new(x1, y0), Vec2::new(cell_w, cell_h)),
                        "crop_bottom",
                        tr(&ctx, "Bottom"),
                        &mut bottom,
                        sh / 2,
                    ),
                    (
                        Rect::from_min_size(Pos2::new(x0, y1), Vec2::new(cell_w, cell_h)),
                        "crop_left",
                        tr(&ctx, "Left"),
                        &mut left,
                        sw / 2,
                    ),
                    (
                        Rect::from_min_size(Pos2::new(x1, y1), Vec2::new(cell_w, cell_h)),
                        "crop_right",
                        tr(&ctx, "Right"),
                        &mut right,
                        sw / 2,
                    ),
                ];
                for (rect, id_salt, label, val, max_val) in cells {
                    changed |= margin_field_cell(ui, rect, id_salt, label, val, max_val, !busy, p);
                }

                if changed {
                    let next = CropBox::from_insets(sw, sh, top, bottom, left, right);
                    self.media.crop.items[idx].crop = Some(next);
                    self.media.crop.items[idx].done = false;
                    self.media.crop.done_summary = None;
                }

                ui.add_space(10.);
                let accel_note = match self.media.crop.accel {
                    EncodeAccel::Cpu => {
                        tr(ui.ctx(), "Software encoding. Smaller files, slower.").to_owned()
                    }
                    EncodeAccel::Gpu => match &self.media.encoder_caps {
                        Some(caps) => {
                            if let Some(hw) = caps.hw_for(VideoCodec::H264) {
                                format!("{} ({})", hw.vendor_label(), hw.ffmpeg_name())
                            } else {
                                tr(ui.ctx(), "No GPU encoder detected. Using CPU.").to_owned()
                            }
                        }
                        None => tr(ui.ctx(), "Checking…").to_owned(),
                    },
                };
                let mut use_gpu = self.media.crop.accel == EncodeAccel::Gpu;
                if switch_row_with_caption(
                    ui,
                    "desktop_crop_gpu",
                    tr(ui.ctx(), "Hardware acceleration"),
                    &accel_note,
                    &mut use_gpu,
                    !busy,
                    p,
                ) {
                    self.media.crop.accel = if use_gpu {
                        EncodeAccel::Gpu
                    } else {
                        EncodeAccel::Cpu
                    };
                    self.media.crop.done_summary = None;
                }

                ui.add_space(8.);
                panel_divider(ui, p);
                ui.add_space(10.);

                let (ow, oh) = crop::output_dimensions(c, self.media.crop.mode);
                detail_row(ui, tr(&ctx, "Original"), &format!("{sw}×{sh}"), p);
                detail_row(ui, tr(&ctx, "Resolution"), &format!("{ow}×{oh}"), p);
                let out_name = crop::crop_output_path(&item_path);
                detail_row(
                    ui,
                    tr(&ctx, "Output"),
                    &out_name.file_name().unwrap_or_default().to_string_lossy(),
                    p,
                );
            } else if let Some(err) = item_err {
                accent_note(ui, p.danger, None, &err, p);
            }
            false
        });

        if let Some(i) = redetect_idx {
            self.trigger_redetect_crop(i, &ctx);
        }

        let event = self.media_bar(ui, HomeTool::Crop, &page, bar, divider, state, None, p);
        self.media.crop.replace = replace;
        match event {
            Some(BarEvent::Start) => self.start_crop_batch(to_run, &ctx),
            Some(BarEvent::Cancel) => self.media.crop.cancel_job(),
            Some(BarEvent::Retry) => {
                let failed: Vec<usize> = self
                    .media
                    .crop
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.failed)
                    .map(|(i, _)| i)
                    .collect();
                self.start_crop_batch(failed, &ctx);
            }
            Some(BarEvent::OpenFolder) => {
                if let Some((_, _, Some(out_path))) = &self.media.crop.done_summary {
                    show_in_folder(out_path);
                }
            }
            Some(BarEvent::ReplaceChanged) => {
                self.media.crop.done_summary = None;
            }
            None => {}
        }
    }

    fn crop_row(&self, ctx: &Context, idx: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.crop.items[idx];
        let path = item.now();
        let sub = if item.detecting {
            tr(ctx, "Checking…").into()
        } else if let Some(err) = &item.probe_error {
            err.clone()
        } else if let Some(c) = item.crop {
            c.bar_summary()
        } else {
            String::new()
        };
        let end = if item.done {
            RowEnd::Word(tr(ctx, "Done").into(), p.accent_ink)
        } else if item.failed {
            RowEnd::Word(tr(ctx, "Error").into(), p.danger)
        } else if let Some(frac) = item.progress {
            RowEnd::Bar(frac, format!("{}%", (frac * 100.).round() as u32))
        } else {
            RowEnd::Word(String::new(), p.muted)
        };
        ListRow {
            path,
            picture: path,
            duration: item.duration(),
            tick: if item.done {
                Tick::Done
            } else if item.ticked {
                Tick::On
            } else {
                Tick::Off
            },
            sub,
            sub_color: if item.failed { p.danger } else { p.muted },
            end,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn margin_field_cell(
    ui: &mut Ui,
    rect: Rect,
    id_salt: &str,
    label: &str,
    val: &mut u32,
    max_val: u32,
    enabled: bool,
    p: Palette,
) -> bool {
    let bg_idx = ui.painter().add(egui::Shape::Noop);
    ui.painter().text(
        Pos2::new(rect.left() + 10., rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.),
        if enabled {
            p.muted
        } else {
            p.muted.gamma_multiply(0.6)
        },
    );
    let inner = Rect::from_min_max(
        Pos2::new(rect.center().x - 6., rect.top() + 2.),
        Pos2::new(rect.right() - 8., rect.bottom() - 2.),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(id_salt)
            .max_rect(inner)
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    {
        let vis = child.visuals_mut();
        for w in [
            &mut vis.widgets.inactive,
            &mut vis.widgets.hovered,
            &mut vis.widgets.active,
            &mut vis.widgets.open,
        ] {
            w.bg_fill = Color32::TRANSPARENT;
            w.weak_bg_fill = Color32::TRANSPARENT;
            w.bg_stroke = Stroke::NONE;
        }
    }
    let resp = child.add_enabled(
        enabled,
        egui::DragValue::new(val)
            .range(0..=max_val)
            .speed(1.0)
            .suffix(" px"),
    );
    let border = if resp.has_focus() || resp.dragged() {
        p.accent_ink
    } else if enabled && (resp.hovered() || ui.rect_contains_pointer(rect)) {
        blend(p.text, p.line, 0.22)
    } else {
        p.line.gamma_multiply(0.85)
    };
    let mut shapes = Vec::with_capacity(2);
    let fill_pts = squircle::squircle_points(rect, 7.0);
    if fill_pts.len() >= 3 {
        shapes.push(egui::Shape::convex_polygon(fill_pts, p.input, Stroke::NONE));
    }
    let stroke_pts = squircle::squircle_points(rect.shrink(0.5), 6.5);
    if stroke_pts.len() >= 3 {
        shapes.push(egui::Shape::closed_line(
            stroke_pts,
            Stroke::new(1.0_f32, border),
        ));
    }
    ui.painter().set(bg_idx, egui::Shape::Vec(shapes));
    resp.changed()
}
