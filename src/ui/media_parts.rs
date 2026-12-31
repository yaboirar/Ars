//! What the four media tools are built from: the list on the left, the picture with its five
//! frames, the rows of details and the bar with the main button.
use super::media_views::{MediaState, PreviewFramesState, ThumbState};
use super::*;
use std::collections::HashMap;

pub(super) fn semibold(size: f32) -> FontId {
    FontId::new(
        size,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    )
}

pub(super) fn heading(size: f32) -> FontId {
    FontId::new(
        size,
        egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
    )
}

pub(super) fn click_if(enabled: bool) -> Sense {
    if enabled {
        Sense::click()
    } else {
        Sense::hover()
    }
}

/// How the two panes of a media tool are placed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum PaneLayout {
    SideBySide,
    /// The window is narrow: the list sits above the settings.
    Stacked,
    /// The window is also short: the list keeps one row so the settings stay in reach.
    Short,
}

/// The narrowest page that still shows the list and the panel next to each other.
const SIDE_BY_SIDE: f32 = 600.;

pub(super) fn pane_layout(avail: Vec2) -> PaneLayout {
    if avail.x >= SIDE_BY_SIDE {
        PaneLayout::SideBySide
    } else if avail.y >= 400. {
        PaneLayout::Stacked
    } else {
        PaneLayout::Short
    }
}

/// Height of the upper pane in a short window: the title line and one row below it.
pub(super) const SHORT_LIST_H: f32 = 112.;

/// Splits the page into the list and the panel. In a short window the list keeps one row, unless
/// it is empty and needs its room for the drop area.
pub(super) fn split_media_panes(
    ui: &Ui,
    id_salt: &str,
    avail: Vec2,
    origin: Pos2,
    has_files: bool,
    inspector_width: &mut f32,
    p: Palette,
) -> (Rect, Rect) {
    let compact = is_compact_ui(ui.ctx());
    if pane_layout(avail) == PaneLayout::Short && !has_files {
        let page = Rect::from_min_size(origin, avail);
        let list = page.with_max_y(page.bottom() - 22.);
        return (list, page.with_min_y(list.bottom() + 6.));
    }
    if pane_layout(avail) == PaneLayout::Short {
        let top = Rect::from_min_size(origin, Vec2::new(avail.x, SHORT_LIST_H));
        let bottom = Rect::from_min_max(
            Pos2::new(origin.x, top.bottom() + 15.),
            Pos2::new(origin.x + avail.x, origin.y + avail.y),
        );
        return (top, bottom);
    }
    if avail.x < SIDE_BY_SIDE {
        let qh = (avail.y * 0.44).clamp(140., (avail.y - 200.).max(140.));
        let q = Rect::from_min_size(origin, Vec2::new(avail.x, qh));
        let y_div = (q.bottom() + 10.).round() + 0.5;
        ui.painter().line_segment(
            [
                Pos2::new(origin.x, y_div),
                Pos2::new(origin.x + avail.x, y_div),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
        );
        let i = Rect::from_min_max(
            Pos2::new(origin.x, q.bottom() + 20.),
            Pos2::new(origin.x + avail.x, origin.y + avail.y),
        );
        return (q, i);
    }

    let gap = if compact { 22. } else { 28. };
    let min_insp = 260.;
    let max_insp = (avail.x - 240. - gap).max(min_insp);
    // A smaller window takes from both sides, so file names stay readable.
    let default_w = if compact { 312_f32 } else { 352. }.min(avail.x * 0.44);
    let insp_w = (if *inspector_width > 1.0 {
        *inspector_width
    } else {
        default_w
    })
    .clamp(min_insp, max_insp);
    let qw = (avail.x - insp_w - gap).max(240.);
    let q = Rect::from_min_size(origin, Vec2::new(qw, avail.y));
    let x_div = (q.right() + gap * 0.5).round() + 0.5;

    let hit = Rect::from_center_size(
        Pos2::new(x_div, origin.y + avail.y * 0.5),
        Vec2::new(8., avail.y),
    );
    let resp = ui.interact(hit, Id::new(id_salt), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if resp.double_clicked() {
        *inspector_width = 0.0;
    } else if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        *inspector_width = (origin.x + avail.x - pos.x - gap * 0.5).clamp(min_insp, max_insp);
    }
    let line_col = if active {
        p.accent_ink.gamma_multiply(0.85)
    } else {
        p.line.gamma_multiply(0.5)
    };
    ui.painter().line_segment(
        [
            Pos2::new(x_div, origin.y),
            Pos2::new(x_div, origin.y + avail.y),
        ],
        Stroke::new(1.0_f32, line_col),
    );
    if active {
        let grip = Rect::from_center_size(
            Pos2::new(x_div, origin.y + avail.y * 0.5),
            Vec2::new(3.0, 36.0),
        );
        ui.painter().rect_filled(grip, 1.5, p.accent_ink);
    }
    let i = Rect::from_min_max(
        Pos2::new(q.right() + gap, origin.y),
        Pos2::new(origin.x + avail.x, origin.y + avail.y),
    );
    (q, i)
}

/// The box in front of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tick {
    On,
    Off,
    /// There is nothing to do with this file here.
    Locked,
    Done,
}

/// What a row says on its right.
pub(super) enum RowEnd {
    Word(String, Color32),
    Bar(f32, String),
    Link(&'static str),
}

pub(super) struct ListRow<'a> {
    pub path: &'a Path,
    /// The file its small picture comes from.
    pub picture: &'a Path,
    pub duration: Option<f64>,
    pub tick: Tick,
    pub sub: String,
    pub sub_color: Color32,
    pub end: RowEnd,
}

pub(super) struct ListSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub empty: &'static str,
    pub icon: fn(&egui::Painter, Pos2, Color32),
    pub count: usize,
    pub selected: Option<usize>,
    pub busy: bool,
    /// Every row can be removed right away, not only the open one.
    pub remove_on_all: bool,
    pub short: bool,
}

#[derive(Default)]
pub(super) struct ListEvents {
    pub select: Option<usize>,
    pub tick: Option<usize>,
    pub remove: Option<usize>,
    pub link: Option<usize>,
    pub clear: bool,
    pub pick_files: bool,
    pub pick_folder: bool,
    pub thumbs: Vec<(PathBuf, Option<f64>)>,
}

/// How far the highlight of a row reaches out on both sides, so that its box lines up with the
/// title above.
const ROW_PAD: f32 = 13.;

pub(super) fn tick_box(painter: &egui::Painter, rect: Rect, tick: Tick, p: Palette) {
    let faint = blend(p.muted, p.bg, 0.31);
    let (fill, line, width) = match tick {
        Tick::On => (p.accent_control, p.accent_control, 1.),
        Tick::Off => (Color32::TRANSPARENT, blend(p.muted, p.bg, 0.62), 1.5),
        Tick::Locked | Tick::Done => (Color32::TRANSPARENT, faint, 1.5),
    };
    let inner = rect.shrink(width * 0.5);
    squircle::paint_squircle(painter, inner, 5.5, fill, Stroke::new(width, line));
    match tick {
        Tick::On => icons::checkbox_mark(painter, rect, p.on_control),
        Tick::Done => icons::checkbox_mark(painter, rect, blend(p.muted, p.bg, 0.75)),
        Tick::Off | Tick::Locked => {}
    }
}

/// Fills the right-click menu of a row.
type RowMenu<'m> = &'m mut dyn FnMut(&mut Ui, usize);

/// The left side of a media tool. `row` describes one file; `menu` fills its right-click menu.
pub(super) fn media_list<'a>(
    ui: &mut Ui,
    pane: Rect,
    spec: &ListSpec,
    thumbs: &HashMap<PathBuf, ThumbState>,
    row: impl Fn(usize) -> ListRow<'a>,
    mut menu: Option<RowMenu<'_>>,
    p: Palette,
) -> ListEvents {
    let mut out = ListEvents::default();
    let compact = is_compact_ui(ui.ctx());
    ui.scope_builder(egui::UiBuilder::new().max_rect(pane), |ui| {
        list_header(ui, pane, spec, &mut out, p);
        ui.add_space(if compact { 6. } else { 8. });
        if spec.short {
            ui.spacing_mut().item_spacing.y = 0.;
        }
        let (line, _) = ui.allocate_exact_size(Vec2::new(pane.width() - 9., 1.), Sense::hover());
        let y = line.center().y.round() + 0.5;
        ui.painter().line_segment(
            [Pos2::new(line.left(), y), Pos2::new(line.right(), y)],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
        );
        if !spec.short {
            ui.add_space(4.);
        }
        let top = ui.cursor().top();
        if spec.count == 0 {
            let area = Rect::from_min_max(Pos2::new(pane.left(), top), pane.max);
            out.pick_files |= empty_drop_area(ui, area, spec, p);
            return;
        }
        let area = Rect::from_min_max(
            Pos2::new(pane.left() - ROW_PAD, top + 4.),
            Pos2::new(pane.right() + 4., pane.bottom()),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
            list_rows(ui, spec, thumbs, &row, &mut menu, &mut out, p);
        });
    });
    out
}

