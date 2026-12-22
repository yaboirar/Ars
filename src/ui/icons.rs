//! Custom rounded-geometric vector icons built from scratch for Ars.
use super::Page;
use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};

fn rounded_segment(painter: &Painter, a: Pos2, b: Pos2, width: f32, color: Color32) {
    let r = width * 0.5;
    painter.line_segment([a, b], Stroke::new(width, color));
    painter.circle_filled(a, r, color);
    painter.circle_filled(b, r, color);
}

fn rounded_polyline(painter: &Painter, points: Vec<Pos2>, width: f32, color: Color32) {
    if points.len() < 2 {
        return;
    }
    let first = points[0];
    let last = *points.last().unwrap();
    let r = width * 0.5;
    painter.add(Shape::line(points, Stroke::new(width, color)));
    painter.circle_filled(first, r, color);
    painter.circle_filled(last, r, color);
}

/// Trace a polyline with smooth circular fillets at interior corners.
fn filleted_open_path(corners: &[Pos2], radius: f32, segments: usize) -> Vec<Pos2> {
    if corners.len() < 3 {
        return corners.to_vec();
    }
    let mut out = Vec::with_capacity(corners.len() * (segments + 1));
    out.push(corners[0]);
    for i in 1..corners.len() - 1 {
        let prev = corners[i - 1];
        let curr = corners[i];
        let next = corners[i + 1];
        let v1 = prev - curr;
        let v2 = next - curr;
        let len1 = v1.length();
        let len2 = v2.length();
        if len1 < 1e-3 || len2 < 1e-3 {
            out.push(curr);
            continue;
        }
        let d1 = v1 / len1;
        let d2 = v2 / len2;
        let max_r = (len1 * 0.45).min(len2 * 0.45).min(radius);
        let p_start = curr + d1 * max_r;
        let p_end = curr + d2 * max_r;
        for step in 0..=segments {
            let t = step as f32 / segments as f32;
            let inv = 1.0 - t;
            // Quadratic Bezier through the corner produces a crisp visual fillet.
            let pt = p_start.to_vec2() * (inv * inv)
                + curr.to_vec2() * (2.0 * inv * t)
                + p_end.to_vec2() * (t * t);
            out.push(pt.to_pos2());
        }
    }
    out.push(*corners.last().unwrap());
    out
}

/// Trace a closed polygon with smooth circular fillets at every corner.
fn filleted_closed_path(corners: &[Pos2], radius: f32, segments: usize) -> Vec<Pos2> {
    let n = corners.len();
    if n < 3 {
        return corners.to_vec();
    }
    let mut out = Vec::with_capacity(n * (segments + 1));
    for i in 0..n {
        let prev = corners[(i + n - 1) % n];
        let curr = corners[i];
        let next = corners[(i + 1) % n];
        let v1 = prev - curr;
        let v2 = next - curr;
        let len1 = v1.length();
        let len2 = v2.length();
        if len1 < 1e-3 || len2 < 1e-3 {
            out.push(curr);
            continue;
        }
        let d1 = v1 / len1;
        let d2 = v2 / len2;
        let max_r = (len1 * 0.45).min(len2 * 0.45).min(radius);
        let p_start = curr + d1 * max_r;
        let p_end = curr + d2 * max_r;
        for step in 0..=segments {
            let t = step as f32 / segments as f32;
            let inv = 1.0 - t;
            let pt = p_start.to_vec2() * (inv * inv)
                + curr.to_vec2() * (2.0 * inv * t)
                + p_end.to_vec2() * (t * t);
            out.push(pt.to_pos2());
        }
    }
    out
}

/// The tool icons share one 16 by 16 grid, one line weight and rounded corners, so they
/// read as a single set. `scale` is the number of points per grid unit.
struct Glyph<'a> {
    painter: &'a Painter,
    c: Pos2,
    scale: f32,
    color: Color32,
}

impl<'a> Glyph<'a> {
    fn tool(painter: &'a Painter, c: Pos2, color: Color32) -> Self {
        Self {
            painter,
            c,
            scale: 1.125,
            color,
        }
    }

