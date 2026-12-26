//! What is on the picture while the mouse moves: the seek bar, and below it the title on the left,
//! everything to play with in the middle and the rest on the right. Nothing is at the very bottom:
//! in full screen the taskbar comes up there.
use super::*;

const BUTTON: f32 = 34.;
/// Height of the persistent top window bar in normal and maximized modes.
pub(super) const WINDOW_BAR_H: f32 = 34.;

/// Where the parts are that lie on the picture.
#[derive(Clone, Copy)]
pub(super) struct Places {
    page: Rect,
    /// The part of the page beside the list.
    pub free: Rect,
    pub list: Option<Rect>,
    play: Rect,
    seek: Rect,
    /// 1 in a window of a usual size, less in a small one.
    scale: f32,
}

impl Places {
    pub(super) fn new(page: Rect, list_open: bool, fullscreen: bool) -> Self {
        let scale = (page.width() / 1080.)
            .min(page.height() / 600.)
            .clamp(0.7, 1.25);
        let width = (page.width() * 0.3).clamp(220., 320.);
        let width = width.min(page.width() * 0.5);
        // Leave room for the persistent top window bar in normal / maximized modes.
        let top_pad = if fullscreen { 0. } else { WINDOW_BAR_H };
        let stage = page.with_min_y(page.top() + top_pad);
        let beside = stage.with_min_x(stage.right() - width);
        // A small window has no room for the controls beside the list, only below it.
        let small = stage.width() < 640.;
        let free = if list_open && !small {
            stage.with_max_x(beside.left())
        } else {
            stage
        };
        let center = Pos2::new(free.center().x, free.bottom() - (46. * scale).max(38.));
        let play = Rect::from_center_size(center, Vec2::splat(50. * scale));
        let line = free.shrink2(Vec2::new(28. * scale, 0.));
        let line = line.with_max_y(play.top() - 7. * scale);
        let seek = line.with_min_y(line.bottom() - 26.);
        let list = if small {
            beside.with_max_y(seek.top() - 4.)
        } else {
            beside
        };
        Self {
            page,
            free,
            list: list_open.then_some(list),
            play,
            seek,
            scale,
        }
    }

    /// Above everything at the bottom, the time under the mouse included.
    pub(super) fn floor(&self) -> f32 {
        self.seek.top() - 26.
    }

    pub(super) fn is_over_controls(&self, pos: Pos2) -> bool {
        // On Linux, the mouse can be told to be somewhere outside of the window.
        let is_below = self.page.contains(pos) && pos.y > self.seek.top();
        is_below || self.list.is_some_and(|list| list.contains(pos))
    }
}

/// Darkens the picture where text and buttons are on it, softly.
pub(super) fn shade(painter: &egui::Painter, page: Rect, places: &Places) {
    let scale = places.scale;
    let band = |top: f32, bottom: f32, dark: [f32; 5]| {
        let mut mesh = egui::Mesh::default();
        for (i, dark) in dark.iter().enumerate() {
            let y = egui::lerp(top..=bottom, i as f32 / 4.);
            let color = Color32::from_black_alpha((dark * 255.) as u8);
            mesh.colored_vertex(Pos2::new(page.left(), y), color);
            mesh.colored_vertex(Pos2::new(page.right(), y), color);
            if i > 0 {
                let i = i as u32 * 2;
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i, i - 1, i + 1);
            }
        }
        painter.add(egui::Shape::mesh(mesh));
    };
    let (top, bottom) = (page.top(), page.bottom());
    band(bottom - 240. * scale, bottom, [0., 0.14, 0.38, 0.62, 0.78]);
    // In normal / maximized modes the solid window bar sits above the picture instead.
    if places.free.top() <= top + 0.5 {
        band(top, top + 84., [0.42, 0.26, 0.13, 0.04, 0.]);
    }
}