fn list_header(ui: &mut Ui, pane: Rect, spec: &ListSpec, out: &mut ListEvents, p: Palette) {
    let compact = is_compact_ui(ui.ctx());
    let hdr_h = if compact { 28. } else { 32. };
    let (hdr, _) = ui.allocate_exact_size(Vec2::new(pane.width(), hdr_h), Sense::hover());
    let mut actions = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(hdr)
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    actions.spacing_mut().item_spacing.x = 4.;
    let mut action = |name: &str, label: &str| {
        let text = tr(actions.ctx(), label);
        let resp = ghost_action(&mut actions, &(spec.id, name), text, !spec.busy, p);
        (resp.clicked(), resp.rect.left())
    };
    if spec.count > 0 {
        out.clear = action("clear", "Clear").0;
    }
    if pane.width() >= 260. {
        out.pick_folder = action("folder", "+ Folder").0;
    }
    let (files, actions_left) = action("files", "+ Files");
    out.pick_files = files;

    let title = one_line(
        ui.painter(),
        tr(ui.ctx(), spec.title),
        heading(if compact { 16. } else { 17. }),
        p.text,
        actions_left - hdr.left() - 4.,
    );
    let title_w = title.size().x;
    let y = hdr.center().y - title.size().y * 0.5;
    ui.painter().galley(Pos2::new(hdr.left(), y), title, p.text);

    let unit = if spec.count == 1 { "file" } else { "files" };
    let count = ui.painter().layout_no_wrap(
        format!("{} {}", spec.count, tr(ui.ctx(), unit)),
        FontId::proportional(12.),
        p.muted,
    );
    let at = hdr.left() + title_w + 10.;
    if at + count.size().x < actions_left {
        let y = hdr.center().y + 1. - count.size().y * 0.5;
        ui.painter().galley(Pos2::new(at, y), count, p.muted);
    }
}

/// The area shown before any file is added. Returns true when it was clicked.
fn empty_drop_area(ui: &mut Ui, area: Rect, spec: &ListSpec, p: Palette) -> bool {
    let id = Id::new((spec.id, "empty_drop"));
    drop_area(ui, area, id, spec.icon, spec.empty, !spec.busy, p)
}

/// A frame to drop files into. Returns true when it was clicked.
pub(super) fn drop_area(
    ui: &Ui,
    area: Rect,
    id: Id,
    icon: impl FnOnce(&egui::Painter, Pos2, Color32),
    text: &str,
    enabled: bool,
    p: Palette,
) -> bool {
    squircle::paint_squircle(
        ui.painter(),
        area,
        12.0,
        Color32::TRANSPARENT,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
    );
    let resp = ui.interact(area, id, click_if(enabled));
    let hov = enabled && resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(
            ui.painter(),
            area.shrink(1.0),
            11.0,
            blend(p.text, p.bg, 0.03),
        );
    }
    let c = area.center();
    icon(
        ui.painter(),
        Pos2::new(c.x, c.y - 20.),
        if hov { p.accent_ink } else { p.muted },
    );
    ui.painter().text(
        Pos2::new(c.x, c.y + 6.),
        Align2::CENTER_CENTER,
        tr(ui.ctx(), text),
        semibold(13.5),
        p.text,
    );
    ui.painter().text(
        Pos2::new(c.x, c.y + 24.),
        Align2::CENTER_CENTER,
        tr(ui.ctx(), "or click to browse"),
        FontId::proportional(12.),
        p.muted,
    );
    enabled && resp.clicked()
}

fn list_rows<'a>(
    ui: &mut Ui,
    spec: &ListSpec,
    thumbs: &HashMap<PathBuf, ThumbState>,
    row: &impl Fn(usize) -> ListRow<'a>,
    menu: &mut Option<RowMenu<'_>>,
    out: &mut ListEvents,
    p: Palette,
) {
    let compact = is_compact_ui(ui.ctx());
    let row_h = if compact { 48. } else { 54. };
    let step = row_h + 2.;
    let add_h = if compact { 34. } else { 40. };
    let mut area = egui::ScrollArea::vertical()
        .id_salt((spec.id, "list"))
        .auto_shrink([false, false]);
    if spec.short {
        ui.visuals_mut().clip_rect_margin = 0.;
        if newly_picked(ui, spec.id, spec.selected) {
            area = area.vertical_scroll_offset(spec.selected.unwrap_or(0) as f32 * step);
        }
    }
    area.show_viewport(ui, |ui, view| {
        let w = ui.available_width();
        let start = ui.max_rect().min;
        ui.set_height(step * spec.count as f32 + 4. + add_h);
        let first = (view.top() / step).floor().max(0.) as usize;
        let last = ((view.bottom() / step).ceil().max(0.) as usize).min(spec.count);
        for i in first..last {
            let rect = Rect::from_min_size(
                Pos2::new(start.x, start.y + step * i as f32),
                Vec2::new(w, row_h),
            );
            list_row(ui, rect, i, spec, thumbs, row(i), menu, out, p);
        }
        let add = Rect::from_min_size(
            Pos2::new(start.x, start.y + step * spec.count as f32 + 4.),
            Vec2::new(w, add_h),
        );
        if add.top() < ui.clip_rect().bottom() {
            out.pick_files |= add_row(ui, add, spec, p);
        }
    });
}

struct RowColumns {
    tick: Rect,
    thumb: Rect,
    text_x: f32,
}

fn row_columns(row: Rect, compact: bool) -> RowColumns {
    let y = row.center().y;
    let thumb = if compact {
        Vec2::new(48., 27.)
    } else {
        Vec2::new(56., 32.)
    };
    let tick = Rect::from_center_size(Pos2::new(row.left() + ROW_PAD + 9., y), Vec2::splat(18.));
    let thumb = Rect::from_center_size(Pos2::new(tick.right() + 10. + thumb.x * 0.5, y), thumb);
    RowColumns {
        tick,
        thumb,
        text_x: thumb.right() + 10.,
    }
}

#[allow(clippy::too_many_arguments)]
fn list_row(
    ui: &mut Ui,
    rect: Rect,
    i: usize,
    spec: &ListSpec,
    thumbs: &HashMap<PathBuf, ThumbState>,
    row: ListRow<'_>,
    menu: &mut Option<RowMenu<'_>>,
    out: &mut ListEvents,
    p: Palette,
) {
    let cols = row_columns(rect, is_compact_ui(ui.ctx()));
    let resp = ui.interact(rect, Id::new((spec.id, "row", i)), Sense::click());
    let tick_resp = ui.interact(
        cols.tick.expand2(Vec2::new(7., 12.)),
        Id::new((spec.id, "tick", i)),
        click_if(!spec.busy && matches!(row.tick, Tick::On | Tick::Off)),
    );
    let selected = spec.selected == Some(i);
    let hov = resp.hovered() || tick_resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if selected {
        squircle::paint_squircle_filled(ui.painter(), rect, 8.0, p.button);
        let pill = Rect::from_center_size(
            Pos2::new(rect.left() + 4.5, rect.center().y),
            Vec2::new(3.0, 20.0),
        );
        ui.painter().rect_filled(pill, 1.5, p.accent_control);
    } else if hov {
        squircle::paint_squircle_filled(ui.painter(), rect, 8.0, blend(p.text, p.input, 0.04));
    }
    if tick_resp.clicked() {
        out.tick = Some(i);
    } else if resp.clicked() || (menu.is_some() && resp.secondary_clicked()) {
        out.select = Some(i);
    }
    if let Some(menu) = menu {
        resp.context_menu(|ui| menu(ui, i));
    }
    tick_box(ui.painter(), cols.tick, row.tick, p);
    let name = row.path.file_name().unwrap_or_default().to_string_lossy();
    tick_resp.widget_info(|| {
        let on = row.tick == Tick::On;
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, !spec.busy, on, &*name)
    });

    let texture = match thumbs.get(row.picture) {
        Some(ThumbState::Ready(h)) => Some(h),
        _ => None,
    };
    paint_thumb(ui, cols.thumb, texture, p, 5.0, true);
    if !thumbs.contains_key(row.picture) {
        out.thumbs.push((row.picture.to_path_buf(), row.duration));
    }

    let remove_x = rect.right() - ROW_PAD - 7.;
    if !spec.busy && (spec.remove_on_all || hov || selected) {
        let at = Rect::from_center_size(Pos2::new(remove_x, rect.center().y), Vec2::splat(22.));
        let remove = ui.interact(at, Id::new((spec.id, "remove", i)), Sense::click());
        if remove.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let fill = blend(p.text, p.input, 0.08);
            squircle::paint_squircle_filled(ui.painter(), at, 6.0, fill);
        }
        let color = if remove.hovered() || selected {
            p.text
        } else {
            blend(p.muted, p.bg, 0.62)
        };
        icons::close(ui.painter(), at.center(), 4.0, 1.4, color);
        if remove.clicked() {
            out.remove = Some(i);
        }
    }

    let end_right = remove_x - 23.;
    let mid = rect.center().y;
    let end_left = match row.end {
        RowEnd::Word(word, color) => {
            let max = (rect.width() * 0.42).max(100.);
            let word = one_line(ui.painter(), &word, FontId::proportional(11.5), color, max);
            let at = Pos2::new(end_right - word.size().x, mid - word.size().y * 0.5);
            ui.painter().galley(at, word, color);
            at.x
        }
        RowEnd::Bar(frac, label) => {
            let bar = Rect::from_min_max(
                Pos2::new(end_right - 64., mid - 2.5),
                Pos2::new(end_right, mid + 2.5),
            );
            progress_line(ui.painter(), bar, frac, blend(p.text, p.button, 0.15), p);
            ui.painter()
                .text(
                    Pos2::new(bar.left() - 8., mid),
                    Align2::RIGHT_CENTER,
                    label,
                    semibold(11.5),
                    p.accent_ink,
                )
                .left()
        }
        RowEnd::Link(label) => {
            let text = tr(ui.ctx(), label);
            let id = Id::new((spec.id, "link", i));
            let (clicked, at) =
                text_link(ui, id, Pos2::new(end_right, mid), text, true, !spec.busy, p);
            if clicked {
                out.link = Some(i);
            }
            at.left()
        }
    };

    let max_w = (end_left - 10. - cols.text_x).max(40.);
    paint_truncated_text(
        ui.painter(),
        Pos2::new(cols.text_x, mid - 8.),
        max_w,
        &name,
        semibold(13.),
        p.text,
    );
    if !row.sub.is_empty() {
        paint_truncated_text(
            ui.painter(),
            Pos2::new(cols.text_x, mid + 9.),
            max_w,
            &row.sub,
            FontId::proportional(11.5),
            row.sub_color,
        );
    }
}

