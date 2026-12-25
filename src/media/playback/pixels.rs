//! Turns the raw pictures of FFmpeg into what the screen needs.
//!
//! FFmpeg could do it too, but it needs several times as long, and the pipe would have to carry
//! almost three times as much.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 8 bits, one color for every four pixels.
    Nv12,
    /// The same with 10 bits.
    P010,
    /// 8 bits, a color for every pixel.
    Yuv444,
    Bgra,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Self::Nv12 => "nv12",
            Self::P010 => "p010le",
            Self::Yuv444 => "yuv444p",
            Self::Bgra => "bgra",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// How much red and blue are part of the brightness.
    fn weights(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Bt2020 => (0.2627, 0.0593),
        }
    }
}

/// How much light a value stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    Normal,
    /// HDR10, HDR10+ and most Dolby Vision.
    Pq,
    /// HDR television.
    Hlg,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub matrix: Matrix,
    /// From 0 to 255 instead of 16 to 235.
    pub is_full: bool,
    pub light: Light,
    /// The brightest spot of the video in candela per square meter.
    pub peak: f32,
}

/// White of paper in an HDR video, in candela per square meter.
const WHITE: f32 = 203.0;
const STEPS: usize = 4096;
/// Pixels done in one go, so that the compiler can use the wide registers.
const LANES: usize = 16;
/// Work for one thread, in pixels. HDR counts more.
const SHARE: usize = 1_600_000;

/// Whole numbers with 16 bits behind the point.
#[derive(Clone, Copy, Debug)]
struct Mix {
    low: i32,
    y: i32,
    red_v: i32,
    green_u: i32,
    green_v: i32,
    blue_u: i32,
}

struct Tone {
    is_hlg: bool,
    /// Light for every value from 0 to 1. 1 is the white of paper.
    light: Box<[f32; STEPS]>,
    /// For HLG: what the brightness is multiplied by, for its square root from 0 to 1.
    system: Box<[f32; STEPS]>,
    /// 256 times the value for the screen, for the square root of the light from 0 to 1.
    shade: Box<[u16; STEPS]>,
    curve: Curve,
    /// Values from 0 to 1.
    low: f32,
    y: f32,
    red_v: f32,
    green_u: f32,
    green_v: f32,
    blue_u: f32,
}

/// Leaves everything up to `knee` alone and squeezes the rest below 1.
#[derive(Clone, Copy)]
struct Curve {
    knee: f32,
    a: f32,
    b: f32,
    scale: f32,
}

impl Curve {
    fn new(peak: f32) -> Self {
        let knee = 0.3;
        let peak = peak.max(1.05);
        let a = -knee * knee * (peak - 1.0) / (knee * knee - 2.0 * knee + peak);
        let b = (knee * knee - 2.0 * knee * peak + peak) / (peak - 1.0);
        let scale = (b * b + 2.0 * b * knee + knee * knee) / (b - a);
        Self { knee, a, b, scale }
    }

    #[inline(always)]
    fn apply(self, x: f32) -> f32 {
        let squeezed = self.scale * (x + self.a) / (x + self.b);
        if x <= self.knee { x } else { squeezed }
    }
}

fn pq_to_light(value: f64) -> f64 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 4096.0 * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 4096.0 * 32.0;
    const C3: f64 = 2392.0 / 4096.0 * 32.0;
    let p = value.powf(1.0 / M2);
    ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10_000.0
}

fn hlg_to_light(value: f64) -> f64 {
    const A: f64 = 0.178_832_77;
    const B: f64 = 1.0 - 4.0 * A;
    let c = 0.5 - A * (4.0 * A).ln();
    if value <= 0.5 {
        value * value / 3.0
    } else {
        (((value - c) / A).exp() + B) / 12.0
    }
}

fn table(f: impl Fn(f64) -> f64) -> Box<[f32; STEPS]> {
    let mut table = Box::new([0.0; STEPS]);
    for (i, value) in table.iter_mut().enumerate() {
        *value = f(i as f64 / (STEPS - 1) as f64) as f32;
    }
    table
}