impl App {
    /// Draws everything that is on the picture, apart from the list.
    pub(super) fn player_controls(
        &mut self,
        ui: &mut Ui,
        _page: Rect,
        places: &Places,
        p: Palette,
    ) {
        let right = self.player_buttons(ui, places, p);
        let left = self.player_transport(ui, places, right);
        self.player_title(ui, places, left - 16.);
        self.player_seek_bar(ui, places, p);
    }

    fn player_play(&mut self, ui: &Ui, place: Rect, scale: f32) {
        let Some(session) = &self.player.session else {
            return;
        };
        let works = !matches!(session.state, State::Failed(_));
        let playing = session.is_playing();
        let ended = session.state == State::Ended;
        let ctx = ui.ctx();
        let resp = ui.interact(place, Id::new("player_play"), click_if(works));
        let painter = ui.painter();
        if works && resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            painter.rect_filled(place, 9., Color32::from_white_alpha(34));
        }
        let ink = if works {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(90)
        };
        let (c, size) = (place.center(), 2.2 * scale);
        let hint = if playing {
            icons::pause_sized(painter, c, size, ink);
            "Pause (Space)"
        } else {
            // Also at the end. A round arrow there looks like one more jump of 5 seconds.
            icons::play_sized(painter, c, size, ink);
            if ended { "Play again" } else { "Play (Space)" }
        };
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, works, hint));
        let clicked = resp.clicked();
        if works && !egui::Popup::is_any_open(ctx) {
            resp.on_hover_text(tr(ctx, hint));
        }
        if clicked {
            self.player_act(Act::Toggle, ctx);
        }
    }

    /// Play in the middle, and on both sides of it what moves through the video and the files.
    /// `right` is where the other buttons begin. Returns where these begin.
    fn player_transport(&mut self, ui: &Ui, places: &Places, right: f32) -> f32 {
        let ctx = ui.ctx().clone();
        let Some(session) = &self.player.session else {
            return right;
        };
        let can_jump = session.length().is_some() && !matches!(session.state, State::Failed(_));
        let saved = &self.player.memory.saved;
        let list = &self.player.list;
        let (has_previous, has_next) = list.has_neighbours(saved.repeat, saved.shuffle);
        let scale = places.scale;
        let step = (BUTTON + 6.) * scale.clamp(0.88, 1.);
        let gap = (places.play.width() + step) * 0.5 + 2.;
        const OUTER_GAP: f32 = 12.;
        // Outside the middle, from the inside: 5 seconds, the other files, the ends.
        let most = right - 10. - places.play.center().x - gap + step * 0.5;
        let mut pairs = (most / step).floor().clamp(0., 3.) as usize;
        if pairs == 3 && most < step * 3.0 + OUTER_GAP {
            pairs = 2;
        }
        let c = places.play.center();
        let mut act = None;
        let sides: [(&str, bool, Act, f32, SideIcon); 6] = [
            (
                "Back 5 seconds",
                can_jump,
                Act::Jump(-5.0),
                -1.,
                icons::jump_5,
            ),
            (
                "Forward 5 seconds",
                can_jump,
                Act::Jump(5.0),
                1.,
                icons::jump_5,
            ),
            (
                "Previous video",
                has_previous,
                Act::Previous,
                -1.,
                icons::skip,
            ),
            ("Next video", has_next, Act::Next, 1., icons::skip),
            ("Go to the start", can_jump, Act::Start, -1., icons::to_edge),
            ("Go to the end", can_jump, Act::End, 1., icons::to_edge),
        ];
        if pairs == 3 {
            let div_off = gap + step * 1.5 + OUTER_GAP * 0.5;
            for way in [-1_f32, 1_f32] {
                let x = c.x + div_off * way;
                ui.painter().line_segment(
                    [Pos2::new(x, c.y - 8.), Pos2::new(x, c.y + 8.)],
                    Stroke::new(1_f32, Color32::from_white_alpha(48)),
                );
            }
        }
        for (i, (hint, enabled, what, way, icon)) in sides.into_iter().enumerate() {
            let slot = i / 2;
            if slot >= pairs {
                break;
            }
            let extra = if slot == 2 { OUTER_GAP } else { 0. };
            let x = c.x + (gap + step * slot as f32 + extra) * way;
            let place = Rect::from_center_size(Pos2::new(x, c.y), Vec2::splat(BUTTON));
            let icon_scale = if slot == 2 { 1.18 } else { 1.3 };
            let draw = |painter: &egui::Painter, c: Pos2, ink: Color32| {
                let ink = if slot == 2 && enabled {
                    Color32::from_white_alpha(205)
                } else {
                    ink
                };
                icon(painter, c, way, icon_scale, ink);
            };
            if button(ui, place, hint, hint, enabled, false, draw).clicked() {
                act = Some(what);
            }
        }
        self.player_play(ui, places.play, scale);
        if let Some(act) = act {
            self.player_act(act, &ctx);
        }
        if pairs == 0 {
            return places.play.left();
        }
        let extra = if pairs == 3 { OUTER_GAP } else { 0. };
        c.x - gap - step * (pairs as f32 - 0.5) - extra
    }

    /// The title, with the episode below it.
    fn player_title(&self, ui: &Ui, places: &Places, right: f32) {
        let Some(session) = &self.player.session else {
            return;
        };
        let ctx = ui.ctx();
        i18n::load_fonts_for(ctx, &session.name);
        let scale = places.scale;
        let left = places.seek.left();
        let y = places.play.center().y;
        let room = right - left;
        if room < 50. {
            return;
        }
        let painter = ui.painter();
        let detail = session.label.detail(ctx);
        let title = session.label.heading();
        let font = heading((21. * scale).max(16.));
        let title = one_line(painter, &title, font, Color32::WHITE, room);
        let height = title.size().y;
        if detail.is_empty() {
            painter.galley(Pos2::new(left, y - height * 0.5), title, Color32::WHITE);
            return;
        }
        painter.galley(Pos2::new(left, y + 1. - height), title, Color32::WHITE);
        let quiet = Color32::from_white_alpha(205);
        let font = FontId::proportional((14. * scale).max(12.));
        let detail = one_line(painter, &detail, font, quiet, room);
        painter.galley(Pos2::new(left, y + 3.), detail, quiet);
    }

    /// The buttons on the right. Returns where they begin.
    fn player_buttons(&mut self, ui: &Ui, places: &Places, p: Palette) -> f32 {
        let ctx = ui.ctx().clone();
        let Some(session) = &self.player.session else {
            return places.free.right();
        };
        let settings = session.settings();
        let is_loud = !settings.muted && settings.volume > 0.0;
        let speed = settings.speed;
        // A small window keeps most of them in the menu.
        let small = places.free.width() < 750.;
        self.player.is_small = small;
        let gap = if small { 2. } else { 6. };
        let y = places.play.center().y;
        let mut x = places.seek.right() + 6.;
        let mut next = || {
            x -= BUTTON;
            let place = Rect::from_center_size(Pos2::new(x + BUTTON * 0.5, y), Vec2::splat(BUTTON));
            x -= gap;
            place
        };
        let mut act = None;
        let (hint, icon): (_, Icon) = if self.player.fullscreen {
            ("Leave full screen (F)", icons::fullscreen_exit)
        } else {
            ("Full screen (F)", icons::fullscreen)
        };
        if button(ui, next(), "player_full", hint, true, false, icon).clicked() {
            act = Some(Act::Fullscreen);
        }
        let open = popup_open(&ctx, "player_more");
        let resp = button(ui, next(), "player_more", "More", true, open, icons::more);
        self.player_more_menu(&resp, p);
        // The list is closed where it was opened, so its button stays with it.
        if self.player.list_open || (!small && self.player.list.items().len() > 1) {
            let open = self.player.list_open;
            let icon = icons::playlist;
            if button(ui, next(), "player_list", "Up next", true, open, icon).clicked() {
                self.player.list_open = !open;
            }
        }
        if !small {
            let open = popup_open(&ctx, "player_tracks");
            let hint = "Subtitles and audio";
            let resp = button(
                ui,
                next(),
                "player_tracks",
                hint,
                true,
                open,
                icons::captions,
            );
            self.player_tracks_menu(&resp, p);
            let open = popup_open(&ctx, "player_volume");
            let icon = |painter: &egui::Painter, c: Pos2, ink: Color32| {
                icons::volume_big(painter, c, is_loud, ink);
            };
            let resp = button(ui, next(), "player_volume", "Volume", true, open, icon);
            if resp.hovered() {
                act = act.or(self.player_wheel_volume(&ctx));
            }
            self.player_volume_menu(&resp, p);
        }
        if places.free.width() > 860. && (speed - 1.0).abs() > 0.001 {
            // Only worth a place while it is not normal. The menu always has it.
            let text = format!("{speed}x");
            let open = popup_open(&ctx, "player_speed");
            let draw = |painter: &egui::Painter, c: Pos2, ink: Color32| {
                painter.text(c, Align2::CENTER_CENTER, &text, semibold(13.), ink);
            };
            let place = next();
            let place = place.with_min_x(place.left() - 8.);
            let resp = button(ui, place, "player_speed", "Speed", true, open, draw);
            self.player_speed_menu(&resp, p);
            x -= 8.;
        }
        if let Some(act) = act {
            self.player_act(act, &ctx);
        }
        x + gap
    }

    pub(super) fn player_wheel_volume(&mut self, ctx: &Context) -> Option<Act> {
        let wheel = ctx.input(|i| i.smooth_scroll_delta.y);
        wheel_steps(&mut self.player.wheel, wheel).map(Act::Louder)
    }

    pub(super) fn player_set_volume(&mut self, volume: f32) {
        let session = self.player.session.as_mut();
        if let Some(playback) = session.and_then(|s| s.playback.as_mut()) {
            playback.set_volume(volume, false);
            self.player_keep_settings();
        }
    }

    /// The time, the bar that jumps where it is clicked, and the length.
    fn player_seek_bar(&mut self, ui: &Ui, places: &Places, p: Palette) {
        let ctx = ui.ctx().clone();
        let player = &mut self.player;
        let Some(session) = &mut player.session else {
            return;
        };
        let row = places.seek;
        let y = row.center().y;
        let font = semibold((13. * places.scale).max(12.));
        // Digits are not all equally wide. The room for the widest keeps the bar where it is.
        let text = |ui: &Ui, text: String, ink: Color32| {
            let widest = text.replace(|c: char| c.is_ascii_digit(), "0");
            let room = ui.painter().layout_no_wrap(widest, font.clone(), ink);
            let shown = ui.painter().layout_no_wrap(text, font.clone(), ink);
            (shown, room.size().x + 1.)
        };
        let (played, played_w) = text(ui, clock(session.at), Color32::WHITE);
        let at = Pos2::new(row.left(), y - played.size().y * 0.5);
        ui.painter().galley(at, played, Color32::WHITE);
        session.redraw_at = session.at.floor() + 1.;
        let Some(length) = session.length() else {
            return;
        };
        let quiet = Color32::from_white_alpha(205);
        let (rest, hint) = if player.shows_time_left {
            (
                format!("-{}", clock(length - session.at)),
                "Show the full length",
            )
        } else {
            (clock(length), "Show the time left")
        };
        let (rest, rest_w) = text(ui, rest, quiet);
        let place = row.with_min_x(row.right() - rest.size().x);
        let at = Pos2::new(place.left(), y - rest.size().y * 0.5);
        ui.painter().galley(at, rest, quiet);
        let resp = ui.interact(place, Id::new("player_time"), Sense::click());
        if resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.on_hover_text(tr(&ctx, hint)).clicked() {
            player.shows_time_left = !player.shows_time_left;
        }

        let area = Rect::from_min_max(
            Pos2::new(row.left() + played_w + 14., row.top()),
            Pos2::new(row.right() - rest_w - 14., row.bottom()),
        );
        let resp = ui.interact(area, Id::new("player_seek"), Sense::click_and_drag());
        let time_at = |x: f32, length: f64| {
            let part = ((x - area.left()) / area.width()).clamp(0., 1.);
            f64::from(part) * length
        };

        // Held: the picture follows the mouse, and only then.
        let mouse = ctx.input(|i| i.pointer.latest_pos());
        let down = resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_down());
        if let Some(playback) = &mut session.playback {
            if let Some(mouse) = mouse.filter(|_| down) {
                let to = time_at(mouse.x, length);
                match &mut player.seeking {
                    None => {
                        player.seeking = Some(Seeking {
                            at: to,
                            resume: !playback.settings().paused || session.state == State::Ended,
                            moved: false,
                        });
                        playback.seek(to);
                        if session.state == State::Ended {
                            playback.play();
                        }
                    }
                    Some(held) if (held.at - to).abs() > 0.001 => {
                        held.at = to;
                        // Sound in short bits is no help while looking for a place.
                        if !std::mem::replace(&mut held.moved, true) && held.resume {
                            playback.pause();
                        }
                        playback.seek(to);
                    }
                    Some(_) => {}
                }
                session.at = to;
            } else if let Some(held) = player.seeking.take()
                && held.moved
                && held.resume
            {
                playback.play();
            }
        }

        let held = player.seeking.is_some();
        let active = held || resp.hovered();
        let grown = ctx.animate_bool_with_time(resp.id, active, 0.1);
        let half = 2.5 + grown;
        let painter = ui.painter();
        let x_of = |secs: f64| area.left() + area.width() * (secs / length).clamp(0., 1.) as f32;
        let line = |from: f32, to: f32| {
            Rect::from_min_max(Pos2::new(from, y - half), Pos2::new(to, y + half))
        };
        let x = x_of(session.at);
        // The next pixel of the bar, or the next second of what is left.
        let pixel = f64::from(area.width() * ctx.pixels_per_point())
            .max(1.)
            .recip()
            * length;
        let step = pixel.min((length - session.at).fract().abs() + 0.001);
        session.redraw_at = session.redraw_at.min(session.at + step.max(0.1));
        // One piece for every chapter, with a small gap between them.
        let mut cuts = vec![area.left()];
        for chapter in session.info.iter().flat_map(|info| &info.chapters) {
            let cut = x_of(chapter.start);
            if cut - cuts[cuts.len() - 1] > 8. && area.right() - cut > 8. {
                cuts.push(cut);
            }
        }
        for (i, &from) in cuts.iter().enumerate() {
            let to = cuts.get(i + 1).map_or(area.right(), |next| next - 3.);
            painter.rect_filled(line(from, to), half, Color32::from_white_alpha(72));
            if x > from {
                painter.rect_filled(line(from, x.min(to)), half, Color32::WHITE);
            }
        }
        if let Some(from) = session.repeat_from {
            let start = x_of(from);
            let end = session.repeat_to.map_or(area.right(), x_of);
            let end = end.max(start + 4.);
            painter.rect_filled(line(start, end), half, p.accent_control);
        }
        painter.circle_filled(Pos2::new(x, y), 6. + 1.5 * grown, Color32::WHITE);
        if active && let Some(mouse) = mouse {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            let at = time_at(mouse.x, length);
            let chapter = session.info.as_ref().and_then(|info| {
                let mut before = info.chapters.iter().rev().filter(|c| c.start <= at + 0.01);
                before.next()?.title.as_deref()
            });
            let x = mouse.x.clamp(area.left(), area.right());
            let spot = Pos2::new(x, area.top() - 28.);
            time_label(ui, spot, &clock(at), chapter, p);
        }
    }
}

