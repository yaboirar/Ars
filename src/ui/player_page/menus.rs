//! What opens from the control bar and with a right click.
use super::super::compress_page::segmented_row_sized;
use super::controls::volume_slider;
use super::keys::{SHORTCUTS, SPEEDS};
use super::view::{Shape, ZOOMS};
use super::*;

/// The page of the menu that is open. Pages inside one small window work at any size, while menus
/// that open next to each other need room for all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum MenuPage {
    #[default]
    Main,
    Tracks,
    Speed,
    Chapters,
    Picture,
    Tools,
    Shortcuts,
}

pub(super) fn popup_id(id: &str) -> Id {
    Id::new((id, "popup"))
}

fn popup<'a>(resp: &Response, id: &str, p: Palette) -> egui::Popup<'a> {
    egui::Popup::menu(resp)
        .id(popup_id(id))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_END)
        .gap(10.)
        .frame(menu_frame(p))
}

/// The most a menu may take, so that it always fits between the buttons and the bar of the window.
fn menu_height(ctx: &Context) -> f32 {
    (ctx.content_rect().height() - 100. - super::controls::WINDOW_BAR_H).clamp(120., 490.)
}

/// What stands at the right end of a row.
enum End<'a> {
    Nothing,
    Check(bool),
    Text(&'a str),
    /// Opens another page.
    Page(&'a str),
}

fn row_height(ui: &Ui) -> f32 {
    if is_compact_ui(ui.ctx()) { 26. } else { 30. }
}

/// Repeats a part of the video. `part` is what is set already.
fn repeat_rows(ui: &mut Ui, part: (Option<f64>, Option<f64>), p: Palette) -> Option<Act> {
    let ctx = ui.ctx().clone();
    let (next, can_stop) = match part {
        (None, _) => ("Repeat from here", false),
        (Some(_), None) => ("Repeat until here", true),
        _ => ("Stop repeating", false),
    };
    let mut act = None;
    if row(ui, tr(&ctx, next), End::Text("A"), true, p) {
        act = Some(Act::RepeatPart);
        ui.close();
    }
    if can_stop && row(ui, tr(&ctx, "Stop repeating"), End::Nothing, true, p) {
        act = Some(Act::StopRepeating);
        ui.close();
    }
    act
}

fn row(ui: &mut Ui, label: &str, end: End, enabled: bool, p: Palette) -> bool {
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let fill = blend(p.text, p.surface, 0.06);
        squircle::paint_squircle_filled(ui.painter(), place, 7., fill);
    }
    let y = place.center().y;
    let right = place.right() - 10.;
    let mut room = place.width() - 20.;
    let quiet = |text: &str, right: f32| {
        let font = FontId::proportional(12.);
        let galley = one_line(ui.painter(), text, font, p.muted, place.width() * 0.5);
        let at = Pos2::new(right - galley.size().x, y - galley.size().y * 0.5);
        let width = galley.size().x;
        ui.painter().galley(at, galley, p.muted);
        width
    };
    match end {
        End::Nothing | End::Check(false) => {}
        End::Check(true) => {
            let mark = Rect::from_center_size(Pos2::new(right - 5., y), Vec2::splat(14.));
            icons::checkbox_mark(ui.painter(), mark, p.accent_ink);
            room -= 22.;
        }
        End::Text(text) => room -= quiet(text, right) + 10.,
        End::Page(text) => {
            icons::chevron_right(ui.painter(), Pos2::new(right - 4., y), p.muted);
            room -= quiet(text, right - 16.) + 26.;
        }
    }
    let ink = if enabled {
        p.text
    } else {
        p.muted.gamma_multiply(0.6)
    };
    let at = Pos2::new(place.left() + 10., y);
    paint_truncated_text(
        ui.painter(),
        at,
        room,
        label,
        FontId::proportional(13.),
        ink,
    );
    resp.clicked()
}