    fn at(&self, (x, y): (f32, f32)) -> Pos2 {
        self.c + Vec2::new(x - 8.0, y - 8.0) * self.scale
    }

    fn width(&self) -> f32 {
        1.45 * self.scale
    }

    fn open(&self, points: &[(f32, f32)]) {
        let corners: Vec<Pos2> = points.iter().map(|p| self.at(*p)).collect();
        self.line(filleted_open_path(&corners, 0.55 * self.scale, 3));
    }

    /// The end caps are a touch narrower than the line: at full width their soft edge
    /// makes them look like dots.
    fn line(&self, path: Vec<Pos2>) {
        let ends = [path[0], path[path.len() - 1]];
        self.painter
            .add(Shape::line(path, Stroke::new(self.width(), self.color)));
        for end in ends {
            self.painter
                .circle_filled(end, self.width() * 0.36, self.color);
        }
    }

    fn closed(&self, points: &[(f32, f32)]) {
        let corners: Vec<Pos2> = points.iter().map(|p| self.at(*p)).collect();
        let path = filleted_closed_path(&corners, 0.55 * self.scale, 3);
        self.painter.add(Shape::closed_line(
            path,
            Stroke::new(self.width(), self.color),
        ));
    }

    fn arc(&self, center: (f32, f32), radius: f32, from_deg: f32, to_deg: f32) {
        let path = arc_points(center, radius, from_deg, to_deg);
        self.line(path.into_iter().map(|p| self.at(p)).collect());
    }

    fn ring(&self, center: (f32, f32), radius: f32) {
        self.painter.circle_stroke(
            self.at(center),
            radius * self.scale,
            Stroke::new(self.width(), self.color),
        );
    }
}

fn arc_points(center: (f32, f32), radius: f32, from_deg: f32, to_deg: f32) -> Vec<(f32, f32)> {
    let steps = 14;
    (0..=steps)
        .map(|i| {
            let deg = from_deg + (to_deg - from_deg) * (i as f32 / steps as f32);
            let (sin, cos) = deg.to_radians().sin_cos();
            (center.0 + cos * radius, center.1 + sin * radius)
        })
        .collect()
}

/// Two sliders, for Settings.
fn sliders(g: &Glyph) {
    g.open(&[(2.0, 5.0), (9.2, 5.0)]);
    g.open(&[(12.8, 5.0), (14.0, 5.0)]);
    g.ring((11.0, 5.0), 1.8);
    g.open(&[(2.0, 11.0), (3.2, 11.0)]);
    g.open(&[(6.8, 11.0), (14.0, 11.0)]);
    g.ring((5.0, 11.0), 1.8);
}

pub fn info_circle(painter: &Painter, c: Pos2, radius: f32, color: Color32) {
    let w = (radius * 0.215).clamp(1.15, 1.65);
    painter.circle_stroke(c, radius, Stroke::new(w, color));
    let dot_r = (radius * 0.125).clamp(0.8, 1.15);
    painter.circle_filled(c + Vec2::new(0.0, -radius * 0.42), dot_r, color);
    rounded_segment(
        painter,
        c + Vec2::new(0.0, -radius * 0.06),
        c + Vec2::new(0.0, radius * 0.44),
        w,
        color,
    );
}