/// The time under the mouse, and the chapter that is there.
fn time_label(ui: &Ui, at: Pos2, time: &str, chapter: Option<&str>, p: Palette) {
    let painter = ui.painter();
    let page = ui.ctx().content_rect().shrink(8.);
    let time = painter.layout_no_wrap(time.to_owned(), semibold(12.), p.text);
    let name = chapter.filter(|name| !name.trim().is_empty()).map(|name| {
        i18n::load_fonts_for(ui.ctx(), name);
        let name = i18n::display(name.trim());
        let room = (page.width() - 110.).clamp(40., 240.);
        one_line(painter, &name, FontId::proportional(12.), p.muted, room)
    });
    let name_w = name.as_ref().map_or(0., |n| n.size().x + 8.);
    let size = Vec2::new(time.size().x + name_w + 18., 26.);
    let most = (page.right() - size.x).max(page.left());
    let left = (at.x - size.x * 0.5).clamp(page.left(), most);
    let place = Rect::from_min_size(Pos2::new(left, at.y), size);
    squircle::paint_squircle_filled(painter, place, 6.5, p.title_bar);
    let y = place.center().y;
    let x = place.left() + 9.;
    let name_x = x + time.size().x + 8.;
    painter.galley(Pos2::new(x, y - time.size().y * 0.5), time, p.text);
    if let Some(name) = name {
        painter.galley(Pos2::new(name_x, y - name.size().y * 0.5), name, p.muted);
    }
}