impl Tone {
    fn new(colors: Colors) -> Self {
        let is_hlg = colors.light == Light::Hlg;
        let peak = if is_hlg { 1000.0 } else { colors.peak };
        let (kr, kb) = colors.matrix.weights();
        let kg = 1.0 - kr - kb;
        let (low, y, c) = if colors.is_full {
            (0.0, 1.0 / 1023.0, 1.0 / 1023.0)
        } else {
            (64.0, 1.0 / 876.0, 1.0 / 896.0)
        };
        // Colors come times 8.
        let c = c / 8.0;
        Self {
            is_hlg,
            light: if is_hlg {
                table(hlg_to_light)
            } else {
                table(|v| pq_to_light(v) / f64::from(WHITE))
            },
            system: table(|root| (root * root).powf(0.2) * 1000.0 / f64::from(WHITE)),
            shade: {
                let shade = table(|root| {
                    let light = root * root;
                    let value = if light <= 0.003_130_8 {
                        light * 12.92
                    } else {
                        1.055 * light.powf(1.0 / 2.4) - 0.055
                    };
                    value * 255.0 * 256.0
                });
                Box::new(shade.map(|value| value as u16))
            },
            curve: Curve::new(peak / WHITE),
            low,
            y,
            red_v: 2.0 * (1.0 - kr) * c,
            green_u: -2.0 * (1.0 - kb) * kb / kg * c,
            green_v: -2.0 * (1.0 - kr) * kr / kg * c,
            blue_u: 2.0 * (1.0 - kb) * c,
        }
    }
}

pub struct Converter {
    layout: Layout,
    width: usize,
    height: usize,
    mix: Mix,
    tone: Option<Tone>,
}

impl Converter {
    /// `width` and `height` must be even.
    pub fn new(layout: Layout, width: u32, height: u32, colors: Colors) -> Self {
        let (kr, kb) = colors.matrix.weights();
        let kg = 1.0 - kr - kb;
        // 10 bits are four times as much as 8.
        let depth = if layout == Layout::P010 { 4.0 } else { 1.0 };
        let (low, y, c) = if colors.is_full {
            let most = if layout == Layout::P010 {
                1023.0
            } else {
                255.0
            };
            (0.0, 255.0 / most, 255.0 / most)
        } else {
            (
                16.0 * depth,
                255.0 / (219.0 * depth),
                255.0 / (224.0 * depth),
            )
        };
        let fixed = |value: f32| (value * 65536.0).round() as i32;
        let c = c / 8.0;
        let is_hdr = colors.light != Light::Normal && layout == Layout::P010;
        Self {
            layout,
            width: width as usize,
            height: height as usize,
            mix: Mix {
                low: low as i32,
                y: fixed(y),
                red_v: fixed(2.0 * (1.0 - kr) * c),
                green_u: fixed(-2.0 * (1.0 - kb) * kb / kg * c),
                green_v: fixed(-2.0 * (1.0 - kr) * kr / kg * c),
                blue_u: fixed(2.0 * (1.0 - kb) * c),
            },
            tone: is_hdr.then(|| Tone::new(colors)),
        }
    }

    /// How many bytes FFmpeg sends for one picture.
    pub fn raw_len(&self) -> usize {
        let pixels = self.width * self.height;
        match self.layout {
            Layout::Nv12 => pixels / 2 * 3,
            Layout::P010 | Layout::Yuv444 => pixels * 3,
            Layout::Bgra => pixels * 4,
        }
    }

    pub fn out_len(&self) -> usize {
        self.width * self.height * 4
    }