pub fn nav(painter: &Painter, c: Pos2, page: Page, color: Color32) {
    let w = 1.6_f32;
    match page {
        Page::Home | Page::Welcome => {
            // Softly pitched roof with a rounded apex.
            let roof = filleted_open_path(
                &[
                    c + Vec2::new(-7.6, -0.6),
                    c + Vec2::new(0.0, -7.2),
                    c + Vec2::new(7.6, -0.6),
                ],
                1.6,
                4,
            );
            rounded_polyline(painter, roof, w, color);
            // House walls with rounded lower corners.
            let walls = filleted_open_path(
                &[
                    c + Vec2::new(-5.4, -2.0),
                    c + Vec2::new(-5.4, 6.4),
                    c + Vec2::new(5.4, 6.4),
                    c + Vec2::new(5.4, -2.0),
                ],
                1.8,
                4,
            );
            rounded_polyline(painter, walls, w, color);
            // Centered rounded doorway.
            let door = filleted_open_path(
                &[
                    c + Vec2::new(-2.0, 6.4),
                    c + Vec2::new(-2.0, 1.6),
                    c + Vec2::new(2.0, 1.6),
                    c + Vec2::new(2.0, 6.4),
                ],
                1.2,
                3,
            );
            rounded_polyline(painter, door, w, color);
        }
        Page::Settings => sliders(&Glyph {
            painter,
            c,
            scale: 1.2,
            color,
        }),
        Page::Configuration => {
            // Three horizontal sliders with clean circular knobs.
            let rows = [(-5.6_f32, -2.8_f32), (0.0, 2.8), (5.6, -1.6)];
            let left = -7.2_f32;
            let right = 7.2_f32;
            let knob_r = 1.75_f32;
            let stroke_w = 1.5_f32;
            for (y, knob_x) in rows {
                let l_end = knob_x - knob_r;
                if l_end > left + 0.4 {
                    rounded_segment(
                        painter,
                        c + Vec2::new(left, y),
                        c + Vec2::new(l_end, y),
                        stroke_w,
                        color,
                    );
                }
                let r_start = knob_x + knob_r;
                if right > r_start + 0.4 {
                    rounded_segment(
                        painter,
                        c + Vec2::new(r_start, y),
                        c + Vec2::new(right, y),
                        stroke_w,
                        color,
                    );
                }
                painter.circle_stroke(
                    c + Vec2::new(knob_x, y),
                    knob_r,
                    Stroke::new(stroke_w, color),
                );
            }
        }
        Page::About => {
            info_circle(painter, c, 7.2, color);
        }
    }
}

pub fn nav_small(painter: &Painter, c: Pos2, page: Page, color: Color32) {
    match page {
        Page::Settings => sliders(&Glyph {
            painter,
            c,
            scale: 0.95,
            color,
        }),
        Page::About => {
            info_circle(painter, c, 5.4, color);
        }
        _ => nav(painter, c, page, color),
    }
}

pub fn close(painter: &Painter, c: Pos2, half: f32, width: f32, color: Color32) {
    rounded_segment(
        painter,
        c + Vec2::new(-half, -half),
        c + Vec2::new(half, half),
        width,
        color,
    );
    rounded_segment(
        painter,
        c + Vec2::new(half, -half),
        c + Vec2::new(-half, half),
        width,
        color,
    );
}

pub fn filter(painter: &Painter, c: Pos2, color: Color32) {
    // Modern 3-bar descending filter icon (rounded pill caps, clean at any size).
    let w = 1.75_f32;
    rounded_segment(
        painter,
        c + Vec2::new(-7.0, -4.6),
        c + Vec2::new(7.0, -4.6),
        w,
        color,
    );
    rounded_segment(
        painter,
        c + Vec2::new(-4.5, 0.0),
        c + Vec2::new(4.5, 0.0),
        w,
        color,
    );
    rounded_segment(
        painter,
        c + Vec2::new(-2.0, 4.6),
        c + Vec2::new(2.0, 4.6),
        w,
        color,
    );
}

pub fn refresh(painter: &Painter, c: Pos2, radius: f32, color: Color32) {
    // Modern dual opposing curved-arrow sync/refresh icon with crisp filled arrowheads.
    let width = 1.6_f32;
    let steps = 16usize;
    let draw_half = |start_deg: f32, sweep_deg: f32| {
        let start = start_deg.to_radians();
        let end = (start_deg + sweep_deg).to_radians();
        let arc: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = start + (end - start) * (i as f32 / steps as f32);
                c + Vec2::angled(a) * radius
            })
            .collect();
        let tip = *arc.last().unwrap();
        rounded_polyline(painter, arc, width, color);
        let tangent = Vec2::new(-end.sin(), end.cos());
        let normal = Vec2::new(-tangent.y, tangent.x);
        let head_len = (radius * 0.44).clamp(2.4, 3.3);
        let head_w = (radius * 0.34).clamp(1.8, 2.5);
        let tri = vec![
            tip + tangent * (head_len * 0.45),
            tip - tangent * (head_len * 0.65) + normal * head_w,
            tip - tangent * (head_len * 0.65) - normal * head_w,
        ];
        painter.add(Shape::convex_polygon(tri, color, Stroke::NONE));
    };
    // Top arc sweeping clockwise toward top-right; bottom arc sweeping clockwise toward bottom-left.
    draw_half(-152.0, 128.0);
    draw_half(28.0, 128.0);
}

