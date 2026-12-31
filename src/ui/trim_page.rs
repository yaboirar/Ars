//! Trim & Join workspace: aspect-fitted preview with hardware-synced playback, unified
//! filmstrip scrubber, labeled 3-column settings deck, and reorderable Join clip list.
use super::compress_page::segmented_row_sized;
use super::media_pages::*;
use super::media_parts::*;
use super::media_views::*;
use super::timeline::{Film, scroll_timeline, time_ruler, timeline_scroll_bar};
use super::*;
use crate::i18n::tr_message;
use crate::media::{
    MediaProbe, StreamKind, format_bytes,
    trim::{self, CutAccuracy, CutMode},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimDrag {
    Start,
    End,
    Playhead,
}

/// Resolves whether a pointer press/hover on the timeline targets the Start handle,
/// End handle, or Playhead. Clicks in the ruler above the filmstrip always target Playhead.
fn pick_trim_drag_target(pos: Pos2, strip: Rect, sx: f32, ex: f32, grab_px: f32) -> TrimDrag {
    if pos.y < strip.top() - 4.0 {
        return TrimDrag::Playhead;
    }
    let ds = (pos.x - sx).abs();
    let de = (pos.x - ex).abs();
    if ds <= grab_px && de <= grab_px {
        if pos.x < sx {
            TrimDrag::Start
        } else if pos.x > ex {
            TrimDrag::End
        } else if ds <= de {
            TrimDrag::Start
        } else {
            TrimDrag::End
        }
    } else if ds <= grab_px {
        TrimDrag::Start
    } else if de <= grab_px {
        TrimDrag::End
    } else {
        TrimDrag::Playhead
    }
}

impl App {
    pub(super) fn trim_join_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let compact = is_compact_ui(&ctx);
        let busy = self.media.is_busy();
        let allow_thumb = self.smoke.is_none();
        let count = self.media.trim_items.len();
        let sel = self
            .media
            .trim_selected
            .filter(|&i| i < self.media.trim_items.len());

        let mut ev = ListEvents::default();
        self.trim_subbar(ui, count, busy, &mut ev, p);
        self.list_events(ui, HomeTool::TrimJoin, &ev, allow_thumb);

        if self.media.trim_items.is_empty() {
            self.media.stop_trim_playback();
            ui.add_space(if compact { 8. } else { 12. });
            let drop_r = ui.available_rect_before_wrap();
            squircle::paint_squircle(
                ui.painter(),
                drop_r,
                12.0,
                Color32::TRANSPARENT,
                Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
            );
            let resp = ui.interact(
                drop_r,
                Id::new(("trim", "empty_drop")),
                if busy { Sense::hover() } else { Sense::click() },
            );
            let hov = !busy && resp.hovered();
            if hov {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                squircle::paint_squircle_filled(
                    ui.painter(),
                    drop_r.shrink(1.0),
                    11.0,
                    blend(p.text, p.bg, 0.03),
                );
            }
            let c = drop_r.center();
            icons::trim_tool(
                ui.painter(),
                Pos2::new(c.x, c.y - 20.),
                if hov { p.accent_ink } else { p.muted },
            );
            ui.painter().text(
                Pos2::new(c.x, c.y + 6.),
                Align2::CENTER_CENTER,
                tr(&ctx, "Drop video files here"),
                semibold(13.5),
                p.text,
            );
            ui.painter().text(
                Pos2::new(c.x, c.y + 24.),
                Align2::CENTER_CENTER,
                tr(&ctx, "or click to browse"),
                FontId::proportional(12.),
                p.muted,
            );
            if !busy && resp.clicked() {
                let picked = rfd::FileDialog::new().pick_files().unwrap_or_default();
                if !picked.is_empty() {
                    self.load_files_for_trim(picked, &ctx);
                }
            }
            if let Some((text, color)) = self.bar_note(&ctx, HomeTool::TrimJoin, p) {
                ui.painter().text(
                    Pos2::new(c.x, drop_r.bottom() - 20.),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(12.),
                    color,
                );
            }
            return;
        }

        if self.media.trim_join_tab {
            self.media.stop_trim_playback();
            self.join_workspace_ui(ui, busy, allow_thumb, p);
        } else {
            self.trim_workspace_ui(ui, sel.unwrap_or(0), busy, allow_thumb, p);
        }
    }

    /// Top subbar matching Rename Videos (`Trim` | `Join` on left; `+ Files` `+ Folder` `Clear` on right).
    fn trim_subbar(
        &mut self,
        ui: &mut Ui,
        count: usize,
        busy: bool,
        ev: &mut ListEvents,
        p: Palette,
    ) {
        let ctx = ui.ctx().clone();
        let compact = is_compact_ui(&ctx);
        let h = if compact { 26. } else { 30. };
        let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
        let hy = bar.bottom() - 0.5;
        ui.painter().line_segment(
            [Pos2::new(bar.left(), hy), Pos2::new(bar.right(), hy)],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
        );

        let mut tabs_right = bar.left();
        let tab_font = semibold(13.);
        for (label, target) in [("Trim", false), ("Join", true)] {
            let active = self.media.trim_join_tab == target;
            let text = tr(&ctx, label);
            let tw = ui
                .painter()
                .layout_no_wrap(text.to_owned(), tab_font.clone(), p.text)
                .size()
                .x;
            let r = Rect::from_min_size(Pos2::new(tabs_right, bar.top()), Vec2::new(tw, h));
            let resp = ui.interact(r, Id::new(("trim_tab", target)), Sense::click());
            let hov = resp.hovered();
            if hov {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ui.painter().text(
                Pos2::new(r.left(), r.center().y - 1.),
                Align2::LEFT_CENTER,
                text,
                tab_font.clone(),
                if active || hov { p.text } else { p.muted },
            );
            if active {
                ui.painter().rect_filled(
                    Rect::from_min_max(
                        Pos2::new(r.left(), r.bottom() - 2.0),
                        Pos2::new(r.right(), r.bottom()),
                    ),
                    1.0,
                    p.accent_control,
                );
            }
            if resp.clicked() && self.media.trim_join_tab != target {
                self.media.trim_join_tab = target;
                self.media.stop_trim_playback();
                self.media.forget_finished(HomeTool::TrimJoin);
            }
            tabs_right = r.right() + 18.;
        }

        let mut actions_left = bar.right();
        let mut add_action = |id: &str, label: &str| -> bool {
            let text = tr(&ctx, label);
            let font = semibold(12.5);
            let g = ui
                .painter()
                .layout_no_wrap(text.to_owned(), font.clone(), p.muted);
            let bw = g.size().x + 14.;
            if actions_left - bw < tabs_right {
                return false;
            }
            let bh = if compact { 22. } else { 24. };
            let r = Rect::from_min_size(
                Pos2::new(actions_left - bw, bar.center().y - bh * 0.5 - 1.),
                Vec2::new(bw, bh),
            );
            actions_left = r.left() - 2.;
            let resp = ui.interact(
                r,
                Id::new(("trim_hdr", id)),
                if busy { Sense::hover() } else { Sense::click() },
            );
            let hov = !busy && resp.hovered();
            if hov {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                squircle::paint_squircle_filled(ui.painter(), r, 6.0, blend(p.text, p.bg, 0.06));
            }
            let col = if busy {
                p.muted.gamma_multiply(0.45)
            } else if hov {
                p.text
            } else {
                p.muted
            };
            ui.painter()
                .text(r.center(), Align2::CENTER_CENTER, text, font, col);
            !busy && resp.clicked()
        };
        if count > 0 {
            ev.clear = add_action("clear", "Clear");
        }
        ev.pick_folder = add_action("folder", "+ Folder");
        ev.pick_files = add_action("files", "+ Files");
    }

    fn trim_workspace_ui(
        &mut self,
        ui: &mut Ui,
        idx: usize,
        busy: bool,
        allow_thumb: bool,
        p: Palette,
    ) {
        ui.spacing_mut().item_spacing.y = 0.;
        let ctx = ui.ctx().clone();
        let total_clips = self.media.trim_items.len();
        let (path, duration, probe_error, has_audio, video_ar) = {
            let item = &self.media.trim_items[idx];
            let pr = item.probe.as_ref();
            let v = pr.and_then(|p| {
                p.streams
                    .iter()
                    .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic)
            });
            let ar = match (v.and_then(|s| s.width), v.and_then(|s| s.height)) {
                (Some(w), Some(h)) if w > 0 && h > 0 => w as f32 / h as f32,
                _ => 16.0 / 9.0,
            };
            (
                item.now().to_path_buf(),
                pr.and_then(|pr| pr.duration_secs),
                item.probe_error.clone(),
                pr.is_some_and(|p| p.streams.iter().any(|s| s.kind == StreamKind::Audio)),
                ar,
            )
        };
        if let Some(err) = probe_error {
            ui.add_space(16.);
            accent_note(ui, p.danger, None, &tr_message(&ctx, &err), p);
            return;
        }
        let Some(dur) = duration.filter(|d| d.is_finite() && *d > 0.2) else {
            ui.add_space(16.);
            small_note(
                ui,
                tr(
                    &ctx,
                    if self.media.trim_probing {
                        "Checking…"
                    } else {
                        "Video duration is unknown."
                    },
                ),
                p,
            );
            return;
        };

        self.media
            .request_timeline_frames(&path, dur, allow_thumb, &ctx);
        if allow_thumb
            && self.media.trim_player.is_none()
            && self
                .media
                .scrub_frame
                .as_ref()
                .is_none_or(|(sp, ..)| sp != &path)
            && self.media.scrub_pending.is_none()
            && self.media.ffmpeg_paths.is_some()
        {
            let init_id = Id::new(("trim_init_scrub", &path));
            let asked = ctx.data(|d| d.get_temp::<bool>(init_id)).unwrap_or(false);
            if !asked {
                ctx.data_mut(|d| d.insert_temp(init_id, true));
                self.media.request_scrub_frame(
                    &path,
                    self.media.trim_playhead_secs,
                    true,
                    true,
                    &ctx,
                );
            }
        }

        // Keyboard shortcuts when neither timestamp field has focus.
        let editing_text = ctx.memory(|m| {
            m.has_focus(Id::new("trim_start_input")) || m.has_focus(Id::new("trim_end_input"))
        });
        if !busy && !editing_text {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::Space)) {
                self.toggle_trim_playback(idx, dur, allow_thumb, &ctx);
            }
            let nudge = if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, egui::Key::ArrowLeft))
            {
                Some(-5.0)
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, egui::Key::ArrowRight)) {
                Some(5.0)
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::ArrowLeft)) {
                Some(-0.5)
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::ArrowRight)) {
                Some(0.5)
            } else {
                None
            };
            if let Some(dt) = nudge {
                self.media.stop_trim_playback();
                let next = (self.media.trim_playhead_secs + dt).clamp(0.0, dur);
                self.media.trim_playhead_secs = next;
                self.media.trim_view.reveal(next, dur);
                self.media
                    .request_scrub_frame(&path, next, true, allow_thumb, &ctx);
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::I)) {
                self.set_trim_start(idx, self.media.trim_playhead_secs, dur);
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::O)) {
                self.set_trim_end(idx, self.media.trim_playhead_secs, dur);
            }
        }

        let (start_s, end_s) = {
            let item = &self.media.trim_items[idx];
            (
                item.start_secs.clamp(0.0, dur),
                item.end_secs.clamp(0.0, dur),
            )
        };
        let playhead = self.media.trim_playhead_secs.clamp(0.0, dur);
        let is_playing = self.media.trim_is_playing();
        let trimmed = start_s > 0.05 || end_s < dur - 0.05;

        let avail_w = ui.available_width();
        let avail_h = ui.available_height().max(220.);
        let short = avail_h < 380.;

        let top_gap = if short { 6. } else { 12. };
        let gap_video = if short { 8. } else { 14. };
        let ctrl_row_h = if short { 26. } else { 28. };
        let gap_ctrl = if short { 4. } else { 7. };
        let ruler_h = if short { 14. } else { 16. };
        let strip_h = if short { 40. } else { 54. };
        let gap_footer_top = if short { 10. } else { 14. };
        let div_h = 1.0_f32;
        let gap_footer_in = if short { 8. } else { 10. };
        let stack_footer = avail_w < 380.;
        let footer_h = if short { 32. } else { 36. };
        let footer_total_h = if stack_footer {
            28. + 6. + 30.
        } else {
            footer_h
        };
        // Errors and notes share the bottom bar when they fit, and get their own line when not.
        let finished_here = self
            .media
            .finished
            .as_ref()
            .is_some_and(|f| f.tool == HomeTool::TrimJoin);
        let message = self.trim_message(&ctx, idx, finished_here, p);
        let message_below = message.as_ref().is_some_and(|(text, _)| {
            if stack_footer {
                return true;
            }
            let font = FontId::proportional(12.);
            let text_w = ui
                .painter()
                .layout_no_wrap(text.clone(), font, p.text)
                .size()
                .x;
            text_w > avail_w - 450.
        });
        let message_h = if message_below { 18. } else { 0. };
        let fixed_h = top_gap
            + message_h
            + gap_video
            + ctrl_row_h
            + gap_ctrl
            + ruler_h
            + strip_h
            + gap_footer_top
            + div_h
            + gap_footer_in
            + footer_total_h;
        let stage_h = (avail_h - fixed_h).max(80.);

        ui.add_space(top_gap);

        // 1. Aspect-fitted video frame (no outer box, no floating overlays on picture).
        let (stage_slot, _) = ui.allocate_exact_size(Vec2::new(avail_w, stage_h), Sense::hover());
        let slot_ar = avail_w / stage_h.max(1.0);
        let vid_sz = if video_ar > slot_ar {
            Vec2::new(avail_w, (avail_w / video_ar).round())
        } else {
            Vec2::new((stage_h * video_ar).round(), stage_h)
        };
        let vid_rect = Rect::from_center_size(stage_slot.center(), vid_sz);
        let vid_resp = ui.interact(
            vid_rect,
            Id::new("trim_video_canvas"),
            if busy { Sense::hover() } else { Sense::click() },
        );
        ui.painter()
            .rect_filled(vid_rect, 8.0, Color32::from_rgb(0x0E, 0x0E, 0x10));
        if let Some(handle) = self.media.current_trim_preview(&path, dur) {
            egui::Image::from_texture((handle.id(), handle.size_vec2()))
                .corner_radius(8.0)
                .paint_at(ui, vid_rect);
        } else {
            icons::play(
                ui.painter(),
                vid_rect.center(),
                Color32::from_white_alpha(64),
            );
        }
        ui.painter().rect_stroke(
            vid_rect,
            8.0,
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );
        if !busy && vid_resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !busy && vid_resp.clicked() {
            self.toggle_trim_playback(idx, dur, allow_thumb, &ctx);
        }

        ui.add_space(gap_video);

        // 2. Transport bar: [Play] [Mute] 0:20.5 / 1:00.1 on left; real pill buttons on right.
        let (ctrl_bar, _) = ui.allocate_exact_size(Vec2::new(avail_w, ctrl_row_h), Sense::hover());
        let left = ctrl_bar.left();
        let right = ctrl_bar.right();
        let cy = ctrl_bar.center().y;

        let play_btn_r = Rect::from_min_size(Pos2::new(left, cy - 13.), Vec2::splat(26.));
        let play_resp = ui
            .interact(
                play_btn_r,
                Id::new("trim_play_btn"),
                if busy { Sense::hover() } else { Sense::click() },
            )
            .on_hover_text(tr(
                &ctx,
                if is_playing {
                    "Pause (Space)"
                } else {
                    "Play (Space)"
                },
            ));
        let play_hov = !busy && play_resp.hovered();
        if play_hov {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        squircle::paint_squircle(
            ui.painter(),
            play_btn_r,
            6.5,
            if play_hov {
                blend(p.text, p.surface, 0.08)
            } else {
                p.surface
            },
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.65)),
        );
        let play_ink = if busy {
            p.muted.gamma_multiply(0.4)
        } else {
            p.text
        };
        if is_playing {
            icons::pause(ui.painter(), play_btn_r.center(), play_ink);
        } else {
            icons::play(ui.painter(), play_btn_r.center(), play_ink);
        }
        if !busy && play_resp.clicked() {
            self.toggle_trim_playback(idx, dur, allow_thumb, &ctx);
        }

        let mute_btn_r = Rect::from_min_size(
            Pos2::new(play_btn_r.right() + 6., cy - 13.),
            Vec2::splat(26.),
        );
        let mute_en = has_audio && !busy;
        let muted = self.media.trim_muted;
        let mute_resp = ui
            .interact(
                mute_btn_r,
                Id::new("trim_mute_btn"),
                if mute_en {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            )
            .on_hover_text(tr(&ctx, if muted { "Unmute" } else { "Mute" }));
        let mute_hov = mute_en && mute_resp.hovered();
        if mute_hov {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        squircle::paint_squircle(
            ui.painter(),
            mute_btn_r,
            6.5,
            if mute_hov {
                blend(p.text, p.surface, 0.08)
            } else {
                p.surface
            },
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.65)),
        );
        let mute_ink = if !mute_en {
            p.muted.gamma_multiply(0.35)
        } else if mute_hov {
            p.text
        } else {
            p.muted
        };
        if muted || !has_audio {
            icons::volume_off(ui.painter(), mute_btn_r.center(), mute_ink);
        } else {
            icons::volume_on(ui.painter(), mute_btn_r.center(), mute_ink);
        }
        if mute_en && mute_resp.clicked() {
            self.media.trim_muted = !self.media.trim_muted;
            if is_playing {
                let at = self.media.trim_playhead_secs;
                let stop_at =
                    (self.media.trim_mode == CutMode::Keep && at < end_s - 0.15).then_some(end_s);
                self.media.start_trim_playback(idx, at, stop_at, &ctx);
            }
        }

        let cur_g =
            ui.painter()
                .layout_no_wrap(trim::format_timestamp(playhead), semibold(12.5), p.text);
        let tot_g = ui.painter().layout_no_wrap(
            format!(" / {}", trim::format_timestamp(dur)),
            FontId::proportional(12.5),
            p.muted,
        );
        let tx = mute_btn_r.right() + 10.;
        ui.painter().galley(
            Pos2::new(tx, cy - cur_g.size().y * 0.5),
            cur_g.clone(),
            p.text,
        );
        let box_w = if avail_w < 300. {
            60.
        } else if avail_w < 560. {
            64.
        } else {
            74.
        };
        let dash_w = if avail_w < 300. { 10.0_f32 } else { 13.0_f32 };
        let reset_w = if trimmed && !busy {
            let text = tr(&ctx, "Reset").to_owned();
            let galley = ui.painter().layout_no_wrap(text, semibold(12.5), p.muted);
            galley.size().x + 8.
        } else {
            0.
        };
        // In a small window the whole length makes way for the button that resets the cut.
        let mut left_cluster_end = tx + cur_g.size().x + 12.;
        let with_total = left_cluster_end + tot_g.size().x;
        if with_total + reset_w + 10. + box_w * 2. + dash_w <= right {
            ui.painter().galley(
                Pos2::new(tx + cur_g.size().x, cy - tot_g.size().y * 0.5),
                tot_g,
                p.muted,
            );
            left_cluster_end = with_total;
        }

        // Right side of timeline bar: selection controls coupled directly to the timeline
        // ([Keep part | Cut out] + [Start] – [End] + optional Reset).
        let mut rx = right;
        let box_h = 26.0_f32;
        let has_time_err = self.media.trim_time_error.is_some();
        let box_border = if has_time_err {
            p.danger
        } else {
            p.line.gamma_multiply(0.75)
        };
        if rx - (box_w * 2. + dash_w) >= left_cluster_end {
            let end_box_r = Rect::from_min_size(
                Pos2::new(rx - box_w, cy - box_h * 0.5),
                Vec2::new(box_w, box_h),
            );
            let dash_r = Rect::from_min_size(
                Pos2::new(end_box_r.left() - dash_w, cy - box_h * 0.5),
                Vec2::new(dash_w, box_h),
            );
            let start_box_r = Rect::from_min_size(
                Pos2::new(dash_r.left() - box_w, cy - box_h * 0.5),
                Vec2::new(box_w, box_h),
            );
            rx = start_box_r.left() - 10.;

            ui.painter().text(
                dash_r.center(),
                Align2::CENTER_CENTER,
                "–",
                FontId::proportional(12.),
                p.muted,
            );
            let mut changed = false;
            for (place, id, text) in [
                (
                    start_box_r,
                    "trim_start_input",
                    &mut self.media.trim_start_text,
                ),
                (end_box_r, "trim_end_input", &mut self.media.trim_end_text),
            ] {
                let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(place));
                let r = squircle::squircle_text_box(
                    &mut c_ui,
                    6.0,
                    p.input,
                    box_border,
                    p.accent_ink,
                    box_h,
                    Some(box_w),
                    |ui| {
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(text)
                                .id(Id::new(id))
                                .desired_width(box_w - 6.)
                                .frame(false)
                                .horizontal_align(egui::Align::Center)
                                .vertical_align(egui::Align::Center)
                                .font(FontId::proportional(if avail_w < 300. { 11. } else { 12. })),
                        )
                    },
                );
                changed |= r.changed();
            }
            if changed {
                self.media.apply_trim_text_inputs(idx, dur);
            }
        }

        let mode_w = if avail_w < 560. { 132. } else { 154. };
        let mode_in_header = rx - mode_w >= left_cluster_end;
        if mode_in_header {
            let mode_r = Rect::from_min_size(
                Pos2::new(rx - mode_w, cy - box_h * 0.5),
                Vec2::new(mode_w, box_h),
            );
            rx = mode_r.left() - 10.;
            let modes = [(CutMode::Keep, "Keep part"), (CutMode::CutOut, "Cut out")];
            let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(mode_r));
            if let Some(next) = segmented_row_sized(
                &mut c_ui,
                "trim_mode",
                &modes,
                &self.media.trim_mode,
                !busy,
                mode_w,
                box_h,
                p,
            ) && next != self.media.trim_mode
            {
                self.media.trim_mode = next;
                self.media.forget_finished(HomeTool::TrimJoin);
            }
        }

        if reset_w > 0. && rx - reset_w >= left_cluster_end {
            let (clicked, r_link) = text_link(
                ui,
                Id::new("trim_reset_link"),
                Pos2::new(rx, cy),
                tr(&ctx, "Reset"),
                false,
                true,
                p,
            );
            rx = r_link.left() - 8.;
            if clicked {
                let item = &mut self.media.trim_items[idx];
                item.start_secs = 0.0;
                item.end_secs = dur;
                self.media.trim_start_text = trim::format_timestamp(0.0);
                self.media.trim_end_text = trim::format_timestamp(dur);
                self.media.trim_time_error = None;
                self.media.forget_finished(HomeTool::TrimJoin);
            }
        }
        if total_clips > 1 {
            let mut next_clip = None;
            Self::paint_clip_stepper(
                ui,
                &mut rx,
                cy,
                box_h,
                left_cluster_end,
                idx,
                total_clips,
                !busy,
                &mut next_clip,
                p,
            );
            if let Some(ni) = next_clip {
                self.media.trim_selected = Some(ni);
                self.media.sync_trim_inputs_for_selected();
                if let Some(item) = self.media.trim_items.get(ni) {
                    let np = item.now().to_path_buf();
                    let ts = item.start_secs;
                    self.media
                        .request_scrub_frame(&np, ts, true, allow_thumb, &ctx);
                }
                return;
            }
        }

        ui.add_space(gap_ctrl);

        // 3. Ruler + filmstrip (inset by 5px so 10px outer handles align flush with left..right).
        let handle_half = 5.0_f32;
        let track_l = left + handle_half;
        let track_r = right - handle_half;
        let track_w = (track_r - track_l).max(80.);

        let (ruler, _) = ui.allocate_exact_size(Vec2::new(avail_w, ruler_h), Sense::hover());
        let (strip_outer, _) = ui.allocate_exact_size(Vec2::new(avail_w, strip_h), Sense::hover());
        let strip = Rect::from_min_max(
            Pos2::new(track_l, strip_outer.top()),
            Pos2::new(track_r, strip_outer.bottom()),
        );
        let view = &mut self.media.trim_view;
        scroll_timeline(ui, ruler.union(strip_outer), strip, dur, view);
        self.follow_playhead(playhead, is_playing, idx, dur, &ctx);
        let view = self.media.trim_view;
        time_ruler(ui, ruler, (track_l, track_w), view, dur, p);
        let view = &mut self.media.trim_view;
        timeline_scroll_bar(ui, "trim_view_bar", strip, dur, view, p);
        self.paint_timeline_strip(
            ui,
            idx,
            &path,
            strip,
            ruler,
            dur,
            start_s,
            end_s,
            playhead,
            !busy,
            allow_thumb,
            p,
        );

        let (start_now, end_now) = {
            let item = &self.media.trim_items[idx];
            (
                item.start_secs.clamp(0.0, dur),
                item.end_secs.clamp(0.0, dur),
            )
        };
        let trimmed_now = start_now > 0.05 || end_now < dur - 0.05;
        let out_len = self.media.trim_items[idx]
            .output_duration_secs
            .filter(|_| finished_here)
            .unwrap_or_else(|| match self.media.trim_mode {
                CutMode::Keep => (end_now - start_now).max(0.0),
                CutMode::CutOut => (start_now + (dur - end_now)).max(0.0),
            });

        ui.add_space(gap_footer_top);
        if let Some((text, color)) = message.as_ref().filter(|_| message_below) {
            let (line, _) = ui.allocate_exact_size(Vec2::new(avail_w, message_h), Sense::hover());
            paint_truncated_text(
                ui.painter(),
                Pos2::new(line.left(), line.center().y - 2.),
                avail_w,
                text,
                FontId::proportional(12.),
                *color,
            );
        }

        // 4. Subordinate single-row export bar below a subtle hairline (encoding precision + output + CTA).
        let (div, _) = ui.allocate_exact_size(Vec2::new(avail_w, div_h), Sense::hover());
        ui.painter().line_segment(
            [
                Pos2::new(div.left(), div.center().y.round() + 0.5),
                Pos2::new(div.right(), div.center().y.round() + 0.5),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.4)),
        );
        ui.add_space(gap_footer_in);

        let active_prog = self.media.trim_items[idx].progress;

        if stack_footer {
            // Narrow panel layout (<380px): clean 2-row footer so controls never collide with Trim.
            let seg_h = 28.0_f32;
            let (seg_row, _) = ui.allocate_exact_size(Vec2::new(avail_w, seg_h), Sense::hover());
            let gap = 6.0_f32;
            let mode_w = ((avail_w - gap) * 0.56).round().max(90.);
            let acc_w = (avail_w - gap - mode_w).max(76.);
            let modes = [(CutMode::Keep, "Keep part"), (CutMode::CutOut, "Cut out")];
            {
                let m_r = Rect::from_min_size(seg_row.min, Vec2::new(mode_w, seg_h));
                let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(m_r));
                if let Some(next) = segmented_row_sized(
                    &mut c_ui,
                    "trim_mode",
                    &modes,
                    &self.media.trim_mode,
                    !busy,
                    mode_w,
                    seg_h,
                    p,
                ) && next != self.media.trim_mode
                {
                    self.media.trim_mode = next;
                    self.media.forget_finished(HomeTool::TrimJoin);
                }
            }
            let acc_r = Rect::from_min_size(
                Pos2::new(seg_row.left() + mode_w + gap, seg_row.top()),
                Vec2::new(acc_w, seg_h),
            );
            let accs = [(CutAccuracy::Fast, "Fast"), (CutAccuracy::Exact, "Exact")];
            {
                let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(acc_r));
                if let Some(next) = segmented_row_sized(
                    &mut c_ui,
                    "trim_acc",
                    &accs,
                    &self.media.trim_accuracy,
                    !busy,
                    acc_w,
                    seg_h,
                    p,
                ) {
                    self.media.trim_accuracy = next;
                }
            }
            let acc_short = match self.media.trim_accuracy {
                CutAccuracy::Fast => tr(&ctx, "Lossless, snaps to keyframe"),
                CutAccuracy::Exact => tr(&ctx, "Exact frame, re-encodes"),
            };
            ui.interact(acc_r, Id::new("trim_acc_tip"), Sense::hover())
                .on_hover_text(acc_short);

            self.media.trim_replace = false;
            ui.add_space(6.);
            let cta_h = 30.0_f32;
            let (cta_row, _) = ui.allocate_exact_size(Vec2::new(avail_w, cta_h), Sense::hover());
            if self.media.trim_running {
                let stop_w = 88.0_f32.min(avail_w * 0.4);
                let stop_r = Rect::from_min_size(
                    Pos2::new(cta_row.right() - stop_w, cta_row.top()),
                    Vec2::new(stop_w, cta_h),
                );
                self.trim_running_bar(
                    ui,
                    cta_row,
                    stop_r,
                    tr(&ctx, "Trimming…"),
                    active_prog.unwrap_or(0.0),
                    p,
                );
                return;
            }
            if !self.trim_folder_button(ui, cta_row, p) {
                let can_run =
                    !busy && self.media.trim_item_ready(idx) && self.media.ffmpeg_paths.is_some();
                let label = match self.media.trim_mode {
                    CutMode::Keep => tr(&ctx, "Trim"),
                    CutMode::CutOut => tr(&ctx, "Cut out"),
                };
                let mut place = ui.new_child(egui::UiBuilder::new().max_rect(cta_row));
                if primary_button(&mut place, label, cta_row.size(), p, can_run).clicked()
                    && can_run
                {
                    self.start_trim_job(idx, &ctx);
                }
            }
            return;
        }

        let (bar_row, _) = ui.allocate_exact_size(Vec2::new(avail_w, footer_h), Sense::hover());
        let btn_w = if avail_w < 430. {
            96.
        } else if avail_w < 580. {
            104.
        } else {
            132.
        };
        let btn_r = Rect::from_min_size(
            Pos2::new(bar_row.right() - btn_w, bar_row.top()),
            Vec2::new(btn_w, footer_h),
        );

        if self.media.trim_running {
            self.trim_running_bar(
                ui,
                bar_row,
                btn_r,
                tr(&ctx, "Trimming…"),
                active_prog.unwrap_or(0.0),
                p,
            );
            return;
        }

        let seg_h = if short { 28. } else { 30. };
        let seg_y = bar_row.center().y - seg_h * 0.5;
        let mut lx = bar_row.left();
        let acc_w = if avail_w < 430. {
            100.
        } else if avail_w < 680. {
            112.
        } else {
            126.
        };
        if !mode_in_header {
            // Long words need all the room there is, while never colliding with acc_r or btn_r.
            let max_mode = (btn_r.left() - 12. - acc_w - 8. - lx).max(110.);
            let mode_w = max_mode.min(190.);
            let m_r = Rect::from_min_size(Pos2::new(lx, seg_y), Vec2::new(mode_w, seg_h));
            let modes = [(CutMode::Keep, "Keep part"), (CutMode::CutOut, "Cut out")];
            let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(m_r));
            if let Some(next) = segmented_row_sized(
                &mut c_ui,
                "trim_mode",
                &modes,
                &self.media.trim_mode,
                !busy,
                mode_w,
                seg_h,
                p,
            ) && next != self.media.trim_mode
            {
                self.media.trim_mode = next;
                self.media.forget_finished(HomeTool::TrimJoin);
            }
            lx += mode_w + 8.;
        }

        let acc_r = Rect::from_min_size(Pos2::new(lx, seg_y), Vec2::new(acc_w, seg_h));
        let accs = [(CutAccuracy::Fast, "Fast"), (CutAccuracy::Exact, "Exact")];
        {
            let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(acc_r));
            if let Some(next) = segmented_row_sized(
                &mut c_ui,
                "trim_acc",
                &accs,
                &self.media.trim_accuracy,
                !busy,
                acc_w,
                seg_h,
                p,
            ) {
                self.media.trim_accuracy = next;
            }
        }
        let acc_short = match self.media.trim_accuracy {
            CutAccuracy::Fast => tr(&ctx, "Lossless, snaps to keyframe"),
            CutAccuracy::Exact => tr(&ctx, "Exact frame, re-encodes"),
        };
        ui.interact(acc_r, Id::new("trim_acc_tip"), Sense::hover())
            .on_hover_text(acc_short);
        lx += acc_w + 12.;

        let sw_lbl_g = ui.painter().layout_no_wrap(
            tr(&ctx, "Replace original").to_owned(),
            FontId::proportional(12.5),
            p.muted,
        );
        let sw_need = sw_lbl_g.size().x + 8. + 38. + 16.;
        let sw_left = if btn_r.left() - lx >= sw_need + 60. {
            let sw_r = Rect::from_min_size(
                Pos2::new(btn_r.left() - 16. - 38., bar_row.center().y - 11.),
                Vec2::new(38., 22.),
            );
            let click_r = Rect::from_min_max(
                Pos2::new(sw_r.left() - 8. - sw_lbl_g.size().x, bar_row.top()),
                Pos2::new(sw_r.right(), bar_row.bottom()),
            );
            let sw_resp = ui
                .interact(click_r, Id::new("trim_replace_sw"), Sense::click())
                .on_hover_text(tr(&ctx, "Moves original to Recycle Bin after verifying."));
            if sw_resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if sw_resp.clicked() && !busy {
                self.media.trim_replace = !self.media.trim_replace;
            }
            ui.painter().galley(
                Pos2::new(
                    sw_r.left() - 8. - sw_lbl_g.size().x,
                    bar_row.center().y - sw_lbl_g.size().y * 0.5,
                ),
                sw_lbl_g,
                if self.media.trim_replace {
                    p.text
                } else {
                    p.muted
                },
            );
            paint_switch(ui, sw_r, sw_resp.id, self.media.trim_replace, p);
            click_r.left() - 14.
        } else {
            // No room for the switch: never replace a file while that cannot be seen.
            self.media.trim_replace = false;
            btn_r.left() - 12.
        };

        let msg_w = (sw_left - lx).max(0.);
        if let Some((text, color)) = message.filter(|_| !message_below) {
            paint_truncated_text(
                ui.painter(),
                Pos2::new(lx, bar_row.center().y),
                msg_w,
                &text,
                FontId::proportional(12.),
                color,
            );
        } else if msg_w >= 70. {
            let summary = if trimmed_now {
                format!("{acc_short}  ·  {}", trim::format_timestamp(out_len))
            } else {
                acc_short.to_owned()
            };
            paint_truncated_text(
                ui.painter(),
                Pos2::new(lx, bar_row.center().y),
                msg_w,
                &summary,
                FontId::proportional(12.),
                p.muted,
            );
        }

        if !self.trim_folder_button(ui, btn_r, p) {
            let can_run =
                !busy && self.media.trim_item_ready(idx) && self.media.ffmpeg_paths.is_some();
            let label = match self.media.trim_mode {
                CutMode::Keep => tr(&ctx, "Trim"),
                CutMode::CutOut => tr(&ctx, "Cut out"),
            };
            let mut place = ui.new_child(egui::UiBuilder::new().max_rect(btn_r));
            if primary_button(&mut place, label, btn_r.size(), p, can_run).clicked() && can_run {
                self.start_trim_job(idx, &ctx);
            }
        }
    }

    /// What went wrong or needs to be known about this video, if anything.
    fn trim_message(
        &self,
        ctx: &Context,
        idx: usize,
        finished: bool,
        p: Palette,
    ) -> Option<(String, Color32)> {
        let item = &self.media.trim_items[idx];
        if let Some(err) = &self.media.trim_time_error {
            return Some((tr_message(ctx, err), p.danger));
        }
        if let Some(note) = self.bar_note(ctx, HomeTool::TrimJoin, p) {
            return Some(note);
        }
        if item.failed {
            return Some((tr_message(ctx, &item.status), p.danger));
        }
        if let Some(err) = &self.media.trim_player_error {
            return Some((tr_message(ctx, err), p.danger));
        }
        (finished && item.done && item.status != "Done")
            .then(|| (tr_message(ctx, &item.status), p.accent_ink))
    }

    /// What the bottom bar shows while a job runs: how far it is, and a way to stop it.
    fn trim_running_bar(
        &mut self,
        ui: &mut Ui,
        bar: Rect,
        button: Rect,
        label: &str,
        frac: f32,
        p: Palette,
    ) {
        let left_r = Rect::from_min_max(bar.min, Pos2::new(button.left() - 16., button.bottom()));
        paint_truncated_text(
            ui.painter(),
            Pos2::new(left_r.left(), left_r.top() + 8.),
            left_r.width() - 50.,
            label,
            semibold(12.5),
            p.text,
        );
        ui.painter().text(
            Pos2::new(left_r.right(), left_r.top() + 8.),
            Align2::RIGHT_CENTER,
            format!("{}%", (frac * 100.).floor() as u32),
            semibold(12.5),
            p.accent_ink,
        );
        let pb = Rect::from_min_max(
            Pos2::new(left_r.left(), left_r.bottom() - 8.),
            Pos2::new(left_r.right(), left_r.bottom() - 3.),
        );
        progress_line(ui.painter(), pb, frac, p.button, p);
        let cancel = tr(ui.ctx(), "Cancel");
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if secondary_button(&mut place, cancel, button.size(), p, true).clicked() {
            self.cancel_media_job();
        }
    }

    /// "Open folder", once a job is done. Returns false when there is nothing to open.
    fn trim_folder_button(&self, ui: &mut Ui, button: Rect, p: Palette) -> bool {
        let finished = self.media.finished.as_ref();
        let Some(done) = finished.filter(|f| f.tool == HomeTool::TrimJoin && f.worked > 0) else {
            return false;
        };
        let label = tr(ui.ctx(), "Open folder");
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if primary_button(&mut place, label, button.size(), p, true).clicked()
            && let Some(path) = &done.folder
        {
            show_in_folder(path);
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_clip_stepper(
        ui: &Ui,
        rx: &mut f32,
        cy: f32,
        h: f32,
        min_x: f32,
        cur_idx: usize,
        total: usize,
        enabled: bool,
        picked: &mut Option<usize>,
        p: Palette,
    ) {
        let txt = format!("{} / {}", cur_idx + 1, total);
        let g = ui.painter().layout_no_wrap(txt, semibold(12.), p.muted);
        let w = (g.size().x + 52.).ceil();
        if *rx - 6. - w < min_x {
            return;
        }
        let rect = Rect::from_min_size(Pos2::new(*rx - 6. - w, cy - h * 0.5), Vec2::new(w, h));
        *rx = rect.left() - 6.;
        let can = [enabled && cur_idx > 0, enabled && cur_idx + 1 < total];
        match stepper(ui, rect, ["trim_prev_clip", "trim_next_clip"], g, can, p) {
            Some(false) => *picked = Some(cur_idx - 1),
            Some(true) => *picked = Some(cur_idx + 1),
            None => {}
        }
    }

    /// Keeps the playhead in sight while a zoomed timeline plays.
    fn follow_playhead(
        &mut self,
        playhead: f64,
        playing: bool,
        idx: usize,
        dur: f64,
        ctx: &Context,
    ) {
        let id = Id::new(("trim_last_playhead", idx));
        let before = ctx.data(|d| d.get_temp::<f64>(id));
        ctx.data_mut(|d| d.insert_temp(id, playhead));
        let view = &mut self.media.trim_view;
        // Someone looking at another part is left alone.
        if playing && before.is_some_and(|t| t != playhead && view.shows(t, dur)) {
            view.reveal(playhead, dur);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_timeline_strip(
        &mut self,
        ui: &Ui,
        idx: usize,
        path: &Path,
        strip: Rect,
        ruler: Rect,
        dur: f64,
        start_s: f64,
        end_s: f64,
        playhead: f64,
        enabled: bool,
        allow_thumb: bool,
        p: Palette,
    ) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(strip, 6.0, Color32::from_gray(16));

        let frames = self.media.timeline_textures(path);
        let stage_fallback = self
            .media
            .scrub_frame
            .as_ref()
            .filter(|(sp, _, _)| sp == path)
            .map(|(_, _, h)| h)
            .or_else(|| {
                self.media
                    .trim_player_tex
                    .as_ref()
                    .filter(|(tp, _, _)| tp == path)
                    .map(|(_, _, h)| h)
            })
            .or_else(|| match self.media.thumbs.get(path) {
                Some(ThumbState::Ready(h)) => Some(h),
                _ => None,
            });

        let view = self.media.trim_view;
        let (view_start, view_len) = view.span(dur);
        let place = |t: f64| ((t - view_start) / view_len) as f32;
        let film = Film {
            path,
            frames,
            tiles: &self.media.zoom_tiles,
            fallback: stage_fallback,
        };
        film.paint(ui, strip, view, dur);
        if allow_thumb {
            let ffmpeg = self.media.ffmpeg_paths.as_ref();
            self.media.zoom_tiles.request(path, view, dur, ffmpeg, &ctx);
        }
        ui.painter().rect_stroke(
            strip,
            6.0,
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );

        let x_of = |t: f64| strip.left() + place(t).clamp(0.0, 1.0) * strip.width();
        let t_of = |x: f32| {
            let frac = ((x - strip.left()) / strip.width().max(1.0)).clamp(0.0, 1.0);
            view_start + f64::from(frac) * view_len
        };
        // A handle that is out of sight cannot be grabbed.
        let in_sight = |t: f64| (-1e-4..=1.0 + 1e-4).contains(&place(t));
        let grab_x = |t: f64| if in_sight(t) { x_of(t) } else { f32::INFINITY };
        let sx = grab_x(start_s);
        let ex = grab_x(end_s);

        // Unified single-widget pointer hit-test so handles can NEVER be shadowed by a scrub overlay.
        const GRAB_PX: f32 = 16.0;
        let hit_rect = Rect::from_min_max(
            Pos2::new(strip.left() - GRAB_PX, ruler.top()),
            Pos2::new(strip.right() + GRAB_PX, strip.bottom() + 4.0),
        );
        let hit_resp = ui.interact(
            hit_rect,
            Id::new(("trim_timeline_hit", idx)),
            if enabled {
                Sense::click_and_drag()
            } else {
                Sense::hover()
            },
        );
        let drag_id = Id::new(("trim_drag_target", idx));

        let mut new_start = start_s;
        let mut new_end = end_s;
        let mut scrub_to: Option<(f64, bool)> = None;
        let mut active_target: Option<TrimDrag> = None;

        if enabled {
            if hit_resp.drag_started() {
                let origin = ctx
                    .input(|i| i.pointer.press_origin())
                    .or_else(|| hit_resp.interact_pointer_pos())
                    .unwrap_or(strip.center());
                let target = pick_trim_drag_target(origin, strip, sx, ex, GRAB_PX);
                ctx.data_mut(|d| d.insert_temp(drag_id, target));
                active_target = Some(target);
            } else if hit_resp.dragged() {
                let target = ctx
                    .data(|d| d.get_temp::<TrimDrag>(drag_id))
                    .unwrap_or_else(|| {
                        let origin = ctx
                            .input(|i| i.pointer.press_origin())
                            .or_else(|| hit_resp.interact_pointer_pos())
                            .unwrap_or(strip.center());
                        let t = pick_trim_drag_target(origin, strip, sx, ex, GRAB_PX);
                        ctx.data_mut(|d| d.insert_temp(drag_id, t));
                        t
                    });
                active_target = Some(target);
            }

            if let Some(target) = active_target
                && let Some(pos) = hit_resp.interact_pointer_pos()
            {
                match target {
                    TrimDrag::Start => {
                        new_start = t_of(pos.x).clamp(0.0, (new_end - 0.1).max(0.0));
                        scrub_to = Some((new_start, false));
                    }
                    TrimDrag::End => {
                        new_end = t_of(pos.x).clamp((new_start + 0.1).min(dur), dur);
                        scrub_to = Some((new_end, false));
                    }
                    TrimDrag::Playhead => {
                        scrub_to = Some((t_of(pos.x).clamp(0.0, dur), false));
                    }
                }
            }

            // Dragging past an edge of a zoomed timeline moves it along.
            if active_target.is_some()
                && view.zoomed(dur)
                && let Some(pos) = hit_resp.interact_pointer_pos()
            {
                let past = if pos.x < strip.left() {
                    pos.x - strip.left()
                } else {
                    (pos.x - strip.right()).max(0.0)
                };
                if past != 0.0 {
                    let speed = f64::from((past / 60.0).clamp(-3.0, 3.0));
                    let dt = f64::from(ctx.input(|i| i.stable_dt).min(0.05));
                    self.media.trim_view.pan(speed * view_len * dt, dur);
                    ctx.request_repaint();
                }
            }

            if hit_resp.drag_stopped() {
                let finished_target = ctx.data(|d| d.get_temp::<TrimDrag>(drag_id));
                ctx.data_mut(|d| d.remove::<TrimDrag>(drag_id));
                match finished_target {
                    Some(TrimDrag::Start) => scrub_to = Some((new_start, true)),
                    Some(TrimDrag::End) => scrub_to = Some((new_end, true)),
                    Some(TrimDrag::Playhead) => {
                        if let Some(pos) = hit_resp.interact_pointer_pos() {
                            scrub_to = Some((t_of(pos.x).clamp(0.0, dur), true));
                        }
                    }
                    None => {}
                }
            } else if hit_resp.clicked()
                && let Some(pos) = hit_resp.interact_pointer_pos()
            {
                ctx.data_mut(|d| d.remove::<TrimDrag>(drag_id));
                match pick_trim_drag_target(pos, strip, sx, ex, GRAB_PX) {
                    TrimDrag::Start => scrub_to = Some((new_start, true)),
                    TrimDrag::End => scrub_to = Some((new_end, true)),
                    TrimDrag::Playhead => scrub_to = Some((t_of(pos.x).clamp(0.0, dur), true)),
                }
            }
        }

        // The hint stays away from the pictures, where it would be in the way.
        let over_ruler = ctx
            .input(|i| i.pointer.hover_pos())
            .is_some_and(|pos| pos.y < strip.top() - 4.0);
        let hit_resp = if over_ruler && active_target.is_none() {
            hit_resp.on_hover_text(tr(&ctx, "Scroll to zoom"))
        } else {
            hit_resp
        };

        let hover_target = if !enabled {
            None
        } else if active_target.is_some() {
            active_target
        } else if hit_resp.hovered() {
            ctx.input(|i| i.pointer.hover_pos())
                .map(|hp| pick_trim_drag_target(hp, strip, sx, ex, GRAB_PX))
        } else {
            None
        };
        match hover_target {
            Some(TrimDrag::Start | TrimDrag::End) => {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            Some(TrimDrag::Playhead) => {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            None => {}
        }

        let draw_sx = x_of(new_start);
        let draw_ex = x_of(new_end);
        let shade = Color32::from_black_alpha(172);
        let bracket_col = match self.media.trim_mode {
            CutMode::Keep => p.accent_control,
            CutMode::CutOut => Color32::from_rgb(0xE0, 0x4F, 0x47),
        };
        match self.media.trim_mode {
            CutMode::Keep => {
                for (from, to) in [(strip.left(), draw_sx), (draw_ex, strip.right())] {
                    if to - from <= 0.5 {
                        continue;
                    }
                    let left_r = if from <= strip.left() + 0.5 { 6 } else { 0 };
                    let right_r = if to >= strip.right() - 0.5 { 6 } else { 0 };
                    ui.painter().rect_filled(
                        Rect::from_min_max(
                            Pos2::new(from, strip.top()),
                            Pos2::new(to, strip.bottom()),
                        ),
                        egui::CornerRadius {
                            nw: left_r,
                            sw: left_r,
                            ne: right_r,
                            se: right_r,
                        },
                        shade,
                    );
                }
            }
            CutMode::CutOut => {
                if draw_ex > draw_sx {
                    ui.painter().rect_filled(
                        Rect::from_min_max(
                            Pos2::new(draw_sx, strip.top()),
                            Pos2::new(draw_ex, strip.bottom()),
                        ),
                        0.0,
                        Color32::from_rgba_unmultiplied(0xE0, 0x4F, 0x47, 120),
                    );
                }
            }
        }

        let rail_h = 2.0;
        if draw_ex > draw_sx {
            for top in [strip.top(), strip.bottom() - rail_h] {
                ui.painter().rect_filled(
                    Rect::from_min_max(Pos2::new(draw_sx, top), Pos2::new(draw_ex, top + rail_h)),
                    0.0,
                    bracket_col,
                );
            }
        }

        let left_active = matches!(hover_target, Some(TrimDrag::Start));
        let right_active = matches!(hover_target, Some(TrimDrag::End));
        for (at, cx_h, is_left, active_h) in [
            (new_start, draw_sx, true, left_active),
            (new_end, draw_ex, false, right_active),
        ] {
            if !in_sight(at) {
                continue;
            }
            let hw = if active_h { 11.0_f32 } else { 9.5_f32 };
            let hr = Rect::from_min_max(
                Pos2::new(cx_h - hw * 0.5, strip.top()),
                Pos2::new(cx_h + hw * 0.5, strip.bottom()),
            );
            let rad = if is_left {
                egui::CornerRadius {
                    nw: 5,
                    sw: 5,
                    ne: 2,
                    se: 2,
                }
            } else {
                egui::CornerRadius {
                    nw: 2,
                    sw: 2,
                    ne: 5,
                    se: 5,
                }
            };
            let fill = if active_h {
                blend(Color32::WHITE, bracket_col, 0.22)
            } else {
                bracket_col
            };
            ui.painter().rect_filled(hr, rad, fill);
            let notch_h = (hr.height() * 0.34).clamp(10., 18.);
            let grip_ink = if active_h {
                Color32::from_rgba_unmultiplied(12, 10, 8, 235)
            } else {
                Color32::from_rgba_unmultiplied(18, 15, 11, 195)
            };
            ui.painter().rect_filled(
                Rect::from_center_size(hr.center(), Vec2::new(1.8, notch_h)),
                0.9,
                grip_ink,
            );
        }

        let shown_playhead = scrub_to.map_or(playhead, |(t, _)| t);
        if in_sight(shown_playhead) {
            let px = x_of(shown_playhead);
            ui.painter().line_segment(
                [
                    Pos2::new(px, strip.top() - 2.),
                    Pos2::new(px, strip.bottom() + 1.),
                ],
                Stroke::new(1.6_f32, Color32::WHITE),
            );
            ui.painter()
                .circle_filled(Pos2::new(px, strip.top() - 2.5), 3.2, Color32::WHITE);
        }

        if (new_start - start_s).abs() > 1e-4 || (new_end - end_s).abs() > 1e-4 {
            let item = &mut self.media.trim_items[idx];
            item.start_secs = new_start;
            item.end_secs = new_end;
            self.media.trim_start_text = trim::format_timestamp(new_start);
            self.media.trim_end_text = trim::format_timestamp(new_end);
            self.media.trim_time_error = None;
            self.media.forget_finished(HomeTool::TrimJoin);
        }
        if let Some((t, immediate)) = scrub_to {
            self.media.stop_trim_playback();
            self.media.trim_playhead_secs = t;
            self.media
                .request_scrub_frame(path, t, immediate, allow_thumb, &ctx);
        }
    }

    fn toggle_trim_playback(&mut self, idx: usize, dur: f64, allow_thumb: bool, ctx: &Context) {
        if self.media.trim_is_playing() {
            self.media.pause_trim_playback(allow_thumb, ctx);
            return;
        }
        let (start_s, end_s) = {
            let it = &self.media.trim_items[idx];
            (it.start_secs, it.end_secs)
        };
        let mut from = self.media.trim_playhead_secs;
        let stop_at = match self.media.trim_mode {
            CutMode::Keep => {
                if from >= end_s - 0.1 || from < start_s - 0.1 {
                    from = start_s;
                }
                Some(end_s)
            }
            CutMode::CutOut => {
                if from >= dur - 0.1 {
                    from = 0.0;
                }
                None
            }
        };
        self.media.trim_view.reveal(from, dur);
        self.media
            .resume_or_start_trim_playback(idx, from, stop_at, ctx);
    }

    fn set_trim_start(&mut self, idx: usize, ts: f64, dur: f64) {
        let end_s = self.media.trim_items[idx].end_secs;
        let s = ts.clamp(0.0, (end_s - 0.1).max(0.0).min(dur));
        self.media.trim_items[idx].start_secs = s;
        self.media.trim_start_text = trim::format_timestamp(s);
        self.media.trim_time_error = None;
        self.media.forget_finished(HomeTool::TrimJoin);
    }

    fn set_trim_end(&mut self, idx: usize, ts: f64, dur: f64) {
        let start_s = self.media.trim_items[idx].start_secs;
        let e = ts.clamp((start_s + 0.1).min(dur), dur);
        self.media.trim_items[idx].end_secs = e;
        self.media.trim_end_text = trim::format_timestamp(e);
        self.media.trim_time_error = None;
        self.media.forget_finished(HomeTool::TrimJoin);
    }

    fn join_workspace_ui(&mut self, ui: &mut Ui, busy: bool, allow_thumb: bool, p: Palette) {
        ui.spacing_mut().item_spacing.y = 0.;
        let ctx = ui.ctx().clone();
        let compact = is_compact_ui(&ctx);
        let join_indices: Vec<usize> = (0..self.media.trim_items.len())
            .filter(|&i| {
                let it = &self.media.trim_items[i];
                it.ticked && it.probe.is_some() && it.probe_error.is_none()
            })
            .collect();
        let join_probes: Vec<&MediaProbe> = join_indices
            .iter()
            .filter_map(|&i| self.media.trim_items[i].probe.as_ref())
            .collect();
        let compat = trim::check_join_compat(&join_probes);
        if !compat.lossless_ok
            && join_indices.len() >= 2
            && self.media.join_accuracy == CutAccuracy::Fast
        {
            self.media.join_accuracy = CutAccuracy::Exact;
        }
        let first_probe = join_probes.first().copied().cloned();

        ui.add_space(if compact { 6. } else { 10. });

        let total_dur = self.media.join_duration_secs.unwrap_or_else(|| {
            join_indices
                .iter()
                .filter_map(|&i| self.media.trim_items[i].probe.as_ref()?.duration_secs)
                .sum()
        });
        let total_bytes: u64 = join_indices
            .iter()
            .filter_map(|&i| self.media.trim_items[i].probe.as_ref())
            .map(|pr| pr.size_bytes)
            .sum();
        let (sum_r, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.), Sense::hover());
        let summary_txt = format!(
            "{}  ·  {}  ·  {}",
            tr(
                &ctx,
                if join_indices.len() == 1 {
                    "{count} file"
                } else {
                    "{count} files"
                }
            )
            .replace("{count}", &join_indices.len().to_string()),
            trim::format_timestamp(total_dur),
            format_bytes(total_bytes),
        );
        paint_truncated_text(
            ui.painter(),
            Pos2::new(sum_r.left(), sum_r.center().y),
            sum_r.width() * 0.42,
            &summary_txt,
            semibold(12.5),
            p.text,
        );
        if let Some(reason) = if compat.lossless_ok {
            Some((
                tr(&ctx, "All clips match. Fast lossless join is ready.").to_owned(),
                p.muted,
            ))
        } else {
            compat.reason.as_ref().map(|r| {
                (
                    format!(
                        "{} {}",
                        tr_message(&ctx, r),
                        tr(&ctx, "Use Exact to join them.")
                    ),
                    p.accent_ink,
                )
            })
        } {
            let max_w = sum_r.width() * 0.56;
            let font = FontId::proportional(12.);
            let g = ui
                .painter()
                .layout_no_wrap(reason.0, font.clone(), reason.1);
            if g.size().x <= max_w {
                ui.painter().galley(
                    Pos2::new(
                        sum_r.right() - g.size().x,
                        sum_r.center().y - g.size().y * 0.5,
                    ),
                    g,
                    reason.1,
                );
            } else {
                paint_truncated_text(
                    ui.painter(),
                    Pos2::new(sum_r.right() - max_w, sum_r.center().y),
                    max_w,
                    &g.job.text,
                    font,
                    reason.1,
                );
            }
        }

        ui.add_space(6.);
        let (div_top, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.), Sense::hover());
        ui.painter().line_segment(
            [div_top.left_center(), div_top.right_center()],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.4)),
        );

        let footer_total = if compact { 44. } else { 48. };
        let list_h = (ui.available_height() - footer_total - 10.).max(80.);
        let mut move_op: Option<(usize, isize)> = None;
        let mut remove_idx = None;
        let mut thumb_reqs = Vec::new();
        let total_items = self.media.trim_items.len();

        egui::ScrollArea::vertical()
            .id_salt("join_clip_list")
            .auto_shrink([false, false])
            .max_height(list_h)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                if total_items < 2 {
                    inspector_empty_state(
                        ui,
                        list_h,
                        icons::trim_tool,
                        tr(&ctx, "Add at least 2 videos to join them."),
                        p,
                    );
                    return;
                }
                for i in 0..total_items {
                    let row_h = if compact { 48. } else { 56. };
                    let (row, row_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), row_h),
                        Sense::hover(),
                    );
                    if row_resp.hovered() {
                        squircle::paint_squircle_filled(
                            ui.painter(),
                            row,
                            7.0,
                            blend(p.text, p.bg, 0.03),
                        );
                    }
                    let item = &self.media.trim_items[i];
                    let ticked = item.ticked;
                    let cy = row.center().y;
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                Pos2::new(row.left(), row.top()),
                                Pos2::new(row.right(), row.top()),
                            ],
                            Stroke::new(1.0_f32, p.line.gamma_multiply(0.32)),
                        );
                    }
                    let cb_r =
                        Rect::from_center_size(Pos2::new(row.left() + 10., cy), Vec2::splat(18.));
                    let cb_resp = ui.interact(
                        cb_r.expand(5.),
                        Id::new(("join_tick", i)),
                        if busy || item.probe_error.is_some() {
                            Sense::hover()
                        } else {
                            Sense::click()
                        },
                    );
                    tick_box(
                        ui.painter(),
                        cb_r,
                        if item.probe_error.is_some() {
                            Tick::Locked
                        } else if ticked {
                            Tick::On
                        } else {
                            Tick::Off
                        },
                        p,
                    );
                    let num_x = cb_r.right() + 12.;
                    ui.painter().text(
                        Pos2::new(num_x, cy),
                        Align2::LEFT_CENTER,
                        format!("{}", i + 1),
                        semibold(12.),
                        p.muted,
                    );
                    let tw = if compact { 54. } else { 64. };
                    let th = if compact { 30. } else { 36. };
                    let thumb_r = Rect::from_center_size(
                        Pos2::new(num_x + 18. + tw * 0.5, cy),
                        Vec2::new(tw, th),
                    );
                    let tex = match self.media.thumbs.get(&item.path) {
                        Some(ThumbState::Ready(h)) => Some(h),
                        _ => {
                            if !self.media.thumbs.contains_key(&item.path) {
                                thumb_reqs.push((
                                    item.path.clone(),
                                    item.probe.as_ref().and_then(|pr| pr.duration_secs),
                                ));
                            }
                            None
                        }
                    };
                    paint_thumb(ui, thumb_r, tex, p, 5.0, true);

                    let del_r =
                        Rect::from_center_size(Pos2::new(row.right() - 14., cy), Vec2::splat(24.));
                    let dn_r = del_r.translate(Vec2::new(-28., 0.));
                    let up_r = dn_r.translate(Vec2::new(-26., 0.));
                    let can_up = !busy && i > 0;
                    let can_dn = !busy && i + 1 < total_items;

                    let name = item.path.file_name().unwrap_or_default().to_string_lossy();
                    let tx = thumb_r.right() + 12.;
                    let max_w = (up_r.left() - tx - 10.).max(80.);
                    paint_truncated_text(
                        ui.painter(),
                        Pos2::new(tx, cy - 8.),
                        max_w,
                        &name,
                        semibold(13.),
                        if ticked { p.text } else { p.muted },
                    );
                    let spec_color = if item.probe_error.is_some() {
                        p.danger
                    } else if let (Some(f0), Some(pr)) = (first_probe.as_ref(), item.probe.as_ref())
                    {
                        if !compat.lossless_ok
                            && ticked
                            && !trim::check_join_compat(&[f0, pr]).lossless_ok
                        {
                            p.accent_ink
                        } else {
                            p.muted
                        }
                    } else {
                        p.muted
                    };
                    let sub = if let Some(e) = &item.probe_error {
                        open_error_line(&ctx, e)
                    } else if let Some(pr) = &item.probe {
                        clip_spec_line(pr)
                    } else {
                        String::new()
                    };
                    paint_truncated_text(
                        ui.painter(),
                        Pos2::new(tx, cy + 9.),
                        max_w,
                        &sub,
                        FontId::proportional(11.5),
                        spec_color,
                    );

                    let up_resp = ui.interact(
                        up_r,
                        Id::new(("join_up", i)),
                        if can_up {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    let dn_resp = ui.interact(
                        dn_r,
                        Id::new(("join_dn", i)),
                        if can_dn {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    let del_resp = ui.interact(
                        del_r,
                        Id::new(("join_del", i)),
                        if busy { Sense::hover() } else { Sense::click() },
                    );
                    if (can_up && up_resp.hovered())
                        || (can_dn && dn_resp.hovered())
                        || (!busy && del_resp.hovered())
                    {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    icons::arrow_up(
                        ui.painter(),
                        up_r.center(),
                        if !can_up {
                            p.muted.gamma_multiply(0.28)
                        } else if up_resp.hovered() {
                            p.text
                        } else {
                            p.muted
                        },
                    );
                    icons::arrow_down(
                        ui.painter(),
                        dn_r.center(),
                        if !can_dn {
                            p.muted.gamma_multiply(0.28)
                        } else if dn_resp.hovered() {
                            p.text
                        } else {
                            p.muted
                        },
                    );
                    icons::close(
                        ui.painter(),
                        del_r.center(),
                        4.0,
                        1.4,
                        if !busy && del_resp.hovered() {
                            p.text
                        } else {
                            p.muted
                        },
                    );

                    if !busy && cb_resp.clicked() && item.probe_error.is_none() {
                        self.media.trim_items[i].ticked = !self.media.trim_items[i].ticked;
                        self.media.forget_finished(HomeTool::TrimJoin);
                    } else if can_up && up_resp.clicked() {
                        move_op = Some((i, -1));
                    } else if can_dn && dn_resp.clicked() {
                        move_op = Some((i, 1));
                    } else if !busy && del_resp.clicked() {
                        remove_idx = Some(i);
                    }
                }
            });

        self.media
            .request_thumbs_batch(thumb_reqs, allow_thumb, &ctx);
        if let Some((idx, delta)) = move_op {
            self.media.move_trim_item(idx, delta);
        } else if let Some(rm) = remove_idx {
            self.remove_file(HomeTool::TrimJoin, rm);
        }

        let (div_b, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.), Sense::hover());
        ui.painter().line_segment(
            [div_b.left_center(), div_b.right_center()],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.4)),
        );
        ui.add_space(if compact { 8. } else { 10. });

        let footer_h = if compact { 32. } else { 36. };
        let join_avail_w = ui.available_width();
        let (bar_row, _) =
            ui.allocate_exact_size(Vec2::new(join_avail_w, footer_h), Sense::hover());
        let (acc_w, btn_w) = if join_avail_w < 310. {
            let aw = ((join_avail_w - 8.) * 0.46).round().max(84.);
            (aw, (join_avail_w - aw - 8.).max(84.))
        } else {
            (136., 136.)
        };
        let btn_r = Rect::from_min_size(
            Pos2::new(bar_row.right() - btn_w, bar_row.top()),
            Vec2::new(btn_w, footer_h),
        );
        if self.media.trim_running {
            self.trim_running_bar(
                ui,
                bar_row,
                btn_r,
                tr(&ctx, "Joining…"),
                self.media.join_progress.unwrap_or(0.0),
                p,
            );
            return;
        }
        let seg_h = if compact { 28. } else { 30. };
        let accs = [(CutAccuracy::Fast, "Fast"), (CutAccuracy::Exact, "Exact")];
        {
            let mut c_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(
                Pos2::new(bar_row.left(), bar_row.center().y - seg_h * 0.5),
                Vec2::new(acc_w, seg_h),
            )));
            if let Some(next) = segmented_row_sized(
                &mut c_ui,
                "join_acc",
                &accs,
                &self.media.join_accuracy,
                !busy,
                acc_w,
                seg_h,
                p,
            ) && (next == CutAccuracy::Exact || compat.lossless_ok)
            {
                self.media.join_accuracy = next;
            }
        }
        let note_x = bar_row.left() + acc_w + 14.;
        let error = self.media.join_error.as_ref().map(|e| (e, p.danger));
        let note = self.media.join_note.as_ref().map(|n| (n, p.accent_ink));
        if let Some((text, color)) = error.or(note) {
            let text = tr_message(&ctx, text);
            let room = (btn_r.left() - note_x - 12.).max(40.);
            paint_truncated_text(
                ui.painter(),
                Pos2::new(note_x, bar_row.center().y),
                room,
                &text,
                FontId::proportional(12.),
                color,
            );
            let area =
                Rect::from_min_size(Pos2::new(note_x, bar_row.top()), Vec2::new(room, footer_h));
            ui.interact(area, Id::new("join_message"), Sense::hover())
                .on_hover_text(text);
        } else if let Some(&fi) = join_indices.first() {
            let fp = &self.media.trim_items[fi].path;
            let ext = trim::trim_output_ext(fp);
            let out_name = self
                .media
                .join_output
                .clone()
                .unwrap_or_else(|| trim::unique_output_path(fp, "joined", ext, false));
            let mode_explain = match self.media.join_accuracy {
                CutAccuracy::Fast => tr(&ctx, "Instant lossless merge"),
                CutAccuracy::Exact => tr(&ctx, "Re-encodes to match Clip 1"),
            };
            let line = format!(
                "{mode_explain}  ·  {}: {}",
                tr(&ctx, "Output"),
                out_name.file_name().unwrap_or_default().to_string_lossy()
            );
            paint_truncated_text(
                ui.painter(),
                Pos2::new(note_x, bar_row.center().y),
                (btn_r.left() - note_x - 12.).max(40.),
                &line,
                FontId::proportional(12.),
                p.muted,
            );
        }

        if !self.trim_folder_button(ui, btn_r, p) {
            let can_join = !busy && join_indices.len() >= 2 && self.media.ffmpeg_paths.is_some();
            let label = files_label(
                &ctx,
                join_indices.len(),
                "Join",
                "Join 1 file",
                "Join {count} files",
            );
            let mut place = ui.new_child(egui::UiBuilder::new().max_rect(btn_r));
            if primary_button(&mut place, &label, btn_r.size(), p, can_join).clicked() && can_join {
                self.start_join_job(&join_indices, &ctx);
            }
        }
    }
}