    /// `raw` and `out` must have the lengths told above.
    pub fn convert(&self, raw: &[u8], out: &mut [u8]) {
        assert!(raw.len() == self.raw_len() && out.len() == self.out_len());
        let work = self.width * self.height * if self.tone.is_some() { 4 } else { 1 };
        let threads = work.div_ceil(SHARE).clamp(1, 4);
        let rows = (self.height.div_ceil(threads) + 1) & !1;
        let row = self.width * 4;
        if threads == 1 || rows >= self.height {
            return self.rows(raw, 0..self.height, out);
        }
        std::thread::scope(|scope| {
            for (i, part) in out.chunks_mut(rows * row).enumerate() {
                let from = i * rows;
                let range = from..from + part.len() / row;
                if range.end == self.height {
                    self.rows(raw, range, part);
                } else {
                    scope.spawn(move || self.rows(raw, range, part));
                }
            }
        });
    }

    fn rows(&self, raw: &[u8], range: Range<usize>, out: &mut [u8]) {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            // Only needs a processor that has what was just asked for.
            return unsafe { self.rows_avx2(raw, range, out) };
        }
        self.rows_any(raw, range, out);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    fn rows_avx2(&self, raw: &[u8], range: Range<usize>, out: &mut [u8]) {
        self.rows_any(raw, range, out);
    }

    #[inline(always)]
    fn rows_any(&self, raw: &[u8], range: Range<usize>, out: &mut [u8]) {
        let (w, h) = (self.width, self.height);
        if self.layout == Layout::Bgra {
            let raw = &raw[range.start * w * 4..range.end * w * 4];
            return over_black(raw, out);
        }
        // A whole number of `LANES`, with one more color to the right for the last pixel.
        let room = w.next_multiple_of(LANES);
        let mut luma = vec![0i32; room];
        let mut u = vec![0i32; room];
        let mut v = vec![0i32; room];
        let mut sums = vec![[0i32; 2]; room / 2 + 1];
        let mut line = vec![0u32; room];
        let mut tone = self.tone.as_ref().map(|tone| (tone, ToneRow::new(room)));
        for (y, out) in range.zip(out.chunks_exact_mut(w * 4)) {
            match self.layout {
                Layout::Nv12 => {
                    let (lumas, colors) = raw.split_at(w * h);
                    for (to, from) in luma.iter_mut().zip(&lumas[y * w..(y + 1) * w]) {
                        *to = i32::from(*from);
                    }
                    let row = |i: usize| &colors.as_chunks::<2>().0[i * w / 2..(i + 1) * w / 2];
                    let (near, far) = neighbors(y, h);
                    for ((sum, near), far) in sums.iter_mut().zip(row(near)).zip(row(far)) {
                        for i in 0..2 {
                            sum[i] = 3 * i32::from(near[i]) + i32::from(far[i]) - 512;
                        }
                    }
                    spread(&mut sums, w, &mut u, &mut v);
                }
                Layout::P010 => {
                    let (lumas, colors) = raw.split_at(w * h * 2);
                    let lumas = &lumas.as_chunks::<2>().0[y * w..(y + 1) * w];
                    for (to, from) in luma.iter_mut().zip(lumas) {
                        *to = i32::from(u16::from_le_bytes(*from) >> 6);
                    }
                    let row = |i: usize| &colors.as_chunks::<4>().0[i * w / 2..(i + 1) * w / 2];
                    let (near, far) = neighbors(y, h);
                    for ((sum, near), far) in sums.iter_mut().zip(row(near)).zip(row(far)) {
                        let ten = |a, b| i32::from(u16::from_le_bytes([a, b]) >> 6);
                        sum[0] = 3 * ten(near[0], near[1]) + ten(far[0], far[1]) - 2048;
                        sum[1] = 3 * ten(near[2], near[3]) + ten(far[2], far[3]) - 2048;
                    }
                    spread(&mut sums, w, &mut u, &mut v);
                }
                Layout::Yuv444 | Layout::Bgra => {
                    let plane = |i: usize| &raw[i * w * h + y * w..i * w * h + (y + 1) * w];
                    for (to, from) in luma.iter_mut().zip(plane(0)) {
                        *to = i32::from(*from);
                    }
                    for (to, from) in u.iter_mut().zip(plane(1)) {
                        *to = (i32::from(*from) - 128) * 8;
                    }
                    for (to, from) in v.iter_mut().zip(plane(2)) {
                        *to = (i32::from(*from) - 128) * 8;
                    }
                }
            }
            match &mut tone {
                Some((tone, row)) => tone_line(tone, row, y, &luma, &u, &v, &mut line),
                None => {
                    let dither = if self.layout == Layout::P010 {
                        dither_row(y)
                    } else {
                        [1 << 15; LANES]
                    };
                    mix_line(self.mix, &dither, &luma, &u, &v, &mut line);
                }
            }
            for (to, from) in out.as_chunks_mut::<4>().0.iter_mut().zip(&line) {
                *to = from.to_le_bytes();
            }
        }
    }
}