pub fn trash(painter: &Painter, c: Pos2, color: Color32) {
    let w = 1.45_f32;
    // Lid bar.
    rounded_segment(
        painter,
        c + Vec2::new(-5.8, -3.8),
        c + Vec2::new(5.8, -3.8),
        w,
        color,
    );
    // Rounded lid handle.
    let handle = filleted_open_path(
        &[
            c + Vec2::new(-2.2, -3.8),
            c + Vec2::new(-2.2, -6.2),
            c + Vec2::new(2.2, -6.2),
            c + Vec2::new(2.2, -3.8),
        ],
        1.1,
        3,
    );
    rounded_polyline(painter, handle, w, color);
    // Tapered bin body with rounded bottom corners.
    let body = filleted_open_path(
        &[
            c + Vec2::new(-4.4, -3.5),
            c + Vec2::new(-3.6, 6.2),
            c + Vec2::new(3.6, 6.2),
            c + Vec2::new(4.4, -3.5),
        ],
        1.6,
        4,
    );
    rounded_polyline(painter, body, w, color);
    // Two subtle vertical ribs.
    for x in [-1.5_f32, 1.5] {
        rounded_segment(
            painter,
            c + Vec2::new(x, -1.2),
            c + Vec2::new(x, 3.5),
            1.2,
            color,
        );
    }
}

pub fn window_minimize(painter: &Painter, c: Pos2, color: Color32) {
    let y = c.y.round() + 0.5;
    rounded_segment(
        painter,
        Pos2::new(c.x - 4.8, y),
        Pos2::new(c.x + 4.8, y),
        1.3,
        color,
    );
}

pub fn window_maximize(painter: &Painter, c: Pos2, color: Color32) {
    let rect = Rect::from_center_size(c, Vec2::splat(9.5));
    painter.rect_stroke(rect, 1.8, Stroke::new(1.3_f32, color), StrokeKind::Inside);
}

pub fn window_restore(painter: &Painter, c: Pos2, color: Color32) {
    let front = Rect::from_min_size(c + Vec2::new(-4.8, -2.4), Vec2::splat(7.4));
    painter.rect_stroke(front, 1.6, Stroke::new(1.3_f32, color), StrokeKind::Inside);
    // Back window corner peeking behind the top-right edge.
    let back = filleted_open_path(
        &[
            c + Vec2::new(-2.2, -2.4),
            c + Vec2::new(-2.2, -4.8),
            c + Vec2::new(4.8, -4.8),
            c + Vec2::new(4.8, 2.2),
            c + Vec2::new(2.4, 2.2),
        ],
        1.5,
        3,
    );
    rounded_polyline(painter, back, 1.3, color);
}

pub fn window_close(painter: &Painter, c: Pos2, color: Color32) {
    close(painter, c, 4.4, 1.35, color);
}

pub fn checkbox_mark(painter: &Painter, cb: Rect, color: Color32) {
    let c = cb.center();
    let s = cb.width().min(cb.height());
    let pts = vec![
        c + Vec2::new(-0.26 * s, 0.02 * s),
        c + Vec2::new(-0.06 * s, 0.21 * s),
        c + Vec2::new(0.26 * s, -0.21 * s),
    ];
    rounded_polyline(painter, pts, (s * 0.115).clamp(1.5, 2.0), color);
}

pub fn checkbox_dash(painter: &Painter, cb: Rect, color: Color32) {
    rounded_segment(
        painter,
        cb.center() - Vec2::new(4.0, 0.0),
        cb.center() + Vec2::new(4.0, 0.0),
        1.85,
        color,
    );
}