/// The last row of the list. Returns true when it was clicked.
fn add_row(ui: &Ui, rect: Rect, spec: &ListSpec, p: Palette) -> bool {
    let resp = ui.interact(rect, Id::new((spec.id, "add_more")), click_if(!spec.busy));
    let hov = !spec.busy && resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), rect, 8.0, blend(p.text, p.input, 0.04));
    }
    let color = if spec.busy {
        p.muted.gamma_multiply(0.45)
    } else if hov {
        p.text
    } else {
        p.muted
    };
    let cols = row_columns(rect, is_compact_ui(ui.ctx()));
    icons::plus(ui.painter(), cols.thumb.center(), color);
    paint_truncated_text(
        ui.painter(),
        Pos2::new(cols.text_x, rect.center().y),
        rect.right() - ROW_PAD - cols.text_x,
        tr(ui.ctx(), "Add or drop more videos"),
        semibold(12.5),
        color,
    );
    !spec.busy && resp.clicked()
}

/// True once each time another file is opened, or when the window has just become short.
fn newly_picked(ui: &Ui, list: &str, selected: Option<usize>) -> bool {
    let id = Id::new((list, "short_window_row"));
    let frame = ui.ctx().cumulative_pass_nr();
    let before = ui
        .ctx()
        .data_mut(|d| d.get_temp::<(Option<usize>, u64)>(id));
    ui.ctx().data_mut(|d| d.insert_temp(id, (selected, frame)));
    before.is_none_or(|(row, at)| row != selected || at + 1 < frame)
}

/// The picture of a video with five frames below it. A click on a frame shows it above. A video
/// that will not open keeps its boxes, empty.
pub(super) fn preview(
    ui: &mut Ui,
    path: &Path,
    duration_secs: Option<f64>,
    media: &mut MediaState,
    allow_spawn: bool,
    p: Palette,
) {
    let _ = preview_inner(ui, path, duration_secs, None, media, allow_spawn, p, true);
}

/// Renders the preview frame uncropped (`cover = false`) and returns the exact fitted video rect
/// so overlays such as Crop black-bar shading match the visible picture pixel-for-pixel.
pub(super) fn preview_fitted(
    ui: &mut Ui,
    path: &Path,
    duration_secs: Option<f64>,
    dims: Option<(u32, u32)>,
    media: &mut MediaState,
    allow_spawn: bool,
    p: Palette,
) -> Rect {
    preview_inner(ui, path, duration_secs, dims, media, allow_spawn, p, false)
}

#[allow(clippy::too_many_arguments)]
fn preview_inner(
    ui: &mut Ui,
    path: &Path,
    duration_secs: Option<f64>,
    dims: Option<(u32, u32)>,
    media: &mut MediaState,
    allow_spawn: bool,
    p: Palette,
    cover: bool,
) -> Rect {
    const FRAMES: usize = 5;
    const GAP: f32 = 4.;
    let w = ui.available_width().max(120.);
    let h = (w * 0.48).round().min(180.);
    let strip_h = (w * 0.108).round().clamp(28., 44.);
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, h + 6. + strip_h + 7.), Sense::hover());
    let big = Rect::from_min_size(area.min, Vec2::new(w, h));
    media.request_preview_frames(path, duration_secs, allow_spawn, ui.ctx());

    let frame_w = (w - GAP * (FRAMES - 1) as f32) / FRAMES as f32;
    let frame_rect = |i: usize| {
        let x = area.left() + (frame_w + GAP) * i as f32;
        Rect::from_min_size(Pos2::new(x, big.bottom() + 6.), Vec2::new(frame_w, strip_h))
    };
    let fitted_rect = |tex: Option<&egui::TextureHandle>| -> Rect {
        let img_ar = tex
            .and_then(|t| {
                let s = t.size_vec2();
                (s.x > 0.0 && s.y > 0.0).then_some(s.x / s.y)
            })
            .or_else(|| {
                dims.filter(|&(dw, dh)| dw > 0 && dh > 0)
                    .map(|(dw, dh)| dw as f32 / dh as f32)
            });
        let Some(ar) = img_ar else {
            return big;
        };
        let rect_ar = big.width() / big.height().max(1.0);
        let size = if ar > rect_ar {
            Vec2::new(big.width(), big.width() / ar)
        } else {
            Vec2::new(big.height() * ar, big.height())
        };
        Rect::from_center_size(big.center(), size)
    };
    let mut picked = None;
    let drawn = match media.previews.get(path) {
        Some(PreviewFramesState::Ready { frames, active }) if !frames.is_empty() => {
            let active = (*active).min(frames.len() - 1);
            let drawn = if cover {
                big
            } else {
                fitted_rect(Some(&frames[active]))
            };
            paint_thumb(ui, big, Some(&frames[active]), p, 8.0, cover);
            for i in 0..FRAMES {
                let rect = frame_rect(i);
                let frame = frames.get(i);
                paint_thumb(ui, rect, frame, p, 3.0, true);
                if frame.is_none() {
                    continue;
                }
                let resp = ui.interact(rect, Id::new(("frame", path, i)), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    picked = Some(i);
                }
                if i == active {
                    let line = Rect::from_min_size(
                        Pos2::new(rect.left(), rect.bottom() + 4.),
                        Vec2::new(rect.width(), 2.),
                    );
                    ui.painter().rect_filled(line, 1., p.accent_control);
                } else if !resp.hovered() {
                    ui.painter().rect_filled(rect, 3., p.bg.gamma_multiply(0.4));
                }
            }
            drawn
        }
        _ => {
            let texture = match media.thumbs.get(path) {
                Some(ThumbState::Ready(h)) => Some(h.clone()),
                _ => None,
            };
            let drawn = if cover {
                big
            } else {
                fitted_rect(texture.as_ref())
            };
            paint_thumb(ui, big, texture.as_ref(), p, 8.0, cover);
            for i in 0..FRAMES {
                empty_box(ui, frame_rect(i), 3.0, p);
            }
            drawn
        }
    };
    if let Some(i) = picked
        && let Some(PreviewFramesState::Ready { active, .. }) = media.previews.get_mut(path)
    {
        *active = i;
    }
    drawn
}

fn empty_box(ui: &Ui, rect: Rect, radius: f32, p: Palette) {
    let fill = if p.bg.r() < 128 {
        Color32::from_gray(10)
    } else {
        Color32::from_rgb(0xD8, 0xCE, 0xBB)
    };
    ui.painter().rect_filled(rect, radius, fill);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
}

