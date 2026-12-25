//! Zoom for the Trim timeline: which part of the video it shows, and the pictures for that part.
use super::*;
use crate::media::{self, ffmpeg::FfmpegBackend, install::FfmpegPaths, trim};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

/// Pictures across the whole video. Every zoom level has twice as many as the one before.
pub(super) const BASE_TILES: u64 = 16;
/// The closest zoom, in seconds across the whole timeline.
const MIN_VIEW_SECS: f64 = 2.0;
const TILE_CACHE_CAP: usize = 320;
/// Pictures are only asked for once the timeline has stopped moving.
const SETTLE: Duration = Duration::from_millis(140);

/// The part of the video that the timeline shows, in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TimeView {
    start: f64,
    /// 0 shows the whole video.
    len: f64,
}

impl TimeView {
    /// Start and length of what is shown.
    pub(super) fn span(self, dur: f64) -> (f64, f64) {
        if self.len <= 0.0 || self.len >= dur {
            return (0.0, dur);
        }
        (self.start.clamp(0.0, dur - self.len), self.len)
    }

    pub(super) fn zoomed(self, dur: f64) -> bool {
        self.span(dur).1 < dur
    }

    /// Zooms in for `factor` above 1 and out below it. `at` is the place that stays where it is,
    /// from 0 at the left edge to 1 at the right.
    pub(super) fn zoom(&mut self, factor: f64, at: f64, dur: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let (start, len) = self.span(dur);
        let at = at.clamp(0.0, 1.0);
        let next = (len / factor).max(MIN_VIEW_SECS.min(dur));
        if next >= dur * 0.999 {
            *self = Self::default();
            return;
        }
        self.len = next;
        self.start = (start + at * (len - next)).clamp(0.0, dur - next);
    }

    pub(super) fn pan(&mut self, secs: f64, dur: f64) {
        if self.zoomed(dur) {
            let (start, len) = self.span(dur);
            self.start = (start + secs).clamp(0.0, dur - len);
        }
    }

    /// Moves along only when `t` is out of sight.
    pub(super) fn reveal(&mut self, t: f64, dur: f64) {
        let (start, len) = self.span(dur);
        if t < start || t > start + len {
            self.pan(t - len * 0.1 - start, dur);
        }
    }

    pub(super) fn shows(self, t: f64, dur: f64) -> bool {
        let (start, len) = self.span(dur);
        (start..=start + len).contains(&t)
    }

    /// The zoom level whose pictures fit, 0 for the ones of the whole video.
    pub(super) fn level(self, dur: f64) -> u32 {
        let (_, len) = self.span(dur);
        ((dur / len).log2() + 1e-6).floor().clamp(0.0, 40.0) as u32
    }
}

/// A zoom level and the place of the picture in it.
pub(super) type TileKey = (u32, u64);

pub(super) fn tile_secs(level: u32, dur: f64) -> f64 {
    dur / (BASE_TILES << level) as f64
}

/// Every picture that is at least partly in sight.
pub(super) fn tiles_in_view(view: TimeView, dur: f64) -> Vec<TileKey> {
    let level = view.level(dur);
    let (start, len) = view.span(dur);
    let step = tile_secs(level, dur);
    let first = (start / step + 1e-6).floor() as u64;
    let last = ((start + len) / step - 1e-6).ceil() as u64;
    (first..last.min(BASE_TILES << level))
        .map(|i| (level, i))
        .collect()
}

struct TileJob {
    path: PathBuf,
    tiles: VecDeque<(TileKey, f64)>,
    id: u64,
}
type JobSlot = Arc<(std::sync::Mutex<Option<TileJob>>, std::sync::Condvar)>;
type TileResult = (PathBuf, TileKey, Option<media::ThumbnailImage>);

/// Pictures for the zoomed timeline of one video.
#[derive(Default)]
pub(crate) struct ZoomTiles {
    path: PathBuf,
    /// `None` when no picture could be read there.
    tiles: HashMap<TileKey, Option<egui::TextureHandle>>,
    order: VecDeque<TileKey>,
    asked: Vec<TileKey>,
    settling: Option<(TimeView, Instant)>,
    slot: Option<JobSlot>,
    latest: Arc<AtomicU64>,
    rx: Option<mpsc::Receiver<TileResult>>,
}

