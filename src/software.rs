//! Native pixel-buffer integration. No GPU device, shader compiler, or web runtime.
use crate::video_layer::{self, Area, VideoFrame, is_empty, overlap};
use crate::{App, Context, StartupSelection};
use eframe::egui::{self, ViewportId};
use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};
enum Wake {
    /// Something asked to be drawn at this time.
    At(Instant),
    /// The screen starts on its next picture.
    #[cfg(windows)]
    Refresh,
    /// Look whether something is due. Comes while Windows moves or resizes the window, because
    /// the event loop has no timers then.
    #[cfg(windows)]
    Tick,
}
/// How often the app runs while nobody can see it: enough for its timers and for the next video.
const HIDDEN_PAUSE: Duration = Duration::from_millis(30);
/// The interface on a video takes up less memory after it has stayed the same for this long.
const LAYER_REST: Duration = Duration::from_secs(2);
/// The mouse can move a thousand times per second. This often is enough while a video plays.
const MOUSE_PAUSE: Duration = Duration::from_millis(17);
/// A covered window is still drawn this often, for its preview on the taskbar.
const COVERED_REFRESH: Duration = Duration::from_secs(1);
#[cfg(windows)]
const COVER_CHECK: Duration = Duration::from_millis(250);
#[cfg(windows)]
struct VsyncPacer {
    state: Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)>,
}
#[cfg(windows)]
impl VsyncPacer {
    fn start(proxy: winit::event_loop::EventLoopProxy<Wake>) -> Self {
        let state = Arc::new((
            std::sync::Mutex::new((false, false)),
            std::sync::Condvar::new(),
        ));
        let bg = Arc::clone(&state);
        // Nobody waits for this thread at the end: with the screen off, DwmFlush can take forever.
        let _ = std::thread::Builder::new()
            .name("ars-vsync".into())
            .spawn(move || {
                let (lock, cv) = &*bg;
                loop {
                    {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while !guard.0 && !guard.1 {
                            guard = cv
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        if guard.1 {
                            break;
                        }
                        guard.0 = false;
                    }
                    // Pace directly on Windows DWM monitor VBlank (avoids 15.6 ms timer quantization).
                    let hr = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
                    if hr < 0 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    if proxy.send_event(Wake::Refresh).is_err() {
                        break;
                    }
                }
            });
        Self { state }
    }
    fn arm(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.0 && !guard.1 {
            guard.0 = true;
            cv.notify_one();
        }
    }
}
#[cfg(windows)]
impl Drop for VsyncPacer {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.1 = true;
        cv.notify_all();
    }
}
/// A picture on the graphics card, where it goes, and the part of that which is seen.
#[cfg(windows)]
type CardVideo = (Arc<crate::media::playback::GpuFrame>, Area, Area);

#[cfg(windows)]
struct Card {
    presenter: crate::media::playback::Presenter,
    /// The whole interface. Empty while nothing is on the video, and while it stays the same.
    interface: Vec<[u8; 4]>,
    /// How many pixels of it are on the card.
    area: usize,
    /// When it last looked different.
    changed: Instant,
    video: Option<CardVideo>,
}

/// The interface only takes up memory for this long after it has changed. It has a picture of its
/// own on the card, and drawing it again takes a few milliseconds.
#[cfg(windows)]
const INTERFACE_REST: Duration = Duration::from_secs(2);

#[cfg(windows)]
impl Card {
    fn new(window: &Window) -> Option<Self> {
        let device = crate::media::playback::SharedDevice::take()?;
        let size = window.inner_size();
        let size = [size.width, size.height];
        let handle = native_handle(window)?;
        Some(Self {
            presenter: crate::media::playback::Presenter::new(device, handle, size)?,
            interface: Vec::new(),
            area: 0,
            changed: Instant::now(),
            video: None,
        })
    }

    /// Gets everything ready for `present`. Returns whether anything looks different now.
    fn draw(
        &mut self,
        scene: &mut Scene,
        size: [u32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        pixels_per_point: f32,
        background: [u8; 4],
    ) -> Result<bool, String> {
        let area = size[0] as usize * size[1] as usize;
        let video = pieces.iter().find_map(|p| card_video(p, pixels_per_point));
        let id = |video: &Option<CardVideo>| video.as_ref().map(|(frame, ..)| frame.id);
        let is_other_picture = id(&self.video) != id(&video);
        scene.start_over |= self.area != area || self.video.is_some() != video.is_some();
        let mut region = scene.changes(&pieces, size, pixels_per_point, background);
        let shown = scene.shown.iter().filter(|d| !is_empty(d.area));
        if video.is_some() && shown.count() == 1 {
            // Only the video: there is nothing to draw, to keep or to blend.
            self.interface = Vec::new();
            self.area = 0;
            self.presenter.remove_overlay();
        } else if !is_empty(region) {
            if self.interface.is_empty() {
                scene.start_over = true;
                region = scene.window;
            }
            self.interface.resize(area, [0; 4]);
            self.area = area;
            self.changed = Instant::now();
            scene.draw(&mut self.interface, pieces, region, video.is_some());
            self.presenter.upload(size, &self.interface, region)?;
        } else if video.is_some() && self.changed.elapsed() > INTERFACE_REST {
            self.interface = Vec::new();
        }
        self.video = video;
        Ok(!is_empty(region) || is_other_picture)
    }

    /// Shows the next picture of the same video. The interface on it stays as it is. Returns false
    /// when it does not go into the place of the last one.
    fn next_picture(
        &mut self,
        size: [u32; 2],
        background: [u8; 4],
        frame: &VideoFrame,
    ) -> Result<bool, String> {
        let (Some(next), Some((shown, ..))) = (&frame.gpu, &mut self.video) else {
            return Ok(false);
        };
        if [next.width, next.height] != [shown.width, shown.height] {
            return Ok(false);
        }
        *shown = Arc::clone(next);
        if self.changed.elapsed() > INTERFACE_REST {
            self.interface = Vec::new();
        }
        self.present(size, background).map(|()| true)
    }

    /// What `present` shows, as red, green, blue.
    fn picture(&self, size: [u32; 2], background: [u8; 4]) -> Vec<u8> {
        let nothing = vec![[0; 4]; size[0] as usize * size[1] as usize];
        let interface = Some(&self.interface).filter(|i| !i.is_empty());
        let interface = interface.unwrap_or(&nothing);
        compose_screenshot_rgb(size, background, interface, self.video.as_ref())
    }

    fn present(&mut self, size: [u32; 2], background: [u8; 4]) -> Result<(), String> {
        let video = self.video.as_ref().map(|(f, to, seen)| (&**f, *to, *seen));
        let background = if video.is_some() {
            [0, 0, 0, 255]
        } else {
            background
        };
        self.presenter.present(size, background, video)
    }
}

/// The interface on a video that the processor draws. It rarely changes, while pictures of the
/// video come many times per second, and most of it is empty.
struct Layer {
    /// All of it, or only the rows that have anything on them.
    pixels: Vec<[u8; 4]>,
    rows: Vec<Row>,
    width: usize,
    is_packed: bool,
    /// When it last looked different.
    changed: Instant,
    /// What is where nothing else is.
    background: [u8; 4],
    video: CpuVideo,
}

/// Where a row of the layer lies in its memory, and the part of it that is not empty.
#[derive(Clone, Copy, Default)]
struct Row {
    start: usize,
    from: usize,
    to: usize,
}

/// A picture in memory, where it goes, and the part of that which is seen.
type CpuVideo = (VideoFrame, Area, Area);

impl Layer {
    fn new(video: CpuVideo) -> Self {
        Self {
            pixels: Vec::new(),
            rows: Vec::new(),
            width: 0,
            is_packed: false,
            changed: Instant::now(),
            background: [0; 4],
            video,
        }
    }