pub(super) fn paint_thumb(
    ui: &Ui,
    rect: Rect,
    tex: Option<&egui::TextureHandle>,
    p: Palette,
    radius: f32,
    cover: bool,
) {
    let Some(handle) = tex else {
        empty_box(ui, rect, radius, p);
        // The frames under a picture are too small for a play sign to mean anything.
        if radius > 3.5 {
            let c = rect.center();
            let s = (rect.height() * 0.22).clamp(3.5, 6.0);
            let tri = vec![
                c + Vec2::new(-s * 0.55, -s * 0.85),
                c + Vec2::new(s * 0.9, 0.0),
                c + Vec2::new(-s * 0.55, s * 0.85),
            ];
            ui.painter().add(egui::Shape::convex_polygon(
                tri,
                p.muted.gamma_multiply(0.62),
                Stroke::NONE,
            ));
        }
        return;
    };
    let img_sz = handle.size_vec2();
    if img_sz.x > 0.0 && img_sz.y > 0.0 && rect.width() > 0.0 && rect.height() > 0.0 {
        let img_ar = img_sz.x / img_sz.y;
        let rect_ar = rect.width() / rect.height();
        let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let (draw_rect, uv) = if cover {
            let uv = if img_ar > rect_ar {
                let m = (1.0 - (rect_ar / img_ar).clamp(0.0, 1.0)) * 0.5;
                full.shrink2(Vec2::new(m, 0.))
            } else {
                let m = (1.0 - (img_ar / rect_ar).clamp(0.0, 1.0)) * 0.5;
                full.shrink2(Vec2::new(0., m))
            };
            (rect, uv)
        } else {
            let size = if img_ar > rect_ar {
                Vec2::new(rect.width(), rect.width() / img_ar)
            } else {
                Vec2::new(rect.height() * img_ar, rect.height())
            };
            empty_box(ui, rect, radius, p);
            (Rect::from_center_size(rect.center(), size), full)
        };
        egui::Image::from_texture((handle.id(), img_sz))
            .uv(uv)
            .corner_radius(radius)
            .paint_at(ui, draw_rect);
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
}

/// The panel on the right: its settings scroll, its bar with the button stays. `body` draws the
/// settings and returns whether a line should separate them from the bar.
pub(super) fn panel(
    ui: &mut Ui,
    id: &str,
    insp: Rect,
    bar_h: f32,
    p: Palette,
    body: impl FnOnce(&mut Ui, Rect) -> bool,
) -> (Rect, bool) {
    let bar = Rect::from_min_max(
        Pos2::new(insp.left(), (insp.bottom() - bar_h).max(insp.top())),
        insp.max,
    );
    let top = Rect::from_min_max(
        insp.min,
        Pos2::new(insp.right(), (bar.top() - 1.).max(insp.top())),
    );
    let mut divider = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
        ui.set_clip_rect(ui.clip_rect().intersect(top.expand2(Vec2::new(12., 0.))));
        let out = egui::ScrollArea::vertical()
            .id_salt((id, "panel"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = (ui.available_width() - 10.).max(120.);
                ui.allocate_ui_with_layout(
                    Vec2::new(width, 0.),
                    Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        divider = body(ui, top);
                    },
                );
            });
        divider |= out.content_size.y > out.inner_rect.height() + 1.;
    });
    ui.painter().rect_filled(bar, 0.0, p.bg);
    (bar, divider)
}

/// What the bar at the bottom of a tool shows.
pub(super) enum BarState<'a> {
    Ready {
        replace: Option<&'a mut bool>,
        label: String,
        enabled: bool,
    },
    /// Files are being looked at. It is quick, so there is only a way out.
    Checking,
    Running {
        label: String,
        frac: f32,
        percent: Option<u32>,
        secs_left: Option<f64>,
    },
    Finished {
        title: String,
        sub: Option<&'static str>,
        some_worked: bool,
        some_failed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarEvent {
    Start,
    Cancel,
    Retry,
    OpenFolder,
    ReplaceChanged,
}

const REPLACE: (&str, &str) = (
    "Replace original",
    "Moves original to Recycle Bin after verifying.",
);

struct BarSizes {
    button: f32,
    below: f32,
    above: f32,
    top: f32,
}

fn bar_sizes(compact: bool) -> BarSizes {
    if compact {
        BarSizes {
            button: 32.,
            below: 4.,
            above: 8.,
            top: 10.,
        }
    } else {
        BarSizes {
            button: 38.,
            below: 8.,
            above: 12.,
            top: 18.,
        }
    }
}

fn switch_height(ui: &Ui, width: f32) -> f32 {
    let text = |label, size| {
        let font = FontId::proportional(size);
        crate::i18n::tr_wrapped(
            ui.painter(),
            ui.ctx(),
            label,
            font,
            Color32::WHITE,
            (width - 48.).max(80.),
        )
        .size()
        .y
    };
    (text(REPLACE.0, 13.) + 1. + text(REPLACE.1, 11.5) + 8.).max(38.)
}

pub(super) fn bar_height(
    ui: &Ui,
    state: &BarState,
    note: Option<&str>,
    width: f32,
    short: bool,
) -> f32 {
    let s = bar_sizes(is_compact_ui(ui.ctx()));
    let note_h = note.map_or(0., |text| {
        note_galley(ui, text, width, Color32::WHITE).size().y + 8.
    });
    let button = s.below + s.button + s.above;
    if short {
        return button + note_h;
    }
    let middle = match state {
        BarState::Ready { replace: None, .. } | BarState::Checking => return button + note_h,
        BarState::Ready { .. } => switch_height(ui, width),
        _ => 38.,
    };
    button + middle + s.top + note_h
}

fn note_galley(ui: &Ui, text: &str, width: f32, color: Color32) -> Arc<egui::Galley> {
    ui.painter().layout(
        text.to_owned(),
        FontId::proportional(11.5),
        color,
        width.max(80.),
    )
}

/// The bar with the main button. `note` is one line above the button about files that did not load.
pub(super) fn bottom_bar(
    ui: &mut Ui,
    bar: Rect,
    state: BarState,
    note: Option<(&str, Color32)>,
    divider: bool,
    short: bool,
    p: Palette,
) -> Option<BarEvent> {
    let compact = is_compact_ui(ui.ctx());
    let s = bar_sizes(compact);
    let inner = Rect::from_min_max(bar.min, Pos2::new(bar.right() - 10., bar.bottom()));
    if divider {
        let y = bar.top().round() + 0.5;
        ui.painter().line_segment(
            [Pos2::new(inner.left(), y), Pos2::new(inner.right(), y)],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
        );
    }
    let mut button = Rect::from_min_max(
        Pos2::new(inner.left(), inner.bottom() - s.below - s.button),
        Pos2::new(inner.right(), inner.bottom() - s.below),
    );
    let mut above = button.top();
    if let Some((text, color)) = note {
        let text = note_galley(ui, text, inner.width(), color);
        above -= text.size().y + 8.;
        ui.painter()
            .galley(Pos2::new(inner.left(), above), text, color);
    }
    // A short window has one line for everything, so the button gives up its left half.
    let info = if short {
        let label = match &state {
            BarState::Finished { some_worked, .. } if *some_worked => "Open folder",
            BarState::Finished { .. } => "Try again",
            _ => "Cancel",
        };
        let min = Vec2::new(104., 0.);
        let w = squircle::button_size(ui.painter(), tr(ui.ctx(), label), button_font(), min).x;
        let split = inner.right() - w.min(inner.width() * 0.5);
        let left = Rect::from_min_max(button.min, Pos2::new(split - 14., button.bottom()));
        if !matches!(
            state,
            BarState::Ready { replace: None, .. } | BarState::Checking
        ) {
            button.min.x = split;
        }
        left
    } else {
        let bottom = above - s.above;
        Rect::from_min_max(
            Pos2::new(inner.left(), bar.top() + s.top),
            Pos2::new(inner.right(), bottom),
        )
    };

    let mut event = None;
    match state {
        BarState::Ready {
            replace,
            label,
            enabled,
        } => {
            if let Some(value) = replace {
                let before = *value;
                if short {
                    button.min.x = short_replace_switch(
                        ui,
                        button.with_max_x(inner.right()).with_min_x(inner.left()),
                        value,
                        p,
                    );
                } else {
                    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(info));
                    toggle_with_caption(&mut place, REPLACE.0, REPLACE.1, value, p);
                }
                if *value != before {
                    event = Some(BarEvent::ReplaceChanged);
                }
            }
            if main_button(ui, button, &label, enabled, p) {
                event = Some(BarEvent::Start);
            }
        }
        BarState::Checking => {
            if quiet_button(ui, button, "Cancel", p) {
                event = Some(BarEvent::Cancel);
            }
        }
        BarState::Running {
            label,
            frac,
            percent,
            secs_left,
        } => {
            progress_block(ui, info, &label, frac, percent, secs_left, p);
            if quiet_button(ui, button, "Cancel", p) {
                event = Some(BarEvent::Cancel);
            }
        }
        BarState::Finished {
            title,
            sub,
            some_worked,
            some_failed,
        } => {
            let mut right = info.right();
            let retry = some_failed && some_worked;
            let text = tr(ui.ctx(), "Try again");
            let width = |text: &str, size| {
                let font = semibold(size);
                let text = ui.painter().layout_no_wrap(text.to_owned(), font, p.text);
                text.size().x
            };
            // Side by side when there is room, otherwise "Try again" goes on the second line.
            let beside = width(&title, 13.) + 12. + width(text, 12.5) <= info.width();
            if retry {
                let dy = if beside { 1. } else { 9. };
                let at = Pos2::new(info.right(), info.center().y + dy);
                let (clicked, rect) = text_link(ui, Id::new("bar_retry"), at, text, true, true, p);
                right = rect.left() - 12.;
                if clicked {
                    event = Some(BarEvent::Retry);
                }
            }
            let two_lines = sub.is_some() || (retry && !beside);
            let title_y = info.center().y + if two_lines { -8. } else { 6. };
            let width = (right - info.left()).max(60.);
            let at = |y| Pos2::new(info.left(), y);
            let title_w = if beside { width } else { info.width() };
            paint_truncated_text(
                ui.painter(),
                at(title_y),
                title_w,
                &title,
                semibold(13.),
                p.text,
            );
            // Next to "Try again" it only stays when all of it fits.
            let shown = |text: &str| {
                let font = FontId::proportional(11.5);
                let text = ui.painter().layout_no_wrap(text.to_owned(), font, p.muted);
                beside || !retry || text.size().x <= width
            };
            if let Some(text) = sub.map(|sub| tr(ui.ctx(), sub)).filter(|t| shown(t)) {
                let font = FontId::proportional(11.5);
                paint_truncated_text(ui.painter(), at(title_y + 17.), width, text, font, p.muted);
            }
            let (label, pressed) = if some_worked {
                ("Open folder", BarEvent::OpenFolder)
            } else {
                ("Try again", BarEvent::Retry)
            };
            if main_button(ui, button, tr(ui.ctx(), label), true, p) {
                event = Some(pressed);
            }
        }
    }
    event
}

