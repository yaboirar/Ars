//! Exact W3C CSS `corner-shape: squircle` (superellipse(2), exponent n = 4) helpers.
use eframe::egui::{
    Color32, FontId, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2,
};
use std::f32::consts::FRAC_PI_2;

/// Generate clockwise vertices for an exact CSS `corner-shape: squircle`
/// (`superellipse(2)` -> |x/r|^4 + |y/r|^4 = 1 inside each r x r corner quadrant).
/// When `top_only` is true, only the top two corners use squircle curvature while the
/// bottom corners stay square (ideal for table headers flush with rows).
pub fn squircle_points_ex(rect: Rect, radius: f32, top_only: bool) -> Vec<Pos2> {
    if !rect.is_finite() || !radius.is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return Vec::new();
    }
    let r = radius
        .max(0.0)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5);
    if r < 0.5 {
        return vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
    }
    let steps = 8usize;
    let mut pts = Vec::with_capacity((steps + 1) * 4);
    let mut push = |pos: Pos2| {
        if pts
            .last()
            .is_none_or(|prev: &Pos2| prev.distance_sq(pos) > 1e-4)
        {
            pts.push(pos);
        }
    };

    let l = rect.left();
    let rt = rect.right();
    let t = rect.top();
    let b = rect.bottom();

    // Exact superellipse(2): (cos(a)^0.5, sin(a)^0.5) satisfies x^4 + y^4 = 1.
    // Top-right corner: center at (rt - r, t + r), angle from 0 (top) to pi/2 (right)
    let tr_c = Pos2::new(rt - r, t + r);
    for i in 0..=steps {
        let a = FRAC_PI_2 * (i as f32 / steps as f32);
        let dx = r * a.sin().sqrt();
        let dy = r * a.cos().sqrt();
        push(Pos2::new(tr_c.x + dx, tr_c.y - dy));
    }

    if top_only {
        push(Pos2::new(rt, b));
        push(Pos2::new(l, b));
    } else {
        // Bottom-right corner: center at (rt - r, b - r), angle from 0 (right) to pi/2 (bottom)
        let br_c = Pos2::new(rt - r, b - r);
        for i in 0..=steps {
            let a = FRAC_PI_2 * (i as f32 / steps as f32);
            let dx = r * a.cos().sqrt();
            let dy = r * a.sin().sqrt();
            push(Pos2::new(br_c.x + dx, br_c.y + dy));
        }

        // Bottom-left corner: center at (l + r, b - r), angle from 0 (bottom) to pi/2 (left)
        let bl_c = Pos2::new(l + r, b - r);
        for i in 0..=steps {
            let a = FRAC_PI_2 * (i as f32 / steps as f32);
            let dx = r * a.sin().sqrt();
            let dy = r * a.cos().sqrt();
            push(Pos2::new(bl_c.x - dx, bl_c.y + dy));
        }
    }

    // Top-left corner: center at (l + r, t + r), angle from 0 (left) to pi/2 (top)
    let tl_c = Pos2::new(l + r, t + r);
    for i in 0..=steps {
        let a = FRAC_PI_2 * (i as f32 / steps as f32);
        let dx = r * a.cos().sqrt();
        let dy = r * a.sin().sqrt();
        push(Pos2::new(tl_c.x - dx, tl_c.y - dy));
    }
    pts
}

pub fn squircle_points(rect: Rect, radius: f32) -> Vec<Pos2> {
    squircle_points_ex(rect, radius, false)
}

pub fn paint_squircle_filled(painter: &Painter, rect: Rect, radius: f32, fill: Color32) {
    if fill == Color32::TRANSPARENT || fill.a() == 0 {
        return;
    }
    let pts = squircle_points(rect, radius);
    if pts.len() >= 3 {
        painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
    }
}

#[allow(dead_code)]
pub fn paint_squircle_top_filled(painter: &Painter, rect: Rect, radius: f32, fill: Color32) {
    if fill == Color32::TRANSPARENT || fill.a() == 0 {
        return;
    }
    let pts = squircle_points_ex(rect, radius, true);
    if pts.len() >= 3 {
        painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
    }
}

