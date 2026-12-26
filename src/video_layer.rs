//! Puts a video picture on the screen, below everything the interface draws.
use eframe::egui::{self, Rect, Ui};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};

/// One picture, ready to show. Cheap to clone.
#[derive(Clone)]
pub struct VideoFrame {
    /// Different for every picture, so the same one is never drawn twice.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// Blue, green, red, 255 for every pixel, row by row, without gaps.
    /// Empty when `gpu` holds the frame directly on the graphics card.
    pub pixels: Arc<Vec<u8>>,
    /// Zero-copy D3D11VA hardware frame, present only on the native Windows player path.
    pub gpu: Option<Arc<crate::media::playback::GpuFrame>>,
}

impl VideoFrame {
    fn rows(&self) -> Option<&[[u8; 4]]> {
        let pixels = self.pixels.as_chunks::<4>().0;
        let expected = (self.width as usize).checked_mul(self.height as usize)?;
        (expected > 0 && pixels.len() == expected).then_some(pixels)
    }
}

/// Shows `frame` in `rect`. Whatever was drawn there before stays hidden behind the picture;
/// what is drawn after it (controls, subtitles) goes on top.
pub fn show(ui: &Ui, rect: Rect, frame: &VideoFrame) {
    let ctx = ui.ctx();
    if is_direct(ctx) {
        // Only marks the place: the window copies the picture there without a texture in between.
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(frame.clone()),
        });
        return;
    }
    let id = egui::Id::new("video_layer");
    let known = ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id));
    let texture = match known {
        Some((shown, texture)) if shown == frame.id => texture,
        known => {
            let Some(rows) = frame.rows() else { return };
            let pixels = rows
                .iter()
                .map(|p| egui::Color32::from_rgb(p[2], p[1], p[0]))
                .collect();
            let image =
                egui::ColorImage::new([frame.width as usize, frame.height as usize], pixels);
            let texture = match known {
                Some((_, mut texture)) => {
                    texture.set(image, egui::TextureOptions::LINEAR);
                    texture
                }
                None => ctx.load_texture("video_layer", image, egui::TextureOptions::LINEAR),
            };
            ctx.data_mut(|d| d.insert_temp(id, (frame.id, texture.clone())));
            texture
        }
    };
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1., 1.)),
        egui::Color32::WHITE,
    );
}

fn direct_id() -> egui::Id {
    egui::Id::new("video_layer_direct")
}

/// Whether the window draws the pictures, which it can also do without the interface.
pub fn is_direct(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(direct_id())) == Some(true)
}

/// From now on `show` leaves the drawing to the window, which then has to call `draw`.
pub fn draw_directly(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(direct_id(), true));
}

#[cfg(windows)]
fn d3d11_device_id() -> egui::Id {
    egui::Id::new("video_layer_d3d11_device")
}

#[cfg(windows)]
pub fn set_d3d11_device(
    ctx: &egui::Context,
    device: Option<Arc<crate::media::playback::SharedDevice>>,
) {
    ctx.data_mut(|d| {
        if let Some(dev) = device {
            d.insert_temp(d3d11_device_id(), dev);
        } else {
            d.remove::<Arc<crate::media::playback::SharedDevice>>(d3d11_device_id());
        }
    });
}

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
pub fn d3d11_device(ctx: &egui::Context) -> Option<Arc<crate::media::playback::SharedDevice>> {
    ctx.data(|d| d.get_temp::<Arc<crate::media::playback::SharedDevice>>(d3d11_device_id()))
}

/// How many real pixels `rect` takes up. A picture of this size is copied as it is, which is the
/// fastest and the sharpest.
pub fn pixel_size(ctx: &egui::Context, rect: Rect) -> [u32; 2] {
    let area = to_pixels(rect, ctx.pixels_per_point());
    [0, 1].map(|i| (area[i + 2] - area[i]).max(1) as u32)
}

/// Real pixels: left, top, right, bottom.
pub type Area = [i32; 4];

pub fn to_pixels(rect: Rect, pixels_per_point: f32) -> Area {
    [rect.min.x, rect.min.y, rect.max.x, rect.max.y]
        .map(|v| (v * pixels_per_point).round().clamp(-1e6, 1e6) as i32)
}