fn main_button(ui: &mut Ui, rect: Rect, label: &str, enabled: bool, p: Palette) -> bool {
    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    primary_button(&mut place, label, rect.size(), p, enabled).clicked() && enabled
}

fn quiet_button(ui: &mut Ui, rect: Rect, label: &str, p: Palette) -> bool {
    let text = tr(ui.ctx(), label);
    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    secondary_button(&mut place, text, rect.size(), p, true).clicked()
}

pub(super) fn progress_line(
    painter: &egui::Painter,
    rect: Rect,
    frac: f32,
    track: Color32,
    p: Palette,
) {
    let round = rect.height() * 0.5;
    painter.rect_filled(rect, round, track);
    let w = rect.width() * frac.clamp(0.0, 1.0);
    if w > 0.5 {
        let done = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        painter.rect_filled(done, round, p.accent_control);
    }
}

fn progress_block(
    ui: &Ui,
    info: Rect,
    label: &str,
    frac: f32,
    percent: Option<u32>,
    secs_left: Option<f64>,
    p: Palette,
) {
    let y = info.center().y - 8.;
    let painter = ui.painter();
    let label = one_line(painter, label, semibold(12.5), p.text, info.width());
    let mut x = info.left();
    let mut put = |text: Arc<egui::Galley>, color| {
        let w = text.size().x;
        painter.galley(Pos2::new(x, y - text.size().y * 0.5), text, color);
        x += w + 10.;
    };
    put(label, p.text);
    if let Some(n) = percent {
        let text = painter.layout_no_wrap(format!("{n}%"), semibold(12.5), p.accent_ink);
        put(text, p.accent_ink);
    }
    if let Some(secs) = secs_left {
        let text = time_left(ui.ctx(), secs);
        let text = painter.layout_no_wrap(text, FontId::proportional(12.5), p.muted);
        let at = Pos2::new(info.right() - text.size().x, y - text.size().y * 0.5);
        // In a very narrow panel the progress matters more.
        if at.x >= x {
            painter.galley(at, text, p.muted);
        }
    }
    let top = info.center().y + 9.;
    let bar = Rect::from_min_max(
        Pos2::new(info.left(), top),
        Pos2::new(info.right(), top + 6.),
    );
    progress_line(painter, bar, frac, p.button, p);
}

/// How long is left, rounded to whole minutes so the text stays calm while it counts down.
pub(super) fn time_left(ctx: &Context, secs: f64) -> String {
    if secs <= 60. {
        return tr(ctx, "Under 1 min left").to_owned();
    }
    let minutes = (secs / 60.).ceil() as u64;
    if minutes < 60 {
        return tr(ctx, "{count} min left").replace("{count}", &minutes.to_string());
    }
    tr(ctx, "{hours} hr {minutes} min left")
        .replace("{hours}", &(minutes / 60).to_string())
        .replace("{minutes}", &(minutes % 60).to_string())
}

/// The "Replace original" switch on the left of a one-line bottom bar. Returns where the
/// button beside it starts.
fn short_replace_switch(ui: &Ui, bar: Rect, value: &mut bool, p: Palette) -> f32 {
    let label = ui.painter().layout(
        tr(ui.ctx(), REPLACE.0).to_owned(),
        FontId::proportional(12.5),
        p.text,
        bar.width() * 0.5 - 60.,
    );
    let area = Rect::from_min_max(
        bar.min,
        Pos2::new(bar.left() + 38. + 10. + label.size().x, bar.bottom()),
    );
    let resp = ui
        .interact(area, Id::new("short_replace"), Sense::click())
        .on_hover_text(tr(ui.ctx(), REPLACE.1));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *value = !*value;
    }
    let track = Rect::from_center_size(
        Pos2::new(bar.left() + 19., bar.center().y),
        Vec2::new(38., 22.),
    );
    paint_switch(ui, track, resp.id, *value, p);
    let y = bar.center().y - label.size().y * 0.5;
    ui.painter()
        .galley(Pos2::new(track.right() + 10., y), label, p.text);
    area.right() + 18.
}

/// Draws "This file" and "All files".
pub(super) fn scope_tabs(ui: &mut Ui, id_prefix: &str, batch_tab: &mut bool, p: Palette) {
    let tab_h = if is_compact_ui(ui.ctx()) { 26. } else { 30. };
    let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), tab_h), Sense::hover());
    let mut x = bar.left();
    for (label, batch) in [("This file", false), ("All files", true)] {
        let active = *batch_tab == batch;
        let text = tr(ui.ctx(), label).to_owned();
        let galley = ui.painter().layout_no_wrap(text, semibold(13.), p.text);
        let rect = Rect::from_min_size(Pos2::new(x, bar.top()), Vec2::new(galley.size().x, tab_h));
        x = rect.right() + 18.;
        let resp = ui.interact(rect, Id::new((id_prefix, label)), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let color = if active || resp.hovered() {
            p.text
        } else {
            p.muted
        };
        let y = rect.center().y - galley.size().y * 0.5;
        ui.painter()
            .galley_with_override_text_color(Pos2::new(rect.left(), y), galley, color);
        if active {
            let line = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 2.), rect.max);
            ui.painter().rect_filled(line, 1.0, p.accent_control);
        }
        if resp.clicked() {
            *batch_tab = batch;
        }
    }
    ui.add_space(4.);
    panel_divider(ui, p);
    ui.add_space(12.);
}

/// A small grey title above a group of settings.
pub(super) fn section_caption(ui: &mut Ui, text: &str, p: Palette) {
    ui.label(RichText::new(text).font(semibold(12.)).color(p.muted));
}

pub(super) fn section_title(ui: &mut Ui, text: &str, p: Palette) -> Rect {
    let h = 22.;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        text,
        heading(14.),
        p.text,
    );
    rect
}

/// Text that can be clicked, ending at `right`. Returns whether it was, and where it is.
pub(super) fn text_link(
    ui: &Ui,
    id: Id,
    right: Pos2,
    label: &str,
    accent: bool,
    enabled: bool,
    p: Palette,
) -> (bool, Rect) {
    let idle = if accent { p.accent_ink } else { p.muted };
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(12.5), idle);
    let rect = Rect::from_min_size(
        Pos2::new(right.x - text.size().x, right.y - text.size().y * 0.5),
        text.size(),
    );
    let resp = ui.interact(rect.expand2(Vec2::new(6., 7.)), id, click_if(enabled));
    let hov = enabled && resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if !enabled {
        idle.gamma_multiply(0.45)
    } else if hov {
        p.text
    } else {
        idle
    };
    ui.painter()
        .galley_with_override_text_color(rect.min, text, color);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, enabled, label));
    (enabled && resp.clicked(), rect)
}