    /// Finds out what looks different in the window. While there is a video in it, `layer` takes
    /// the pieces. Without one they come back, and `scene` has to draw them.
    fn take(
        layer: &mut Option<Self>,
        scene: &mut Scene,
        size: [u32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        pixels_per_point: f32,
        background: [u8; 4],
    ) -> (Vec<egui::ClippedPrimitive>, Area) {
        let video = pieces.iter().find_map(|p| cpu_video(p, pixels_per_point));
        scene.start_over |= layer.is_some() != video.is_some();
        scene.is_below_layer = video.is_some();
        let Some(video) = video else {
            *layer = None;
            let changed = scene.changes(&pieces, size, pixels_per_point, background);
            return (pieces, changed);
        };
        let layer = layer.get_or_insert_with(|| Self::new(video.clone()));
        let changed = layer.draw(scene, size, pieces, pixels_per_point, background, video);
        (Vec::new(), changed)
    }

    /// Takes over a new interface. Returns the part of the window that looks different now.
    fn draw(
        &mut self,
        scene: &mut Scene,
        size: [u32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        pixels_per_point: f32,
        background: [u8; 4],
        video: CpuVideo,
    ) -> Area {
        let [width, height] = size.map(|side| side as usize);
        let (old, before, seen) = (&self.video.0, self.video.2, video.2);
        let is_same = old.id == video.0.id && self.video.1 == video.1 && before == seen;
        let picture = if is_same { NOTHING } else { join(before, seen) };
        self.video = video;
        self.background = background;
        let region = scene.changes(&pieces, size, pixels_per_point, background);
        if is_empty(region) {
            self.rest();
            return overlap(picture, scene.window);
        }
        if self.width != width || self.rows.len() != height {
            self.width = width;
            self.is_packed = false;
            self.pixels = vec![[0; 4]; width * height];
            self.rows = vec![Row::default(); height];
        } else {
            self.unpack();
        }
        scene.draw(&mut self.pixels, pieces, region, true);
        self.changed = Instant::now();
        let [_, top, _, bottom] = region.map(|v| v as usize);
        for (y, row) in self.rows.iter_mut().enumerate() {
            row.start = y * width;
            if (top..bottom).contains(&y) {
                let pixels = &self.pixels[row.start..row.start + width];
                let is_there = |pixel: &[u8; 4]| *pixel != [0; 4];
                row.from = pixels.iter().position(is_there).unwrap_or(width);
                row.to = pixels
                    .iter()
                    .rposition(is_there)
                    .map_or(row.from, |x| x + 1);
            }
        }
        overlap(join(region, picture), scene.window)
    }

    /// Goes on to the next picture. Returns the part of the window where it is.
    fn next_picture(&mut self, frame: &VideoFrame) -> Area {
        self.video.0 = frame.clone();
        self.rest();
        self.video.2
    }

    /// Keeps only the rows with something on them once it has not changed for a while.
    fn rest(&mut self) {
        if self.is_packed || self.changed.elapsed() < LAYER_REST {
            return;
        }
        let mut packed = Vec::new();
        for row in &mut self.rows {
            if row.from < row.to {
                let start = packed.len();
                packed.extend_from_slice(&self.pixels[row.start..row.start + self.width]);
                row.start = start;
            }
        }
        packed.shrink_to_fit();
        self.pixels = packed;
        self.is_packed = true;
    }

    fn unpack(&mut self) {
        if !std::mem::take(&mut self.is_packed) {
            return;
        }
        let packed = std::mem::take(&mut self.pixels);
        self.pixels = vec![[0; 4]; self.width * self.rows.len()];
        for (row, out) in self
            .rows
            .iter()
            .zip(self.pixels.chunks_exact_mut(self.width))
        {
            if row.from < row.to {
                out.copy_from_slice(&packed[row.start..row.start + self.width]);
            }
        }
    }

    /// Draws the video and what lies on it, but only inside of `region`. `out` is the window.
    fn compose(&self, out: &mut [[u8; 4]], region: Area) {
        let width = self.width;
        let (frame, to, seen) = &self.video;
        let seen = overlap(*seen, region);
        let around = [
            [region[0], region[1], region[2], seen[1]],
            [region[0], seen[3], region[2], region[3]],
            [region[0], seen[1], seen[0], seen[3]],
            [seen[2], seen[1], region[2], seen[3]],
        ];
        let around = if is_empty(seen) {
            &[region][..]
        } else {
            &around
        };
        for &area in around.iter().filter(|area| !is_empty(**area)) {
            fill(out, width, area, self.background);
        }
        video_layer::draw(out, width, *to, seen, frame);
        let [left, top, right, bottom] = region.map(|v| v.max(0) as usize);
        let rows = self.rows.iter().enumerate().skip(top);
        for (y, row) in rows.take(bottom.saturating_sub(top)) {
            let (from, to) = (row.from.max(left), row.to.min(right));
            if from < to {
                let above = &self.pixels[row.start + from..row.start + to];
                lay_over(&mut out[y * width + from..y * width + to], above);
            }
        }
    }
}

/// Puts `above`, whose colors are already multiplied with their opacity, on `below`.
fn lay_over(below: &mut [[u8; 4]], above: &[[u8; 4]]) {
    #[cfg(target_arch = "x86_64")]
    let (below, above) = {
        let (four_below, below) = below.as_chunks_mut::<4>();
        let (four_above, above) = above.as_chunks::<4>();
        for (below, above) in four_below.iter_mut().zip(four_above) {
            lay_four_over(below, above);
        }
        (below, above)
    };
    for (below, above) in below.iter_mut().zip(above) {
        for (below, color) in below.iter_mut().zip(above) {
            let rest = u16::from(*below) * u16::from(255 - above[3]) + 128;
            *below = color.saturating_add(((rest + (rest >> 8)) >> 8) as u8);
        }
    }
}

/// The same for four pixels at once, with what every 64-bit processor from Intel and AMD has.
#[cfg(target_arch = "x86_64")]
fn lay_four_over(below: &mut [[u8; 4]; 4], above: &[[u8; 4]; 4]) {
    use std::arch::x86_64::*;
    // SAFETY: both are 16 bytes long, and SSE2 is always there.
    unsafe {
        let (from, to) = (above.as_ptr().cast(), below.as_mut_ptr().cast());
        let above = _mm_loadu_si128(from);
        let zero = _mm_setzero_si128();
        if _mm_movemask_epi8(_mm_cmpeq_epi8(above, zero)) == 0xffff {
            return;
        }
        // 255 minus the opacity of every pixel, in all four of its bytes.
        let opacity = _mm_srli_epi32::<24>(above);
        let opacity = _mm_or_si128(opacity, _mm_slli_epi32::<8>(opacity));
        let opacity = _mm_or_si128(opacity, _mm_slli_epi32::<16>(opacity));
        let rest = _mm_xor_si128(opacity, _mm_set1_epi8(-1));
        let below = _mm_loadu_si128(to);
        let mix = |below, rest| {
            let mixed = _mm_add_epi16(_mm_mullo_epi16(below, rest), _mm_set1_epi16(128));
            _mm_srli_epi16::<8>(_mm_add_epi16(mixed, _mm_srli_epi16::<8>(mixed)))
        };
        let first = mix(
            _mm_unpacklo_epi8(below, zero),
            _mm_unpacklo_epi8(rest, zero),
        );
        let second = mix(
            _mm_unpackhi_epi8(below, zero),
            _mm_unpackhi_epi8(rest, zero),
        );
        let mixed = _mm_packus_epi16(first, second);
        _mm_storeu_si128(to, _mm_adds_epu8(above, mixed));
    }
}

fn cpu_video(piece: &egui::ClippedPrimitive, pixels_per_point: f32) -> Option<CpuVideo> {
    let (rect, frame) = video(&piece.primitive)?;
    let to = video_layer::to_pixels(rect, pixels_per_point);
    let clip = video_layer::to_pixels(piece.clip_rect, pixels_per_point);
    (frame.gpu.is_none()).then(|| (frame.clone(), to, overlap(to, clip)))
}

struct Runner {
    // Both must be released before the window, and the surface before its context.
    /// Draws the window on the graphics card. Only the player does.
    #[cfg(windows)]
    card: Option<Card>,
    #[cfg(windows)]
    card_lost: Option<Instant>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    buffer_context: Option<softbuffer::Context<Arc<Window>>>,
    input: Option<egui_winit::State>,
    window: Option<Arc<Window>>,
    ctx: Context,
    in_run: Arc<AtomicBool>,
    scene: Scene,
    /// What lies on a video that the processor draws.
    layer: Option<Layer>,
    /// The part that the last redraw changed.
    last_change: Area,
    app: Option<App>,
    viewport: egui::ViewportBuilder,
    smoke: Option<PathBuf>,
    selection: Option<StartupSelection>,
    due: Option<Instant>,
    /// When the next picture of the video comes. The interface does not have to run for it.
    picture_due: Option<Instant>,
    last_frame_start: Option<Instant>,
    frame_interval: Duration,
    needs_paint: bool,
    painted_size: Option<(u32, u32)>,
    painted_at: Option<Instant>,
    #[cfg(windows)]
    vsync: VsyncPacer,
    #[cfg(windows)]
    damage_tracked: bool,
    /// When we last looked whether other windows cover this one, and what we saw.
    #[cfg(windows)]
    cover: Option<(Instant, bool)>,
    #[cfg(windows)]
    full_screen: bool,
    #[cfg(target_os = "linux")]
    drag_after_restore: bool,
    /// What the X server says about other windows on top.
    #[cfg(target_os = "linux")]
    obscured: bool,
    events: Vec<egui::Event>,
    close_requested: bool,
    error: Option<String>,
    paint_ms: Vec<f64>,
}
fn frame_interval_from_mhz(mhz: Option<u32>) -> Duration {
    let mhz = mhz.unwrap_or(60_000).clamp(30_000, 240_000);
    Duration::from_nanos(1_000_000_000_000 / u64::from(mhz))
}
fn monitor_frame_interval(window: &Window) -> Duration {
    frame_interval_from_mhz(
        window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz()),
    )
}
/// What the buffer of the window shows, to find out which part of it has to be drawn again.
struct Scene {
    painter: EguiSoftwareRender,
    shown: Vec<Drawn>,
    window: Area,
    pixels_per_point: f32,
    background: [u8; 4],
    /// Nothing in the buffer can be kept.
    start_over: bool,
    textures_changed: bool,
    /// Another picture of a video is not a change. See `Layer`.
    is_below_layer: bool,
}
/// One piece of the interface, or a video picture.
#[derive(PartialEq)]
struct Drawn {
    /// Where it is cut off and what it is painted with.
    hash: u64,
    area: Area,
    /// The interface can be one single piece, of which only a small part changes.
    parts: Vec<Part>,
}
/// Two triangles, which are mostly one letter or one rectangle.
#[derive(Clone, Copy, PartialEq)]
struct Part {
    hash: u64,
    area: [i16; 4],
}
const NOTHING: Area = [0; 4];
fn join(a: Area, b: Area) -> Area {
    if is_empty(a) {
        return b;
    }
    if is_empty(b) {
        return a;
    }
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}
fn covers(outer: Area, inner: Area) -> bool {
    overlap(outer, inner) == inner
}
fn video(primitive: &egui::epaint::Primitive) -> Option<(egui::Rect, &VideoFrame)> {
    match primitive {
        egui::epaint::Primitive::Callback(c) => Some((c.rect, c.callback.downcast_ref()?)),
        egui::epaint::Primitive::Mesh(_) => None,
    }
}
/// The renderer goes this many pixels past the end of a clip rectangle.
const CLIP_EXTRA: f32 = 1.5;
/// The pixels that the renderer keeps to for this clip rectangle.
fn clip_area(clip: egui::Rect, pixels_per_point: f32) -> Area {
    let near = |v: f32| (v * pixels_per_point + 0.5).clamp(0., 1e6) as i32;
    let far = |v: f32| (v * pixels_per_point + CLIP_EXTRA + 0.5).clamp(0., 1e6) as i32;
    [
        near(clip.min.x),
        near(clip.min.y),
        far(clip.max.x),
        far(clip.max.y),
    ]
}
/// Makes the renderer keep to `region` as well.
fn clip_to(clip: &mut egui::Rect, region: Area, pixels_per_point: f32) {
    let near = |v: i32| v as f32 / pixels_per_point;
    let far = |v: i32| (v as f32 - CLIP_EXTRA - 0.25) / pixels_per_point;
    clip.min = clip.min.max(egui::pos2(near(region[0]), near(region[1])));
    clip.max = clip.max.min(egui::pos2(far(region[2]), far(region[3])));
}
/// Where two lists of parts, painted in this order, look different.
fn difference(old: &[Part], new: &[Part]) -> Area {
    let wide = |part: &Part| part.area.map(i32::from);
    if old.len() == new.len() {
        let pairs = old.iter().zip(new).filter(|(a, b)| a != b);
        return pairs.fold(NOTHING, |all, (a, b)| join(all, join(wide(a), wide(b))));
    }
    let [old, new] = without_same_ends(old, new);
    let parts = old.iter().chain(new);
    parts.fold(NOTHING, |all, part| join(all, wide(part)))
}
/// Something came or went: everything before and after it is still the same.
fn without_same_ends<'a, T: PartialEq>(old: &'a [T], new: &'a [T]) -> [&'a [T]; 2] {
    let same = |(a, b): &(&T, &T)| a == b;
    let before = old.iter().zip(new).take_while(same).count();
    let rest = old.len().min(new.len()) - before;
    let ends = old.iter().rev().zip(new.iter().rev());
    let after = ends.take(rest).take_while(same).count();
    [
        &old[before..old.len() - after],
        &new[before..new.len() - after],
    ]
}
const HASH_OFFSET: u64 = 0xcbf29ce484222325;
fn add_to(hash: u64, value: u64) -> u64 {
    let hash = (hash ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash ^ hash >> 32
}
fn describe(piece: &egui::ClippedPrimitive, pixels_per_point: f32, sees_pictures: bool) -> Drawn {
    let mut hash = HASH_OFFSET;
    let mut mix = |v: u64| hash = add_to(hash, v);
    let pair = |a: f32, b: f32| u64::from(a.to_bits()) | (u64::from(b.to_bits()) << 32);
    let mut parts = Vec::new();
    let clip = piece.clip_rect;
    mix(pair(clip.min.x, clip.min.y));
    mix(pair(clip.max.x, clip.max.y));
    let area = match &piece.primitive {
        egui::epaint::Primitive::Mesh(mesh) => {
            mix(match mesh.texture_id {
                egui::TextureId::Managed(id) => id,
                egui::TextureId::User(id) => id ^ 0x9e3779b97f4a7c15,
            });
            let clip = clip_area(clip, pixels_per_point);
            let mut whole = NOTHING;
            parts.reserve_exact(mesh.indices.len().div_ceil(6));
            for corners in mesh.indices.chunks(6) {
                let mut bounds = egui::Rect::NOTHING;
                let mut hash = HASH_OFFSET;
                for v in corners
                    .iter()
                    .filter_map(|i| mesh.vertices.get(*i as usize))
                {
                    bounds.extend_with(v.pos);
                    hash = add_to(hash, pair(v.pos.x, v.pos.y));
                    hash = add_to(hash, pair(v.uv.x, v.uv.y));
                    let color = u32::from_le_bytes(v.color.to_array());
                    hash = add_to(hash, u64::from(color));
                }
                let [l, t, r, b] = video_layer::to_pixels(bounds, pixels_per_point);
                let area = overlap([l - 1, t - 1, r + 1, b + 1], clip);
                // What nobody sees does not have to be drawn again.
                let area = if is_empty(area) { NOTHING } else { area };
                let hash = if is_empty(area) { 0 } else { hash };
                whole = join(whole, area);
                parts.push(Part {
                    hash,
                    area: area.map(|v| v.clamp(0, i32::from(i16::MAX)) as i16),
                });
            }
            whole
        }
        callback => match video(callback) {
            Some((rect, frame)) => {
                mix(pair(rect.min.x, rect.min.y));
                mix(pair(rect.max.x, rect.max.y));
                // The interface stays as it is when the graphics card has another picture below it.
                if frame.gpu.is_none() && sees_pictures {
                    mix(frame.id);
                    mix(Arc::as_ptr(&frame.pixels) as u64);
                }
                overlap(
                    video_layer::to_pixels(rect, pixels_per_point),
                    video_layer::to_pixels(clip, pixels_per_point),
                )
            }
            None => NOTHING,
        },
    };
    Drawn { hash, area, parts }
}
#[cfg(windows)]
fn card_video(piece: &egui::ClippedPrimitive, pixels_per_point: f32) -> Option<CardVideo> {
    let (rect, frame) = video(&piece.primitive)?;
    let gpu = Arc::clone(frame.gpu.as_ref()?);
    let to = video_layer::to_pixels(rect, pixels_per_point);
    let clip = video_layer::to_pixels(piece.clip_rect, pixels_per_point);
    Some((gpu, to, overlap(to, clip)))
}
fn fill(pixels: &mut [[u8; 4]], width: usize, area: Area, color: [u8; 4]) {
    let [l, t, r, b] = area.map(|v| v.max(0) as usize);
    for y in t..b {
        pixels[y * width + l..y * width + r.max(l)].fill(color);
    }
}
impl Scene {
    fn new() -> Self {
        Self {
            // Direct rendering avoids per-frame multi-MB cached primitive allocations and
            // triple-pass full-screen alpha blending during scrolling and animations.
            painter: EguiSoftwareRender::new(ColorFieldOrder::Bgra).with_caching(false),
            shown: Vec::new(),
            window: NOTHING,
            pixels_per_point: 1.,
            background: [0; 4],
            start_over: true,
            textures_changed: false,
            is_below_layer: false,
        }
    }
    /// Takes in new textures and forgets old ones, without drawing anything.
    fn textures(&mut self, delta: &egui::TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        self.textures_changed |= !delta.set.is_empty();
        let nowhere = &mut [[0; 4]];
        self.painter
            .render(&mut BufferMutRef::new(nowhere, 1, 1), &[], delta, 1.);
    }
    /// Which part of the window looks different from what was drawn last. `draw` has to follow.
    fn changes(
        &mut self,
        pieces: &[egui::ClippedPrimitive],
        size: [u32; 2],
        pixels_per_point: f32,
        background: [u8; 4],
    ) -> Area {
        let window = [0, 0, size[0] as i32, size[1] as i32];
        self.start_over |= self.window != window
            || self.pixels_per_point != pixels_per_point
            || self.background != background;
        self.window = window;
        self.pixels_per_point = pixels_per_point;
        self.background = background;
        let new: Vec<Drawn> = pieces
            .iter()
            .map(|p| describe(p, pixels_per_point, !self.is_below_layer))
            .collect();
        let old = std::mem::replace(&mut self.shown, new);
        if std::mem::take(&mut self.textures_changed) || self.start_over {
            return window;
        }
        let new = &self.shown;
        let changed = if old.len() == new.len() {
            (old.iter().zip(new)).fold(NOTHING, |all, (a, b)| {
                let changed = if a.hash == b.hash {
                    difference(&a.parts, &b.parts)
                } else {
                    join(a.area, b.area)
                };
                join(all, changed)
            })
        } else {
            let [old, new] = without_same_ends(&old, new);
            let pieces = old.iter().chain(new);
            pieces.fold(NOTHING, |all, d| join(all, d.area))
        };
        overlap(changed, window)
    }
    /// Draws `region` again and leaves every other pixel alone. `pieces` are the ones that
    /// `changes` has seen. What has nothing on it is left see-through when it is drawn `over_video`.
    fn draw(
        &mut self,
        pixels: &mut [[u8; 4]],
        pieces: Vec<egui::ClippedPrimitive>,
        region: Area,
        over_video: bool,
    ) {
        let [_, _, w, h] = self.window;
        let (width, height) = (w as usize, h as usize);
        let pixels_per_point = self.pixels_per_point;
        // What a video picture hides does not have to be drawn.
        let first = pieces.iter().zip(&self.shown).rposition(|(p, d)| {
            let video = video(&p.primitive).filter(|(_, frame)| frame.gpu.is_none());
            video.is_some() && covers(d.area, region)
        });
        if over_video {
            fill(pixels, width, overlap(region, self.window), [0; 4]);
        } else if first.is_none() {
            let edges = [
                [0, 0, w, 2],
                [0, h - 2, w, h],
                [0, 0, 2, h],
                [w - 2, 0, w, h],
            ];
            let areas = if self.start_over {
                &[self.window][..]
            } else {
                &edges
            };
            for &area in areas {
                fill(pixels, width, overlap(area, region), self.background);
            }
        }
        self.start_over = false;
        let mut batch = Vec::with_capacity(pieces.len());
        let mut flush = |batch: &mut Vec<egui::ClippedPrimitive>, pixels: &mut [[u8; 4]]| {
            if !batch.is_empty() {
                self.painter.render(
                    &mut BufferMutRef::new(pixels, width, height),
                    batch,
                    &egui::TexturesDelta::default(),
                    pixels_per_point,
                );
                batch.clear();
            }
        };
        let pieces = pieces.into_iter().zip(&self.shown);
        for (mut piece, drawn) in pieces.skip(first.unwrap_or(0)) {
            if is_empty(overlap(drawn.area, region)) {
                continue;
            }
            if let Some((rect, frame)) = video(&piece.primitive) {
                flush(&mut batch, pixels);
                let seen = overlap(drawn.area, region);
                if over_video || frame.gpu.is_some() {
                    // The graphics card puts it there, or `Layer` does.
                    fill(pixels, width, seen, [0; 4]);
                } else {
                    let to = video_layer::to_pixels(rect, pixels_per_point);
                    video_layer::draw(pixels, width, to, seen, frame);
                }
            } else {
                if region != self.window {
                    clip_to(&mut piece.clip_rect, region, pixels_per_point);
                }
                batch.push(piece);
            }
        }
        flush(&mut batch, pixels);
    }
}
fn next_due(
    requested: Instant,
    last_frame_start: Option<Instant>,
    frame_interval: Duration,
    existing: Option<Instant>,
) -> Instant {
    let earliest =
        last_frame_start.map_or(requested, |start| requested.max(start + frame_interval));
    existing.map_or(earliest, |old| old.min(earliest))
}
impl Runner {
    fn schedule(&mut self, when: Instant) {
        self.needs_paint = true;
        self.due = Some(next_due(
            when,
            self.last_frame_start,
            self.frame_interval,
            self.due,
        ));
    }
    /// When to draw a change while a video plays: together with its next picture, instead of
    /// drawing everything twice. That can take too long for a video with few pictures.
    fn with_next_picture(&self) -> Option<Instant> {
        let latest = self.last_frame_start? + MOUSE_PAUSE;
        self.picture_due.map(|picture| picture.min(latest))
    }
    /// Runs the app again together with the next picture of the screen.
    fn schedule_refresh(&mut self) {
        #[cfg(windows)]
        {
            self.needs_paint = true;
            self.vsync.arm();
            // That signal may never come: the screen can be off or locked.
            let late = Instant::now() + self.frame_interval * 3;
            self.due = Some(self.due.map_or(late, |due| due.min(late)));
        }
        #[cfg(not(windows))]
        self.schedule(Instant::now());
    }
    /// Whether other windows hide this one completely.
    fn is_covered(&mut self) -> bool {
        #[cfg(windows)]
        {
            let known = self.cover.filter(|(at, _)| at.elapsed() < COVER_CHECK);
            let (at, covered) = known.unwrap_or_else(|| {
                let window = self.window.as_ref().and_then(|w| native_handle(w));
                (Instant::now(), window.is_some_and(is_covered))
            });
            self.cover = Some((at, covered));
            covered
        }
        #[cfg(target_os = "linux")]
        {
            self.obscured
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        false
    }
    fn paint_if_due(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        let is_due = |when: Option<Instant>| when.is_some_and(|when| when <= now);
        let painted = if is_due(self.due) {
            self.paint(el, false)
        } else if is_due(self.picture_due) {
            self.next_picture(el)
        } else {
            return;
        };
        if let Err(e) = painted {
            self.error = Some(e);
            el.exit();
        }
    }
    /// Shows the next picture of the video below the interface that is already there. This takes a
    /// small part of the work of a `paint`, which is only for when anything else changes.
    fn next_picture(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        self.picture_due = None;
        let started = Instant::now();
        let window = &self.window.clone().unwrap();
        let size = window.inner_size();
        let is_ready = self.painted_size == Some((size.width, size.height))
            && !self.close_requested
            && window.is_minimized() != Some(true)
            && !self.is_covered();
        let app = self.app.as_mut().filter(|_| is_ready);
        if let Some(next) = app.and_then(App::player_next_picture) {
            let Some(frame) = next.frame else {
                self.picture_due = Some(next.next);
                return Ok(());
            };
            self.last_frame_start = Some(started);
            if self.show_picture(window, size.into(), &frame)? {
                self.painted_at = Some(started);
                self.picture_due = Some(next.next.max(started + self.frame_interval));
                if self.smoke.is_some() {
                    self.paint_ms.push(started.elapsed().as_secs_f64() * 1000.);
                }
                return Ok(());
            }
        }
        self.needs_paint = true;
        self.paint(el, false)
    }
    /// Returns false when that is not possible without the interface.
    fn show_picture(
        &mut self,
        window: &Arc<Window>,
        size: [u32; 2],
        frame: &VideoFrame,
    ) -> Result<bool, String> {
        #[cfg(windows)]
        let background = self.background();
        #[cfg(windows)]
        if let Some(card) = &mut self.card {
            return match card.next_picture(size, background, frame) {
                Ok(shown) => Ok(shown),
                Err(_) => self.replace_card(window).map(|()| true),
            };
        }
        #[cfg(not(windows))]
        let _ = window;
        let Some(layer) = &mut self.layer else {
            return Ok(false);
        };
        let changed = layer.next_picture(frame);
        let Some(size) = NonZeroU32::new(size[0]).zip(NonZeroU32::new(size[1])) else {
            return Ok(false);
        };
        self.put_on_surface(size.into(), Vec::new(), changed, false, false)?;
        Ok(true)
    }
    fn background(&self) -> [u8; 4] {
        if self.app.as_ref().is_some_and(|a| a.settings.dark_mode) {
            [20, 20, 20, 255]
        } else {
            // BGRA of warm brownish Mondstadt parchment background #ECE6DA
            [0xDA, 0xE6, 0xEC, 0xFF]
        }
    }
    fn paint(&mut self, el: &ActiveEventLoop, exposed: bool) -> Result<(), String> {
        let started = Instant::now();
        let window = &self.window.clone().unwrap();
        #[cfg(target_os = "linux")]
        if self.drag_after_restore && !window.is_maximized() {
            self.drag_after_restore = false;
            if self.ctx.input(|i| i.pointer.primary_down()) {
                let _ = window.drag_window();
                self.events.push(egui::Event::PointerButton {
                    pos: self
                        .ctx
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or_default(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                self.ctx.request_repaint();
            }
        }
        let size = window.inner_size();
        let sides = [size.width, size.height].map(NonZeroU32::new);
        let [Some(width), Some(height)] = sides else {
            return Ok(());
        };
        let minimized = window.is_minimized() == Some(true);
        if !self.needs_paint && minimized {
            return Ok(());
        }
        if !self.needs_paint && self.painted_size == Some((size.width, size.height)) {
            #[cfg(windows)]
            let background = self.background();
            #[cfg(windows)]
            if let Some(card) = &mut self.card {
                if card.present([size.width, size.height], background).is_err() {
                    self.replace_card(window)?;
                }
                return Ok(());
            }
            if let Some(surface) = self.surface.as_mut() {
                let buffer = surface.buffer_mut().map_err(|e| e.to_string())?;
                // Windows and X11 retain the previous pixels. An expose/move can
                // present them directly without rebuilding or rasterizing the UI.
                if buffer.age() == 1 {
                    #[cfg(windows)]
                    {
                        let damage = if self.damage_tracked {
                            take_damage(size.width, size.height)
                        } else {
                            Some(softbuffer::Rect {
                                x: 0,
                                y: 0,
                                width,
                                height,
                            })
                        };
                        buffer
                            .present_with_damage(damage.as_slice())
                            .map_err(|e| e.to_string())?;
                    }
                    #[cfg(not(windows))]
                    buffer.present().map_err(|e| e.to_string())?;
                    return Ok(());
                }
            }
        }
        self.needs_paint = false;
        self.due = None;
        self.picture_due = None;
        self.last_frame_start = Some(started);
        let input = self.input.as_mut().unwrap();
        let mut raw = input.take_egui_input(window);
        raw.predicted_dt = self.frame_interval.as_secs_f32();
        let info = raw.viewports.entry(ViewportId::ROOT).or_default();
        egui_winit::update_viewport_info(info, &self.ctx, window, false);
        if self.close_requested {
            info.events.push(egui::ViewportEvent::Close);
        }
        raw.events.append(&mut self.events);
        // Keep wheel scrolling crisp, instant, and blur-free (no viscous exponential tail).
        raw.events = instant_wheel_events(std::mem::take(&mut raw.events), &self.ctx);
        self.in_run.store(true, Ordering::Release);
        let prev_zoom = self.app.as_ref().unwrap().effective_zoom;
        let mut out = self
            .ctx
            .run(raw, |ctx| self.app.as_mut().unwrap().update_ui(ctx));
        let new_zoom = self.app.as_ref().unwrap().effective_zoom;
        let zoom_changed = (new_zoom - prev_zoom).abs() > 0.005;
        if zoom_changed {
            let new_ppp = (window.scale_factor() as f32 * new_zoom).max(0.1);
            let mut fresh = input.take_egui_input(window);
            fresh.events.clear();
            fresh.predicted_dt = self.frame_interval.as_secs_f32();
            fresh.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(size.width as f32 / new_ppp, size.height as f32 / new_ppp),
            ));
            let info = fresh.viewports.entry(ViewportId::ROOT).or_default();
            egui_winit::update_viewport_info(info, &self.ctx, window, false);
            let second = self
                .ctx
                .run(fresh, |ctx| self.app.as_mut().unwrap().update_ui(ctx));
            out.textures_delta.append(second.textures_delta);
            out.shapes = second.shapes;
            out.pixels_per_point = second.pixels_per_point;
            out.platform_output = second.platform_output;
            // What the first pass asked for still has to happen.
            for (id, mut new) in second.viewport_output {
                if let Some(old) = out.viewport_output.remove(&id) {
                    new.commands.splice(0..0, old.commands);
                    new.repaint_delay = new.repaint_delay.min(old.repaint_delay);
                }
                out.viewport_output.insert(id, new);
            }
        }
        self.in_run.store(false, Ordering::Release);
        input.handle_platform_output(window, out.platform_output);
        let mut actions = Vec::new();
        let mut close = self.close_requested;
        let mut repaint_delay = Duration::MAX;
        let mut told_window = false;
        if let Some(v) = out.viewport_output.get(&ViewportId::ROOT) {
            repaint_delay = v.repaint_delay;
            let mut info = egui::ViewportInfo::default();
            for command in &v.commands {
                match command {
                    egui::ViewportCommand::Close => close = true,
                    egui::ViewportCommand::CancelClose => close = false,
                    _ => {}
                }
            }
            let commands = v.commands.clone();
            told_window = !commands.is_empty();
            #[cfg(target_os = "linux")]
            let commands = {
                let mut commands = commands;
                if window.is_maximized()
                    && commands
                        .iter()
                        .any(|c| matches!(c, egui::ViewportCommand::StartDrag))
                {
                    // Xfce does not restore borderless maximized windows on move.
                    // Wait for the window manager's restore before starting its move.
                    commands.retain(|c| !matches!(c, egui::ViewportCommand::StartDrag));
                    window.set_maximized(false);
                    self.drag_after_restore = true;
                    repaint_delay = repaint_delay.min(Duration::from_millis(30));
                }
                commands
            };
            #[cfg(target_os = "linux")]
            let native_drag = commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::StartDrag));
            egui_winit::process_viewport_commands(
                &self.ctx,
                &mut info,
                commands,
                window,
                &mut actions,
            );
            #[cfg(target_os = "linux")]
            if native_drag {
                // The window manager consumes mouse-up during a native move.
                // Release only the UI's press so the next drag is a new gesture.
                self.events.push(egui::Event::PointerButton {
                    pos: self
                        .ctx
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or_default(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                repaint_delay = Duration::ZERO;
            }
        }
        self.close_requested = false;
        if close {
            // A busy disk can take seconds to save. Nobody has to look at a dead window until then.
            window.set_visible(false);
            crate::instance::close();
            self.app.as_mut().unwrap().leave();
            el.exit();
            return Ok(());
        }
        #[cfg(windows)]
        self.follow_full_screen(window);
        // Nobody would see it, or a command above has just changed the size, which leads straight
        // to the next redraw.
        let too_early = !minimized && told_window && window.inner_size() != size;
        let covered = !minimized
            && actions.is_empty()
            && self
                .painted_at
                .is_some_and(|at| at.elapsed() < COVERED_REFRESH)
            && self.is_covered();
        let picture_due = self.app.as_ref().and_then(App::player_picture_due);
        if minimized || covered || too_early {
            self.scene.textures(&out.textures_delta);
            if let Some(due) = picture_due {
                repaint_delay = repaint_delay.min(due.saturating_duration_since(started));
            }
            if too_early {
                self.schedule(started);
            } else if repaint_delay < Duration::MAX {
                self.schedule(started + repaint_delay.max(HIDDEN_PAUSE));
            }
            if let Some(at) = self.painted_at.filter(|_| covered) {
                self.schedule(at + COVERED_REFRESH);
            }
            return Ok(());
        }
        self.painted_at = Some(started);
        self.picture_due = picture_due.map(|due| due.max(started + self.frame_interval));
        let background = self.background();
        let free = std::mem::take(&mut out.textures_delta.free);
        self.scene.textures(&out.textures_delta);
        let pieces = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let is_picture = |a: &_| matches!(a, egui_winit::ActionRequested::Screenshot(_));
        let shot = actions.iter().any(is_picture);
        #[cfg(windows)]
        let rgb = if self.card.is_some() {
            let shown = self.show_on_card(
                [width, height],
                pieces,
                out.pixels_per_point,
                background,
                exposed,
                shot,
            );
            match shown {
                Ok(rgb) => rgb,
                Err(_) => {
                    self.replace_card(window)?;
                    None
                }
            }
        } else {
            self.show_on_surface(
                [width, height],
                pieces,
                out.pixels_per_point,
                background,
                exposed,
                shot,
            )?
        };
        #[cfg(not(windows))]
        let rgb = self.show_on_surface(
            [width, height],
            pieces,
            out.pixels_per_point,
            background,
            exposed,
            shot,
        )?;
        if let Some(rgb) = rgb {
            let size = [size.width as usize, size.height as usize];
            let image = Arc::new(egui::ColorImage::from_rgb(size, &rgb));
            for action in actions {
                if let egui_winit::ActionRequested::Screenshot(user_data) = action {
                    self.events.push(egui::Event::Screenshot {
                        viewport_id: ViewportId::ROOT,
                        user_data,
                        image: Arc::clone(&image),
                    });
                }
            }
            repaint_delay = Duration::ZERO;
        }
        self.scene.textures(&egui::TexturesDelta {
            set: Vec::new(),
            free,
        });
        if repaint_delay == Duration::ZERO {
            match self.with_next_picture() {
                Some(soon) => self.schedule(soon),
                None => self.schedule_refresh(),
            }
        } else if repaint_delay < Duration::MAX {
            self.schedule(Instant::now() + repaint_delay);
        }
        if self.smoke.is_some() {
            self.paint_ms.push(started.elapsed().as_secs_f64() * 1000.);
        }
        Ok(())
    }
    /// Shows the interface, and a video in it. Returns the window as red, green, blue for a `shot`.
    fn show_on_surface(
        &mut self,
        size: [NonZeroU32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        pixels_per_point: f32,
        background: [u8; 4],
        exposed: bool,
        shot: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let (pieces, changed) = Layer::take(
            &mut self.layer,
            &mut self.scene,
            size.map(NonZeroU32::get),
            pieces,
            pixels_per_point,
            background,
        );
        self.put_on_surface(size, pieces, changed, exposed, shot)
    }
    /// Draws what has `changed`: the `layer` with its video when there is one, or else `pieces`.
    fn put_on_surface(
        &mut self,
        size: [NonZeroU32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        changed: Area,
        exposed: bool,
        shot: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let [width, height] = size.map(NonZeroU32::get);
        if is_empty(changed) && !exposed && !shot {
            return Ok(None);
        }
        let surface = self.surface.as_mut().unwrap();
        if self.painted_size != Some((width, height)) {
            surface
                .resize(size[0], size[1])
                .map_err(|e| e.to_string())?;
        }
        let mut buffer = surface.buffer_mut().map_err(|e| e.to_string())?;
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "Window dimensions overflow".to_owned())?;
        if buffer.len() < expected {
            return Err("Surface buffer smaller than window dimensions".to_owned());
        }
        // The buffer may hold an older picture than the one on the screen.
        let region = match buffer.age() {
            1 => changed,
            2 => join(changed, self.last_change),
            _ => {
                self.scene.start_over |= self.layer.is_none();
                self.scene.window
            }
        };
        self.last_change = changed;
        let pixels: &mut [[u8; 4]] = &mut bytemuck::cast_slice_mut(&mut buffer)[..expected];
        if let Some(layer) = self.layer.as_ref().filter(|_| !is_empty(region)) {
            layer.compose(pixels, region);
        } else if !is_empty(region) {
            self.scene.draw(pixels, pieces, region, false);
        }
        let rgb = shot.then(|| pixels.iter().flat_map(|p| [p[2], p[1], p[0]]).collect());
        #[cfg(windows)]
        let region = if self.damage_tracked {
            let exposed = PAINT_DAMAGE.with(std::cell::Cell::take);
            overlap(join(region, exposed.unwrap_or(NOTHING)), self.scene.window)
        } else if exposed {
            self.scene.window
        } else {
            region
        };
        #[cfg(not(windows))]
        let region = if exposed { self.scene.window } else { region };
        if let Some(damage) = clipped_damage(region, width, height) {
            buffer
                .present_with_damage(&[damage])
                .map_err(|e| e.to_string())?;
        }
        self.painted_size = Some((width, height));
        Ok(rgb)
    }
}

/// egui eases every notched wheel step over ~0.1–0.3 s, which on a CPU renderer means
/// several full-window redraws per notch and a scroll that lands late. egui applies
/// small point deltas (< 8 pt) at once, so each notch is passed on as small steps that
/// all arrive in this same frame. Ctrl/Cmd+wheel (zoom) is left untouched.
fn instant_wheel_events(events: Vec<egui::Event>, ctx: &egui::Context) -> Vec<egui::Event> {
    const STEP: f32 = 7.5;
    let line = ctx.options(|o| o.input_options.line_scroll_speed);
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        let egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            modifiers,
        } = ev
        else {
            out.push(ev);
            continue;
        };
        if modifiers.ctrl || modifiers.command {
            out.push(ev);
            continue;
        }
        let points = delta * 1.45 * line;
        let steps = (points.length() / STEP).ceil().clamp(1., 400.);
        let each = points / steps;
        for _ in 0..steps as usize {
            out.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: each,
                modifiers,
            });
        }
    }
    out
}

#[cfg(windows)]
thread_local! {
    static PAINT_DAMAGE: std::cell::Cell<Option<Area>> = const { std::cell::Cell::new(None) };
    static TICKER: std::cell::RefCell<Option<winit::event_loop::EventLoopProxy<Wake>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
impl Runner {
    /// The same on the graphics card. After an error everything on it is lost.
    fn show_on_card(
        &mut self,
        size: [NonZeroU32; 2],
        pieces: Vec<egui::ClippedPrimitive>,
        pixels_per_point: f32,
        background: [u8; 4],
        exposed: bool,
        shot: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let size = size.map(NonZeroU32::get);
        let card = self.card.as_mut().ok_or("No graphics card")?;
        let is_resized = self.painted_size != Some((size[0], size[1]));
        self.scene.start_over |= shot;
        if card.draw(&mut self.scene, size, pieces, pixels_per_point, background)?
            || exposed
            || is_resized
        {
            card.present(size, background)?;
        }
        self.painted_size = Some((size[0], size[1]));
        Ok(shot.then(|| card.picture(size, background)))
    }

    /// The graphics card was reset or got another driver, so everything on it is gone. The player
    /// notices that it has another device and opens the video again at the same place.
    fn replace_card(&mut self, window: &Arc<Window>) -> Result<(), String> {
        // A window can only have one at a time.
        self.card = None;
        let last = self.card_lost.replace(Instant::now());
        if last.is_none_or(|last| last.elapsed() > Duration::from_secs(10)) {
            for wait in [0, 100, 400] {
                std::thread::sleep(Duration::from_millis(wait));
                self.card = Card::new(window);
                if self.card.is_some() {
                    break;
                }
            }
        }
        let device = self.card.as_ref().map(|card| card.presenter.device());
        video_layer::set_d3d11_device(&self.ctx, device);
        if self.card.is_none() && self.surface.is_none() {
            let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
            let surface = softbuffer::Surface::new(&context, window.clone());
            self.surface = Some(surface.map_err(|e| e.to_string())?);
            self.buffer_context = Some(context);
        }
        self.painted_size = None;
        self.scene.start_over = true;
        self.schedule(Instant::now());
        Ok(())
    }

    /// Windows rounds the corners of the window, but a video on the full screen needs them all.
    fn follow_full_screen(&mut self, window: &Window) {
        let full_screen = window.fullscreen().is_some();
        if std::mem::replace(&mut self.full_screen, full_screen) != full_screen
            && let Some(window) = native_handle(window)
        {
            round_corners(window, !full_screen);
        }
    }
}

#[cfg(windows)]
fn compose_screenshot_rgb(
    size: [u32; 2],
    background: [u8; 4],
    ui: &[[u8; 4]],
    video: Option<&CardVideo>,
) -> Vec<u8> {
    let (w, h) = (size[0] as usize, size[1] as usize);
    let mut base = vec![background; w * h];
    if let Some((frame, dst, clip)) = video
        && let Some(bgra) = frame.snapshot_bgra()
    {
        let tmp = VideoFrame {
            id: 0,
            width: frame.width,
            height: frame.height,
            pixels: Arc::new(bgra),
            gpu: None,
        };
        base.fill([0, 0, 0, 255]);
        video_layer::draw(&mut base, w, *dst, *clip, &tmp);
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for (bg, fg) in base.iter().zip(ui.iter().take(w * h)) {
        let inv = 255 - u16::from(fg[3]);
        let blend = |f: u8, b: u8| f.saturating_add(((u16::from(b) * inv + 127) / 255) as u8);
        rgb.push(blend(fg[2], bg[2]));
        rgb.push(blend(fg[1], bg[1]));
        rgb.push(blend(fg[0], bg[0]));
    }
    rgb
}

#[cfg(windows)]
fn native_handle(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get() as _),
        _ => None,
    }
}

#[cfg(windows)]
fn round_corners(window: windows_sys::Win32::Foundation::HWND, round: bool) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let preference = if round {
        DWMWCP_ROUND
    } else {
        DWMWCP_DONOTROUND
    };
    // Our own window; DWM copies the value.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&preference as *const i32).cast(),
            std::mem::size_of_val(&preference) as u32,
        );
    }
}