impl ZoomTiles {
    pub(super) fn clear(&mut self) {
        self.path = PathBuf::new();
        self.tiles.clear();
        self.order.clear();
        self.asked.clear();
        self.settling = None;
        self.latest.fetch_add(1, Ordering::Relaxed);
    }

    /// The picture for a place, and whether it is the right one or a rougher stand-in.
    pub(super) fn get(
        &self,
        path: &Path,
        (level, index): TileKey,
    ) -> Option<(&egui::TextureHandle, bool)> {
        if self.path != path {
            return None;
        }
        (1..=level).rev().find_map(|l| {
            let tile = self.tiles.get(&(l, index >> (level - l)))?.as_ref()?;
            Some((tile, l == level))
        })
    }

    pub(super) fn ready(&self, view: TimeView, dur: f64) -> bool {
        // The whole video uses the pictures of the timeline itself.
        view.level(dur) == 0
            || tiles_in_view(view, dur)
                .iter()
                .all(|key| self.tiles.contains_key(key))
    }

    /// Asks for what is missing in sight, a moment after the timeline stops moving.
    pub(super) fn request(
        &mut self,
        path: &Path,
        view: TimeView,
        dur: f64,
        ffmpeg: Option<&FfmpegPaths>,
        ctx: &Context,
    ) {
        if self.path != path {
            self.clear();
            self.path = path.to_path_buf();
        }
        let Some(ffmpeg) = ffmpeg else { return };
        if view.level(dur) == 0 {
            return;
        }
        let missing: Vec<TileKey> = tiles_in_view(view, dur)
            .into_iter()
            .filter(|key| !self.tiles.contains_key(key))
            .collect();
        if missing.is_empty() || missing.iter().all(|key| self.asked.contains(key)) {
            return;
        }
        match self.settling {
            Some((seen, since)) if seen == view => {
                let waited = since.elapsed();
                if waited < SETTLE {
                    ctx.request_repaint_after(SETTLE - waited);
                    return;
                }
            }
            _ => {
                self.settling = Some((view, Instant::now()));
                ctx.request_repaint_after(SETTLE);
                return;
            }
        }
        if self.slot.is_none() {
            let (slot, rx) = spawn_worker(ffmpeg.clone(), Arc::clone(&self.latest), ctx.clone());
            self.slot = Some(slot);
            self.rx = Some(rx);
        }
        let Some(slot) = &self.slot else { return };
        let id = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let tiles = missing
            .iter()
            .map(|&key| {
                let step = tile_secs(key.0, dur);
                let at = (key.1 as f64 + 0.5) * step;
                (key, at.clamp(0.0, (dur - 0.1).max(0.0)))
            })
            .collect();
        if let Ok(mut job) = slot.0.lock() {
            *job = Some(TileJob {
                path: path.to_path_buf(),
                tiles,
                id,
            });
            slot.1.notify_one();
            self.asked = missing;
        }
    }

    /// Takes in the pictures that are done.
    pub(super) fn poll(&mut self, ctx: &Context) {
        let Some(rx) = &self.rx else { return };
        let mut done = Vec::new();
        for _ in 0..32 {
            match rx.try_recv() {
                Ok(tile) => done.push(tile),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.slot = None;
                    self.asked.clear();
                    break;
                }
            }
        }
        let any = !done.is_empty();
        for (path, key, image) in done {
            if path != self.path {
                continue;
            }
            let texture = image.map(|image| {
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width as usize, image.height as usize],
                    &image.rgba,
                );
                let name = format!("zoom:{}:{}", key.0, key.1);
                ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR)
            });
            if self.tiles.insert(key, texture).is_none() {
                self.order.push_back(key);
            }
            while self.order.len() > TILE_CACHE_CAP {
                if let Some(old) = self.order.pop_front() {
                    self.tiles.remove(&old);
                    self.asked.retain(|key| *key != old);
                }
            }
        }
        if any {
            ctx.request_repaint();
        }
    }
}