pub(super) struct TrackRowEvent {
    pub default_clicked: bool,
    pub move_up: bool,
    pub move_down: bool,
}

/// One audio or subtitle track: its box, its name and, when there are several, the arrows that
/// move it. "Make default" shows up on the row under the mouse.
#[allow(clippy::too_many_arguments)]
pub(super) fn track_row(
    ui: &mut Ui,
    id: impl std::hash::Hash + Copy,
    label: &str,
    keep: &mut bool,
    is_default: bool,
    can_up: bool,
    can_down: bool,
    enabled: bool,
    p: Palette,
) -> TrackRowEvent {
    let rect = track_row_area(ui, enabled, p);
    let mid = rect.center().y;
    let tick = Rect::from_center_size(Pos2::new(rect.left() + 9., mid), Vec2::splat(18.));
    let resp = ui.interact(
        tick.expand2(Vec2::new(6., 10.)),
        Id::new((id, "keep")),
        click_if(enabled),
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if enabled && resp.clicked() {
        *keep = !*keep;
    }
    tick_box(
        ui.painter(),
        tick,
        if *keep { Tick::On } else { Tick::Off },
        p,
    );

    let mut right = rect.right();
    let mut moved = [false; 2];
    if can_up || can_down {
        type Arrow = fn(&egui::Painter, Pos2, Color32);
        let arrows: [(&str, bool, Arrow); 2] = [
            ("down", can_down, icons::arrow_down),
            ("up", can_up, icons::arrow_up),
        ];
        for (i, (name, can, icon)) in arrows.into_iter().enumerate() {
            let c = Pos2::new(rect.right() - 7. - 26. * i as f32, mid);
            let at = Rect::from_center_size(c, Vec2::new(24., 26.));
            let resp = ui.interact(at, Id::new((id, name)), click_if(enabled && can));
            let hov = enabled && can && resp.hovered();
            if hov {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let color = if !can || !enabled {
                blend(p.muted, p.bg, 0.28)
            } else if hov {
                p.text
            } else {
                blend(p.text, p.muted, 0.6)
            };
            icon(ui.painter(), c, color);
            moved[i] = enabled && can && resp.clicked();
        }
        right -= 14. + 12. + 14. + 20.;
    }
    let default_clicked = default_word(
        ui,
        id,
        Pos2::new(right, mid),
        rect,
        is_default,
        enabled,
        p,
        &mut right,
    );
    track_name(ui, id, rect, 30., right - 12., label, *keep, p);
    TrackRowEvent {
        default_clicked,
        move_up: moved[1],
        move_down: moved[0],
    }
}

/// A subtitle file that will be added. It has no box: it can only be taken out again.
pub(super) fn added_file_row(
    ui: &mut Ui,
    id: impl std::hash::Hash + Copy,
    name: &str,
    is_default: bool,
    enabled: bool,
    p: Palette,
) -> (bool, bool) {
    let rect = track_row_area(ui, enabled, p);
    let mid = rect.center().y;
    icons::plus(ui.painter(), Pos2::new(rect.left() + 9., mid), p.accent_ink);
    let c = Pos2::new(rect.right() - 7., mid);
    let resp = ui.interact(
        Rect::from_center_size(c, Vec2::splat(24.)),
        Id::new((id, "remove")),
        click_if(enabled),
    );
    let hov = enabled && resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    icons::close(
        ui.painter(),
        c,
        4.0,
        1.4,
        if hov { p.text } else { p.muted },
    );
    let mut right = rect.right() - 14. - 20.;
    let at = Pos2::new(right, mid);
    let default_clicked = default_word(ui, id, at, rect, is_default, enabled, p, &mut right);
    track_name(ui, id, rect, 30., right - 12., name, true, p);
    (enabled && resp.clicked(), default_clicked)
}

fn track_row_area(ui: &mut Ui, enabled: bool, p: Palette) -> Rect {
    let h = if is_compact_ui(ui.ctx()) { 34. } else { 40. };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
    if enabled && under_mouse(ui, rect) {
        let wide = rect.expand2(Vec2::new(10., 0.));
        squircle::paint_squircle_filled(ui.painter(), wide, 8.0, p.button);
    }
    rect
}

fn under_mouse(ui: &Ui, rect: Rect) -> bool {
    !egui::Popup::is_any_open(ui.ctx())
        && ui.rect_contains_pointer(rect.expand2(Vec2::new(10., 0.)))
}

#[allow(clippy::too_many_arguments)]
fn default_word(
    ui: &Ui,
    id: impl std::hash::Hash,
    at: Pos2,
    row: Rect,
    is_default: bool,
    enabled: bool,
    p: Palette,
    left: &mut f32,
) -> bool {
    if !is_default && !(enabled && under_mouse(ui, row)) {
        return false;
    }
    let label = if is_default {
        "Default"
    } else {
        "Make default"
    };
    let text = ui.painter().layout_no_wrap(
        tr(ui.ctx(), label).to_owned(),
        semibold(12.),
        if is_default { p.accent_ink } else { p.text },
    );
    let rect = Rect::from_min_size(
        Pos2::new(at.x - text.size().x, at.y - text.size().y * 0.5),
        text.size(),
    );
    *left = rect.left();
    let resp = ui.interact(
        rect.expand2(Vec2::new(6., 8.)),
        Id::new((id, "default")),
        click_if(enabled),
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().galley(rect.min, text, p.text);
    enabled && resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn track_name(
    ui: &Ui,
    id: impl std::hash::Hash,
    row: Rect,
    indent: f32,
    right: f32,
    name: &str,
    kept: bool,
    p: Palette,
) {
    let left = row.left() + indent;
    let cut = paint_truncated_text(
        ui.painter(),
        Pos2::new(left, row.center().y),
        (right - left).max(30.),
        name,
        FontId::proportional(13.),
        if kept { p.text } else { p.muted },
    );
    if cut {
        let area = Rect::from_min_max(Pos2::new(left, row.top()), Pos2::new(right, row.bottom()));
        ui.interact(area, Id::new((id, "name")), Sense::hover())
            .on_hover_text(name);
    }
}

/// The row that opens and closes the settings few people need.
pub(super) fn more_options_row(ui: &mut Ui, open: &mut bool, caption: &str, p: Palette) -> bool {
    let h = 40.;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    let hov = resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let wide = rect.expand2(Vec2::new(6., 0.));
        squircle::paint_squircle_filled(ui.painter(), wide, 8.0, blend(p.text, p.bg, 0.04));
    }
    let y = rect.center().y;
    let text_w = rect.width() - 40.;
    let at = |dy| Pos2::new(rect.left(), y + dy);
    let title = tr(ui.ctx(), "More options");
    let title_y = if *open { 0. } else { -8. };
    paint_truncated_text(
        ui.painter(),
        at(title_y),
        text_w,
        title,
        semibold(13.),
        p.text,
    );
    if !*open {
        let text = tr(ui.ctx(), caption);
        let font = FontId::proportional(11.5);
        paint_truncated_text(ui.painter(), at(9.), text_w, text, font, p.muted);
    }
    let c = Pos2::new(rect.right() - 16., y);
    let color = if hov { p.text } else { p.muted };
    if *open {
        icons::chevron_up(ui.painter(), c, color);
    } else {
        icons::chevron_down(ui.painter(), c, color);
    }
    let clicked = resp.clicked();
    if clicked {
        *open = !*open;
    }
    clicked
}

pub(super) fn subtitle_timing_row(
    ui: &mut Ui,
    id_salt: &str,
    shift_ms: &mut i64,
    enabled: bool,
    p: Palette,
) -> bool {
    let w = ui.available_width();
    let btn_sz = 22.;
    let val_w = 42.;
    let ctrl_w = btn_sz + val_w + btn_sz;
    let ctrl_h = 22.;
    let max_w = (w - ctrl_w - 12.).max(110.);
    let title_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        "Subtitle timing",
        FontId::proportional(13.),
        p.text,
        max_w,
    );
    let title_h = title_galley.size().y;
    let cap_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        "Shift subtitles earlier or later.",
        FontId::proportional(11.5),
        p.muted,
        max_w,
    );
    let cap_h = cap_galley.size().y;
    let gap = 1.0_f32;
    let text_h = title_h + gap + cap_h;
    let total_h = (text_h + 8.0).max(38.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    let title_y = rect.top() + (rect.height() - text_h) * 0.5;
    ui.painter()
        .galley(Pos2::new(rect.left(), title_y), title_galley, p.text);
    ui.painter().galley(
        Pos2::new(rect.left(), title_y + title_h + gap),
        cap_galley,
        p.muted,
    );
    let cy = rect.center().y;
    // The plus sign ends where the switches above and below end.
    let group_left = rect.right() - ctrl_w + 6.;
    let minus_r = Rect::from_min_size(
        Pos2::new(group_left, cy - ctrl_h * 0.5),
        Vec2::new(btn_sz, ctrl_h),
    );
    let val_r = Rect::from_min_size(
        Pos2::new(minus_r.right(), cy - ctrl_h * 0.5),
        Vec2::new(val_w, ctrl_h),
    );
    let plus_r = Rect::from_min_size(
        Pos2::new(val_r.right(), cy - ctrl_h * 0.5),
        Vec2::new(btn_sz, ctrl_h),
    );

    let minus_resp = ui
        .interact(minus_r, Id::new((id_salt, "m")), click_if(enabled))
        .on_hover_text("-0.5s");
    let plus_resp = ui
        .interact(plus_r, Id::new((id_salt, "p")), click_if(enabled))
        .on_hover_text("+0.5s");
    let can_reset = enabled && *shift_ms != 0;
    let val_resp = ui.interact(val_r, Id::new((id_salt, "v")), click_if(can_reset));

    let paint_icon_btn = |r: Rect, resp: &Response, is_plus: bool| {
        let hov = enabled && resp.hovered();
        if hov {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let alpha = if resp.is_pointer_button_down_on() {
                0.13
            } else {
                0.07
            };
            squircle::paint_squircle_filled(ui.painter(), r, 6.0, blend(p.text, p.bg, alpha));
        }
        let col = if !enabled {
            p.muted.gamma_multiply(0.45)
        } else if hov {
            p.text
        } else {
            blend(p.text, p.muted, 0.5)
        };
        if is_plus {
            icons::plus(ui.painter(), r.center(), col);
        } else {
            icons::minus(ui.painter(), r.center(), col);
        }
    };
    paint_icon_btn(minus_r, &minus_resp, false);
    paint_icon_btn(plus_r, &plus_resp, true);

    if can_reset && val_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), val_r, 6.0, blend(p.text, p.bg, 0.06));
    }

    let val_text = if *shift_ms == 0 {
        "0.0s".to_owned()
    } else {
        format!("{:+.1}s", *shift_ms as f64 / 1000.0)
    };
    ui.painter().text(
        val_r.center(),
        Align2::CENTER_CENTER,
        val_text,
        semibold(12.5),
        if !enabled {
            p.muted.gamma_multiply(0.6)
        } else if *shift_ms == 0 {
            p.text
        } else {
            p.accent_ink
        },
    );

    let before = *shift_ms;
    if enabled && minus_resp.clicked() {
        *shift_ms = (*shift_ms - 500).clamp(-60_000, 60_000);
    }
    if enabled && plus_resp.clicked() {
        *shift_ms = (*shift_ms + 500).clamp(-60_000, 60_000);
    }
    if can_reset && val_resp.clicked() {
        *shift_ms = 0;
    }
    *shift_ms != before
}