/// Whether one window in front hides all of this one, or it is on another virtual desktop. Any
/// doubt counts as visible.
#[cfg(windows)]
fn is_covered(window: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::GetWindowRgnBox,
        },
        UI::WindowsAndMessaging::{
            GW_HWNDPREV, GWL_EXSTYLE, GetSystemMetrics, GetWindow, GetWindowLongPtrW, IsIconic,
            IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TRANSPARENT,
        },
    };
    const SEE_THROUGH: u32 = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
    // Only asks Windows about windows; a handle that is gone by now makes a call fail.
    unsafe {
        let cloaked = |w| {
            let mut value = 0_u32;
            let to = (&mut value as *mut u32).cast();
            DwmGetWindowAttribute(w, DWMWA_CLOAKED as u32, to, 4) == 0 && value != 0
        };
        let bounds = |w| {
            let mut r = RECT::default();
            let to = (&mut r as *mut RECT).cast();
            let size = std::mem::size_of::<RECT>() as u32;
            (DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS as u32, to, size) == 0)
                .then_some([r.left, r.top, r.right, r.bottom])
        };
        if cloaked(window) {
            return true;
        }
        let Some(own) = bounds(window) else {
            return false;
        };
        let (left, top) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        let screens = [
            left,
            top,
            left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let own = overlap(own, screens);
        if is_empty(own) {
            return false;
        }
        let mut above = window;
        for _ in 0..1000 {
            above = GetWindow(above, GW_HWNDPREV);
            if above.is_null() {
                return false;
            }
            if IsWindowVisible(above) != 0
                && IsIconic(above) == 0
                && GetWindowLongPtrW(above, GWL_EXSTYLE) as u32 & SEE_THROUGH == 0
                && bounds(above).is_some_and(|b| covers(b, own))
                && GetWindowRgnBox(above, &mut RECT::default()) == 0
                && !cloaked(above)
            {
                return true;
            }
        }
        false
    }
}