/// From silence to the volume of the file. Returns the new volume, and whether the mouse is on it.
pub(super) fn volume_slider(
    ui: &Ui,
    area: Rect,
    id: &str,
    volume: f32,
    muted: bool,
    p: Palette,
) -> (Option<f32>, bool) {
    let resp = ui.interact(area, Id::new(id), Sense::click_and_drag());
    let hovered = resp.hovered() || resp.dragged();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let track = Rect::from_center_size(area.center(), Vec2::new(area.width() - 14., 4.));
    let mut shown = if muted { 0. } else { volume.min(1.) };
    let mut value = None;
    if resp.is_pointer_button_down_on()
        && let Some(mouse) = resp.interact_pointer_pos()
    {
        let part = ((mouse.x - track.left()) / track.width()).clamp(0., 1.);
        let part = (part * 100.).round() / 100.;
        shown = part;
        value = Some(part);
    }
    let x = track.left() + track.width() * shown;
    let painter = ui.painter();
    painter.rect_filled(track, 2., blend(p.text, p.title_bar, 0.2));
    painter.rect_filled(track.with_max_x(x), 2., p.text);
    let c = Pos2::new(x, track.center().y);
    painter.circle_filled(c, if hovered { 5.5 } else { 4.5 }, p.text);
    (value, hovered)
}