fn spawn_worker(
    ffmpeg: FfmpegPaths,
    latest: Arc<AtomicU64>,
    ctx: Context,
) -> (JobSlot, mpsc::Receiver<TileResult>) {
    let slot: JobSlot = Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
    let worker_slot = Arc::clone(&slot);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let backend = FfmpegBackend::new(ffmpeg);
        loop {
            let job = {
                let Ok(mut next) = worker_slot.0.lock() else {
                    return;
                };
                loop {
                    if let Some(job) = next.take() {
                        break job;
                    }
                    match worker_slot.1.wait(next) {
                        Ok(guard) => next = guard,
                        Err(_) => return,
                    }
                }
            };
            let TileJob { path, tiles, id } = job;
            let queue = std::sync::Mutex::new(tiles);
            std::thread::scope(|scope| {
                for _ in 0..3 {
                    scope.spawn(|| {
                        // A newer request means these pictures are no longer in sight.
                        while latest.load(Ordering::Relaxed) == id {
                            let Some((key, at)) = queue.lock().ok().and_then(|mut q| q.pop_front())
                            else {
                                return;
                            };
                            let image = backend.extract_exact_frame(&path, at, 160);
                            if tx.send((path.clone(), key, image)).is_err() {
                                return;
                            }
                            ctx.request_repaint();
                        }
                    });
                }
            });
        }
    });
    (slot, rx)
}

/// The pictures along a timeline, from the roughest that is there to the right one.
pub(super) struct Film<'a> {
    pub path: &'a Path,
    /// Pictures across the whole video.
    pub frames: Option<&'a [Option<egui::TextureHandle>]>,
    pub tiles: &'a ZoomTiles,
    /// Shown, darker, until there is anything else.
    pub fallback: Option<&'a egui::TextureHandle>,
}

impl Film<'_> {
    pub(super) fn paint(&self, ui: &Ui, strip: Rect, view: TimeView, dur: f64) {
        let (view_start, view_len) = view.span(dur);
        let place = |t: f64| ((t - view_start) / view_len) as f32;
        let tiles = tiles_in_view(view, dur);
        for &(level, i) in &tiles {
            let step = tile_secs(level, dur);
            let r = Rect::from_min_max(
                Pos2::new(
                    strip.left() + place(i as f64 * step) * strip.width(),
                    strip.top(),
                ),
                Pos2::new(
                    strip.left() + place((i + 1) as f64 * step) * strip.width() + 0.5,
                    strip.bottom(),
                ),
            );
            let mut exact_tile = true;
            let zoomed_tile = self.tiles.get(self.path, (level, i));
            if let Some((_, right_one)) = zoomed_tile {
                exact_tile = right_one;
            }
            let tex = zoomed_tile
                .map(|(tile, _)| tile)
                .or_else(|| {
                    let fs = self.frames?;
                    exact_tile = level == 0;
                    let whole = (i >> level) as usize;
                    let mapped = (whole * fs.len()) / BASE_TILES as usize;
                    if let Some(Some(t)) = fs.get(mapped) {
                        return Some(t);
                    }
                    exact_tile = false;
                    (1..fs.len()).find_map(|d| {
                        mapped
                            .checked_sub(d)
                            .and_then(|l| fs.get(l)?.as_ref())
                            .or_else(|| fs.get(mapped + d)?.as_ref())
                    })
                })
                .or_else(|| {
                    exact_tile = false;
                    self.fallback
                });
            if let Some(handle) = tex {
                let img_sz = handle.size_vec2();
                let img_ar = img_sz.x / img_sz.y.max(1.0);
                let rect_ar = r.width() / r.height().max(1.0);
                let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                let mut uv = if img_ar > rect_ar {
                    let m = (1.0 - (rect_ar / img_ar).clamp(0.0, 1.0)) * 0.5;
                    full.shrink2(Vec2::new(m, 0.))
                } else {
                    let m = (1.0 - (img_ar / rect_ar).clamp(0.0, 1.0)) * 0.5;
                    full.shrink2(Vec2::new(0., m))
                };
                // A picture at the edge of a zoomed timeline is only partly in sight.
                let shown = r.intersect(strip);
                let uv_per_px = uv.width() / r.width().max(0.01);
                uv.min.x += (shown.left() - r.left()) * uv_per_px;
                uv.max.x -= (r.right() - shown.right()) * uv_per_px;
                let tint = if exact_tile {
                    Color32::WHITE
                } else {
                    Color32::from_gray(155)
                };
                let left_r = if r.left() <= strip.left() + 0.5 { 6 } else { 0 };
                let right_r = if r.right() >= strip.right() - 0.5 {
                    6
                } else {
                    0
                };
                let cr = egui::CornerRadius {
                    nw: left_r,
                    sw: left_r,
                    ne: right_r,
                    se: right_r,
                };
                egui::Image::from_texture((handle.id(), img_sz))
                    .uv(uv)
                    .tint(tint)
                    .corner_radius(cr)
                    .paint_at(ui, shown);
            }
        }
    }
}

