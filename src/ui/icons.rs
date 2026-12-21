//! Custom rounded-geometric vector icons built from scratch for Ars.
use super::Page;
use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};
use std::f32::consts::TAU;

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
        Page::Settings => {
            // Smooth 6-tooth rounded cogwheel + center hub.
            let steps = 72;
            let points: Vec<Pos2> = (0..steps)
                .map(|i| {
                    let angle = i as f32 * TAU / steps as f32;
                    // Raised-cosine plateau wave gives rounded teeth with clean flats.
                    let wave = (6.0 * angle).cos();
                    let tooth = (wave * 2.2).clamp(-1.0, 1.0) * 0.5 + 0.5;
                    let radius = 5.4 + 2.35 * tooth;
                    c + Vec2::angled(angle) * radius
                })
                .collect();
            painter.add(Shape::closed_line(points, Stroke::new(w, color)));
            painter.circle_stroke(c, 2.5, Stroke::new(w, color));
        }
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
    let w = 1.35_f32;
    match page {
        Page::Settings => {
            let steps = 60;
            let points: Vec<Pos2> = (0..steps)
                .map(|i| {
                    let angle = i as f32 * TAU / steps as f32;
                    let wave = (6.0 * angle).cos();
                    let tooth = (wave * 2.2).clamp(-1.0, 1.0) * 0.5 + 0.5;
                    let radius = 3.9 + 1.65 * tooth;
                    c + Vec2::angled(angle) * radius
                })
                .collect();
            painter.add(Shape::closed_line(points, Stroke::new(w, color)));
            painter.circle_stroke(c, 1.85, Stroke::new(w, color));
        }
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
    painter.text(
        c + Vec2::new(0.0, 0.5),
        eframe::egui::Align2::CENTER_CENTER,
        "ABC",
        eframe::egui::FontId::new(
            8.8,
            eframe::egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        color,
    );
}

pub fn remux_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Clean circular swap arrows around a small play triangle.
    let r = 7.1_f32;
    let w = 1.5_f32;
    let arc_pts = |start_deg: f32, end_deg: f32| -> Vec<Pos2> {
        let steps = 16;
        (0..=steps)
            .map(|i| {
                let deg = start_deg + (end_deg - start_deg) * (i as f32 / steps as f32);
                let a = deg.to_radians();
                c + Vec2::new(a.cos(), a.sin()) * r
            })
            .collect()
    };
    let top_end = -25.0_f32;
    let bot_end = 155.0_f32;
    rounded_polyline(painter, arc_pts(-150.0, top_end), w, color);
    rounded_polyline(painter, arc_pts(30.0, bot_end), w, color);
    let draw_tip = |deg: f32| {
        let a = deg.to_radians();
        let tip = c + Vec2::new(a.cos(), a.sin()) * r;
        let radial = Vec2::new(a.cos(), a.sin());
        let tangent = Vec2::new(-a.sin(), a.cos());
        let head = vec![
            tip - tangent * 2.9 + radial * 1.9,
            tip + tangent * 0.2,
            tip - tangent * 2.6 - radial * 2.2,
        ];
        rounded_polyline(painter, head, 1.4, color);
    };
    draw_tip(top_end);
    draw_tip(bot_end);
    painter.add(Shape::convex_polygon(
        vec![
            c + Vec2::new(-1.5, -2.5),
            c + Vec2::new(2.6, 0.0),
            c + Vec2::new(-1.5, 2.5),
        ],
        color,
        Stroke::NONE,
    ));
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
    // Rounded shield/pulse outline symbolizing diagnostics & repair.
    let pts = filleted_open_path(
        &[
            c + Vec2::new(-8.0, 0.0),
            c + Vec2::new(-4.5, 0.0),
            c + Vec2::new(-2.2, -6.0),
            c + Vec2::new(1.5, 6.2),
            c + Vec2::new(4.2, -2.5),
            c + Vec2::new(5.6, 0.0),
            c + Vec2::new(8.2, 0.0),
        ],
        0.8,
        3,
    );
    rounded_polyline(painter, pts, 1.7, color);
}

pub fn recover_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Parametric open-end wrench (circular head, crisp jaw notch, hollow rounded handle).
    let head_c = c + Vec2::new(2.5, -2.5);
    let head_r = 4.4_f32;
    let butt_c = c + Vec2::new(-4.8, 4.8);
    let hw = 1.75_f32;
    let join_half = (hw / head_r).asin();
    let handle_angle = 135.0_f32.to_radians();
    let u = Vec2::new(
        std::f32::consts::FRAC_1_SQRT_2,
        -std::f32::consts::FRAC_1_SQRT_2,
    );
    let v = Vec2::new(
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    );

    let mut pts = Vec::with_capacity(40);
    // 1. Lower head arc (lower jaw tip -> lower neck).
    let lh_start = (-12.0_f32).to_radians();
    let lh_end = handle_angle - join_half;
    for i in 0..=12 {
        let a = lh_start + (lh_end - lh_start) * (i as f32 / 12.0);
        pts.push(head_c + Vec2::angled(a) * head_r);
    }
    // 2. Rounded handle butt arc (lower edge -> tip -> upper edge).
    let b_start = 45.0_f32.to_radians();
    let b_end = 225.0_f32.to_radians();
    for i in 0..=10 {
        let a = b_start + (b_end - b_start) * (i as f32 / 10.0);
        pts.push(butt_c + Vec2::angled(a) * hw);
    }
    // 3. Upper head arc (upper neck -> upper jaw tip).
    let uh_start = handle_angle + join_half;
    let uh_end = 282.0_f32.to_radians();
    for i in 0..=12 {
        let a = uh_start + (uh_end - uh_start) * (i as f32 / 12.0);
        pts.push(head_c + Vec2::angled(a) * head_r);
    }
    // 4. Inner jaw notch (upper inner corner -> lower inner corner).
    pts.push(head_c + u * 0.55 - v * 1.85);
    pts.push(head_c + u * 0.55 + v * 1.85);

    painter.add(Shape::closed_line(pts, Stroke::new(1.4_f32, color)));
}

pub fn tracks_tool(painter: &Painter, c: Pos2, color: Color32) {
    // Speaker cone with two curved sound waves (volume-2 style).
    let w = 1.55_f32;
    let cone_corners = [
        c + Vec2::new(-6.8, -2.2),
        c + Vec2::new(-4.0, -2.2),
        c + Vec2::new(-1.2, -5.0),
        c + Vec2::new(-1.2, 5.0),
        c + Vec2::new(-4.0, 2.2),
        c + Vec2::new(-6.8, 2.2),
    ];
    let cone = filleted_closed_path(&cone_corners, 0.85, 3);
    painter.add(Shape::closed_line(cone, Stroke::new(w, color)));

    let arc_center = c + Vec2::new(-0.4, 0.0);
    let draw_wave = |radius: f32, half_deg: f32, steps: usize| {
        let start = (-half_deg).to_radians();
        let end = half_deg.to_radians();
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = start + (end - start) * (i as f32 / steps as f32);
                arc_center + Vec2::angled(a) * radius
            })
            .collect();
        rounded_polyline(painter, pts, w, color);
    };
    draw_wave(3.4, 46.0, 12);
    draw_wave(6.2, 52.0, 14);
}