fn clip_spec_line(pr: &MediaProbe) -> String {
    let mut parts = Vec::new();
    if let Some(v) = pr
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Video && !s.is_attached_pic)
    {
        parts.push(v.codec.to_uppercase());
        if let (Some(w), Some(h)) = (v.width, v.height) {
            parts.push(format!("{w}×{h}"));
        }
        if let Some(fps) = v.fps_f64() {
            parts.push(format!("{fps:.2} fps"));
        }
    }
    if let Some(a) = pr.streams.iter().find(|s| s.kind == StreamKind::Audio) {
        parts.push(a.codec.to_uppercase());
    }
    if let Some(dur) = pr.duration_secs {
        parts.push(trim::format_timestamp(dur));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_zooms_a_long_video_so_handles_move_by_fractions_of_a_second() {
        const DUR: f64 = 7200.0;
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let root = std::env::temp_dir().join(format!("ars-zoom-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut app = App::new(&cc, Some(root.join("app")));
        app.data = root.join("data");
        let mut item = TrimItem::new(root.join("two hours.mp4"), String::new());
        item.probe = Some(MediaProbe {
            path: item.path.clone(),
            format_name: "mov,mp4".into(),
            duration_secs: Some(DUR),
            size_bytes: 1,
            start_time_secs: None,
            streams: Vec::new(),
            mp4_faststart: None,
        });
        item.end_secs = DUR;
        app.media.trim_items.push(item);
        app.media.trim_selected = Some(0);
        app.media.sync_trim_inputs_for_selected();

        let render = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 700.))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.trim_join_ui(ui));
            });
        };
        let wheel = |points: f32, modifiers| {
            vec![
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0., points),
                    modifiers,
                };
                8
            ]
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        render(&mut app, vec![]);
        let hit = ctx
            .read_response(Id::new(("trim_timeline_hit", 0usize)))
            .unwrap()
            .rect;
        let strip = hit.shrink2(Vec2::new(16., 0.));
        let at = Pos2::new(strip.left() + strip.width() * 0.3, hit.bottom() - 20.);
        render(&mut app, vec![egui::Event::PointerMoved(at)]);

        // One second is a small part of a pixel before zooming in.
        assert!(f64::from(strip.width()) / DUR < 0.2);
        for _ in 0..16 {
            render(&mut app, wheel(7.5, Modifiers::NONE));
        }
        let (start, len) = app.media.trim_view.span(DUR);
        assert!(len < 60., "still {len} seconds wide");
        let under_pointer = start + 0.3 * len;
        assert!((under_pointer - 0.3 * DUR).abs() < 0.5, "{under_pointer}");

        // The Start handle follows the pointer at the new scale.
        app.media.trim_items[0].start_secs = under_pointer;
        render(&mut app, vec![]);
        let to = at + Vec2::new(100., 0.);
        render(&mut app, vec![button(at, true)]);
        render(&mut app, vec![egui::Event::PointerMoved(to)]);
        render(&mut app, vec![button(to, false)]);
        let moved = app.media.trim_items[0].start_secs - under_pointer;
        let expected = 100. / f64::from(strip.width()) * len;
        assert!((moved - expected).abs() < 0.05, "{moved} vs {expected}");
        assert_eq!(app.media.trim_items[0].end_secs, DUR);

        // Shift moves along without zooming.
        render(&mut app, wheel(-7.5, Modifiers::SHIFT));
        let (shifted, same_len) = app.media.trim_view.span(DUR);
        assert!((same_len - len).abs() < 1e-9 && (shifted - start).abs() > 0.1);

        for _ in 0..40 {
            render(&mut app, wheel(-7.5, Modifiers::NONE));
        }
        assert_eq!(app.media.trim_view.span(DUR), (0., DUR));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trim_handle_hit_test_prioritizes_handles_and_respects_ruler() {
        let strip = Rect::from_min_max(Pos2::new(100.0, 200.0), Pos2::new(700.0, 252.0));
        // Far-left Start handle at 0:00 (sx = 100.0), even 10px to the left of the strip edge.
        assert_eq!(
            pick_trim_drag_target(Pos2::new(90.0, 225.0), strip, 100.0, 700.0, 16.0),
            TrimDrag::Start
        );
        // Far-right End handle at dur (ex = 700.0), even 10px to the right of the strip edge.
        assert_eq!(
            pick_trim_drag_target(Pos2::new(710.0, 225.0), strip, 100.0, 700.0, 16.0),
            TrimDrag::End
        );
        // Middle of the strip scrubs the playhead without moving Start or End.
        assert_eq!(
            pick_trim_drag_target(Pos2::new(400.0, 225.0), strip, 180.0, 560.0, 16.0),
            TrimDrag::Playhead
        );
        // Clicking in the ruler above the strip always scrubs the playhead, even directly above a handle.
        assert_eq!(
            pick_trim_drag_target(Pos2::new(180.0, 188.0), strip, 180.0, 560.0, 16.0),
            TrimDrag::Playhead
        );
        // Narrow selection where Start and End are only 12px apart: left side grabs Start, right side grabs End.
        assert_eq!(
            pick_trim_drag_target(Pos2::new(296.0, 225.0), strip, 300.0, 312.0, 16.0),
            TrimDrag::Start
        );
        assert_eq!(
            pick_trim_drag_target(Pos2::new(316.0, 225.0), strip, 300.0, 312.0, 16.0),
            TrimDrag::End
        );
    }
}