pub fn minus(painter: &Painter, c: Pos2, color: Color32) {
    rounded_segment(
        painter,
        c - Vec2::new(4.5, 0.0),
        c + Vec2::new(4.5, 0.0),
        1.75,
        color,
    );
}

pub fn plus(painter: &Painter, c: Pos2, color: Color32) {
    rounded_segment(
        painter,
        c - Vec2::new(4.5, 0.0),
        c + Vec2::new(4.5, 0.0),
        1.75,
        color,
    );
    rounded_segment(
        painter,
        c - Vec2::new(0.0, 4.5),
        c + Vec2::new(0.0, 4.5),
        1.75,
        color,
    );
}

pub fn chevron_down(painter: &Painter, c: Pos2, color: Color32) {
    let pts = filleted_open_path(
        &[
            c + Vec2::new(-4.5, -2.25),
            c + Vec2::new(0.0, 2.25),
            c + Vec2::new(4.5, -2.25),
        ],
        1.2,
        4,
    );
    rounded_polyline(painter, pts, 1.55, color);
}

pub fn chevron_up(painter: &Painter, c: Pos2, color: Color32) {
    let pts = filleted_open_path(
        &[
            c + Vec2::new(-4.5, 2.25),
            c + Vec2::new(0.0, -2.25),
            c + Vec2::new(4.5, 2.25),
        ],
        1.2,
        4,
    );
    rounded_polyline(painter, pts, 1.55, color);
}

pub fn arrow_up(painter: &Painter, c: Pos2, color: Color32) {
    arrow(painter, c, -1.0, color);
}

pub fn arrow_down(painter: &Painter, c: Pos2, color: Color32) {
    arrow(painter, c, 1.0, color);
}

fn arrow(painter: &Painter, c: Pos2, way: f32, color: Color32) {
    let at = |x: f32, y: f32| c + Vec2::new(x, y * way);
    rounded_segment(painter, at(0.0, -4.8), at(0.0, 4.8), 1.5, color);
    let head = filleted_open_path(&[at(-4.0, 0.9), at(0.0, 4.9), at(4.0, 0.9)], 0.6, 3);
    rounded_polyline(painter, head, 1.5, color);
}

pub fn chevron_right(painter: &Painter, c: Pos2, color: Color32) {
    let pts = filleted_open_path(
        &[
            c + Vec2::new(-2.25, -4.5),
            c + Vec2::new(2.25, 0.0),
            c + Vec2::new(-2.25, 4.5),
        ],
        1.2,
        4,
    );
    rounded_polyline(painter, pts, 1.55, color);
}

pub fn include_files(painter: &Painter, c: Pos2, color: Color32) {
    let rect = Rect::from_center_size(c, Vec2::splat(12.2));
    painter.rect_stroke(rect, 3.0, Stroke::new(1.5_f32, color), StrokeKind::Middle);
    let check = filleted_open_path(
        &[
            c + Vec2::new(-3.0, 0.1),
            c + Vec2::new(-0.8, 2.3),
            c + Vec2::new(3.2, -2.0),
        ],
        0.5,
        3,
    );
    rounded_polyline(painter, check, 1.55, color);
}

pub fn exclude_files(painter: &Painter, c: Pos2, color: Color32) {
    let rect = Rect::from_center_size(c, Vec2::splat(12.2));
    painter.rect_stroke(rect, 3.0, Stroke::new(1.5_f32, color), StrokeKind::Middle);
    rounded_segment(
        painter,
        c + Vec2::new(-3.2, 0.0),
        c + Vec2::new(3.2, 0.0),
        1.55,
        color,
    );
}