pub(super) type Icon = fn(&egui::Painter, Pos2, Color32);
/// The same for one that also exists the other way round, and in different sizes.
type SideIcon = fn(&egui::Painter, Pos2, f32, f32, Color32);

fn popup_open(ctx: &Context, id: &str) -> bool {
    egui::Popup::is_id_open(ctx, menus::popup_id(id))
}

#[allow(clippy::too_many_arguments)]
/// Only an icon, with a soft background while the mouse is on it or while what it opens is open.
fn button(
    ui: &Ui,
    place: Rect,
    id: &str,
    hint: &str,
    enabled: bool,
    is_open: bool,
    icon: impl Fn(&egui::Painter, Pos2, Color32),
) -> Response {
    let resp = ui.interact(place, Id::new(id), click_if(enabled));
    let hovered = enabled && resp.hovered();
    if hovered || is_open {
        let fill = Color32::from_white_alpha(34);
        ui.painter().rect_filled(place, 9., fill);
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let ink = if enabled {
        Color32::WHITE
    } else {
        Color32::from_white_alpha(80)
    };
    icon(ui.painter(), place.center(), ink);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, hint));
    if !enabled || egui::Popup::is_any_open(ui.ctx()) {
        resp
    } else {
        resp.on_hover_text(tr(ui.ctx(), hint))
    }
}

/// Padding above the playlist header (the docked window bar already sits above it when windowed).
pub(super) fn above_list(full: bool) -> f32 {
    if full { 8. } else { 0. }
}