/// A track with what is worth knowing about it in small letters.
fn track_row(ui: &mut Ui, name: &str, detail: &str, selected: bool, p: Palette) -> bool {
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if selected || resp.hovered() {
        let fill = if selected {
            p.selected
        } else {
            blend(p.text, p.surface, 0.06)
        };
        squircle::paint_squircle_filled(ui.painter(), place, 7., fill);
    }
    let y = place.center().y;
    let font = FontId::proportional(11.5);
    let detail = ui
        .painter()
        .layout_no_wrap(detail.to_owned(), font, p.muted);
    let width = detail.size().x;
    let at = Pos2::new(place.right() - 10. - width, y - detail.size().y * 0.5);
    ui.painter().galley(at, detail, p.muted);
    let ink = if selected { p.accent_ink } else { p.text };
    let at = Pos2::new(place.left() + 10., y);
    let room = place.width() - 30. - width;
    paint_truncated_text(ui.painter(), at, room, name, FontId::proportional(13.), ink);
    resp.clicked()
}

/// A single-choice row using a subtle neutral wash and right-aligned checkmark so active menu
/// choices stay calm and legible over dark video.
fn choice_row(ui: &mut Ui, label: &str, note: &str, selected: bool, p: Palette) -> bool {
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if selected || resp.hovered() {
        let fill = if selected {
            Color32::from_white_alpha(20)
        } else {
            blend(p.text, p.surface, 0.06)
        };
        squircle::paint_squircle_filled(ui.painter(), place, 7., fill);
    }
    let y = place.center().y;
    let mut right = place.right() - 10.;
    if selected {
        let mark = Rect::from_center_size(Pos2::new(right - 5., y), Vec2::splat(14.));
        icons::checkbox_mark(ui.painter(), mark, Color32::WHITE);
        right -= 22.;
    }
    let note_w = if !note.is_empty() {
        let font = FontId::proportional(11.5);
        let galley = ui.painter().layout_no_wrap(note.to_owned(), font, p.muted);
        let w = galley.size().x;
        let at = Pos2::new(right - w, y - galley.size().y * 0.5);
        ui.painter().galley(at, galley, p.muted);
        w + 10.
    } else {
        0.
    };
    let at = Pos2::new(place.left() + 10., y);
    let room = (right - at.x - note_w).max(20.);
    let font = if selected {
        semibold(13.)
    } else {
        FontId::proportional(13.)
    };
    paint_truncated_text(ui.painter(), at, room, label, font, p.text);
    resp.clicked()
}

fn divider(ui: &mut Ui, p: Palette) {
    ui.add_space(4.);
    panel_divider(ui, p);
    ui.add_space(4.);
}

/// What a track is made of, in one word or two.
fn track_detail(track: &Track) -> String {
    let codec = match track.codec.as_str() {
        "subrip" | "srt" => "SRT",
        "ass" | "ssa" => "ASS",
        "webvtt" => "VTT",
        "mov_text" => "TEXT",
        "hdmv_pgs_subtitle" => "PGS",
        "dvd_subtitle" => "DVD",
        "dvb_subtitle" => "DVB",
        "eac3" => "E-AC3",
        other if other.starts_with("pcm") => "PCM",
        _ => "",
    };
    let codec = if codec.is_empty() {
        track
            .codec
            .chars()
            .take(8)
            .collect::<String>()
            .to_uppercase()
    } else {
        codec.to_owned()
    };
    let channels = match track.channels {
        None | Some(0) => String::new(),
        Some(1) => "1.0".into(),
        Some(2) => "2.0".into(),
        Some(6) => "5.1".into(),
        Some(8) => "7.1".into(),
        Some(n) => format!("{n} ch"),
    };
    [codec, channels]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ")
}

impl App {
    pub(super) fn player_tracks_menu(&mut self, resp: &Response, p: Palette) {
        popup(resp, "player_tracks", p).show(|ui| {
            let height = menu_height(ui.ctx());
            ui.set_max_height(height);
            ui.set_width(268.);
            self.player_tracks(ui, height, p);
        });
    }