pub fn select_all(painter: &Painter, c: Pos2, all_selected: bool, color: Color32) {
    let front = Rect::from_center_size(c + Vec2::new(-1.3, 1.3), Vec2::splat(10.0));
    let back = filleted_open_path(
        &[
            c + Vec2::new(-1.8, -5.8),
            c + Vec2::new(5.8, -5.8),
            c + Vec2::new(5.8, 1.8),
        ],
        1.6,
        3,
    );
    rounded_polyline(painter, back, 1.4, color.gamma_multiply(0.8));
    painter.rect_stroke(front, 2.6, Stroke::new(1.45_f32, color), StrokeKind::Middle);
    if all_selected {
        let check = filleted_open_path(
            &[
                front.center() + Vec2::new(-2.4, 0.1),
                front.center() + Vec2::new(-0.6, 1.9),
                front.center() + Vec2::new(2.6, -1.7),
            ],
            0.4,
            3,
        );
        rounded_polyline(painter, check, 1.45, color);
    }
}

pub fn compact_list(painter: &Painter, c: Pos2, color: Color32) {
    for row in 0..4 {
        let y = c.y - 4.5 + row as f32 * 3.0;
        rounded_segment(
            painter,
            Pos2::new(c.x - 6.0, y),
            Pos2::new(c.x + 6.0, y),
            1.5,
            color,
        );
    }
}

pub fn magnifier(painter: &Painter, c: Pos2, color: Color32) {
    let lens = c + Vec2::new(-1.4, -1.4);
    let r = 4.6;
    painter.circle_stroke(lens, r, Stroke::new(1.55_f32, color));
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let start = lens + Vec2::splat(diag * (r + 0.3));
    let end = lens + Vec2::splat(diag * (r + 4.0));
    rounded_segment(painter, start, end, 1.65, color);
}

pub fn rename_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Pencil.
    Glyph::tool(painter, c, color).closed(&[
        (10.8, 2.7),
        (13.3, 5.2),
        (5.6, 12.9),
        (2.5, 13.5),
        (3.1, 10.4),
    ]);
}

pub fn remux_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Two arrows going round.
    let g = Glyph::tool(painter, c, color);
    g.arc((8.0, 8.0), 5.4, -165.0, -33.0);
    g.arc((8.0, 8.0), 5.4, 15.0, 147.0);
    g.open(&[(12.9, 2.4), (12.9, 5.2), (10.0, 5.2)]);
    g.open(&[(3.1, 13.6), (3.1, 10.8), (6.0, 10.8)]);
}

pub fn sidebar_toggle(painter: &Painter, c: Pos2, color: Color32) {
    let outer = Rect::from_center_size(c, Vec2::new(15.0, 12.0));
    painter.rect_stroke(outer, 2.5, Stroke::new(1.5_f32, color), StrokeKind::Middle);
    let x = c.x - 2.6;
    painter.line_segment(
        [
            Pos2::new(x, outer.top() + 1.0),
            Pos2::new(x, outer.bottom() - 1.0),
        ],
        Stroke::new(1.4_f32, color),
    );
}

pub fn diagnose_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Heartbeat line.
    Glyph::tool(painter, c, color).open(&[
        (1.5, 8.5),
        (4.5, 8.5),
        (6.5, 3.5),
        (9.5, 12.5),
        (11.5, 8.5),
        (14.5, 8.5),
    ]);
}

pub fn recover_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Wrench: an open head on the upper right, a rounded handle to the lower left.
    let mut outline = arc_points((10.5, 5.4), 3.3, -14.0, 115.0);
    outline.extend(arc_points((3.55, 12.35), 1.2, 45.0, 225.0));
    outline.extend(arc_points((10.5, 5.4), 3.3, 155.0, 284.0));
    outline.extend([(9.6, 4.1), (10.0, 5.9), (11.8, 6.3)]);
    Glyph::tool(painter, c, color).closed(&outline);
}

pub fn tracks_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Speaker with two sound waves.
    let g = Glyph::tool(painter, c, color);
    g.closed(&[
        (2.5, 6.2),
        (4.8, 6.2),
        (8.0, 3.5),
        (8.0, 12.5),
        (4.8, 9.8),
        (2.5, 9.8),
    ]);
    g.arc((8.2, 8.0), 3.0, -42.0, 42.0);
    g.arc((8.4, 8.0), 5.4, -44.0, 44.0);
}