/// Times above the timeline, with room for more of them when it is wider.
pub(super) fn time_ruler(
    ui: &Ui,
    ruler: Rect,
    (track_l, track_w): (f32, f32),
    view: TimeView,
    dur: f64,
    p: Palette,
) {
    let (view_start, view_len) = view.span(dur);
    let target_labels = (track_w / 90.).clamp(2., 10.);
    let raw_step = view_len / target_labels as f64;
    let step = [
        0.2, 0.5, 1., 2., 5., 10., 15., 30., 60., 120., 300., 600., 1200., 1800., 3600., 7200.,
    ]
    .into_iter()
    .find(|&s| s >= raw_step)
    .unwrap_or(14400.);
    let minor = step / 2.;
    let tick_col = p.line.gamma_multiply(0.75);
    let text_col = p.muted.gamma_multiply(0.8);
    let first = (view_start / minor - 1e-6).ceil() as i64;
    let last = ((view_start + view_len) / minor + 1e-6).floor() as i64;
    for tick in first..=last {
        let t = tick as f64 * minor;
        let x = track_l + (((t - view_start) / view_len).clamp(0.0, 1.0) as f32) * track_w;
        let is_major = tick % 2 == 0;
        let th = if is_major { 4.5 } else { 2.5 };
        ui.painter().line_segment(
            [
                Pos2::new(x, ruler.bottom() - th),
                Pos2::new(x, ruler.bottom()),
            ],
            Stroke::new(1.0_f32, tick_col),
        );
        // The first label sits at the edge; later ones need room on both sides.
        if is_major && x <= track_l + track_w - 24. && (tick == 0 || x >= track_l + 24.) {
            let txt = trim::format_timestamp(t);
            let align = if t < 0.01 {
                Align2::LEFT_BOTTOM
            } else {
                Align2::CENTER_BOTTOM
            };
            ui.painter().text(
                Pos2::new(x, ruler.bottom() - 5.5),
                align,
                txt,
                FontId::proportional(10.5),
                text_col,
            );
        }
    }
    let rx = track_l + track_w;
    ui.painter().line_segment(
        [
            Pos2::new(rx, ruler.bottom() - 4.5),
            Pos2::new(rx, ruler.bottom()),
        ],
        Stroke::new(1.0_f32, tick_col),
    );
}

/// Scrolling over the timeline zooms at the pointer; sideways or with Shift it moves along.
pub(super) fn scroll_timeline(ui: &Ui, area: Rect, strip: Rect, dur: f64, view: &mut TimeView) {
    if !ui.rect_contains_pointer(area) {
        return;
    }
    let (scroll, pinch, pointer) = ui.ctx().input_mut(|i| {
        let scroll = std::mem::take(&mut i.smooth_scroll_delta);
        (scroll, i.zoom_delta(), i.pointer.hover_pos())
    });
    let width = f64::from(strip.width().max(1.0));
    if scroll.x != 0.0 {
        let (_, len) = view.span(dur);
        view.pan(-f64::from(scroll.x) / width * len, dur);
    }
    let factor = (f64::from(scroll.y) * 0.0055).exp() * f64::from(pinch);
    if factor != 1.0
        && let Some(pos) = pointer
    {
        view.zoom(factor, f64::from(pos.x - strip.left()) / width, dur);
    }
}