    fn player_tracks(&mut self, ui: &mut Ui, height: f32, p: Palette) {
        let ctx = ui.ctx().clone();
        ui.spacing_mut().item_spacing.y = 2.;
        let tabs = [(false, "Subtitles"), (true, "Audio")];
        let width = ui.available_width();
        let tab_h = row_height(ui);
        let now = self.player.audio_tab;
        let tab = segmented_row_sized(ui, "player_tabs", &tabs, &now, true, width, tab_h, p);
        self.player.audio_tab = tab.unwrap_or(now);
        ui.add_space(4.);

        let Some(session) = &self.player.session else {
            return;
        };
        let audio = self.player.audio_tab;
        let info = session.info.clone().unwrap_or_default();
        let settings = session.settings();
        let delay = if audio {
            settings.audio_delay
        } else {
            settings.subtitle_delay
        };
        let mut rows: Vec<(Option<usize>, String, String)> = Vec::new();
        let chosen = if audio {
            for (i, track) in info.audio.iter().enumerate() {
                let name = track_name(&ctx, track, None, i);
                rows.push((Some(i), name, track_detail(track)));
            }
            audio_track(session)
        } else {
            rows.push((None, tr(&ctx, "Off").to_owned(), String::new()));
            for (i, track) in info.subtitles.iter().enumerate() {
                let file = subtitle_file(&session.subtitle_files, track);
                let detail = match &track.file {
                    Some(path) => jobs::subtitle_file_label(path, &session.path),
                    None => track_detail(track),
                };
                let name = match (&track.file, file.and_then(|f| f.language.as_ref())) {
                    (Some(_), None) => tr(&ctx, "Subtitle file").to_owned(),
                    _ => track_name(&ctx, track, file, i),
                };
                rows.push((Some(i), name, shortened(&detail, 22)));
            }
            settings.subtitle
        };
        for (_, name, _) in &rows {
            i18n::load_fonts_for(&ctx, name);
        }
        let below = if audio { 1. } else { 2. } * (tab_h + 2.) + 9.;
        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt(("player_tracks", audio))
            .max_height((height - tab_h - 6. - below).max(tab_h * 2.))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                if audio && rows.is_empty() {
                    row(ui, tr(&ctx, "No sound"), End::Nothing, false, p);
                }
                for (track, name, detail) in &rows {
                    if track_row(ui, name, detail, *track == chosen, p) {
                        clicked = Some(*track);
                    }
                }
            });
        divider(ui, p);
        if !audio && row(ui, tr(&ctx, "Add subtitle file"), End::Nothing, true, p) {
            ui.close();
            let owner = self.native_window;
            self.player.jobs.ask(Pick::Subtitles, owner, &ctx);
        }
        let moved = timing_row(ui, audio, delay, p);
        match clicked {
            Some(track) if track == chosen => {}
            Some(Some(track)) if audio => self.player_audio(track, &ctx),
            Some(track) if !audio => self.player_subtitle(track, &ctx),
            _ => {}
        }
        if let Some(by) = moved {
            let act = if audio {
                Act::AudioTiming(by)
            } else {
                Act::SubtitleTiming(by)
            };
            self.player_act(act, &ctx);
        }
    }

    /// How loud it is: a button for silence, the slider, and the number.
    pub(super) fn player_volume_menu(&mut self, resp: &Response, p: Palette) {
        let Some(session) = &self.player.session else {
            return;
        };
        let settings = session.settings();
        let (volume, muted) = (settings.volume, settings.muted);
        popup(resp, "player_volume", p).show(|ui| {
            let ctx = ui.ctx().clone();
            ui.set_width(216.);
            let size = Vec2::new(ui.available_width(), row_height(ui));
            let (place, _) = ui.allocate_exact_size(size, Sense::hover());
            let y = place.center().y;
            let icon = Rect::from_center_size(Pos2::new(place.left() + 16., y), Vec2::splat(28.));
            let resp = ui.interact(icon, Id::new("player_mute"), Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                let fill = blend(p.text, p.surface, 0.08);
                squircle::paint_squircle_filled(ui.painter(), icon, 6.5, fill);
            }
            let silent = muted || volume <= 0.0;
            if silent {
                icons::volume_off(ui.painter(), icon.center(), p.text);
            } else {
                icons::volume_on(ui.painter(), icon.center(), p.text);
            }
            let hint = if silent { "Unmute" } else { "Mute" };
            if resp.on_hover_text(tr(&ctx, hint)).clicked() {
                self.player_act(Act::Mute, &ctx);
            }
            let slider = place
                .with_min_x(icon.right() + 2.)
                .with_max_x(place.right() - 42.);
            let id = "player_volume_slider";
            let (value, hovered) = volume_slider(ui, slider, id, volume, muted, p);
            if let Some(volume) = value {
                self.player_set_volume(volume);
            }
            if hovered && let Some(act) = self.player_wheel_volume(&ctx) {
                self.player_act(act, &ctx);
            }
            let percent = if muted { 0. } else { volume * 100. };
            ui.painter().text(
                Pos2::new(place.right() - 6., y),
                Align2::RIGHT_CENTER,
                format!("{percent:.0}%"),
                semibold(12.),
                p.text,
            );
        });
    }

    pub(super) fn player_speed_menu(&mut self, resp: &Response, p: Palette) {
        popup(resp, "player_speed", p).show(|ui| {
            let height = menu_height(ui.ctx());
            ui.set_max_height(height);
            ui.set_width(172.);
            egui::ScrollArea::vertical()
                .id_salt("player_speed_popup")
                .max_height(height)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    self.player_speeds(ui, p);
                });
        });
    }

    fn player_speeds(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let now = self.player.session.as_ref().map(|s| s.settings().speed);
        for speed in SPEEDS {
            let label = format!("{speed}x");
            let note = if (speed - 1.0).abs() < 0.001 {
                tr(&ctx, "Normal")
            } else {
                ""
            };
            let selected = now.is_some_and(|n| (n - speed).abs() < 0.001);
            if choice_row(ui, &label, note, selected, p) {
                self.player_act(Act::Speed(speed), &ctx);
            }
        }
    }

    pub(super) fn player_more_menu(&mut self, resp: &Response, p: Palette) {
        if resp.clicked() {
            self.player.menu = MenuPage::Main;
        }
        popup(resp, "player_more", p).show(|ui| self.player_menu(ui, false, p));
    }

    pub(super) fn player_context_menu(&mut self, resp: &Response, p: Palette) {
        if resp.secondary_clicked() {
            self.player.menu = MenuPage::Main;
        }
        egui::Popup::context_menu(resp)
            .id(popup_id("player_context"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(menu_frame(p))
            .show(|ui| {
                self.player_menu(ui, true, p);
            });
    }

    fn player_menu(&mut self, ui: &mut Ui, is_context: bool, p: Palette) {
        let ctx = ui.ctx().clone();
        let mut height = menu_height(&ctx);
        // A menu starts with the size it had before, which may have been a shorter page.
        ui.set_max_height(height);
        ui.set_width(244.);
        ui.spacing_mut().item_spacing.y = 2.;
        let page = self.player.menu;
        if page != MenuPage::Main {
            let title = match page {
                MenuPage::Tracks => "Subtitles and audio",
                MenuPage::Speed => "Speed",
                MenuPage::Chapters => "Chapters",
                MenuPage::Picture => "Picture",
                MenuPage::Tools => "Open in another tool",
                MenuPage::Main | MenuPage::Shortcuts => "Shortcuts",
            };
            if back_row(ui, tr(&ctx, title), p) {
                self.player.menu = MenuPage::Main;
            }
            divider(ui, p);
            height -= row_height(ui) + 13.;
        }
        if page == MenuPage::Tracks {
            return self.player_tracks(ui, height, p);
        }
        egui::ScrollArea::vertical()
            .id_salt(("player_menu", is_context, page as u8))
            .max_height(height)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                match page {
                    MenuPage::Main if is_context => self.player_video_menu(ui, p),
                    MenuPage::Main => self.player_main_menu(ui, p),
                    MenuPage::Speed => self.player_speeds(ui, p),
                    MenuPage::Chapters => self.player_chapters(ui, p),
                    MenuPage::Picture => self.player_picture_menu(ui, p),
                    MenuPage::Tools => self.player_tools(ui, p),
                    MenuPage::Shortcuts => shortcut_rows(ui, p),
                    MenuPage::Tracks => {}
                }
            });
    }

    fn player_video_menu(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let Some(session) = &self.player.session else {
            return;
        };
        let works = !matches!(session.state, State::Failed(_));
        let ended = session.state == State::Ended;
        let playing = session.is_playing();
        let speed = session.settings().speed;
        let part = (session.repeat_from, session.repeat_to);
        let chapters = session
            .info
            .as_ref()
            .is_some_and(|i| !i.chapters.is_empty());
        let has_picture = session.frame.is_some() && !session.is_music();
        let path = session.path.clone();
        let for_tools = jobs::other_tools_open(&path);
        let mut act = None;
        let mut page = None;

        let toggle_label = if ended {
            "Play again"
        } else if playing {
            "Pause"
        } else {
            "Play"
        };
        let key = End::Text(tr(&ctx, "Space"));
        if row(ui, tr(&ctx, toggle_label), key, works, p) {
            act = Some(Act::Toggle);
            ui.close();
        }
        divider(ui, p);

        let reveal_label = if cfg!(windows) {
            "Show in File Explorer"
        } else {
            "Show in folder"
        };
        if row(ui, tr(&ctx, reveal_label), End::Nothing, true, p) {
            ui.close();
            super::super::media_pages::show_in_folder(&path);
        }
        if row(ui, tr(&ctx, "Copy file path"), End::Nothing, true, p) {
            ctx.copy_text(path.to_string_lossy().into_owned());
            ui.close();
            self.player_say(tr(&ctx, "Path copied").to_owned(), &ctx);
        }
        if row(ui, tr(&ctx, "Save picture"), End::Text("S"), has_picture, p) {
            act = Some(Act::SavePicture);
            ui.close();
        }
        divider(ui, p);

        if row(ui, tr(&ctx, "Subtitles and audio"), End::Page(""), true, p) {
            page = Some(MenuPage::Tracks);
        }
        let speed_text = format!("{speed}x");
        if row(ui, tr(&ctx, "Speed"), End::Page(&speed_text), true, p) {
            page = Some(MenuPage::Speed);
        }
        if chapters && row(ui, tr(&ctx, "Chapters"), End::Page(""), true, p) {
            page = Some(MenuPage::Chapters);
        }
        if row(ui, tr(&ctx, "Picture"), End::Page(""), has_picture, p) {
            page = Some(MenuPage::Picture);
        }
        act = repeat_rows(ui, part, p).or(act);
        divider(ui, p);

        let on_top = self.player.on_top[0];
        if row(ui, tr(&ctx, "Always on top"), End::Check(on_top), true, p) {
            self.player.on_top[0] = !on_top;
        }
        if for_tools && row(ui, tr(&ctx, "Open in another tool"), End::Page(""), true, p) {
            page = Some(MenuPage::Tools);
        }
        if row(ui, tr(&ctx, "Shortcuts"), End::Page(""), true, p) {
            page = Some(MenuPage::Shortcuts);
        }
        if let Some(page) = page {
            self.player.menu = page;
        }
        if let Some(act) = act {
            self.player_act(act, &ctx);
        }
    }

    fn player_main_menu(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let Some(session) = &self.player.session else {
            return;
        };
        let settings = session.settings();
        let (volume, muted, speed) = (settings.volume, settings.muted, settings.speed);
        let part = (session.repeat_from, session.repeat_to);
        let chapters = session
            .info
            .as_ref()
            .is_some_and(|i| !i.chapters.is_empty());
        let has_picture = session.frame.is_some() && !session.is_music();
        let for_tools = jobs::other_tools_open(&session.path);
        let mut act = None;
        let mut page = None;

        if self.player.is_small {
            let size = Vec2::new(ui.available_width(), row_height(ui));
            let (place, _) = ui.allocate_exact_size(size, Sense::hover());
            let at = Pos2::new(place.left() + 10., place.center().y);
            let font = FontId::proportional(13.);
            paint_truncated_text(ui.painter(), at, 100., tr(&ctx, "Volume"), font, p.text);
            let slider = place.with_min_x(place.right() - 116.);
            let id = "player_menu_volume";
            let (value, _) = volume_slider(ui, slider, id, volume, muted, p);
            if let Some(volume) = value {
                self.player_set_volume(volume);
            }
            if row(ui, tr(&ctx, "Subtitles and audio"), End::Page(""), true, p) {
                page = Some(MenuPage::Tracks);
            }
            let open = self.player.list_open;
            if row(ui, tr(&ctx, "Up next"), End::Check(open), true, p) {
                self.player.list_open = !open;
                ui.close();
            }
        }
        let speed = format!("{speed}x");
        if row(ui, tr(&ctx, "Speed"), End::Page(&speed), true, p) {
            page = Some(MenuPage::Speed);
        }
        if self.player.list.items().len() > 1 {
            if row(ui, tr(&ctx, "Next video"), End::Text("N"), true, p) {
                act = Some(Act::Next);
            }
            if row(ui, tr(&ctx, "Previous video"), End::Text("P"), true, p) {
                act = Some(Act::Previous);
            }
        }
        divider(ui, p);

        if row(ui, tr(&ctx, "Open files"), End::Nothing, true, p) {
            ui.close();
            let owner = self.native_window;
            self.player.jobs.ask(Pick::Play, owner, &ctx);
        }
        if row(ui, tr(&ctx, "Close video"), End::Nothing, true, p) {
            ui.close();
            return self.player_close(&ctx);
        }
        divider(ui, p);
        if chapters && row(ui, tr(&ctx, "Chapters"), End::Page(""), true, p) {
            page = Some(MenuPage::Chapters);
        }
        if row(ui, tr(&ctx, "Picture"), End::Page(""), has_picture, p) {
            page = Some(MenuPage::Picture);
        }
        if row(ui, tr(&ctx, "Save picture"), End::Text("S"), has_picture, p) {
            act = Some(Act::SavePicture);
            ui.close();
        }
        act = repeat_rows(ui, part, p).or(act);
        divider(ui, p);
        let on_top = self.player.on_top[0];
        if row(ui, tr(&ctx, "Always on top"), End::Check(on_top), true, p) {
            self.player.on_top[0] = !on_top;
        }
        let resume = self.player.memory.saved.resume;
        let label = tr(&ctx, "Continue where I stopped");
        if row(ui, label, End::Check(resume), true, p) {
            let saved = &mut self.player.memory.saved;
            saved.resume = !resume;
            if resume {
                saved.forget_places();
            }
            self.player_note_place();
        }
        divider(ui, p);
        let label = tr(&ctx, "Open in another tool");
        if for_tools && row(ui, label, End::Page(""), true, p) {
            page = Some(MenuPage::Tools);
        }
        if row(ui, tr(&ctx, "Shortcuts"), End::Page(""), true, p) {
            page = Some(MenuPage::Shortcuts);
        }
        if let Some(page) = page {
            self.player.menu = page;
        }
        if let Some(act) = act {
            self.player_act(act, &ctx);
        }
    }

    fn player_chapters(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let Some(session) = &mut self.player.session else {
            return;
        };
        let Some(info) = session.info.clone() else {
            return;
        };
        let now = info
            .chapters
            .iter()
            .rposition(|c| c.start <= session.at + 0.01);
        for (i, chapter) in info.chapters.iter().enumerate() {
            let title = chapter.title.as_deref().map(str::trim);
            let title = title.filter(|t| !t.is_empty());
            let number = || tr(&ctx, "Chapter {count}").replace("{count}", &(i + 1).to_string());
            let title = title.map_or_else(number, |t| i18n::display(t).into_owned());
            i18n::load_fonts_for(&ctx, &title);
            if track_row(ui, &title, &clock(chapter.start), now == Some(i), p)
                && let Some(playback) = &mut session.playback
            {
                playback.seek(chapter.start);
                session.at = chapter.start;
            }
        }
    }

    fn player_picture_menu(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let now = self.player.view.shape;
        for (shape, label) in Shape::ALL {
            if choice_row(ui, tr(&ctx, label), "", now == shape, p) {
                self.player.view.shape = shape;
            }
        }
        divider(ui, p);
        let zoom = self.player.view.zoom;
        if let Some(next) = zoom_row(ui, zoom, p) {
            self.player.view.zoom_to(next);
        }
    }

    fn player_tools(&mut self, ui: &mut Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        let tools: [(&str, HomeTool, super::controls::Icon); 7] = [
            ("Trim & Join", HomeTool::TrimJoin, icons::trim_tool),
            ("Crop", HomeTool::Crop, icons::crop_tool),
            ("Change Format", HomeTool::Remux, icons::remux_tool),
            ("Compress", HomeTool::Compress, icons::compress_tool),
            ("Audio & Subtitles", HomeTool::Tracks, icons::tracks_tool),
            ("Diagnose & Fix", HomeTool::Diagnose, icons::diagnose_tool),
            ("Rename Videos", HomeTool::Rename, icons::rename_tool),
        ];
        for (label, tool, icon) in tools {
            let size = Vec2::new(ui.available_width(), row_height(ui));
            let (place, resp) = ui.allocate_exact_size(size, Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                let fill = blend(p.text, p.surface, 0.06);
                squircle::paint_squircle_filled(ui.painter(), place, 7., fill);
            }
            let y = place.center().y;
            icon(ui.painter(), Pos2::new(place.left() + 20., y), p.muted);
            let at = Pos2::new(place.left() + 38., y);
            let font = FontId::proportional(13.);
            let room = place.width() - 48.;
            paint_truncated_text(ui.painter(), at, room, tr(&ctx, label), font, p.text);
            if resp.clicked() {
                ui.close();
                self.player_open_in(tool, &ctx);
            }
        }
    }
}

fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let end: String = text.chars().take(most - 1).collect();
    format!("{end}…")
}

fn back_row(ui: &mut Ui, title: &str, p: Palette) -> bool {
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let fill = blend(p.text, p.surface, 0.06);
        squircle::paint_squircle_filled(ui.painter(), place, 7., fill);
    }
    let y = place.center().y;
    icons::chevron_left(ui.painter(), Pos2::new(place.left() + 14., y), p.muted);
    let at = Pos2::new(place.left() + 28., y);
    let room = place.width() - 38.;
    paint_truncated_text(ui.painter(), at, room, title, semibold(13.), p.text);
    resp.clicked()
}

fn shortcut_rows(ui: &mut Ui, p: Palette) {
    for (what, keys) in SHORTCUTS {
        let size = Vec2::new(ui.available_width(), 25.);
        let (place, _) = ui.allocate_exact_size(size, Sense::hover());
        let y = place.center().y;
        let font = FontId::proportional(12.);
        let keys = ui
            .painter()
            .layout_no_wrap(keys.to_owned(), semibold(12.), p.muted);
        let width = keys.size().x;
        let at = Pos2::new(place.right() - 10. - width, y - keys.size().y * 0.5);
        ui.painter().galley(at, keys, p.muted);
        let at = Pos2::new(place.left() + 10., y);
        let room = place.width() - 32. - width;
        paint_truncated_text(ui.painter(), at, room, tr(ui.ctx(), what), font, p.text);
    }
}