#[cfg(windows)]
unsafe extern "system" fn watch_window(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    w: usize,
    l: isize,
    id: usize,
    _data: usize,
) -> isize {
    const TICK: usize = 0x4152;
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::GetUpdateRect,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass},
            WindowsAndMessaging::{
                KillTimer, SetTimer, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE, WM_EXITMENULOOP,
                WM_EXITSIZEMOVE, WM_NCDESTROY, WM_PAINT, WM_TIMER,
            },
        },
    };
    // Capture before winit validates WM_PAINT, including paints it defers during
    // native move/resize loops. No app pointers or allocations retained.
    unsafe {
        if message == WM_PAINT {
            let mut r = RECT::default();
            if GetUpdateRect(hwnd, &mut r, 0) != 0 {
                PAINT_DAMAGE.with(|pending| {
                    pending.set(Some(merge_damage(
                        pending.get(),
                        [r.left, r.top, r.right, r.bottom],
                    )))
                });
            }
        } else if message == WM_ENTERSIZEMOVE || message == WM_ENTERMENULOOP {
            SetTimer(hwnd, TICK, 10, None);
        } else if message == WM_EXITSIZEMOVE || message == WM_EXITMENULOOP {
            KillTimer(hwnd, TICK);
        } else if message == WM_TIMER && w == TICK {
            TICKER.with_borrow(|ticker| {
                if let Some(ticker) = ticker {
                    let _ = ticker.send_event(Wake::Tick);
                }
            });
            return 0;
        } else if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(watch_window), id);
            PAINT_DAMAGE.with(|pending| pending.set(None));
        }
        DefSubclassProc(hwnd, message, w, l)
    }
}