pub fn overlap(a: Area, b: Area) -> Area {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

pub fn is_empty(a: Area) -> bool {
    a[0] >= a[2] || a[1] >= a[3]
}

/// Puts `frame` into `to`, but touches only what is inside `clip`. `buffer` holds full rows of
/// `width` pixels.
pub fn draw(buffer: &mut [[u8; 4]], width: usize, to: Area, clip: Area, frame: &VideoFrame) {
    let Some(rows) = frame.rows() else { return };
    if width == 0 || is_empty(to) {
        return;
    }
    let limit = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let window = [0, 0, limit(width), limit(buffer.len() / width)];
    let seen = overlap(overlap(to, clip), window);
    if is_empty(seen) {
        return;
    }
    let band = &mut buffer[seen[1] as usize * width..seen[3] as usize * width];
    let (frame_w, frame_h) = (frame.width as usize, frame.height as usize);
    let off_by = |size: usize, from: i32, to: i32| (to - from).unsigned_abs().abs_diff(size as u32);
    if off_by(frame_w, to[0], to[2]) <= 1 && off_by(frame_h, to[1], to[3]) <= 1 {
        copy(band, width, to, seen, rows, frame_w);
    } else {
        scale(band, width, to, seen, rows, [frame_w, frame_h]);
    }
}

/// `band` holds the rows of the window that `seen` covers. A picture that is one pixel too small,
/// from rounding, repeats its last row and column.
fn copy(
    band: &mut [[u8; 4]],
    width: usize,
    to: Area,
    seen: Area,
    rows: &[[u8; 4]],
    frame_w: usize,
) {
    let first_row = (seen[1] - to[1]) as usize;
    if seen[0] == to[0] && width == frame_w && (seen[2] - seen[0]) as usize == width {
        let from = &rows[(first_row * width).min(rows.len())..];
        let whole = from.len().min(band.len());
        band[..whole].copy_from_slice(&from[..whole]);
        if whole < band.len() {
            band[whole..].copy_from_slice(&rows[rows.len() - width..]);
        }
        return;
    }
    let last_row = rows.len() / frame_w - 1;
    let left = ((seen[0] - to[0]) as usize).min(frame_w - 1);
    for (y, line) in band.chunks_exact_mut(width).enumerate() {
        let from = (first_row + y).min(last_row) * frame_w;
        let from = &rows[from + left..from + frame_w];
        let line = &mut line[seen[0] as usize..seen[2] as usize];
        let whole = from.len().min(line.len());
        line[..whole].copy_from_slice(&from[..whole]);
        line[whole..].fill(from[from.len() - 1]);
    }
}

/// Which two pixels to mix for one pixel on the screen, and how much of the second, up to 256.
#[derive(Clone, Copy)]
struct Mix {
    first: usize,
    second: usize,
    share: u32,
}

/// `at` counts from the start of a side that is `shown` pixels long and has `size` in the picture.
fn mix(at: usize, shown: usize, size: usize) -> Mix {
    let (at, shown, size) = (at as u64, shown as u64, size as u64);
    let place = ((2 * at + 1) * size * 128 / shown)
        .saturating_sub(128)
        .min((size - 1) * 256);
    Mix {
        first: (place / 256) as usize,
        second: (place / 256 + 1).min(size - 1) as usize,
        share: (place % 256) as u32,
    }
}

fn scale(
    band: &mut [[u8; 4]],
    width: usize,
    to: Area,
    seen: Area,
    rows: &[[u8; 4]],
    [frame_w, frame_h]: [usize; 2],
) {
    let shown = [(to[2] - to[0]) as usize, (to[3] - to[1]) as usize];
    let columns: Vec<Mix> = (seen[0]..seen[2])
        .map(|x| mix((x - to[0]) as usize, shown[0], frame_w))
        .collect();
    let first_row = (seen[1] - to[1]) as usize;
    let part = |lines: &mut [[u8; 4]], start: usize| {
        // The two source rows in use, already as wide as on the screen. Neighbouring rows on the
        // screen mostly need the same ones.
        let mut ready = [(usize::MAX, Vec::new()), (usize::MAX, Vec::new())];
        for (y, line) in lines.chunks_exact_mut(width).enumerate() {
            let line = &mut line[seen[0] as usize..seen[2] as usize];
            let m = mix(first_row + start + y, shown[1], frame_h);
            if ready[0].0 != m.first {
                ready.swap(0, 1);
            }
            for (slot, row) in ready.iter_mut().zip([m.first, m.second]) {
                if slot.0 != row {
                    slot.0 = row;
                    widen(
                        &rows[row * frame_w..(row + 1) * frame_w],
                        &columns,
                        &mut slot.1,
                    );
                }
            }
            blend_rows(line, &ready[0].1, &ready[1].1, m.share);
        }
    };
    let lines = band.len() / width;
    let threads = match lines * columns.len() {
        0..400_000 => 1,
        _ => std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2).min(4)),
    };
    let each = lines.div_ceil(threads);
    std::thread::scope(|s| {
        let mut parts = band.chunks_mut(each * width).enumerate();
        let own = parts.next();
        for (i, lines) in parts {
            let part = &part;
            s.spawn(move || part(lines, i * each));
        }
        if let Some((_, lines)) = own {
            part(lines, 0);
        }
    });
}