/// The rows of colors around a row of pixels. The first one counts three times as much.
fn neighbors(y: usize, height: usize) -> (usize, usize) {
    let near = y / 2;
    let far = if y.is_multiple_of(2) {
        near.saturating_sub(1)
    } else {
        (near + 1).min(height / 2 - 1)
    };
    (near, far)
}

/// Every second pixel lies on a color, the others between two of them.
#[inline(always)]
fn spread(sums: &mut [[i32; 2]], width: usize, u: &mut [i32], v: &mut [i32]) {
    let half = width / 2;
    sums[half] = sums[half - 1];
    let u = &mut u.as_chunks_mut::<2>().0[..half];
    let v = &mut v.as_chunks_mut::<2>().0[..half];
    let next = &sums[1..=half];
    for (((u, v), here), next) in u.iter_mut().zip(v).zip(&sums[..half]).zip(next) {
        *u = [here[0] * 2, here[0] + next[0]];
        *v = [here[1] * 2, here[1] + next[1]];
    }
}

/// Spreads what gets lost between two shades over neighboring pixels, so no bands show up.
fn dither_row(y: usize) -> [i32; LANES] {
    const BAYER: [[i32; 8]; 8] = [
        [0, 32, 8, 40, 2, 34, 10, 42],
        [48, 16, 56, 24, 50, 18, 58, 26],
        [12, 44, 4, 36, 14, 46, 6, 38],
        [60, 28, 52, 20, 62, 30, 54, 22],
        [3, 35, 11, 43, 1, 33, 9, 41],
        [51, 19, 59, 27, 49, 17, 57, 25],
        [15, 47, 7, 39, 13, 45, 5, 37],
        [63, 31, 55, 23, 61, 29, 53, 21],
    ];
    std::array::from_fn(|x| (BAYER[y % 8][x % 8] * 2 + 1) << 9)
}

#[inline(always)]
fn mix_line(mix: Mix, dither: &[i32; LANES], luma: &[i32], u: &[i32], v: &[i32], out: &mut [u32]) {
    let luma = luma.as_chunks::<LANES>().0;
    let u = u.as_chunks::<LANES>().0;
    let v = v.as_chunks::<LANES>().0;
    let out = out.as_chunks_mut::<LANES>().0;
    for (((out, y), u), v) in out.iter_mut().zip(luma).zip(u).zip(v) {
        for i in 0..LANES {
            let light = (y[i] - mix.low) * mix.y + dither[i];
            let red = (light + v[i] * mix.red_v) >> 16;
            let green = (light + u[i] * mix.green_u + v[i] * mix.green_v) >> 16;
            let blue = (light + u[i] * mix.blue_u) >> 16;
            out[i] = 0xff00_0000
                | (red.clamp(0, 255) as u32) << 16
                | (green.clamp(0, 255) as u32) << 8
                | blue.clamp(0, 255) as u32;
        }
    }
}

/// Room for the steps between the raw values of a row and its pixels.
struct ToneRow {
    steps: [Vec<u16>; 3],
    light: [Vec<f32>; 3],
}

impl ToneRow {
    fn new(len: usize) -> Self {
        Self {
            steps: std::array::from_fn(|_| vec![0; len]),
            light: std::array::from_fn(|_| vec![0.0; len]),
        }
    }
}