/// "Timing" with a step back, the value and a step forward. Returns how far to move it: 0 puts it
/// back to nothing.
fn timing_row(ui: &mut Ui, audio: bool, delay: f64, p: Palette) -> Option<f64> {
    let ctx = ui.ctx().clone();
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, _) = ui.allocate_exact_size(size, Sense::hover());
    let y = place.center().y;
    let at = Pos2::new(place.left() + 10., y);
    let font = FontId::proportional(13.);
    paint_truncated_text(ui.painter(), at, 110., tr(&ctx, "Timing"), font, p.text);
    let mut moved = None;
    let plus = Rect::from_center_size(Pos2::new(place.right() - 16., y), Vec2::splat(24.));
    let value = Rect::from_center_size(Pos2::new(plus.left() - 28., y), Vec2::new(54., 24.));
    let minus = Rect::from_center_size(Pos2::new(value.left() - 14., y), Vec2::splat(24.));
    for (at, by) in [(minus, -0.1), (plus, 0.1)] {
        let id = Id::new(("player_timing", audio, by > 0.));
        let resp = ui.interact(at, id, Sense::click());
        if resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            let fill = blend(p.text, p.surface, 0.1);
            squircle::paint_squircle_filled(ui.painter(), at, 7., fill);
        }
        let ink = if resp.hovered() { p.text } else { p.muted };
        let half = Vec2::new(4., 0.);
        let line = Stroke::new(1.5_f32, ink);
        ui.painter()
            .line_segment([at.center() - half, at.center() + half], line);
        if by > 0. {
            let half = Vec2::new(0., 4.);
            ui.painter()
                .line_segment([at.center() - half, at.center() + half], line);
        }
        if resp.clicked() {
            moved = Some(by);
        }
    }
    let changed = delay.abs() > 0.05;
    let id = Id::new(("player_timing_value", audio));
    let resp = ui.interact(value, id, click_if(changed));
    if changed && resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let text = tr(&ctx, "{count} s").replace("{count}", &timing(delay));
    let ink = if changed { p.accent_ink } else { p.text };
    ui.painter().text(
        value.center(),
        Align2::CENTER_CENTER,
        text,
        semibold(12.5),
        ink,
    );
    if resp.clicked() {
        moved = Some(0.0);
    }
    moved
}