pub fn paint_squircle_stroke(painter: &Painter, rect: Rect, radius: f32, stroke: Stroke) {
    if !stroke.width.is_finite()
        || stroke.width <= 0.0
        || stroke.color == Color32::TRANSPARENT
        || stroke.color.a() == 0
    {
        return;
    }
    let inset = stroke.width * 0.5;
    let pts = squircle_points(rect.shrink(inset), (radius - inset).max(0.0));
    if pts.len() >= 3 {
        painter.add(Shape::closed_line(pts, stroke));
    }
}

pub fn paint_squircle(painter: &Painter, rect: Rect, radius: f32, fill: Color32, stroke: Stroke) {
    if fill != Color32::TRANSPARENT {
        paint_squircle_filled(painter, rect, radius, fill);
    }
    paint_squircle_stroke(painter, rect, radius, stroke);
}

fn padded(text: Vec2, min_size: Vec2) -> Vec2 {
    (text + Vec2::new(28.0, 16.0)).max(min_size)
}

/// The size `squircle_button` takes for this label, for laying things out around it.
pub fn button_size(painter: &Painter, label: &str, font: FontId, min_size: Vec2) -> Vec2 {
    let galley = painter.layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    padded(galley.size(), min_size)
}

#[allow(clippy::too_many_arguments)]
pub fn squircle_button(
    ui: &mut Ui,
    label: &str,
    font: FontId,
    min_size: Vec2,
    radius: f32,
    fill: Color32,
    hover_fill: Color32,
    active_fill: Color32,
    border: Color32,
    hover_border: Color32,
    text_color: Color32,
    enabled: bool,
    explicit_rect: Option<Rect>,
    id_override: Option<Id>,
) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, text_color);
    let desired = padded(galley.size(), min_size);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = if let Some(r) = explicit_rect {
        let id = id_override.unwrap_or_else(|| ui.next_auto_id());
        let resp = ui.interact(r, id, sense);
        (r, resp)
    } else {
        let (r, resp) = ui.allocate_exact_size(desired, sense);
        (r, resp)
    };
    let (bg, stroke_col, ink) = if !enabled {
        (
            fill.gamma_multiply(0.55),
            border.gamma_multiply(0.55),
            text_color.gamma_multiply(0.5),
        )
    } else if response.is_pointer_button_down_on() {
        (active_fill, hover_border, text_color)
    } else if response.hovered() {
        (hover_fill, hover_border, text_color)
    } else {
        (fill, border, text_color)
    };
    paint_squircle(
        ui.painter(),
        rect,
        radius,
        bg,
        Stroke::new(1.0_f32, stroke_col),
    );
    ui.painter().galley_with_override_text_color(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
    if enabled && response.hovered() {
        ui.ctx()
            .set_cursor_icon(eframe::egui::CursorIcon::PointingHand);
    }
    response.widget_info(|| {
        eframe::egui::WidgetInfo::labeled(eframe::egui::WidgetType::Button, enabled, label)
    });
    response
}

#[allow(clippy::too_many_arguments)]
pub fn squircle_text_box(
    ui: &mut Ui,
    radius: f32,
    fill: Color32,
    border: Color32,
    focused_border: Color32,
    height: f32,
    width: Option<f32>,
    add_contents: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let w = width.unwrap_or_else(|| ui.available_width());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let bg_idx = ui.painter().add(Shape::Noop);
    let inner = rect.shrink2(Vec2::new(2.0, 1.0));
    let mut child = ui.new_child(eframe::egui::UiBuilder::new().max_rect(inner).layout(
        eframe::egui::Layout::left_to_right(eframe::egui::Align::Center),
    ));
    let resp = add_contents(&mut child);
    let stroke_col = if resp.has_focus() {
        focused_border
    } else {
        border
    };
    let mut shapes = Vec::with_capacity(2);
    let fill_pts = squircle_points(rect, radius);
    if fill_pts.len() >= 3 {
        shapes.push(Shape::convex_polygon(fill_pts, fill, Stroke::NONE));
    }
    let stroke_pts = squircle_points(rect.shrink(0.5), (radius - 0.5).max(0.0));
    if stroke_pts.len() >= 3 {
        shapes.push(Shape::closed_line(
            stroke_pts,
            Stroke::new(1.0_f32, stroke_col),
        ));
    }
    ui.painter().set(bg_idx, Shape::Vec(shapes));
    resp
}