#[cfg(windows)]
fn take_damage(width: u32, height: u32) -> Option<softbuffer::Rect> {
    PAINT_DAMAGE.with(|pending| clipped_damage(pending.take()?, width, height))
}

#[cfg(any(windows, test))]
fn merge_damage(previous: Option<[i32; 4]>, next: [i32; 4]) -> [i32; 4] {
    previous.map_or(next, |p| {
        [
            p[0].min(next[0]),
            p[1].min(next[1]),
            p[2].max(next[2]),
            p[3].max(next[3]),
        ]
    })
}

fn clipped_damage(rect: [i32; 4], width: u32, height: u32) -> Option<softbuffer::Rect> {
    let left = i64::from(rect[0]).clamp(0, i64::from(width));
    let top = i64::from(rect[1]).clamp(0, i64::from(height));
    let right = i64::from(rect[2]).clamp(left, i64::from(width));
    let bottom = i64::from(rect[3]).clamp(top, i64::from(height));
    Some(softbuffer::Rect {
        x: left as u32,
        y: top as u32,
        width: NonZeroU32::new((right - left) as u32)?,
        height: NonZeroU32::new((bottom - top) as u32)?,
    })
}

impl ApplicationHandler<Wake> for Runner {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let result = (|| -> Result<(), String> {
            let window = Arc::new(
                egui_winit::create_window(&self.ctx, el, &self.viewport)
                    .map_err(|e| e.to_string())?,
            );
            // The window has its own now, and this one is a whole megabyte.
            self.viewport.icon = None;
            self.frame_interval = monitor_frame_interval(&window);
            let hwnd = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get() as usize),
                _ => None,
            };
            #[cfg(windows)]
            if let Some(hwnd) = hwnd {
                // Fall back to the original full cached present if registration fails.
                self.damage_tracked = unsafe {
                    windows_sys::Win32::UI::Shell::SetWindowSubclass(
                        hwnd as _,
                        Some(watch_window),
                        0x414e5054,
                        0,
                    ) != 0
                };
                round_corners(hwnd as _, true);
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
                    LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW,
                    WM_SETICON,
                };
                unsafe {
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let res_id = std::ptr::without_provenance::<u16>(1);
                    let big = LoadImageW(
                        hinst,
                        res_id,
                        IMAGE_ICON,
                        GetSystemMetrics(SM_CXICON),
                        GetSystemMetrics(SM_CYICON),
                        LR_DEFAULTCOLOR | LR_SHARED,
                    );
                    if !big.is_null() {
                        SendMessageW(hwnd as _, WM_SETICON, ICON_BIG as usize, big as isize);
                    }
                    let small = LoadImageW(
                        hinst,
                        res_id,
                        IMAGE_ICON,
                        GetSystemMetrics(SM_CXSMICON),
                        GetSystemMetrics(SM_CYSMICON),
                        LR_DEFAULTCOLOR | LR_SHARED,
                    );
                    if !small.is_null() {
                        SendMessageW(hwnd as _, WM_SETICON, ICON_SMALL as usize, small as isize);
                    }
                }
            }
            let input = egui_winit::State::new(
                self.ctx.clone(),
                ViewportId::ROOT,
                &window,
                Some(window.scale_factor() as f32),
                None,
                None,
            );
            let mut app = App::initialize_core(
                &self.ctx,
                self.smoke.clone(),
                self.selection.is_none(),
                hwnd,
            );
            #[cfg(windows)]
            let is_on_card = {
                self.card = if crate::IS_PLAYER.load(Ordering::Relaxed) {
                    Card::new(&window)
                } else {
                    None
                };
                let device = self.card.as_ref().map(|card| card.presenter.device());
                video_layer::set_d3d11_device(&self.ctx, device);
                self.card.is_some()
            };
            #[cfg(not(windows))]
            let is_on_card = false;
            if !is_on_card {
                let context =
                    softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
                let surface = softbuffer::Surface::new(&context, window.clone());
                self.surface = Some(surface.map_err(|e| e.to_string())?);
                self.buffer_context = Some(context);
            }
            if let Some(dir) = &self.smoke {
                let info = if is_on_card {
                    r#"{"adapter":"D3D11 VideoProcessor","backend":"D3D11 zero-copy","type":"Hardware"}"#
                } else {
                    r#"{"adapter":"Native pixel buffer","backend":"CPU rasterizer","type":"Cpu"}"#
                };
                let _ = std::fs::write(dir.join("graphics.json"), info);
            }
            if let Some(selection) = self.selection.take() {
                app.request_selection(selection, &self.ctx);
            }
            self.app = Some(app);
            self.input = Some(input);
            window.request_redraw();
            self.window = Some(window);
            Ok(())
        })();
        if let Err(e) = result {
            self.error = Some(e);
            el.exit();
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::At(when) => self.schedule(when),
            #[cfg(windows)]
            Wake::Refresh if self.needs_paint => self.due = Some(Instant::now()),
            #[cfg(windows)]
            Wake::Refresh | Wake::Tick => {}
        }
        self.paint_if_due(el);
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        if window.id() != id {
            return;
        }
        #[cfg(windows)]
        {
            self.cover = None;
        }
        #[cfg(target_os = "linux")]
        if let WindowEvent::Occluded(obscured) = event {
            self.obscured = obscured;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            if let Err(e) = self.paint(el, true) {
                self.error = Some(e);
                el.exit();
            }
            return;
        }
        if matches!(event, WindowEvent::CloseRequested) {
            self.close_requested = true;
        }
        // Moving the existing surface does not change a single client-area pixel.
        // Still refresh monitor cadence in case the window moved to another display.
        if matches!(event, WindowEvent::Moved(_)) {
            self.frame_interval = monitor_frame_interval(window);
            return;
        }
        if matches!(
            event,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
        ) {
            self.frame_interval = monitor_frame_interval(window);
        }
        let is_mouse = matches!(
            event,
            WindowEvent::CursorMoved { .. }
                | WindowEvent::CursorEntered { .. }
                | WindowEvent::CursorLeft { .. }
        );
        let response = self.input.as_mut().unwrap().on_window_event(window, &event);
        if response.repaint || self.close_requested {
            let now = Instant::now();
            if let Some(soon) = self.with_next_picture()
                && is_mouse
                && !self.close_requested
            {
                self.schedule(soon);
                return;
            }
            let due_now = self
                .last_frame_start
                .is_none_or(|start| now.duration_since(start) >= self.frame_interval);
            if due_now || self.close_requested {
                self.needs_paint = true;
                if let Err(e) = self.paint(el, false) {
                    self.error = Some(e);
                    el.exit();
                }
            } else {
                self.schedule_refresh();
            }
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.paint_if_due(el);
        if el.exiting() {
            // On Windows, winit only looks at this after its next wait, which could be endless.
            el.set_control_flow(ControlFlow::Poll);
        } else if let Some(due) = self.due.into_iter().chain(self.picture_due).min() {
            el.set_control_flow(ControlFlow::WaitUntil(due));
        } else {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        if let Some(app) = &mut self.app {
            app.save_settings();
        }
        #[cfg(windows)]
        {
            self.card = None;
            video_layer::set_d3d11_device(&self.ctx, None);
        }
        if let Some(dir) = &self.smoke {
            self.paint_ms.sort_by(f64::total_cmp);
            let n = self.paint_ms.len();
            if n > 0 {
                let _ = std::fs::write(
                    dir.join("drawing.json"),
                    serde_json::json!({
                        "frames": n,
                        "mean_full_frame_ms": self.paint_ms.iter().sum::<f64>() / n as f64,
                        "p95_full_frame_ms": self.paint_ms[(n - 1) * 95 / 100],
                        "max_full_frame_ms": self.paint_ms[n - 1]
                    })
                    .to_string(),
                );
            }
        }
    }
}
pub fn run(
    viewport: egui::ViewportBuilder,
    smoke: Option<PathBuf>,
    selection: Option<StartupSelection>,
) -> eframe::Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event()
        .build()
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    let proxy = event_loop.create_proxy();
    #[cfg(windows)]
    let vsync = VsyncPacer::start(event_loop.create_proxy());
    #[cfg(windows)]
    TICKER.set(Some(event_loop.create_proxy()));
    let in_run = Arc::new(AtomicBool::new(false));
    let in_run_cb = Arc::clone(&in_run);
    let ctx = Context::default();
    video_layer::draw_directly(&ctx);
    let ui_thread = std::thread::current().id();
    ctx.set_request_repaint_callback(move |r| {
        // The interface reads its own requests right after it has run. One from another thread
        // could come too late for that, and egui does not repeat it.
        if in_run_cb.load(Ordering::Acquire) && std::thread::current().id() == ui_thread {
            return;
        }
        if let Some(when) = Instant::now().checked_add(r.delay) {
            let _ = proxy.send_event(Wake::At(when));
        }
    });
    let mut runner = Runner {
        #[cfg(windows)]
        card: None,
        #[cfg(windows)]
        card_lost: None,
        surface: None,
        buffer_context: None,
        input: None,
        window: None,
        ctx,
        in_run,
        scene: Scene::new(),
        layer: None,
        last_change: NOTHING,
        app: None,
        viewport,
        smoke,
        selection,
        due: None,
        picture_due: None,
        last_frame_start: None,
        frame_interval: frame_interval_from_mhz(None),
        needs_paint: true,
        painted_size: None,
        painted_at: None,
        #[cfg(windows)]
        vsync,
        #[cfg(windows)]
        damage_tracked: false,
        #[cfg(windows)]
        cover: None,
        #[cfg(windows)]
        full_screen: false,
        #[cfg(target_os = "linux")]
        drag_after_restore: false,
        #[cfg(target_os = "linux")]
        obscured: false,
        events: Vec::new(),
        close_requested: false,
        error: None,
        paint_ms: Vec::new(),
    };
    event_loop
        .run_app(&mut runner)
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    if let Some(e) = runner.error {
        return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
            e,
        ))));
    }
    Ok(())
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    #[test]
    fn damage_copies_only_the_invalid_visible_pixels() {
        let r = clipped_damage([-5, -2, 40, 30], 100, 80).unwrap();
        assert_eq!((r.x, r.y, r.width.get(), r.height.get()), (0, 0, 40, 30));
        let r = clipped_damage([90, 70, 150, 150], 100, 80).unwrap();
        assert_eq!((r.x, r.y, r.width.get(), r.height.get()), (90, 70, 10, 10));
        assert!(clipped_damage([100, 0, 120, 10], 100, 80).is_none());
        assert!(clipped_damage([40, 20, 10, 5], 100, 80).is_none());
    }

    #[test]
    fn deferred_paint_regions_are_merged_without_losing_exposed_pixels() {
        let first = merge_damage(None, [10, 20, 30, 40]);
        let union = merge_damage(Some(first), [60, 5, 80, 15]);
        assert_eq!(union, [10, 5, 80, 40]);
        let damage = clipped_damage(union, 100, 80).unwrap();
        assert_eq!(
            (damage.x, damage.y, damage.width.get(), damage.height.get()),
            (10, 5, 70, 35)
        );
    }

    #[test]
    fn frame_pacing_tracks_monitor_refresh_from_frame_start() {
        assert_eq!(
            frame_interval_from_mhz(None),
            Duration::from_nanos(16_666_666)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(100_000)),
            Duration::from_millis(10)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(144_000)),
            Duration::from_nanos(6_944_444)
        );
        // Clamp extreme or bogus refresh rates cleanly.
        assert_eq!(
            frame_interval_from_mhz(Some(1_000)),
            Duration::from_nanos(33_333_333)
        );
        assert_eq!(
            frame_interval_from_mhz(Some(999_000)),
            Duration::from_nanos(4_166_666)
        );

        let start = Instant::now();
        let interval = Duration::from_millis(10);
        // An immediate repaint requested 3ms into a frame schedules at start + 10ms, not end + 16ms.
        assert_eq!(
            next_due(
                start + Duration::from_millis(3),
                Some(start),
                interval,
                None
            ),
            start + interval
        );
        // A later timer keeps its requested deadline.
        let later = start + Duration::from_millis(280);
        assert_eq!(next_due(later, Some(start), interval, None), later);
        // An earlier wakeup preempts a pending delayed timer.
        assert_eq!(
            next_due(
                start + Duration::from_millis(5),
                Some(start),
                interval,
                Some(later)
            ),
            start + interval
        );
    }
}