/// Every step is a loop of its own, because the compiler cannot make the lookups wide.
#[inline(always)]
fn tone_line(
    tone: &Tone,
    row: &mut ToneRow,
    y: usize,
    luma: &[i32],
    u: &[i32],
    v: &[i32],
    out: &mut [u32],
) {
    const TOP: f32 = (STEPS - 1) as f32;
    // Next to such a big number, the last bits are the rounded value. A cast would be done one
    // by one.
    let step = |value: f32| (value.clamp(0.0, 1.0) * TOP + 8_388_608.0).to_bits() as u16;
    let [red, green, blue] = &mut row.steps;
    let red = red.as_chunks_mut::<LANES>().0;
    let green = green.as_chunks_mut::<LANES>().0;
    let blue = blue.as_chunks_mut::<LANES>().0;
    let steps = red.iter_mut().zip(green).zip(blue);
    let luma = luma.as_chunks::<LANES>().0;
    let colors = u
        .as_chunks::<LANES>()
        .0
        .iter()
        .zip(v.as_chunks::<LANES>().0);
    for ((((red, green), blue), y), (u, v)) in steps.zip(luma).zip(colors) {
        for i in 0..LANES {
            let light = (y[i] as f32 - tone.low) * tone.y;
            let (u, v) = (u[i] as f32, v[i] as f32);
            red[i] = step(light + v * tone.red_v);
            green[i] = step(light + u * tone.green_u + v * tone.green_v);
            blue[i] = step(light + u * tone.blue_u);
        }
    }
    for (light, steps) in row.light.iter_mut().zip(&row.steps) {
        for (light, step) in light.iter_mut().zip(steps) {
            *light = tone.light[usize::from(*step) % STEPS];
        }
    }
    let [red, green, blue] = &mut row.light;
    if tone.is_hlg {
        for ((r, g), b) in red.iter_mut().zip(&mut *green).zip(&mut *blue) {
            let light = 0.2627 * *r + 0.678 * *g + 0.0593 * *b;
            let factor = tone.system[usize::from(step(light.sqrt())) % STEPS];
            *r *= factor;
            *g *= factor;
            *b *= factor;
        }
    }
    let light = red.as_chunks::<LANES>().0.iter();
    let light = light
        .zip(green.as_chunks::<LANES>().0)
        .zip(blue.as_chunks::<LANES>().0);
    let [red, green, blue] = &mut row.steps;
    let red = red.as_chunks_mut::<LANES>().0;
    let green = green.as_chunks_mut::<LANES>().0;
    let blue = blue.as_chunks_mut::<LANES>().0;
    let steps = red.iter_mut().zip(green).zip(blue);
    for (((r0, g0), b0), ((red, green), blue)) in light.zip(steps) {
        for i in 0..LANES {
            // From the wide colors of HDR to those of a normal screen.
            let r1 = (1.6605 * r0[i] - 0.5876 * g0[i] - 0.0728 * b0[i]).max(0.0);
            let g1 = (-0.1246 * r0[i] + 1.1329 * g0[i] - 0.0083 * b0[i]).max(0.0);
            let b1 = (-0.0182 * r0[i] - 0.1006 * g0[i] + 1.1187 * b0[i]).max(0.0);
            let most = r1.max(g1).max(b1).max(1e-6);
            let factor = tone.curve.apply(most) / most;
            red[i] = step((r1 * factor).sqrt());
            green[i] = step((g1 * factor).sqrt());
            blue[i] = step((b1 * factor).sqrt());
        }
    }
    let dither = dither_row(y).map(|d| (d >> 8) as u32);
    let [red, green, blue] = &row.steps;
    let steps = red.iter().zip(green).zip(blue);
    for ((i, out), ((red, green), blue)) in out.iter_mut().enumerate().zip(steps) {
        let shade =
            |step: u16| (u32::from(tone.shade[usize::from(step) % STEPS]) + dither[i % LANES]) >> 8;
        *out = 0xff00_0000 | shade(*red) << 16 | shade(*green) << 8 | shade(*blue);
    }
}