/// A label with a caption and native pill switch on its right. Returns true when toggled.
pub(super) fn switch_row_with_caption(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    caption: &str,
    value: &mut bool,
    enabled: bool,
    p: Palette,
) -> bool {
    let w = ui.available_width();
    let text_w = (w - 50.).max(90.);
    let title_col = if enabled { p.text } else { p.muted };
    let cap_col = if enabled && *value {
        p.muted
    } else {
        p.muted.gamma_multiply(0.8)
    };
    let title = ui.painter().layout(
        label.to_owned(),
        FontId::proportional(13.),
        title_col,
        text_w,
    );
    let cap = ui.painter().layout(
        caption.to_owned(),
        FontId::proportional(11.5),
        cap_col,
        text_w,
    );
    let title_h = title.size().y;
    let gap = 2.0_f32;
    let text_h = title_h + gap + cap.size().y;
    let total_h = (text_h + 8.0).max(40.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, total_h), click_if(enabled));
    let popup_open = egui::Popup::is_any_open(ui.ctx());
    if enabled && !popup_open && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(
            ui.painter(),
            rect.expand2(Vec2::new(6., 0.)),
            8.0,
            blend(p.text, p.bg, 0.04),
        );
    }
    let mut changed = false;
    if enabled && !popup_open && resp.clicked() {
        *value = !*value;
        changed = true;
    }
    let top = rect.top() + (rect.height() - text_h) * 0.5;
    ui.painter()
        .galley(Pos2::new(rect.left(), top), title, title_col);
    ui.painter()
        .galley(Pos2::new(rect.left(), top + title_h + gap), cap, cap_col);
    let track = Rect::from_center_size(
        Pos2::new(rect.right() - 19., rect.center().y),
        Vec2::new(38., 22.),
    );
    paint_switch(ui, track, Id::new((id_salt, "switch")), *value, p);
    changed
}

/// The closed part of a dropdown. The arrow turns orange while its list is open.
pub(super) fn dropdown_box(
    ui: &Ui,
    rect: Rect,
    label: &str,
    enabled: bool,
    open: bool,
    hovered: bool,
    p: Palette,
) {
    let fill = if !enabled {
        blend(p.input, p.button, 0.35)
    } else if open {
        blend(p.accent_fill, p.button, 0.55)
    } else if hovered {
        blend(p.text, p.button, 0.08)
    } else {
        p.button
    };
    let line = if !enabled {
        p.line.gamma_multiply(0.45)
    } else if open {
        p.accent_ink
    } else if hovered {
        blend(p.accent_ink, p.line, 0.35)
    } else {
        p.line
    };
    let stroke = Stroke::new(1.0_f32, line);
    squircle::paint_squircle(ui.painter(), rect, 9.0, fill, stroke);
    paint_truncated_text(
        ui.painter(),
        Pos2::new(rect.left() + 12., rect.center().y),
        (rect.width() - 36.).max(40.),
        label,
        FontId::proportional(13.),
        if enabled { p.text } else { p.muted },
    );
    icons::chevron_down(
        ui.painter(),
        Pos2::new(rect.right() - 14.5, rect.center().y),
        if !enabled {
            p.muted.gamma_multiply(0.5)
        } else if open {
            p.accent_ink
        } else {
            p.muted
        },
    );
}

/// A label with a dropdown on its right. Returns the newly chosen value.
#[allow(clippy::too_many_arguments)]
pub(super) fn dropdown_row<T: Clone + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    options: &[(T, &str)],
    current: &T,
    enabled: bool,
    p: Palette,
) -> Option<T> {
    let w = ui.available_width();
    let ctrl_h = if is_compact_ui(ui.ctx()) { 26. } else { 30. };
    let color = if enabled { p.text } else { p.muted };
    // As wide as what is chosen, so a longer language is not cut off.
    let shown = options.iter().find(|(value, _)| value == current);
    let shown = shown.map_or("", |(_, l)| *l);
    let font = FontId::proportional(13.);
    let chosen_w = ui.painter().layout_no_wrap(shown.to_owned(), font, color);
    let ctrl_w = (w * 0.48).clamp(136., 170.);
    let ctrl_w = ctrl_w.max((chosen_w.size().x + 40.).min(w * 0.62));
    let text = ui.painter().layout(
        label.to_owned(),
        FontId::proportional(13.),
        color,
        (w - ctrl_w - 12.).max(90.),
    );
    let h = (text.size().y + 6.).max(ctrl_h + 4.);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let y = rect.center().y - text.size().y * 0.5;
    ui.painter().galley(Pos2::new(rect.left(), y), text, color);
    let control = Rect::from_min_size(
        Pos2::new(rect.right() - ctrl_w, rect.center().y - ctrl_h * 0.5),
        Vec2::new(ctrl_w, ctrl_h),
    );
    let popup_id = Id::new((id_salt, "popup"));
    let open = enabled && egui::Popup::is_id_open(ui.ctx(), popup_id);
    let trigger = ui.interact(control, Id::new((id_salt, "trigger")), click_if(enabled));
    let hov = enabled && trigger.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    dropdown_box(ui, control, shown, enabled, open, hov, p);
    if !enabled {
        return None;
    }
    let mut chosen = None;
    egui::Popup::menu(&trigger)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(menu_frame(p))
        .show(|ui| {
            ui.set_width((ctrl_w.max(180.) - 12.).max(140.));
            egui::ScrollArea::vertical()
                .id_salt((id_salt, "scroll"))
                .max_height(240.)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    for (value, label) in options {
                        let selected = value == current;
                        if menu_item(ui, label, selected, p) {
                            if !selected {
                                chosen = Some(value.clone());
                            }
                            ui.close();
                        }
                    }
                });
        });
    chosen
}

pub(super) fn menu_frame(p: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(10)
        .inner_margin(6.)
}

