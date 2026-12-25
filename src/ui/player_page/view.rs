//! Where the picture goes, and the subtitles on it.
use super::super::*;
use crate::i18n;
use crate::media::playback::{Line, Run};

/// The shape a picture is shown in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Shape {
    #[default]
    Original,
    Wide,
    Classic,
    /// Pulled to the whole area.
    Stretch,
    /// The whole area, with the edges cut off.
    Crop,
}

impl Shape {
    pub(super) const ALL: [(Self, &'static str); 5] = [
        (Self::Original, "Normal"),
        (Self::Wide, "16:9"),
        (Self::Classic, "4:3"),
        (Self::Stretch, "Stretch"),
        (Self::Crop, "Crop"),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub shape: Shape,
    pub zoom: f32,
    /// How far the middle of the picture is moved, in areas.
    pub pan: Vec2,
}

impl Default for View {
    fn default() -> Self {
        Self {
            shape: Shape::Original,
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }
}

pub(super) const ZOOMS: [f32; 5] = [1.0, 1.25, 1.5, 2.0, 3.0];

impl View {
    /// The place of a picture of this size. It reaches past the area when it is cropped or zoomed.
    pub(super) fn picture(&self, area: Rect, size: Vec2) -> Rect {
        let natural = if size.x > 0. && size.y > 0. {
            size.x / size.y
        } else {
            16. / 9.
        };
        let aspect = match self.shape {
            Shape::Original | Shape::Crop => natural,
            Shape::Wide => 16. / 9.,
            Shape::Classic => 4. / 3.,
            Shape::Stretch => area.aspect_ratio(),
        };
        let wider = aspect > area.aspect_ratio();
        let by_width = Vec2::new(area.width(), area.width() / aspect);
        let by_height = Vec2::new(area.height() * aspect, area.height());
        let fitted = if wider != (self.shape == Shape::Crop) {
            by_width
        } else {
            by_height
        };
        let size = fitted * self.zoom.clamp(1.0, 8.0);
        // Never further than its own edge.
        let room = ((size - area.size()) * 0.5).max(Vec2::ZERO);
        let pan = (self.pan * area.size()).clamp(-room, room);
        Rect::from_center_size(area.center() + pan, size)
    }

    pub(super) fn move_by(&mut self, delta: Vec2, area: Rect, size: Vec2) {
        let old = self.picture(area, size);
        self.pan = (old.center() + delta - area.center()) / area.size();
        // Keep what is really shown, so the way back starts at once.
        self.pan = (self.picture(area, size).center() - area.center()) / area.size();
    }

    pub(super) fn zoom_to(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(1.0, 8.0);
        if self.zoom == 1.0 {
            self.pan = Vec2::ZERO;
        }
    }
}

/// Keeps a line with Arabic in it to one style, because its words change places when drawn.
fn paragraphs(line: &Line) -> Vec<Vec<Run>> {
    let mut out: Vec<Vec<Run>> = vec![Vec::new()];
    for run in &line.runs {
        for (i, part) in run.text.split('\n').enumerate() {
            if i > 0 {
                out.push(Vec::new());
            }
            if !part.is_empty()
                && let Some(last) = out.last_mut()
            {
                last.push(Run {
                    text: part.to_owned(),
                    ..run.clone()
                });
            }
        }
    }
    for runs in &mut out {
        if runs.iter().any(|r| i18n::is_rtl_text(&r.text)) {
            let text: String = runs.iter().map(|r| r.text.as_str()).collect();
            runs[0].text = text;
            runs.truncate(1);
        }
    }
    out
}

fn format_of(run: &Run, size: f32) -> egui::TextFormat {
    let family = if run.bold {
        i18n::FAMILY_SUBTITLE_BOLD
    } else {
        i18n::FAMILY_SUBTITLE
    };
    let [r, g, b] = run.color.unwrap_or([255, 255, 255]);
    let color = Color32::from_rgb(r, g, b);
    let line = Stroke::new((size * 0.06).max(1.0), color);
    egui::TextFormat {
        font_id: FontId::new(size, egui::FontFamily::Name(family.into())),
        color,
        italics: run.italic,
        underline: if run.underline { line } else { Stroke::NONE },
        strikethrough: if run.strike { line } else { Stroke::NONE },
        ..Default::default()
    }
}

fn galley_of(
    painter: &egui::Painter,
    line: &Line,
    size: f32,
    width: f32,
    halign: egui::Align,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob {
        halign,
        ..Default::default()
    };
    job.wrap.max_width = width;
    let paragraphs = paragraphs(line);
    for (i, runs) in paragraphs.iter().enumerate() {
        if i > 0 {
            job.append("\n", 0.0, format_of(&Run::default(), size));
        }
        for run in runs {
            let format = format_of(run, size);
            let text = if i18n::is_rtl_text(&run.text) {
                let fits = |text: &str| {
                    let font = format.font_id.clone();
                    let galley = painter.layout_no_wrap(text.to_owned(), font, Color32::WHITE);
                    galley.size().x <= width
                };
                i18n::display_lines(&run.text, fits).join("\n")
            } else {
                i18n::display(&run.text).into_owned()
            };
            job.append(&text, 0.0, format);
        }
    }
    painter.layout_job(job)
}

/// The height of the letters for a picture of this height, in points.
fn text_size(height: f32, pixels_per_point: f32) -> f32 {
    let size = (height * 0.054).clamp(14.0, 96.0);
    // Whole steps: every other size would need its own letters while the window is resized.
    let step = 2.0 / pixels_per_point;
    (size / step).round().max(1.0) * step
}

/// Draws the subtitles of this moment on the picture. The lowest ones end above `floor`.
pub(super) fn draw_subtitles(
    painter: &egui::Painter,
    ctx: &Context,
    picture: Rect,
    lines: &[Line],
    floor: f32,
) {
    let size = text_size(picture.height(), ctx.pixels_per_point());
    let gap = size * 0.12;
    let margin = (picture.height() * 0.045).max(6.0);
    let bottom = (picture.bottom() - margin).min(floor - 8.0);
    // How much of the top, the middle and the bottom is taken, for left, middle and right.
    let mut taken = [[0.0_f32; 3]; 3];
    for line in lines {
        for run in &line.runs {
            i18n::load_fonts_for(ctx, &run.text);
        }
        let place = usize::from(line.align.clamp(1, 9) - 1);
        let (column, row) = (place % 3, place / 3);
        let halign = [egui::Align::Min, egui::Align::Center, egui::Align::Max][column];
        let width = picture.width() * 0.92;
        let galley = galley_of(painter, line, size, width, halign);
        let height = galley.size().y;
        let (x, y) = if let Some([x, y]) = line.at {
            let x = picture.left() + picture.width() * x.clamp(0.0, 1.0);
            let y = picture.top() + picture.height() * y.clamp(0.0, 1.0);
            (x, y - height * [1.0, 0.5, 0.0][row])
        } else {
            let used = &mut taken[row][column];
            let y = match row {
                0 => bottom - *used - height,
                1 => picture.center().y - height * 0.5 + *used,
                _ => picture.top() + margin + *used,
            };
            *used += height + gap;
            let side = picture.width() * 0.04;
            let x = match column {
                0 => picture.left() + side,
                1 => picture.center().x,
                _ => picture.right() - side,
            };
            (x, y)
        };
        let y = y.clamp(
            picture.top(),
            (picture.bottom().min(floor) - height).max(picture.top()),
        );
        let at = Pos2::new(x, y);
        // Netflix-style neutral legibility: soft layered drop shadow plus a whisper-thin halo,
        // avoiding thick black sticker outlines around letters.
        let shadow_rgb = edge_color(line);
        let alpha_of = |a: u8| {
            Color32::from_rgba_unmultiplied(shadow_rgb.r(), shadow_rgb.g(), shadow_rgb.b(), a)
        };
        let drop = (size * 0.052).max(1.2);
        for (offset, alpha) in [
            (Vec2::new(0.0, drop * 0.95), 145),
            (Vec2::new(drop * 0.55, drop * 1.1), 130),
            (Vec2::new(-drop * 0.35, drop * 0.8), 90),
        ] {
            painter.galley_with_override_text_color(
                at + offset,
                Arc::clone(&galley),
                alpha_of(alpha),
            );
        }
        let halo = (size * 0.024).max(0.6);
        let halo_ink = alpha_of(110);
        for dir in [
            Vec2::new(-halo, 0.0),
            Vec2::new(halo, 0.0),
            Vec2::new(0.0, -halo),
            Vec2::new(0.0, halo),
        ] {
            painter.galley_with_override_text_color(at + dir, Arc::clone(&galley), halo_ink);
        }
        painter.galley(at, galley, Color32::WHITE);
    }
}

/// Black, or white around letters that are nearly black themselves.
fn edge_color(line: &Line) -> Color32 {
    let dark = |c: [u8; 3]| c.iter().all(|v| *v < 60);
    let all_dark = line.runs.iter().all(|r| r.color.is_some_and(dark));
    if all_dark && !line.runs.is_empty() {
        Color32::from_white_alpha(220)
    } else {
        Color32::from_black_alpha(235)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect::from_min_max(Pos2::new(100., 50.), Pos2::new(900., 550.));
    const HD: Vec2 = Vec2::new(1920., 1080.);

    #[test]
    fn a_picture_fits_fills_or_covers_its_area() {
        let place = |shape| {
            let view = View {
                shape,
                ..View::default()
            };
            view.picture(AREA, HD)
        };
        assert_eq!(place(Shape::Original).size(), Vec2::new(800., 450.));
        let classic = place(Shape::Classic).size();
        assert!((classic - Vec2::new(500. * 4. / 3., 500.)).length() < 0.01);
        assert_eq!(place(Shape::Stretch), AREA);
        let crop = place(Shape::Crop);
        assert!(crop.contains_rect(AREA) && (crop.height() - 500.).abs() < 0.01);
        for shape in Shape::ALL {
            assert!((place(shape.0).center() - AREA.center()).length() < 0.01);
        }
    }

    #[test]
    fn a_zoomed_picture_can_be_moved_up_to_its_edge() {
        let mut view = View::default();
        view.zoom_to(2.0);
        view.move_by(Vec2::new(5000., 0.), AREA, HD);
        assert!((view.picture(AREA, HD).left() - AREA.left()).abs() < 0.01);
        view.move_by(Vec2::new(-10., 0.), AREA, HD);
        assert!((view.picture(AREA, HD).left() - AREA.left() + 10.).abs() < 0.01);
        view.zoom_to(1.0);
        assert_eq!(view, View::default());
    }

    #[test]
    fn subtitles_stay_on_the_picture_and_do_not_cover_each_other() {
        let ctx = Context::default();
        i18n::configure(&ctx, "en-US");
        let line = |text: &str, align, at| Line {
            runs: vec![Run {
                text: text.into(),
                ..Run::default()
            }],
            align,
            at,
        };
        let long = "This line is much too long for one row, so it has to be broken into several \
                    of them before it can be shown on a small picture like this one.";
        let lines = [
            line("First", 2, None),
            line("Second\nwith two rows", 2, None),
            line(long, 8, None),
            line("Sign", 5, Some([0.0, 1.0])),
        ];
        let picture = Rect::from_min_size(Pos2::ZERO, Vec2::new(320., 180.));
        let run = |ctx: &Context| {
            ctx.run(Default::default(), |ctx| {
                let painter = ctx.layer_painter(egui::LayerId::background());
                draw_subtitles(&painter, ctx, picture, &lines, 150.);
            })
        };
        let _ = run(&ctx);
        let shapes = run(&ctx).shapes;
        // Each one is drawn seven times for its edge and then once more.
        let places: Vec<Rect> = shapes
            .chunks(8)
            .filter_map(|layers| match &layers[7].shape {
                egui::Shape::Text(t) => Some(t.galley.rect.translate(t.pos.to_vec2())),
                _ => None,
            })
            .collect();
        assert_eq!(places.len(), 4);
        for place in &places {
            assert!(
                place.top() >= -0.01 && place.bottom() <= 150.01,
                "{place:?}"
            );
        }
        assert!(places[1].bottom() <= places[0].top());
        assert!(places[2].height() > places[0].height() * 2.);
        assert!(places[2].left() >= 0. && places[2].right() <= 320.);
    }
}