/// What can be seen through shows black.
#[inline(always)]
fn over_black(raw: &[u8], out: &mut [u8]) {
    let raw = raw.as_chunks::<4>().0;
    for (to, from) in out.as_chunks_mut::<4>().0.iter_mut().zip(raw) {
        let alpha = u32::from(from[3]);
        let on = |value: u8| ((u32::from(value) * alpha * 257 + 32768) >> 16) as u8;
        *to = [on(from[0]), on(from[1]), on(from[2]), 255];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(matrix: Matrix, is_full: bool, light: Light) -> Colors {
        Colors {
            matrix,
            is_full,
            light,
            peak: 1000.0,
        }
    }

    /// One color as FFmpeg would send it.
    fn yuv(rgb: [f32; 3], matrix: Matrix, is_full: bool, bits: u32) -> [f32; 3] {
        let (kr, kb) = matrix.weights();
        let y = kr * rgb[0] + (1.0 - kr - kb) * rgb[1] + kb * rgb[2];
        let u = (rgb[2] - y) / (2.0 * (1.0 - kb));
        let v = (rgb[0] - y) / (2.0 * (1.0 - kr));
        let unit = (1u32 << (bits - 8)) as f32;
        let most = ((1u32 << bits) - 1) as f32;
        if is_full {
            [y * most, u * most + 128.0 * unit, v * most + 128.0 * unit]
        } else {
            [
                (16.0 + 219.0 * y) * unit,
                (128.0 + 224.0 * u) * unit,
                (128.0 + 224.0 * v) * unit,
            ]
        }
    }

    fn flat(layout: Layout, w: usize, h: usize, value: [f32; 3]) -> Vec<u8> {
        let most = if layout == Layout::P010 {
            1023.0
        } else {
            255.0
        };
        let [y, u, v] = value.map(|v| v.round().min(most) as u16);
        match layout {
            Layout::Nv12 => {
                let mut raw = vec![y as u8; w * h];
                raw.extend([u as u8, v as u8].repeat(w * h / 4));
                raw
            }
            Layout::P010 => {
                let mut raw = (y << 6).to_le_bytes().repeat(w * h);
                let color = [(u << 6).to_le_bytes(), (v << 6).to_le_bytes()].concat();
                raw.extend(color.repeat(w * h / 4));
                raw
            }
            Layout::Yuv444 => [y, u, v]
                .iter()
                .flat_map(|v| vec![*v as u8; w * h])
                .collect(),
            Layout::Bgra => unreachable!(),
        }
    }

    #[test]
    fn colors_come_out_right_for_every_layout_matrix_and_range() {
        let tests = [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [0.0, 0.0, 0.0],
            [0.5, 0.25, 0.75],
        ];
        for layout in [Layout::Nv12, Layout::P010, Layout::Yuv444] {
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                for is_full in [false, true] {
                    for rgb in tests {
                        // Not a multiple of what is done in one go.
                        let (w, h) = (38, 6);
                        let bits = if layout == Layout::P010 { 10 } else { 8 };
                        let raw = flat(layout, w, h, yuv(rgb, matrix, is_full, bits));
                        let c = colors(matrix, is_full, Light::Normal);
                        let converter = Converter::new(layout, w as u32, h as u32, c);
                        let mut out = vec![0; converter.out_len()];
                        converter.convert(&raw, &mut out);
                        for pixel in out.as_chunks::<4>().0 {
                            let want = [rgb[2], rgb[1], rgb[0], 1.0].map(|v| v * 255.0);
                            for (got, want) in pixel.iter().zip(want) {
                                assert!(
                                    (f32::from(*got) - want).abs() < 3.1,
                                    "{layout:?} {matrix:?} {is_full} {rgb:?}: {pixel:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn colors_between_two_samples_are_mixed() {
        let c = colors(Matrix::Bt601, true, Light::Normal);
        let converter = Converter::new(Layout::Nv12, 4, 2, c);
        let raw = [
            100, 100, 100, 100, 100, 100, 100, 100, //
            128, 128, 128, 228,
        ];
        let mut out = vec![0; converter.out_len()];
        converter.convert(&raw, &mut out);
        let red: Vec<u8> = out[..16].iter().skip(2).step_by(4).copied().collect();
        assert_eq!(red, [100, 170, 240, 240]);
    }

    #[test]
    fn see_through_pixels_show_black() {
        let c = colors(Matrix::Bt601, true, Light::Normal);
        let converter = Converter::new(Layout::Bgra, 2, 2, c);
        let raw = [
            200, 100, 50, 255, 200, 100, 50, 0, 200, 100, 50, 128, 255, 255, 255, 255,
        ];
        let mut out = vec![0; converter.out_len()];
        converter.convert(&raw, &mut out);
        assert_eq!(out[..8], [200, 100, 50, 255, 0, 0, 0, 255]);
        assert_eq!(out[8..], [100, 50, 25, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn hdr_is_squeezed_into_normal_colors() {
        // 203 candela is white on paper, 1000 the brightest there is.
        let code = |light: f64| {
            let (mut low, mut high) = (0.0, 1.0);
            for _ in 0..60 {
                let middle = (low + high) / 2.0;
                if pq_to_light(middle) < light {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            low as f32
        };
        let shown = |rgb: [f32; 3], light: Light| {
            let c = colors(Matrix::Bt2020, false, light);
            let converter = Converter::new(Layout::P010, 32, 4, c);
            let raw = flat(Layout::P010, 32, 4, yuv(rgb, Matrix::Bt2020, false, 10));
            let mut out = vec![0; converter.out_len()];
            converter.convert(&raw, &mut out);
            [out[2], out[1], out[0]]
        };
        let gray = |light: f64| shown([code(light); 3], Light::Pq);
        assert!(gray(0.0).iter().all(|v| *v == 0), "{:?}", gray(0.0));
        assert!(gray(1000.0).iter().all(|v| *v >= 253), "{:?}", gray(1000.0));
        assert!(
            gray(203.0).iter().all(|v| (200..230).contains(v)),
            "{:?}",
            gray(203.0)
        );
        let steps: Vec<u8> = [1.0, 5.0, 20.0, 60.0, 203.0, 500.0, 900.0]
            .iter()
            .map(|light| gray(*light)[0])
            .collect();
        assert!(steps.is_sorted() && steps[0] > 5, "{steps:?}");
        // No tint, and a red stays a red.
        let [r, g, b] = gray(100.0);
        assert!(r.abs_diff(g) < 3 && g.abs_diff(b) < 3, "{r} {g} {b}");
        let [r, g, b] = shown([code(300.0), 0.0, 0.0], Light::Pq);
        assert!(r > 180 && g < 30 && b < 60, "{r} {g} {b}");
        let white = shown([0.75; 3], Light::Hlg);
        assert!(white.iter().all(|v| (190..240).contains(v)), "{white:?}");
        assert!(shown([1.0; 3], Light::Hlg).iter().all(|v| *v > 250));
    }

    #[test]
    #[ignore = "a measurement"]
    fn measure_colors() {
        for (layout, light) in [
            (Layout::Nv12, Light::Normal),
            (Layout::P010, Light::Normal),
            (Layout::Yuv444, Light::Normal),
            (Layout::Bgra, Light::Normal),
            (Layout::P010, Light::Pq),
            (Layout::P010, Light::Hlg),
        ] {
            let converter = Converter::new(layout, 1920, 1080, colors(Matrix::Bt709, false, light));
            let raw: Vec<u8> = (0..converter.raw_len())
                .map(|i| (i * 7 % 251) as u8)
                .collect();
            let mut out = vec![0; converter.out_len()];
            let mut times: Vec<_> = (0..60)
                .map(|_| {
                    let start = std::time::Instant::now();
                    converter.rows(&raw, 0..1080, &mut out);
                    start.elapsed()
                })
                .collect();
            times.sort();
            let start = std::time::Instant::now();
            for _ in 0..60 {
                converter.convert(&raw, &mut out);
            }
            println!(
                "{layout:?} {light:?}: {:?} on one thread, {:?} as used",
                times[30],
                start.elapsed() / 60
            );
        }
    }
}