pub(super) fn menu_item(ui: &mut Ui, label: &str, selected: bool, p: Palette) -> bool {
    let h = if is_compact_ui(ui.ctx()) { 26. } else { 30. };
    let (row, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if selected || resp.hovered() {
        let fill = if selected {
            p.selected
        } else {
            blend(p.text, p.surface, 0.06)
        };
        squircle::paint_squircle_filled(ui.painter(), row, 7.0, fill);
    }
    ui.painter().text(
        Pos2::new(row.left() + 10., row.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.),
        if selected { p.accent_ink } else { p.text },
    );
    resp.clicked()
}

pub(super) fn one_line(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(12.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

pub(super) fn paint_truncated_text(
    painter: &egui::Painter,
    left_center: Pos2,
    max_w: f32,
    text: &str,
    font: FontId,
    color: Color32,
) -> bool {
    let galley = one_line(painter, text, font, color, max_w);
    let truncated = galley.elided;
    let y = left_center.y - galley.size().y * 0.5;
    painter.galley(Pos2::new(left_center.x, y), galley, color);
    truncated
}

pub(super) fn inspector_empty_state(
    ui: &mut Ui,
    min_h: f32,
    draw_icon: impl FnOnce(&egui::Painter, Pos2, Color32),
    text: &str,
    p: Palette,
) {
    let width = ui.available_width().max(120.);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, min_h.max(120.)), Sense::hover());
    let c = rect.center();
    let max_w = (rect.width() - 32.).clamp(120., 230.);
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(12.5), p.muted, max_w);
    job.halign = egui::Align::Center;
    let galley = ui.painter().layout_job(job);
    let icon_sz = 18.0_f32;
    let gap = 10.0_f32;
    let total_h = icon_sz + gap + galley.size().y;
    let top_y = c.y - total_h * 0.5;
    draw_icon(
        ui.painter(),
        Pos2::new(c.x, top_y + icon_sz * 0.5),
        p.muted.gamma_multiply(0.75),
    );
    let pos = Pos2::new(
        c.x - galley.rect.center().x,
        top_y + icon_sz + gap - galley.rect.min.y,
    );
    ui.painter().galley(pos, galley, p.muted);
}

/// "2 / 7" between two arrows. Returns true for the next one and false for the one before.
pub(super) fn stepper(
    ui: &Ui,
    rect: Rect,
    ids: [&str; 2],
    g: Arc<egui::Galley>,
    [can_prev, can_next]: [bool; 2],
    p: Palette,
) -> Option<bool> {
    squircle::paint_squircle(
        ui.painter(),
        rect,
        6.5,
        p.surface,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.65)),
    );
    let (cy, h) = (rect.center().y, rect.height());
    let prev_r = Rect::from_min_size(rect.min, Vec2::new(22., h));
    let next_r = Rect::from_min_size(Pos2::new(rect.right() - 22., rect.top()), Vec2::new(22., h));
    let prev_resp = ui.interact(
        prev_r,
        Id::new(ids[0]),
        if can_prev {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let next_resp = ui.interact(
        next_r,
        Id::new(ids[1]),
        if can_next {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if (can_prev && prev_resp.hovered()) || (can_next && next_resp.hovered()) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    icons::chevron_left(
        ui.painter(),
        prev_r.center(),
        if !can_prev {
            p.muted.gamma_multiply(0.3)
        } else if prev_resp.hovered() {
            p.text
        } else {
            p.muted
        },
    );
    icons::chevron_right(
        ui.painter(),
        next_r.center(),
        if !can_next {
            p.muted.gamma_multiply(0.3)
        } else if next_resp.hovered() {
            p.text
        } else {
            p.muted
        },
    );
    ui.painter().galley(
        Pos2::new(rect.center().x - g.size().x * 0.5, cy - g.size().y * 0.5),
        g,
        p.text,
    );
    if can_prev && prev_resp.clicked() {
        return Some(false);
    }
    (can_next && next_resp.clicked()).then_some(true)
}

pub(super) fn panel_divider(ui: &mut Ui, p: Palette) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.), Sense::hover());
    let y = r.center().y.round() + 0.5;
    ui.painter().line_segment(
        [Pos2::new(r.left(), y), Pos2::new(r.right(), y)],
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
    );
}

pub(super) fn ghost_action(
    ui: &mut Ui,
    id: &impl std::hash::Hash,
    label: &str,
    enabled: bool,
    p: Palette,
) -> Response {
    let font = semibold(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.muted);
    let h = if is_compact_ui(ui.ctx()) { 24. } else { 26. };
    let w = galley.size().x + 16.;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let resp = ui.interact(rect, Id::new(id), click_if(enabled));
    let hovered = enabled && resp.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), rect, 7.0, blend(p.text, p.bg, 0.06));
    }
    let color = if !enabled {
        p.muted.gamma_multiply(0.5)
    } else if hovered {
        p.text
    } else {
        p.muted
    };
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, color);
    resp
}

/// A title, and a caption if it needs one, with a small button on the right.
pub(super) fn action_row(
    ui: &mut Ui,
    title: &str,
    caption: Option<&str>,
    button: &str,
    enabled: bool,
    p: Palette,
) -> bool {
    let button_h = if is_compact_ui(ui.ctx()) { 26. } else { 32. };
    let button_w = ui
        .painter()
        .layout_no_wrap(button.to_owned(), semibold(13.), p.text)
        .size()
        .x
        .max(40.)
        + 28.;
    let text_w = (ui.available_width() - button_w - 16.).max(80.);
    let title = ui
        .painter()
        .layout(title.to_owned(), FontId::proportional(13.), p.text, text_w);
    let caption = caption.map(|text| {
        let font = FontId::proportional(11.5);
        ui.painter().layout(text.to_owned(), font, p.muted, text_w)
    });
    let text_h = title.size().y + caption.as_ref().map_or(0., |c| c.size().y + 1.);
    let (row, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), (text_h + 8.).max(38.)),
        Sense::hover(),
    );
    let top = row.center().y - text_h / 2.;
    let caption_y = top + title.size().y + 1.;
    ui.painter()
        .galley(Pos2::new(row.left(), top), title, p.text);
    if let Some(caption) = caption {
        ui.painter()
            .galley(Pos2::new(row.left(), caption_y), caption, p.muted);
    }
    let button_rect = Rect::from_center_size(
        Pos2::new(row.right() - button_w / 2., row.center().y),
        Vec2::new(button_w, button_h),
    );
    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(button_rect));
    secondary_button(&mut place, button, button_rect.size(), p, enabled).clicked() && enabled
}

pub(super) fn detail_row(ui: &mut Ui, label: &str, value: &str, p: Palette) {
    let w = ui.available_width();
    let lg = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(12.), p.muted);
    let label_w = lg.size().x.max(60.);
    let mut value = egui::text::LayoutJob::simple(
        value.to_owned(),
        FontId::proportional(12.),
        p.text,
        (w - label_w - 12.).max(60.),
    );
    value.halign = egui::Align::RIGHT;
    value.wrap.max_rows = 2;
    let vg = ui.painter().layout_job(value);
    let h = (lg.size().y.max(vg.size().y) + 11.).max(27.);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().galley(
        Pos2::new(rect.left(), rect.center().y - lg.size().y * 0.5),
        lg,
        p.muted,
    );
    // Text aligned to the right is placed by its right edge.
    ui.painter().galley(
        Pos2::new(rect.right(), rect.center().y - vg.size().y * 0.5),
        vg,
        p.text,
    );
}

/// One quiet line under a control.
pub(super) fn small_note(ui: &mut Ui, text: &str, p: Palette) {
    ui.add(egui::Label::new(RichText::new(text).size(12.).color(p.muted)).wrap());
}

pub(super) fn accent_note(
    ui: &mut Ui,
    bar_color: Color32,
    caption: Option<&str>,
    text: &str,
    p: Palette,
) {
    let w = ui.available_width();
    let pad_l = 10.;
    let pad_y = 3.;
    let text_w = (w - pad_l).max(60.);
    let cg = caption.map(|c| {
        ui.painter()
            .layout_no_wrap(c.to_owned(), semibold(11.), bar_color)
    });
    let mg = ui
        .painter()
        .layout(text.to_owned(), FontId::proportional(12.), p.text, text_w);
    let cap_h = cg.as_ref().map_or(0., |g| g.size().y + 3.);
    let total_h = pad_y * 2. + cap_h + mg.size().y;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    ui.painter().rect_filled(
        Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + 2.),
            Pos2::new(rect.left() + 2., rect.bottom() - 2.),
        ),
        1.0,
        bar_color,
    );
    let mut ty = rect.top() + pad_y;
    if let Some(g) = cg {
        ui.painter()
            .galley(Pos2::new(rect.left() + pad_l, ty), g, bar_color);
        ty += cap_h;
    }
    ui.painter()
        .galley(Pos2::new(rect.left() + pad_l, ty), mg, p.text);
}