/// A thin bar below a zoomed timeline: which part of the video it shows, and a way to move.
pub(super) fn timeline_scroll_bar(
    ui: &Ui,
    id: &str,
    strip: Rect,
    dur: f64,
    view: &mut TimeView,
    p: Palette,
) {
    if !view.zoomed(dur) {
        return;
    }
    let (start, len) = view.span(dur);
    let bar = Rect::from_min_max(
        Pos2::new(strip.left(), strip.bottom() + 5.),
        Pos2::new(strip.right(), strip.bottom() + 8.),
    );
    let thumb_w = ((len / dur) as f32 * bar.width()).max(28.);
    let room = (bar.width() - thumb_w).max(1.);
    let left = bar.left() + (start / (dur - len)) as f32 * room;
    let thumb = Rect::from_min_size(Pos2::new(left, bar.top()), Vec2::new(thumb_w, 3.));
    let resp = ui.interact(
        Rect::from_min_max(
            Pos2::new(bar.left(), strip.bottom() + 4.),
            Pos2::new(bar.right(), strip.bottom() + 11.),
        ),
        Id::new(id),
        Sense::click_and_drag(),
    );
    if let Some(pos) = resp.interact_pointer_pos() {
        let to_secs = (dur - len) / f64::from(room);
        let on_thumb = thumb.x_range().contains(pos.x);
        if (resp.clicked() || resp.drag_started()) && !on_thumb {
            let target = f64::from(pos.x - bar.left() - thumb_w * 0.5) * to_secs;
            view.pan(target - start, dur);
        } else if resp.dragged() {
            let moved = f64::from(resp.drag_delta().x) * to_secs;
            view.pan(moved, dur);
        }
    }
    let active = resp.hovered() || resp.dragged();
    ui.painter()
        .rect_filled(bar, 1.5, p.line.gamma_multiply(0.35));
    ui.painter()
        .rect_filled(thumb, 1.5, if active { p.text } else { p.muted });
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_HOURS: f64 = 7200.0;

    #[test]
    fn zooming_keeps_the_place_under_the_pointer() {
        let mut view = TimeView::default();
        assert_eq!(view.span(TWO_HOURS), (0.0, TWO_HOURS));
        for _ in 0..12 {
            view.zoom(1.4, 0.25, TWO_HOURS);
            let (start, len) = view.span(TWO_HOURS);
            assert!((start + 0.25 * len - 1800.0).abs() < 1e-6);
        }
        assert!(view.zoomed(TWO_HOURS));
        for _ in 0..12 {
            view.zoom(1.0 / 1.4, 0.25, TWO_HOURS);
        }
        assert_eq!(view, TimeView::default());
    }

    #[test]
    fn zoom_stops_at_two_seconds_and_stays_inside_the_video() {
        let mut view = TimeView::default();
        for _ in 0..200 {
            view.zoom(1.4, 1.0, TWO_HOURS);
        }
        let (start, len) = view.span(TWO_HOURS);
        assert!((start - (TWO_HOURS - 2.0)).abs() < 1e-6 && len == 2.0);
        view.pan(1e9, TWO_HOURS);
        assert_eq!(view.span(TWO_HOURS).0, TWO_HOURS - 2.0);
        view.pan(-1e9, TWO_HOURS);
        assert_eq!(view.span(TWO_HOURS).0, 0.0);
        // A video that is shorter than the closest zoom cannot be zoomed.
        let mut short = TimeView::default();
        short.zoom(4.0, 0.5, 1.5);
        assert!(!short.zoomed(1.5));
    }

    #[test]
    fn reveal_moves_only_when_out_of_sight() {
        let mut view = TimeView {
            start: 100.0,
            len: 50.0,
        };
        view.reveal(120.0, TWO_HOURS);
        assert_eq!(view.start, 100.0);
        view.reveal(400.0, TWO_HOURS);
        assert_eq!(view.start, 395.0);
        assert!(view.shows(400.0, TWO_HOURS));
        view.reveal(0.0, TWO_HOURS);
        assert_eq!(view.start, 0.0);
    }

    #[test]
    fn pictures_cover_the_view_at_every_zoom() {
        let mut view = TimeView::default();
        assert_eq!(tiles_in_view(view, TWO_HOURS).len(), 16);
        for i in 0..40 {
            view.zoom(1.3, 0.37, TWO_HOURS);
            let tiles = tiles_in_view(view, TWO_HOURS);
            assert!((8..=18).contains(&tiles.len()), "step {i}: {}", tiles.len());
            let step = tile_secs(tiles[0].0, TWO_HOURS);
            let (start, len) = view.span(TWO_HOURS);
            assert!(tiles[0].1 as f64 * step <= start + 1e-3);
            assert!((tiles[tiles.len() - 1].1 + 1) as f64 * step >= start + len - 1e-3);
        }
    }
}