fn widen(row: &[[u8; 4]], columns: &[Mix], out: &mut Vec<[u8; 4]>) {
    // All four colors at once, each in its own 16 bits.
    fn spread(p: [u8; 4]) -> u64 {
        let v = u64::from(u32::from_le_bytes(p));
        let v = (v | v << 16) & 0x0000_ffff_0000_ffff;
        (v | v << 8) & 0x00ff_00ff_00ff_00ff
    }
    out.clear();
    out.extend(columns.iter().map(|m| {
        let share = u64::from(m.share);
        let v = spread(row[m.first]) * (256 - share)
            + spread(row[m.second]) * share
            + 0x0080_0080_0080_0080;
        let v = (v >> 8) & 0x00ff_00ff_00ff_00ff;
        let v = (v | v >> 8) & 0x0000_ffff_0000_ffff;
        ((v | v >> 16) as u32).to_le_bytes()
    }));
}

fn blend_rows(line: &mut [[u8; 4]], first: &[[u8; 4]], second: &[[u8; 4]], share: u32) {
    if share == 0 {
        line.copy_from_slice(first);
        return;
    }
    let share = share as u16;
    let bytes = line.as_flattened_mut().iter_mut();
    let from = first.as_flattened().iter().zip(second.as_flattened());
    for (out, (&a, &b)) in bytes.zip(from) {
        *out = ((u16::from(a) * (256 - share) + u16::from(b) * share + 128) >> 8) as u8;
    }
}

/// Keeps the screen on while a video plays. Call it from the interface as often as you like, with
/// `false` once nothing plays any more. Closing the app ends it too.
pub fn keep_awake(on: bool) {
    #[cfg(windows)]
    {
        // Belongs to the calling thread, and Windows forgets it when that thread ends.
        thread_local!(static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if ON.replace(on) != on {
            let what = if on { SYSTEM_AND_DISPLAY } else { 0 };
            unsafe { SetThreadExecutionState(CONTINUOUS | what) };
        }
    }
    #[cfg(target_os = "linux")]
    {
        static ON: AtomicBool = AtomicBool::new(false);
        if ON.swap(on, Ordering::AcqRel) != on {
            set_awake(on, &ON);
        }
    }
}

// Written out here because it is the only thing needed from its windows-sys feature.
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}
#[cfg(windows)]
const CONTINUOUS: u32 = 0x8000_0000;
#[cfg(windows)]
const SYSTEM_AND_DISPLAY: u32 = 0x1 | 0x2;