/// "Zoom" stepper matching `timing_row`. Clicking the percentage resets back to 100%.
fn zoom_row(ui: &mut Ui, zoom: f32, p: Palette) -> Option<f32> {
    let ctx = ui.ctx().clone();
    let size = Vec2::new(ui.available_width(), row_height(ui));
    let (place, _) = ui.allocate_exact_size(size, Sense::hover());
    let y = place.center().y;
    let at = Pos2::new(place.left() + 10., y);
    paint_truncated_text(
        ui.painter(),
        at,
        100.,
        tr(&ctx, "Zoom"),
        FontId::proportional(13.),
        p.text,
    );
    let plus = Rect::from_center_size(Pos2::new(place.right() - 16., y), Vec2::splat(24.));
    let value = Rect::from_center_size(Pos2::new(plus.left() - 28., y), Vec2::new(54., 24.));
    let minus = Rect::from_center_size(Pos2::new(value.left() - 14., y), Vec2::splat(24.));
    let prev = ZOOMS.iter().rev().copied().find(|z| *z < zoom - 0.01);
    let next = ZOOMS.iter().copied().find(|z| *z > zoom + 0.01);
    let mut picked = None;
    for (at, target, is_plus) in [(minus, prev, false), (plus, next, true)] {
        let enabled = target.is_some();
        let id = Id::new(("player_zoom_step", is_plus));
        let resp = ui.interact(at, id, click_if(enabled));
        if enabled && resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            let fill = blend(p.text, p.surface, 0.1);
            squircle::paint_squircle_filled(ui.painter(), at, 7., fill);
        }
        let ink = if !enabled {
            p.muted.gamma_multiply(0.45)
        } else if resp.hovered() {
            p.text
        } else {
            p.muted
        };
        let half = Vec2::new(4., 0.);
        let line = Stroke::new(1.5_f32, ink);
        ui.painter()
            .line_segment([at.center() - half, at.center() + half], line);
        if is_plus {
            let half = Vec2::new(0., 4.);
            ui.painter()
                .line_segment([at.center() - half, at.center() + half], line);
        }
        if resp.clicked() {
            picked = target;
        }
    }
    let changed = (zoom - 1.0).abs() > 0.01;
    let resp = ui.interact(value, Id::new("player_zoom_value"), click_if(changed));
    if changed && resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let text = format!("{:.0}%", zoom * 100.);
    ui.painter().text(
        value.center(),
        Align2::CENTER_CENTER,
        text,
        semibold(12.5),
        p.text,
    );
    if resp.clicked() {
        picked = Some(1.0);
    }
    picked
}
