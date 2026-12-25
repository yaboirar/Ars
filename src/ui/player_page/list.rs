//! What plays next, at the side of the picture.
use super::*;

const HEAD_H: f32 = 40.;

impl App {
    pub(super) fn player_list(&mut self, ui: &mut Ui, area: Rect, p: Palette) {
        let ctx = ui.ctx().clone();
        // Nothing below the list gets its clicks.
        ui.interact(area, Id::new("player_list_area"), Sense::click_and_drag());
        ui.painter().rect_filled(area, 0., p.title_bar);
        // The window has its buttons above the list.
        let area = area.with_min_y(area.top() + controls::above_list(self.player.fullscreen));
        let head = area.with_max_y(area.top() + HEAD_H);
        self.player_list_head(ui, head, p);

        let row_h = if is_compact_ui(&ctx) { 28. } else { 34. };
        let rows = Rect::from_min_max(
            Pos2::new(area.left() + 1., head.bottom()),
            Pos2::new(area.right() - 1., area.bottom()),
        );
        // In a series the name of the show says nothing new in every row.
        let mut items = self.player.list.items().iter().map(|i| &i.label.title);
        let first = items.next();
        let one_show = items.all(|title| Some(title) == first);
        let current = self.player.list.current();
        let count = self.player.list.items().len();
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("player_list")
            .auto_shrink([false, false]);
        if self.player.list_shows != current {
            // Bring what plays into sight, once.
            self.player.list_shows = current;
            let above = current.unwrap_or(0) as f32 * row_h - rows.height() * 0.4;
            let most = (count as f32 * row_h - rows.height()).max(0.);
            scroll = scroll.vertical_scroll_offset(above.clamp(0., most));
        }
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(rows));
        place.spacing_mut().item_spacing.y = 0.;
        let mut go = None;
        let mut remove = None;
        scroll.show_rows(&mut place, row_h, count, |ui, shown| {
            let first = shown.start;
            let top = ui.max_rect().top();
            for i in shown {
                let (row, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::hover());
                match self.player_list_row(ui, row, i, current == Some(i), one_show, p) {
                    Some(RowEvent::Play) => go = Some(i),
                    Some(RowEvent::Remove) => remove = Some(i),
                    None => {}
                }
            }
            self.player_list_drag(ui, rows, top - first as f32 * row_h, row_h, p);
        });
        if let Some(i) = remove {
            self.player.list.remove(i);
            self.player.list_shows = self.player.list.current();
        }
        if let Some(i) = go {
            self.player_go(i, &ctx);
        }
    }

    fn player_list_head(&mut self, ui: &Ui, head: Rect, p: Palette) {
        let ctx = ui.ctx().clone();
        let y = head.center().y;
        let mut x = head.right() - 10.;
        let mut place = || {
            x -= 30.;
            Rect::from_center_size(Pos2::new(x + 15., y), Vec2::splat(28.))
        };
        if quiet_icon(
            ui,
            place(),
            "player_add",
            "Add files",
            false,
            p,
            icons::plus,
        ) {
            self.player.jobs.ask(Pick::Add, self.native_window, &ctx);
        }
        let saved = &mut self.player.memory.saved;
        let (hint, icon): (_, controls::Icon) = match saved.repeat {
            Repeat::Off => ("Repeat all", icons::repeat),
            Repeat::All => ("Repeat one", icons::repeat),
            Repeat::One => ("Repeat off", icons::repeat_one),
        };
        let on = saved.repeat != Repeat::Off;
        if quiet_icon(ui, place(), "player_repeat", hint, on, p, icon) {
            saved.repeat = saved.repeat.turned();
        }
        let on = saved.shuffle;
        if quiet_icon(
            ui,
            place(),
            "player_shuffle",
            "Shuffle",
            on,
            p,
            icons::shuffle,
        ) {
            saved.shuffle = !on;
            self.player.list.forget_order();
        }
        let left = head.left() + 16.;
        let title = tr(&ctx, "Up next");
        let title = one_line(ui.painter(), title, semibold(13.), p.text, x - left - 6.);
        let end = left + title.size().x;
        let at = Pos2::new(left, y - title.size().y * 0.5);
        ui.painter().galley(at, title, p.text);
        let count = self.player.list.items().len();
        let unit = tr(&ctx, if count == 1 { "file" } else { "files" });
        let font = FontId::proportional(12.);
        let count = ui
            .painter()
            .layout_no_wrap(format!("{count} {unit}"), font, p.muted);
        if end + 10. + count.size().x < x {
            let at = Pos2::new(end + 10., y - count.size().y * 0.5);
            ui.painter().galley(at, count, p.muted);
        }
    }

    fn player_list_row(
        &mut self,
        ui: &Ui,
        row: Rect,
        index: usize,
        current: bool,
        one_show: bool,
        p: Palette,
    ) -> Option<RowEvent> {
        let ctx = ui.ctx();
        let item = &self.player.list.items()[index];
        let back = Rect::from_min_max(
            Pos2::new(row.left() + 7., row.top() + 1.),
            Pos2::new(row.right() - 7., row.bottom() - 1.),
        );
        let resp = ui.interact(
            back,
            Id::new(("player_item", item.id)),
            Sense::click_and_drag(),
        );
        let held = self.player.dragged.is_some();
        let hovered = !held && ui.rect_contains_pointer(back) && ui.clip_rect().intersects(back);
        let mut right = back.right() - 12.;
        let cross = Rect::from_center_size(
            Pos2::new(back.right() - 15., back.center().y),
            Vec2::splat(22.),
        );
        if hovered {
            right = cross.left() - 6.;
        }
        i18n::load_fonts_for(ctx, &item.name);
        let name = if one_show && item.label.episode.is_some() {
            item.label.detail(ctx)
        } else {
            item.label.with_detail(ctx)
        };
        if current || hovered || self.player.dragged == Some(index) {
            let strength = if current { 0.1 } else { 0.05 };
            let fill = blend(p.text, p.title_bar, strength);
            squircle::paint_squircle_filled(ui.painter(), back, 6.5, fill);
        }
        let (font, ink) = if current {
            (semibold(13.), p.text)
        } else {
            (FontId::proportional(13.), blend(p.text, p.muted, 0.5))
        };
        let at = Pos2::new(back.left() + 9., back.center().y);
        let cut = paint_truncated_text(ui.painter(), at, right - at.x, &name, font, ink);
        let mut event = None;
        if hovered {
            let id = Id::new(("player_item_remove", item.id));
            let gone = ui.interact(cross, id, Sense::click());
            if gone.hovered() {
                let fill = blend(p.text, p.title_bar, 0.14);
                squircle::paint_squircle_filled(ui.painter(), cross, 6., fill);
            }
            let ink = if gone.hovered() { p.text } else { p.muted };
            icons::close(ui.painter(), cross.center(), 4., 1.4, ink);
            if gone
                .on_hover_text(tr(ctx, "Remove from the list"))
                .clicked()
            {
                event = Some(RowEvent::Remove);
            }
        }
        let resp = if cut && !held {
            resp.on_hover_text(i18n::display(&item.name))
        } else {
            resp
        };
        if resp.drag_started() {
            self.player.dragged = Some(index);
        }
        if resp.clicked() && event.is_none() {
            event = Some(RowEvent::Play);
        }
        event
    }

    /// Moves a row with the mouse. `top` is where the first row of the whole list would be.
    fn player_list_drag(&mut self, ui: &Ui, rows: Rect, top: f32, row_h: f32, p: Palette) {
        let Some(from) = self.player.dragged else {
            return;
        };
        let ctx = ui.ctx();
        let (mouse, down) = ctx.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down()));
        let count = self.player.list.items().len();
        let to = mouse.map(|m| ((m.y - top) / row_h).round().clamp(0., count as f32) as usize);
        if !down {
            self.player.dragged = None;
            if let Some(to) = to {
                self.player.list.move_before(from, to);
                self.player.list_shows = self.player.list.current();
            }
            return;
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        let (Some(to), Some(mouse)) = (to, mouse) else {
            return;
        };
        if to != from && to != from + 1 {
            let y = top + to as f32 * row_h;
            let line = Rect::from_min_max(
                Pos2::new(rows.left() + 10., y - 1.),
                Pos2::new(rows.right() - 12., y + 1.),
            );
            ui.painter().rect_filled(line, 1., p.accent_control);
        }
        // Near the ends the list moves along.
        let edge = 26.;
        let by = if mouse.y < rows.top() + edge {
            5.
        } else if mouse.y > rows.bottom() - edge {
            -5.
        } else {
            return;
        };
        ui.scroll_with_delta(Vec2::new(0., by));
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

enum RowEvent {
    Play,
    Remove,
}

/// A button without a box. It takes the color of Ars while it is on.
fn quiet_icon(
    ui: &Ui,
    place: Rect,
    id: &str,
    hint: &str,
    on: bool,
    p: Palette,
    icon: controls::Icon,
) -> bool {
    let resp = ui.interact(place, Id::new(id), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let fill = blend(p.text, p.title_bar, 0.1);
        squircle::paint_squircle_filled(ui.painter(), place, 6.5, fill);
    }
    let ink = if on {
        p.accent_ink
    } else if resp.hovered() {
        p.text
    } else {
        p.muted
    };
    icon(ui.painter(), place.center(), ink);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint));
    resp.on_hover_text(tr(ui.ctx(), hint)).clicked()
}