#[cfg(target_os = "linux")]
fn set_awake(on: bool, still_on: &'static AtomicBool) {
    use std::process::{Command, Stdio};
    use std::time::Duration;
    static KEEPER: std::sync::Mutex<Option<std::thread::Thread>> = std::sync::Mutex::new(None);
    let mut keeper = KEEPER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = keeper.take() {
        old.unpark();
    }
    if !on {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("ars-awake".into())
        .spawn(move || {
            let me = std::thread::current().id();
            let wanted = || {
                still_on.load(Ordering::Acquire)
                    && KEEPER
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .is_some_and(|t| t.id() == me)
            };
            let quiet = |name: &str, args: &[&str], input: Stdio| {
                Command::new(name)
                    .args(args)
                    .stdin(input)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            };
            // Each of these holds the screen for as long as `cat` runs, and `cat` ends when its
            // input closes: when we drop it, and also when Ars is gone for any other reason.
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
            let (name, args): (_, &[&str]) = if desktop.contains("GNOME") {
                ("gnome-session-inhibit", &["--inhibit", "idle", "cat"])
            } else if desktop.contains("KDE") {
                ("kde-inhibit", &["--power", "--screenSaver", "cat"])
            } else {
                ("systemd-inhibit", &["--what=idle", "--who=Ars", "cat"])
            };
            let mut holder = quiet(name, args, Stdio::piped()).ok();
            while wanted() {
                // For the desktops that only watch for a key or the mouse.
                if let Ok(mut poke) = quiet("xdg-screensaver", &["reset"], Stdio::null()) {
                    let _ = poke.wait();
                }
                if wanted() {
                    std::thread::park_timeout(Duration::from_secs(50));
                }
            }
            if let Some(holder) = &mut holder {
                drop(holder.stdin.take());
                let _ = holder.wait();
            }
        });
    *keeper = spawned.ok().map(|handle| handle.thread().clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: [u8; 4] = [9, 9, 9, 9];

    fn picture(id: u64, width: u32, height: u32) -> VideoFrame {
        let pixels = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| pixel(id, x, y)))
            .collect();
        VideoFrame {
            id,
            width,
            height,
            pixels: Arc::new(pixels),
            gpu: None,
        }
    }
    fn pixel(id: u64, x: u32, y: u32) -> [u8; 4] {
        [
            (x * 7 + id as u32 * 31) as u8,
            (y * 11) as u8,
            (x * 3 + y * 5) as u8,
            255,
        ]
    }

    #[test]
    fn a_picture_that_fits_is_copied_exactly_and_never_past_an_edge() {
        let (w, h) = (9_i32, 8_i32);
        let clips = [
            [0, 0, w, h],
            [2, 1, 7, 6],
            [-50, -50, 50, 50],
            [3, 3, 4, 4],
            [5, 5, 5, 9],
            [7, 2, 3, 6],
        ];
        // The second sizes are one off, as after rounding: the last row and column repeat.
        for (size, shown) in [((5, 4), (5, 4)), ((5, 4), (6, 5)), ((5, 4), (4, 3))] {
            let frame = picture(1, size.0, size.1);
            for (x, y) in (-7..11).flat_map(|x| (-6..10).map(move |y| (x, y))) {
                for clip in clips {
                    let to = [x, y, x + shown.0, y + shown.1];
                    let mut buffer = vec![EMPTY; (w * h) as usize];
                    draw(&mut buffer, w as usize, to, clip, &frame);
                    let seen = overlap(to, clip);
                    for (i, got) in buffer.iter().enumerate() {
                        let (px, py) = (i as i32 % w, i as i32 / w);
                        let inside = px >= seen[0] && px < seen[2] && py >= seen[1] && py < seen[3];
                        let expected = if inside {
                            let column = ((px - x) as u32).min(size.0 - 1);
                            pixel(1, column, ((py - y) as u32).min(size.1 - 1))
                        } else {
                            EMPTY
                        };
                        assert_eq!(*got, expected, "{to:?} {clip:?} at {px},{py}");
                    }
                }
            }
        }
        // Exactly as wide as the window, which goes through one single copy.
        let frame = picture(2, 9, 6);
        let mut buffer = vec![EMPTY; 72];
        draw(&mut buffer, 9, [0, -1, 9, 6], [0, 0, 9, 7], &frame);
        for (i, got) in buffer.iter().enumerate() {
            let (x, y) = (i as u32 % 9, i as u32 / 9);
            let expected = if y < 6 {
                pixel(2, x, (y + 1).min(5))
            } else {
                EMPTY
            };
            assert_eq!(*got, expected, "at {x},{y}");
        }
    }

    #[test]
    fn scaling_is_smooth_and_the_same_for_every_part() {
        for (size, shown) in [
            ((64, 36), (151, 85)),
            ((64, 36), (33, 19)),
            ((1, 1), (7, 5)),
            ((3, 1), (10, 10)),
            ((1, 3), (1, 9)),
            ((640, 360), (1280, 720)),
        ] {
            let frame = picture(3, size.0, size.1);
            let (w, h) = (shown.0 + 5, shown.1 + 4);
            let to = [2, 3, 2 + shown.0 as i32, 3 + shown.1 as i32];
            let mut whole = vec![EMPTY; (w * h) as usize];
            draw(
                &mut whole,
                w as usize,
                to,
                [0, 0, w as i32, h as i32],
                &frame,
            );
            for (i, got) in whole.iter().enumerate() {
                let (x, y) = (i as i32 % w as i32, i as i32 / w as i32);
                if x < to[0] || x >= to[2] || y < to[1] || y >= to[3] {
                    assert_eq!(*got, EMPTY);
                    continue;
                }
                let place = |at: i32, from: i32, shown: u32, size: u32| {
                    let v = (f64::from(at - from) + 0.5) * f64::from(size) / f64::from(shown) - 0.5;
                    let v = v.clamp(0., f64::from(size - 1));
                    (v as u32, (v as u32 + 1).min(size - 1), v.fract())
                };
                let (x0, x1, fx) = place(x, to[0], shown.0, size.0);
                let (y0, y1, fy) = place(y, to[1], shown.1, size.1);
                for c in 0..4 {
                    let p = |x, y| f64::from(pixel(3, x, y)[c]);
                    let top = p(x0, y0) * (1. - fx) + p(x1, y0) * fx;
                    let bottom = p(x0, y1) * (1. - fx) + p(x1, y1) * fx;
                    let expected = top * (1. - fy) + bottom * fy;
                    assert!(
                        (f64::from(got[c]) - expected).abs() <= 2.5,
                        "{size:?} to {shown:?} at {x},{y}: {got:?}, expected {expected}"
                    );
                }
            }
            let mut parts = vec![EMPTY; (w * h) as usize];
            let (mx, my) = (w as i32 / 3, h as i32 / 2);
            for clip in [
                [0, 0, mx, my],
                [mx, 0, w as i32, my],
                [0, my, mx, h as i32],
                [mx, my, w as i32, h as i32],
            ] {
                draw(&mut parts, w as usize, to, clip, &frame);
            }
            assert!(parts == whole, "{size:?} to {shown:?} in parts");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_screen_is_kept_on_only_while_asked() {
        // Asking for the same state again returns what was in force.
        let in_force = |flags| unsafe { SetThreadExecutionState(CONTINUOUS | flags) };
        keep_awake(true);
        keep_awake(true);
        assert_eq!(
            in_force(SYSTEM_AND_DISPLAY),
            CONTINUOUS | SYSTEM_AND_DISPLAY
        );
        keep_awake(false);
        assert_eq!(in_force(0), CONTINUOUS);
    }

    #[test]
    fn broken_and_extreme_sizes_draw_nothing_or_only_what_is_visible() {
        let all = [0, 0, 6, 5];
        let mut buffer = vec![EMPTY; 30];
        let mut bad = picture(1, 4, 4);
        bad.height = 5;
        draw(&mut buffer, 6, all, all, &bad);
        bad.width = u32::MAX;
        bad.height = u32::MAX;
        draw(&mut buffer, 6, all, all, &bad);
        draw(&mut buffer, 6, all, all, &picture(1, 0, 4));
        draw(&mut buffer, 6, all, all, &picture(1, 4, 0));
        let frame = picture(1, 4, 4);
        draw(&mut buffer, 0, all, all, &frame);
        draw(&mut [], 6, all, all, &frame);
        draw(&mut buffer, 6, [2, 2, 2, 4], all, &frame);
        draw(&mut buffer, 6, [4, 4, 1, 1], all, &frame);
        draw(&mut buffer, 6, [6, 0, 10, 4], all, &frame);
        assert!(buffer.iter().all(|p| *p == EMPTY));
        let far = 1_000_000;
        draw(&mut buffer, 6, [-far, -far, far, far], all, &frame);
        assert!(buffer.iter().all(|p| p[3] == 255));
        let area = to_pixels(
            Rect::from_min_max(egui::pos2(f32::NAN, -1e30), egui::pos2(1e30, 2.)),
            1.5,
        );
        assert_eq!(area, [0, -far, far, 3]);
    }
}