#[cfg(test)]
mod scene_tests {
    use super::*;
    use egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};

    fn picture(id: u64, width: u32, height: u32) -> VideoFrame {
        let pixels = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8 ^ id as u8, y as u8, 77, 255]))
            .collect();
        VideoFrame {
            id,
            width,
            height,
            pixels: Arc::new(pixels),
            gpu: None,
        }
    }

    /// One window, drawn only where it changes, next to the same window drawn in full every time.
    struct Pair {
        ctx: Context,
        scenes: [Scene; 2],
        buffers: [Vec<[u8; 4]>; 2],
        /// The same window once more, with the interface in a layer.
        layered: (Scene, Option<Layer>, Vec<[u8; 4]>),
        size: [u32; 2],
        scale: f32,
        events: Vec<egui::Event>,
        time: f64,
    }
    impl Pair {
        fn new(size: [u32; 2], scale: f32) -> Self {
            let ctx = Context::default();
            video_layer::draw_directly(&ctx);
            Self {
                ctx,
                scenes: [Scene::new(), Scene::new()],
                buffers: [Vec::new(), Vec::new()],
                layered: (Scene::new(), None, Vec::new()),
                size,
                scale,
                events: Vec::new(),
                time: 0.,
            }
        }
        /// Returns what the first window had to draw.
        fn frame(&mut self, ui: impl FnMut(&Context)) -> Area {
            self.time += 0.01;
            let points = vec2(self.size[0] as f32, self.size[1] as f32) / self.scale;
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, points)),
                time: Some(self.time),
                events: std::mem::take(&mut self.events),
                ..Default::default()
            };
            let info = raw.viewports.entry(ViewportId::ROOT).or_default();
            info.native_pixels_per_point = Some(self.scale);
            let mut out = self.ctx.run(raw, ui);
            let free = std::mem::take(&mut out.textures_delta.free);
            let pieces = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            let mut drawn = NOTHING;
            for (i, scene) in self.scenes.iter_mut().enumerate() {
                scene.textures(&out.textures_delta);
                let count = (self.size[0] * self.size[1]) as usize;
                let buffer = &mut self.buffers[i];
                scene.start_over |= i == 1;
                let area =
                    scene.changes(&pieces, self.size, out.pixels_per_point, [20, 20, 20, 255]);
                buffer.resize(count, [0; 4]);
                if !is_empty(area) {
                    scene.draw(buffer, pieces.clone(), area, false);
                }
                scene.textures(&egui::TexturesDelta {
                    set: Vec::new(),
                    free: free.clone(),
                });
                if i == 0 {
                    drawn = area;
                }
            }
            let (scene, layer, buffer) = &mut self.layered;
            scene.textures(&out.textures_delta);
            buffer.resize((self.size[0] * self.size[1]) as usize, [0; 4]);
            let (left, area) = Layer::take(
                layer,
                scene,
                self.size,
                pieces,
                out.pixels_per_point,
                [20, 20, 20, 255],
            );
            match layer {
                Some(layer) => layer.compose(buffer, area),
                None if is_empty(area) => {}
                None => scene.draw(buffer, left, area, false),
            }
            scene.textures(&egui::TexturesDelta {
                set: Vec::new(),
                free,
            });
            // Colors that are mixed in another order are rounded in another way.
            let near = |(a, b): (&[u8; 4], &[u8; 4])| (0..3).all(|i| a[i].abs_diff(b[i]) <= 4);
            let wrong = (buffer.iter().zip(&self.buffers[1])).position(|pair| !near(pair));
            if let Some(i) = wrong {
                let (x, y) = (i % self.size[0] as usize, i / self.size[0] as usize);
                let (is, right) = (buffer[i], self.buffers[1][i]);
                panic!("{x},{y} is {is:?} instead of {right:?} with a layer, drew {area:?}");
            }
            let [part, full] = &self.buffers;
            let wrong = part.iter().zip(full).position(|(a, b)| a != b);
            if let Some(i) = wrong {
                let (x, y) = (i % self.size[0] as usize, i / self.size[0] as usize);
                panic!(
                    "{x},{y} is {:?} instead of {:?} after drawing {drawn:?} at scale {}",
                    part[i], full[i], self.scale
                );
            }
            drawn
        }
        fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
            self.buffers[0][(y * self.size[0] + x) as usize]
        }
    }

    /// In full screen nothing but the video is there until the mouse moves.
    #[cfg(windows)]
    #[test]
    fn the_interface_leaves_the_card_and_comes_back() {
        use crate::media::playback::native::{d3d11::hidden_window, tests::one_picture};
        let Some(device) = crate::media::playback::SharedDevice::create() else {
            return;
        };
        let Some(frame) = one_picture(&device) else {
            return;
        };
        let size = [320, 180];
        let window = hidden_window();
        let presenter = crate::media::playback::Presenter::new(device, window.0, size);
        let mut card = Card {
            presenter: presenter.expect("a presenter"),
            interface: Vec::new(),
            area: 0,
            changed: Instant::now(),
            video: None,
        };
        let mut scene = Scene::new();
        let ctx = Context::default();
        video_layer::draw_directly(&ctx);
        let all = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320., 180.));
        let button = egui::Rect::from_min_size(egui::pos2(20., 20.), egui::vec2(40., 30.));
        let is_resting = std::cell::Cell::new(false);
        let mut show = |has_video: bool, buttons: u8| {
            if is_resting.get() {
                card.changed -= INTERFACE_REST;
            }
            let input = egui::RawInput {
                screen_rect: Some(all),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let frameless = egui::CentralPanel::default().frame(egui::Frame::NONE);
                frameless.show(ctx, |ui| {
                    if has_video {
                        video_layer::show(ui, all, &frame);
                    } else {
                        ui.painter().rect_filled(all, 0., egui::Color32::BLUE);
                    }
                    for i in 0..buttons {
                        let button = button.translate(egui::vec2(f32::from(i) * 200., 0.));
                        ui.painter().rect_filled(button, 0., egui::Color32::GREEN);
                    }
                });
            });
            scene.textures(&out.textures_delta);
            let pieces = ctx.tessellate(out.shapes, 1.);
            let changed = card.draw(&mut scene, size, pieces, 1., [20, 20, 20, 255]);
            card.present(size, [20, 20, 20, 255]).unwrap();
            let picture = card.picture(size, [20, 20, 20, 255]);
            (changed.unwrap(), card.interface.len(), picture)
        };
        let at = |picture: &[u8], x: usize, y: usize| {
            let i = (y * 320 + x) * 3;
            [picture[i], picture[i + 1], picture[i + 2]]
        };
        let whole = 320 * 180;
        let (_, kept, bare) = show(true, 0);
        assert_eq!(kept, 0);
        assert_ne!(at(&bare, 40, 35), [0, 255, 0]);
        assert!(bare.iter().any(|v| *v > 60), "the video itself is missing");
        let (changed, kept, with_button) = show(true, 1);
        assert!(changed && kept == whole);
        assert_eq!(at(&with_button, 40, 35), [0, 255, 0]);
        assert_eq!(at(&with_button, 200, 100), at(&bare, 200, 100));
        // Nothing moved, so nothing is drawn.
        assert!(!show(true, 1).0);
        assert!(show(true, 0).2 == bare, "something was left behind");
        assert!(show(true, 1).2 == with_button);
        // It gives its memory back while it stays the same, and is whole again after a change.
        is_resting.set(true);
        let (changed, kept, _) = show(true, 1);
        assert!(!changed && kept == 0);
        is_resting.set(false);
        let (changed, kept, two) = show(true, 2);
        assert!(changed && kept == whole);
        assert_eq!([at(&two, 40, 35), at(&two, 240, 35)], [[0, 255, 0]; 2]);
        assert_eq!(at(&two, 200, 100), at(&bare, 200, 100));
        assert!(show(true, 1).2 == with_button);
        // The video is closed.
        let (_, _, empty) = show(false, 1);
        assert_eq!(
            [at(&empty, 40, 35), at(&empty, 200, 100)],
            [[0, 255, 0], [0, 0, 255]]
        );
        assert!(show(true, 0).2 == bare);
    }

    #[test]
    fn four_pixels_at_once_are_mixed_like_one() {
        for opacity in 0..=255_u8 {
            let most = u16::from(opacity) + 1;
            let above: Vec<[u8; 4]> = (0..259_u16)
                .map(|i| [i % most, i * 7 % most, i * 31 % most, u16::from(opacity)])
                .map(|pixel| pixel.map(|v| v as u8))
                .collect();
            let mut below: Vec<[u8; 4]> = (0..259_u32)
                .map(|i| [i as u8, (i * 5) as u8, (255 - i % 256) as u8, 255])
                .collect();
            let right: Vec<[u8; 4]> = (below.iter().zip(&above))
                .map(|(below, above)| {
                    let mix = |i: usize| {
                        let rest = f64::from(below[i]) * f64::from(255 - opacity) / 255.0;
                        (f64::from(above[i]) + rest.round()).min(255.0) as u8
                    };
                    [mix(0), mix(1), mix(2), mix(3)]
                })
                .collect();
            lay_over(&mut below, &above);
            assert!(below == right, "at {opacity}");
        }
    }

    #[test]
    fn drawing_only_the_changes_looks_the_same_as_drawing_everything() {
        for (size, scale) in [([400, 260], 1.), ([441, 283], 1.25), ([520, 380], 1.7)] {
            let mut pair = Pair::new(size, scale);
            let mut seed = 0x2545_f491_4f6c_dd1d_u64;
            let mut random = |below: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % below
            };
            let (mut volume, mut subtitle, mut popup) = (0.5_f32, 0_u64, false);
            let (mut video, mut controls, mut moved) = (true, 1., 0.);
            let mut partial = 0;
            for step in 0..150_u64 {
                match random(9) {
                    0 => subtitle = random(4),
                    1 => volume = random(100) as f32 / 100.,
                    2 => popup = !popup,
                    3 => controls = random(5) as f32 / 4.,
                    4 => moved = random(300) as f32 / 7.,
                    5 if random(8) == 0 => video = !video,
                    6 => pair.events.push(egui::Event::PointerMoved(pos2(
                        random(320) as f32,
                        random(230) as f32,
                    ))),
                    _ => {}
                }
                // The layer packs itself up now and then, and shows pictures by itself in between.
                let (_, layer, buffer) = &mut pair.layered;
                if let Some(layer) = layer {
                    if random(4) == 0 {
                        layer.changed -= LAYER_REST;
                    }
                    if random(3) == 0 {
                        let area = layer.next_picture(&picture(1000 + step, 120, 80));
                        layer.compose(buffer, area);
                    }
                }
                // The picture stays the same now and then, and is not always the right size.
                let id = step - step % (1 + random(2));
                let area = pair.frame(|ctx| {
                    egui::TopBottomPanel::top("title").show(ctx, |ui| ui.heading("Ars"));
                    egui::SidePanel::left("side")
                        .exact_width(90.)
                        .show(ctx, |ui| {
                            for name in ["Rename", "Remux", "Play"] {
                                let _ = ui.button(name);
                            }
                        });
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let rect = ui.max_rect().shrink2(vec2(3.3, 20.7));
                        if video {
                            let [w, h] = video_layer::pixel_size(ctx, rect);
                            let (w, h) = if id % 3 == 0 { (w / 2, h / 3) } else { (w, h) };
                            video_layer::show(ui, rect, &picture(id, w, h));
                        }
                        let painter = ui.painter();
                        let bar = Rect::from_min_max(
                            pos2(rect.left(), rect.bottom() - 40.),
                            rect.max + vec2(0., 6.),
                        );
                        painter.rect_filled(
                            bar.translate(vec2(0., -moved)),
                            8.,
                            Color32::from_black_alpha(150).gamma_multiply(controls),
                        );
                        painter.circle_stroke(
                            rect.min + vec2(moved * 5., 30.),
                            12.5,
                            (2.5, Color32::LIGHT_BLUE),
                        );
                        if subtitle > 0 {
                            painter.text(
                                rect.center_bottom() - vec2(0., 60.),
                                egui::Align2::CENTER_BOTTOM,
                                format!("Subtitle {subtitle}\nwith two lines"),
                                egui::FontId::proportional(21.),
                                Color32::WHITE,
                            );
                        }
                        ui.add(egui::Slider::new(&mut volume, 0.0..=1.0));
                    });
                    if popup {
                        egui::Window::new("Tracks")
                            .fixed_pos(pos2(130. + moved, 90.))
                            .show(ctx, |ui| ui.label("Japanese"));
                    }
                });
                partial += u32::from(area != [0, 0, size[0] as i32, size[1] as i32]);
            }
            assert!(partial > 110, "only {partial} of 150 were partial");
        }
    }

    #[test]
    fn a_new_picture_touches_only_its_own_place_and_stays_below_the_controls() {
        let mut pair = Pair::new([400, 300], 1.);
        let show = |pair: &mut Pair, frame: &VideoFrame| {
            pair.frame(|ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::RED))
                    .show(ctx, |ui| {
                        let rect = Rect::from_min_size(pos2(50., 40.), Vec2::new(200., 100.));
                        ui.painter()
                            .rect_filled(rect.expand(5.), 0., Color32::GREEN);
                        video_layer::show(ui, rect, frame);
                        let bar = Rect::from_min_max(pos2(50., 120.), pos2(250., 160.));
                        ui.painter().rect_filled(bar, 0., Color32::BLUE);
                    });
            })
        };
        let (first, second) = (picture(1, 200, 100), picture(2, 200, 100));
        // The fonts arrive with the first ones, which means drawing everything.
        show(&mut pair, &first);
        show(&mut pair, &first);
        assert_eq!(show(&mut pair, &first), NOTHING);
        assert_eq!(show(&mut pair, &second), [50, 40, 250, 140]);
        assert_eq!(pair.pixel(60, 50), [10 ^ 2, 10, 77, 255], "the picture");
        assert_eq!(pair.pixel(60, 130), [255, 0, 0, 255], "the bar on top");
        assert_eq!(pair.pixel(60, 150), [255, 0, 0, 255], "the bar below");
        assert_eq!(pair.pixel(47, 50), [0, 255, 0, 255], "the frame around it");
        assert_eq!(pair.pixel(300, 50), [0, 0, 255, 255], "the page");
    }

    #[test]
    fn a_picture_larger_than_its_place_stays_inside_it() {
        let mut pair = Pair::new([300, 200], 1.);
        for id in 1..4 {
            pair.frame(|ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::RED))
                    .show(ctx, |ui| {
                        let place = Rect::from_min_max(pos2(40., 30.), pos2(140., 90.));
                        let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(place));
                        inside.set_clip_rect(place);
                        video_layer::show(&inside, place.expand(35.), &picture(id, 170, 130));
                    });
            });
        }
        for y in 0..200 {
            for x in 0..300 {
                let inside = (40..140).contains(&x) && (30..90).contains(&y);
                let red = pair.pixel(x, y) == [0, 0, 255, 255];
                assert_eq!(red, !inside, "at {x},{y}");
            }
        }
    }

    #[test]
    fn areas_join_and_clip_exactly() {
        assert_eq!(join(NOTHING, [3, 4, 5, 6]), [3, 4, 5, 6]);
        assert_eq!(join([3, 4, 5, 6], [9, 9, 9, 20]), [3, 4, 5, 6]);
        assert_eq!(join([3, 4, 5, 6], [1, 5, 4, 9]), [1, 4, 5, 9]);
        for scale in [0.8, 1., 1.25, 1.5, 1.7, 2.25, 3.] {
            for left in 0..90 {
                let region = [left, left / 2, left + 1 + left % 13, 60 + left * 41];
                let mut clip = Rect::EVERYTHING;
                clip_to(&mut clip, region, scale);
                assert_eq!(clip_area(clip, scale), region, "at scale {scale}");
            }
        }
    }

    #[test]
    #[ignore = "measures, with --release"]
    fn drawing_speed() {
        for size in [[1920_u32, 1080], [2560, 1440], [3840, 2160]] {
            for (name, bar, subtitles, half) in [
                ("(a) only the picture", false, false, false),
                ("(b) with a control bar", true, false, false),
                ("(c) with other subtitles every time", true, true, false),
                ("(d) picture of half the size", false, false, true),
            ] {
                let ctx = Context::default();
                video_layer::draw_directly(&ctx);
                let mut scene = Scene::new();
                let mut buffer = vec![[0; 4]; (size[0] * size[1]) as usize];
                let by = 1 + u32::from(half);
                let frames: Vec<_> = (0..12)
                    .map(|id| picture(id, size[0] / by, size[1] / by))
                    .collect();
                let mut parts = [const { Vec::new() }; 3];
                for step in 0..240 {
                    let screen = vec2(size[0] as f32, size[1] as f32);
                    let raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                        ..Default::default()
                    };
                    let start = Instant::now();
                    let out = ctx.run(raw, |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let rect = ctx.content_rect();
                            video_layer::show(ui, rect, &frames[step % frames.len()]);
                            let bottom = rect.center_bottom();
                            if bar {
                                ui.painter().rect_filled(
                                    Rect::from_min_max(pos2(0., bottom.y - 110.), rect.max),
                                    0.,
                                    Color32::from_black_alpha(160),
                                );
                                for i in 0..8 {
                                    ui.painter().text(
                                        pos2(60. + i as f32 * 150., bottom.y - 40.),
                                        egui::Align2::LEFT_CENTER,
                                        "01:23:45",
                                        egui::FontId::proportional(18.),
                                        Color32::WHITE,
                                    );
                                }
                            }
                            if subtitles {
                                ui.painter().text(
                                    bottom - vec2(0., 130.),
                                    egui::Align2::CENTER_BOTTOM,
                                    format!("Subtitle number {}\nwith a second line", step % 100),
                                    egui::FontId::proportional(48.),
                                    Color32::WHITE,
                                );
                            }
                        });
                    });
                    let ran = Instant::now();
                    scene.textures(&out.textures_delta);
                    let pieces = ctx.tessellate(out.shapes, out.pixels_per_point);
                    let background = [20, 20, 20, 255];
                    let area = scene.changes(&pieces, size, out.pixels_per_point, background);
                    let compared = Instant::now();
                    scene.draw(&mut buffer, pieces, area, false);
                    if step >= 120 {
                        for (part, time) in
                            parts
                                .iter_mut()
                                .zip([ran - start, compared - ran, compared.elapsed()])
                        {
                            part.push(time.as_secs_f64() * 1000.);
                        }
                    }
                }
                let [ui, compare, draw] = parts.map(|mut p| {
                    p.sort_by(f64::total_cmp);
                    (p[p.len() / 2], p[p.len() * 95 / 100])
                });
                println!(
                    "{}x{} {name}: interface {:.2} ms, compare {:.2} ms, draw {:.2} ms (95%: {:.2})",
                    size[0], size[1], ui.0, compare.0, draw.0, draw.1
                );
            }
        }
    }
}
