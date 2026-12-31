use super::*;
use crate::i18n::tr_message;

/// The visible part of the welcome logo, as a share of its square image.
const WELCOME_LOGO_INK: Rect = Rect {
    min: Pos2::new(20. / 320., 8. / 320.),
    max: Pos2::new(311. / 320., 299. / 320.),
};

impl App {
    pub(super) fn about_header(&self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let avail = ui.available_width();
        let pad_x = if compact { 16. } else { 28. };
        let width = (avail - pad_x * 2.).max(200.).min(avail);
        let read_w = width;
        let body_color = blend(p.text, p.muted, 0.2);

        let r = Rect::from_min_size(ui.cursor().min + Vec2::new(pad_x, 0.), Vec2::new(width, 0.));
        let inner_resp = ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            ui.add_space(if compact { 8. } else { 14. });
            let title_font = FontId::new(
                if compact { 20. } else { 24. },
                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
            );
            let title_galley =
                ui.painter()
                    .layout_no_wrap(tr(ui.ctx(), "About Ars").into(), title_font, p.text);
            let ver_text = format!("v{APP_VERSION}");
            let ver_font = FontId::new(
                12.5,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            );
            let ver_galley = ui.painter().layout_no_wrap(ver_text, ver_font, p.muted);
            let row_h = title_galley.size().y.max(ver_galley.size().y);
            let (header_row, _) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
            let title_w = title_galley.size().x;
            let title_h = title_galley.size().y;
            ui.painter().galley(
                Pos2::new(header_row.left(), header_row.center().y - title_h * 0.5),
                title_galley,
                p.text,
            );
            if title_w + 10. + ver_galley.size().x <= width {
                ui.painter().galley(
                    Pos2::new(
                        header_row.left() + title_w + 10.,
                        header_row.bottom() - ver_galley.size().y - 3.,
                    ),
                    ver_galley,
                    p.muted,
                );
            }
            ui.add_space(if compact { 5. } else { 6. });
            let desc = crate::i18n::tr_wrapped(
                ui.painter(),
                ui.ctx(),
                "A fast, free, open-source video manager for organizing, converting, and fixing your videos.",
                FontId::proportional(13.5),
                body_color,
                read_w,
            );
            let (desc_rect, _) = ui.allocate_exact_size(desc.size(), Sense::hover());
            ui.painter().galley(desc_rect.min, desc, body_color);
            ui.add_space(if compact { 12. } else { 16. });
            let (div, _) = ui.allocate_exact_size(Vec2::new(width, 1.), Sense::hover());
            ui.painter().line_segment(
                [div.left_center(), div.right_center()],
                Stroke::new(1.0_f32, p.line.gamma_multiply(0.65)),
            );
        });
        let used_h = (inner_resp.response.rect.bottom() - r.top()).max(0.);
        ui.advance_cursor_after_rect(Rect::from_min_size(r.min, Vec2::new(avail, used_h)));
    }
    pub(super) fn about_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        // End where the header's divider ends: the same margin as on the left, measured
        // from the visible area (the scroll content can report a wider width).
        // Central panel's right margin + the page's own right padding (see update_ui).
        let margin = if compact { 16. + 16. } else { 22. + 28. };
        let width = (ui.clip_rect().right() - margin - ui.cursor().left())
            .min(ui.available_width())
            .max(200.);

        // FAQ heading row.
        let faq_label = tr(ui.ctx(), "FAQ");
        let faq_font = FontId::new(
            if compact { 15. } else { 16.5 },
            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
        );
        let faq_galley = ui
            .painter()
            .layout_no_wrap(faq_label.into(), faq_font, p.text);
        let row_h = if compact { 26. } else { 30. };
        let (faq_row, _) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
        ui.painter().galley(
            Pos2::new(
                faq_row.left(),
                faq_row.center().y - faq_galley.size().y * 0.5,
            ),
            faq_galley,
            p.text,
        );

        // Opened from a setting's (i) icon in Configuration: scroll to its answer and mark it.
        let scroll_target = self.faq_scroll_to.take().map(FaqTopic::item);
        let highlight = self.faq_highlight.map(FaqTopic::item);
        let ex_prefix = format!("{} ", tr(ui.ctx(), "Example:"));
        let semibold = |size: f32| {
            FontId::new(
                size,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            )
        };
        // Each tool's questions share one card; an answer opens in place under its question.
        let pad_x = if compact { 12. } else { 16. };
        let v_pad = if compact { 10. } else { 13. };
        let text_w = (width - pad_x * 2.).clamp(120., 660.);
        let question_w = (width - pad_x * 2. - 24.).max(80.);
        let answer_color = blend(p.text, p.muted, 0.5);
        let mut toggled = None;

        for (gi, &(group_label, tool, ref range)) in FAQ_GROUPS.iter().enumerate() {
            ui.add_space(if gi == 0 {
                4.
            } else if compact {
                16.
            } else {
                22.
            });
            let (hdr, _) = ui.allocate_exact_size(Vec2::new(width, 22.), Sense::hover());
            let icon_c = Pos2::new(hdr.left() + 9., hdr.center().y);
            match tool {
                HomeTool::Player => icons::player_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Rename => icons::rename_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Remux => icons::remux_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Compress => icons::compress_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::TrimJoin => icons::trim_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Crop => icons::crop_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Diagnose => icons::diagnose_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Recover => icons::recover_tool(ui.painter(), icon_c, p.accent_ink),
                HomeTool::Tracks => icons::tracks_tool(ui.painter(), icon_c, p.accent_ink),
            }
            ui.painter().text(
                Pos2::new(hdr.left() + 25., hdr.center().y),
                Align2::LEFT_CENTER,
                tr(ui.ctx(), group_label),
                semibold(13.),
                p.muted,
            );
            ui.add_space(6.);

            // Lay every row out first so the card can be painted behind them.
            let mut rows = Vec::with_capacity(range.len());
            for i in range.clone() {
                let item = &FAQ_ITEMS[i];
                let question = crate::i18n::tr_wrapped(
                    ui.painter(),
                    ui.ctx(),
                    item.question,
                    semibold(if compact { 13.5 } else { 14. }),
                    p.text,
                    question_w,
                );
                let body = self.faq_expanded[i].then(|| {
                    let answer = crate::i18n::tr_wrapped(
                        ui.painter(),
                        ui.ctx(),
                        item.answer,
                        FontId::proportional(13.5),
                        answer_color,
                        text_w,
                    );
                    let example = faq_example_galley(ui, &ex_prefix, item.example, text_w, p);
                    (answer, example)
                });
                // Collapsed: the question sits centred in its padding. Open: the answer
                // follows the question closely and the padding moves below it.
                let header_h = v_pad
                    + question.size().y
                    + if body.is_some() {
                        FAQ_ANSWER_GAP
                    } else {
                        v_pad
                    };
                let body_h = body.as_ref().map_or(0., |(answer, example)| {
                    answer.size().y
                        + example
                            .as_ref()
                            .map_or(0., |e| FAQ_EXAMPLE_GAP + faq_example_height(e))
                        + v_pad
                        + 2.
                });
                rows.push((i, question, header_h, body, header_h + body_h));
            }

            let card_h: f32 = rows.iter().map(|row| row.4).sum();
            let (card, _) = ui.allocate_exact_size(Vec2::new(width, card_h), Sense::hover());
            squircle::paint_squircle(
                ui.painter(),
                card,
                10.,
                p.surface,
                Stroke::new(1.0_f32, p.line.gamma_multiply(0.4)),
            );
            let row_count = rows.len();
            let mut y = card.top();
            for (ri, (i, question, header_h, body, height)) in rows.into_iter().enumerate() {
                let header_rect =
                    Rect::from_min_size(Pos2::new(card.left(), y), Vec2::new(width, header_h));
                let resp = ui.interact(header_rect, Id::new(("faq_item", i)), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let row_rect =
                    Rect::from_min_size(Pos2::new(card.left(), y), Vec2::new(width, height));
                let lit = highlight == Some(i);
                if lit {
                    // Neutral highlight: a faint band in the text colour, no accent.
                    squircle::paint_squircle_filled(
                        ui.painter(),
                        row_rect.shrink(4.),
                        7.,
                        blend(p.text, p.surface, 0.07),
                    );
                }
                if scroll_target == Some(i) {
                    ui.scroll_to_rect(row_rect, Some(egui::Align::Center));
                }
                let q_h = question.size().y;
                let q_pos = Pos2::new(card.left() + pad_x, y + v_pad);
                ui.painter().galley(q_pos, question, p.text);
                let chev = Pos2::new(card.right() - pad_x - 4., q_pos.y + q_h * 0.5);
                let chev_color = if lit { p.text } else { p.muted };
                if body.is_some() {
                    icons::chevron_down(ui.painter(), chev, chev_color);
                } else {
                    icons::chevron_right(ui.painter(), chev, chev_color);
                }
                if let Some((answer, example)) = body {
                    let x = card.left() + pad_x;
                    let by = y + header_h;
                    let answer_h = answer.size().y;
                    ui.painter().galley(Pos2::new(x, by), answer, answer_color);
                    if let Some(example) = example {
                        paint_faq_example(
                            ui,
                            Pos2::new(x, by + answer_h + FAQ_EXAMPLE_GAP),
                            example,
                            text_w,
                            p,
                        );
                    }
                }
                if ri + 1 < row_count {
                    let line_y = (y + height).round() + 0.5;
                    ui.painter().line_segment(
                        [
                            Pos2::new(card.left() + pad_x, line_y),
                            Pos2::new(card.right() - pad_x, line_y),
                        ],
                        Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
                    );
                }
                if resp.clicked() {
                    toggled = Some(i);
                }
                y += height;
            }
        }

        if let Some(i) = toggled {
            self.faq_expanded[i] = !self.faq_expanded[i];
            if !self.faq_expanded[i] && highlight == Some(i) {
                self.faq_highlight = None;
            }
        }
    }
    pub(super) fn episode_marker_dialog(&mut self, ctx: &Context) {
        let p = self.palette();
        let name = if self.series.trim().is_empty() {
            "Ars"
        } else {
            self.series.trim()
        };
        let Some(dialog) = self.episode_dialog.as_mut() else {
            return;
        };
        let mut apply = false;
        let mut close = false;
        let response = egui::Modal::new(Id::new("episode_marker_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1_f32, p.line))
                    .corner_radius(12)
                    .inner_margin(18.),
            )
            .show(ctx, |ui| {
                let modal_w = (ctx.input(|i| i.content_rect().width()) - 80.).clamp(260., 340.);
                ui.set_width(modal_w);
                ui.spacing_mut().item_spacing.y = 0.;
                let Some(first) = dialog
                    .entries
                    .iter()
                    .find(|e| e.numbering.is_none())
                    .or_else(|| dialog.entries.first())
                else {
                    return;
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(ui.ctx(), "Mark as episode"))
                            .font(FontId::new(
                                15.,
                                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
                            ))
                            .color(p.text),
                    );
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.), Sense::hover());
                        if icon_button(
                            ui,
                            rect,
                            "episode_marker_close",
                            ActionIcon::Close,
                            p,
                            true,
                            false,
                        )
                        .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.add_space(3.);
                let filename = first.path.file_name().unwrap_or_default().to_string_lossy();
                if dialog.unknown_count <= 1 {
                    ui.add(
                        egui::Label::new(RichText::new(filename.as_ref()).size(12.).color(p.muted))
                            .truncate(),
                    )
                    .on_hover_text(filename.as_ref());
                } else {
                    ui.label(
                        RichText::new(
                            tr(ui.ctx(), "{count} files need episode numbers")
                                .replace("{count}", &dialog.unknown_count.to_string()),
                        )
                        .size(12.)
                        .color(p.muted),
                    );
                }
                ui.add_space(12.);
                let (div_r, _) = ui.allocate_exact_size(Vec2::new(modal_w, 1.), Sense::hover());
                let dy = div_r.center().y.round() + 0.5;
                ui.painter().line_segment(
                    [Pos2::new(div_r.left(), dy), Pos2::new(div_r.right(), dy)],
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.4)),
                );
                ui.add_space(12.);

                let gap = 10.;
                let col_w = ((modal_w - gap) * 0.5).max(96.);
                let field_h = 56.;
                let (fields_r, _) =
                    ui.allocate_exact_size(Vec2::new(modal_w, field_h), Sense::hover());
                let left_r = Rect::from_min_size(fields_r.min, Vec2::new(col_w, field_h));
                let right_r = Rect::from_min_size(
                    Pos2::new(left_r.right() + gap, fields_r.top()),
                    Vec2::new(col_w, field_h),
                );
                let ep_label = if dialog.unknown_count > 1 {
                    "First episode"
                } else {
                    "Episode"
                };
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(left_r)
                        .layout(Layout::top_down(egui::Align::Min)),
                    |ui| {
                        modal_number_field(
                            ui,
                            "ep_dialog_season",
                            tr(ui.ctx(), "Season"),
                            &mut dialog.season,
                            999,
                            col_w,
                            p,
                        );
                    },
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(right_r)
                        .layout(Layout::top_down(egui::Align::Min)),
                    |ui| {
                        modal_number_field(
                            ui,
                            "ep_dialog_episode",
                            tr(ui.ctx(), ep_label),
                            &mut dialog.first_episode,
                            9999,
                            col_w,
                            p,
                        );
                    },
                );

                ui.add_space(12.);
                ui.label(
                    RichText::new(tr(ui.ctx(), "Output"))
                        .font(FontId::new(
                            11.5,
                            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                        ))
                        .color(p.muted),
                );
                ui.add_space(5.);
                let ext = first.path.extension().unwrap_or_default().to_string_lossy();
                let rendered = format!(
                    "{}.{ext}",
                    dialog.format.render_name(
                        name,
                        &engine::episode_name(&first.path, &dialog.format),
                        &first.path.file_stem().unwrap_or_default().to_string_lossy(),
                        dialog.season,
                        dialog.first_episode
                    )
                );
                let (prev_r, prev_resp) =
                    ui.allocate_exact_size(Vec2::new(modal_w, 32.), Sense::hover());
                squircle::paint_squircle(
                    ui.painter(),
                    prev_r,
                    8.0,
                    p.input,
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
                );
                let prev_inner = prev_r.shrink2(Vec2::new(10., 0.));
                let mut prev_child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(prev_inner)
                        .layout(Layout::left_to_right(egui::Align::Center)),
                );
                let prev_lbl_resp = prev_child.add(
                    egui::Label::new(
                        RichText::new(&rendered)
                            .font(FontId::new(
                                12.5,
                                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                            ))
                            .color(p.text),
                    )
                    .truncate(),
                );
                if prev_resp.hovered() || prev_lbl_resp.hovered() {
                    prev_lbl_resp.on_hover_text(&rendered);
                }

                if dialog.entries.len() > dialog.unknown_count {
                    ui.add_space(6.);
                    ui.label(
                        RichText::new(tr(ui.ctx(), "Existing episode numbers are kept."))
                            .size(11.5)
                            .color(p.muted),
                    );
                }
                if let Some(error) = &dialog.error {
                    ui.add_space(6.);
                    let error = tr_message(ui.ctx(), error);
                    ui.label(RichText::new(error).size(11.5).color(p.danger));
                }
                ui.add_space(16.);
                let (cancel, ok) = dialog_buttons(ui, p);
                close |= cancel;
                if ok || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
            });
        if close || response.should_close() {
            self.episode_dialog = None;
        } else if apply {
            self.apply_episode_marker();
        }
    }
    fn episode_title_modal(&mut self, ctx: &Context) {
        let p = self.palette();
        let Some(dialog) = self.episode_title_dialog.as_mut() else {
            return;
        };
        let mut close = false;
        let mut apply = false;
        let response = egui::Modal::new(Id::new("episode_title"))
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1_f32, p.line))
                    .corner_radius(12)
                    .inner_margin(20.),
            )
            .show(ctx, |ui| {
                ui.set_width((ctx.input(|i| i.content_rect().width()) - 80.).clamp(220., 440.));
                ui.horizontal(|ui| {
                    ui.heading(tr(ui.ctx(), "Episode title"));
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.), Sense::hover());
                        if icon_button(ui, rect, "title_close", ActionIcon::Close, p, true, false)
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.spacing_mut().item_spacing.y = 6.;
                let filename = dialog
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                ui.add(egui::Label::new(RichText::new(&filename).color(p.muted)).truncate())
                    .on_hover_text(&filename);
                ui.add_space(6.);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut dialog.title)
                        .desired_width(f32::INFINITY)
                        .margin(Vec2::new(10., 8.))
                        .char_limit(255),
                );
                // Ready to type as soon as the dialog opens.
                if ui.memory(|m| m.focused().is_none()) {
                    edit.request_focus();
                }
                ui.label(
                    RichText::new(tr(ui.ctx(), "Leave empty to omit the episode title."))
                        .size(12.)
                        .color(p.muted),
                );
                if let Some(error) = &dialog.error {
                    let error = tr_message(ui.ctx(), error);
                    ui.label(RichText::new(error).color(p.danger));
                }
                ui.add_space(8.);
                let (cancel, ok) = dialog_buttons(ui, p);
                close |= cancel;
                if ok || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
            });
        if close || response.should_close() {
            self.episode_title_dialog = None;
        } else if apply {
            self.apply_episode_title();
        }
    }
    pub(super) fn table(&mut self, ui: &mut Ui, p: Palette) {
        let compact = is_compact_ui(ui.ctx());
        let header_h = if compact { 30. } else { 38. };
        let height = ui.available_height().max(0.);
        let width = ui.available_width();
        let top = ui.cursor().min;
        let header = Rect::from_min_size(top, Vec2::new(width, header_h));
        ui.painter().line_segment(
            [
                Pos2::new(header.left(), header.bottom().round() + 0.5),
                Pos2::new(header.right(), header.bottom().round() + 0.5),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        );
        for divider in 0..2 {
            let columns = FileColumns::new(
                width,
                self.settings.table_name_ratio,
                self.settings.table_status_width,
            );
            if divider == 1 && !columns.status {
                continue;
            }
            let offsets = columns.offsets();
            let x = top.x + offsets[divider + 1];
            let grip = Rect::from_center_size(
                Pos2::new(x, header.center().y),
                Vec2::new(10., header.height() - 4.),
            );
            let response = ui.interact(
                grip,
                Id::new(("column_divider", divider)),
                Sense::click_and_drag(),
            );
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if response.drag_started() {
                let start = ui
                    .input(|i| i.pointer.press_origin())
                    .unwrap_or(grip.center());
                self.column_drag = Some((divider, x - start.x));
            }
            let reset = response.double_clicked();
            if (response.dragged() || reset)
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let offset = self
                    .column_drag
                    .filter(|(i, _)| *i == divider)
                    .map_or(0., |(_, offset)| offset);
                let position = pointer.x + offset - top.x;
                if divider == 0 {
                    let names = columns.widths[0] + columns.widths[1];
                    let original = if reset {
                        names * 0.5
                    } else {
                        (position - 42.).clamp(columns.minimum_name, names - columns.minimum_name)
                    };
                    if names > 0. {
                        self.settings.table_name_ratio = (original / names).clamp(0.05, 0.95);
                    }
                } else {
                    let available = columns.widths.iter().sum::<f32>();
                    let maximum = (available - columns.widths[0] - columns.minimum_name).max(90.);
                    let status_width = if reset {
                        116_f32.clamp(90., maximum)
                    } else {
                        (available - (position - 42.)).clamp(90., maximum)
                    };
                    self.settings.table_status_width = status_width;
                    self.settings.table_name_ratio =
                        (columns.widths[0] / (available - status_width)).clamp(0.05, 0.95);
                }
            }
            if response.drag_stopped() || reset {
                self.column_drag = None;
                self.save_settings();
            }
            let current = FileColumns::new(
                width,
                self.settings.table_name_ratio,
                self.settings.table_status_width,
            );
            let boundary = top.x + current.offsets()[divider + 1];
            ui.painter().line_segment(
                [
                    Pos2::new(boundary, header.top() + 8.),
                    Pos2::new(boundary, header.bottom() - 8.),
                ],
                Stroke::new(1_f32, p.line),
            );
        }
        let columns = FileColumns::new(
            width,
            self.settings.table_name_ratio,
            self.settings.table_status_width,
        );
        let offsets = columns.offsets();
        let total = self.rows.len();
        let included = self.row_counts().3;
        let all = total > 0 && total == included;
        let some = included > 0;
        let check = Rect::from_center_size(
            Pos2::new(header.left() + 19., header.center().y),
            Vec2::splat(17.),
        );
        squircle::paint_squircle(
            ui.painter(),
            check,
            6.0,
            if some { p.accent_control } else { p.input },
            Stroke::new(
                1.0_f32,
                if some {
                    p.accent_control
                } else if total > 0 {
                    p.muted
                } else {
                    p.line
                },
            ),
        );
        if all {
            icons::checkbox_mark(ui.painter(), check, p.on_control);
        } else if some {
            icons::checkbox_dash(ui.painter(), check, p.on_control);
        }
        let response = ui.interact(
            check.expand(5.),
            Id::new("include_all_header"),
            if total > 0 {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if response
            .on_hover_text(tr(
                ui.ctx(),
                if some {
                    "Exclude all files"
                } else {
                    "Include all files"
                },
            ))
            .clicked()
        {
            self.counts.set(None);
            for row in &mut self.rows {
                row.included = !some;
            }
        }
        for (i, label) in ["Original filename", "New filename", "Status"]
            .into_iter()
            .enumerate()
        {
            if i == 2 && !columns.status {
                continue;
            }
            let rect = Rect::from_min_max(
                Pos2::new(top.x + offsets[i] + 10., header.top()),
                Pos2::new(top.x + offsets[i + 1] - 10., header.bottom()),
            );
            paint_left_font(
                ui,
                rect,
                label,
                p.muted,
                FontId::new(
                    12.,
                    egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                ),
            );
        }
        ui.advance_cursor_after_rect(header);
        let remaining = (height - header_h).max(0.);
        if self.rows.is_empty() {
            if remaining >= 45. {
                ui.painter().text(
                    top + Vec2::new(width / 2., header_h + remaining / 2.),
                    Align2::CENTER_CENTER,
                    tr(
                        ui.ctx(),
                        if self.root.is_some() {
                            "No files match the selected file types"
                        } else {
                            "Choose or drop a folder"
                        },
                    ),
                    FontId::proportional(15.),
                    p.muted,
                );
            }
            ui.allocate_space(Vec2::new(width, remaining));
            return;
        }
        let allow_thumb = self.smoke.is_none();
        if allow_thumb {
            self.media.ensure_ffmpeg_checked(&self.data);
        }
        let show_thumbs = !self.settings.is_compact_list();
        let row_height = if show_thumbs { 40. } else { 26. };
        let thumb_w = 48.;
        let thumb_h = 27.;
        let mut thumb_reqs: Vec<PathBuf> = Vec::new();
        let mut action = None;
        let mut marker_action = None;
        let mut title_action = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(remaining)
            .show_rows(ui, row_height, self.rows.len(), |ui, range| {
                self.max_visible_rows = self.max_visible_rows.max(range.len());
                let mut visible: Vec<(usize, Rect)> = Vec::with_capacity(range.len());
                for index in range {
                    let row = &self.rows[index];
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(width, row_height), Sense::hover());
                    // The row ends at its line but starts at the line above, past the row gap.
                    let mut band = rect;
                    band.min.y -= ui.spacing().item_spacing.y - 1.;
                    let response =
                        ui.interact(band, Id::new(("file_row", &row.source)), Sense::click());
                    if row.highlighted {
                        ui.painter().rect_filled(band, 0, p.button);
                    } else if response.hovered() {
                        ui.painter().rect_filled(band, 0, blend(p.text, p.bg, 0.04));
                    }
                    ui.painter().line_segment(
                        [rect.left_bottom(), rect.right_bottom()],
                        Stroke::new(1.0_f32, p.line),
                    );
                    let cb = Rect::from_center_size(
                        Pos2::new(rect.left() + 19., rect.center().y),
                        Vec2::splat(17.),
                    );
                    squircle::paint_squircle(
                        ui.painter(),
                        cb,
                        6.0,
                        if row.included {
                            p.accent_control
                        } else {
                            p.input
                        },
                        Stroke::new(
                            1.0_f32,
                            if row.included {
                                p.accent_control
                            } else {
                                p.muted
                            },
                        ),
                    );
                    if row.included {
                        icons::checkbox_mark(ui.painter(), cb, p.on_control);
                    }
                    if show_thumbs {
                        let thumb_r = Rect::from_center_size(
                            Pos2::new(
                                rect.left() + offsets[0] + 10. + thumb_w * 0.5,
                                rect.center().y,
                            ),
                            Vec2::new(thumb_w, thumb_h),
                        );
                        let tex = match self.media.thumbs.get(&row.source) {
                            Some(media_views::ThumbState::Ready(h)) => Some(h),
                            _ => None,
                        };
                        media_parts::paint_thumb(ui, thumb_r, tex, p, 4.0, true);
                        if allow_thumb
                            && ui.clip_rect().intersects(rect)
                            && !self.media.thumbs.contains_key(&row.source)
                        {
                            thumb_reqs.push(row.source.clone());
                        }
                    }
                    let check =
                        ui.interact(cb.expand(5.), Id::new(("check", index)), Sense::click());
                    visible.push((index, rect));
                    if self.smoke.is_none() {
                        response.clone().on_hover_ui(|ui| {
                            let card_w = 232.;
                            ui.set_width(card_w);
                            ui.set_max_width(card_w);
                            ui.spacing_mut().item_spacing.y = 0.;
                            let tex = match self.media.thumbs.get(&row.source) {
                                Some(media_views::ThumbState::Ready(h)) => Some(h),
                                _ => None,
                            };
                            if let Some(h) = tex {
                                let img_sz = h.size_vec2();
                                if img_sz.x > 0.0 && img_sz.y > 0.0 {
                                    let s = (card_w / img_sz.x).min(132. / img_sz.y);
                                    let thumb_sz = Vec2::new(
                                        (img_sz.x * s).round().max(48.),
                                        (img_sz.y * s).round().max(48.),
                                    );
                                    let (slot, _) = ui.allocate_exact_size(
                                        Vec2::new(card_w, thumb_sz.y),
                                        Sense::hover(),
                                    );
                                    let pr = Rect::from_center_size(slot.center(), thumb_sz);
                                    media_parts::paint_thumb(ui, pr, Some(h), p, 7.0, true);
                                } else {
                                    let (pr, _) = ui.allocate_exact_size(
                                        Vec2::new(card_w, 126.),
                                        Sense::hover(),
                                    );
                                    media_parts::paint_thumb(ui, pr, None, p, 7.0, false);
                                }
                            } else {
                                let (pr, _) =
                                    ui.allocate_exact_size(Vec2::new(card_w, 126.), Sense::hover());
                                media_parts::paint_thumb(ui, pr, None, p, 7.0, false);
                                if allow_thumb && !self.media.thumbs.contains_key(&row.source) {
                                    thumb_reqs.push(row.source.clone());
                                }
                            }
                            ui.add_space(8.);
                            let semibold_name = FontId::new(
                                12.5,
                                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                            );
                            if row.target.is_some() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&row.output)
                                            .font(semibold_name)
                                            .color(p.text),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(2.);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&row.original).size(11.5).color(p.muted),
                                    )
                                    .wrap(),
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&row.original)
                                            .font(semibold_name)
                                            .color(p.text),
                                    )
                                    .wrap(),
                                );
                                if !row.output.is_empty() && row.output != row.original {
                                    ui.add_space(2.);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(tr(ui.ctx(), &row.output))
                                                .size(11.5)
                                                .color(p.muted),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                            ui.add_space(6.);
                            let (div_r, _) =
                                ui.allocate_exact_size(Vec2::new(card_w, 1.), Sense::hover());
                            let dy = div_r.center().y.round() + 0.5;
                            ui.painter().line_segment(
                                [Pos2::new(div_r.left(), dy), Pos2::new(div_r.right(), dy)],
                                Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
                            );
                            ui.add_space(5.);
                            let kind = tr(
                                ui.ctx(),
                                match row.kind {
                                    engine::MediaKind::Movie => "Movie",
                                    engine::MediaKind::Episode => "Episode",
                                },
                            );
                            let status = tr(ui.ctx(), row.status.as_ref());
                            let meta = if status.is_empty() {
                                kind.to_owned()
                            } else {
                                format!("{kind} · {status}")
                            };
                            ui.label(RichText::new(meta).size(11.).color(if row.ready {
                                p.accent_ink
                            } else {
                                p.muted
                            }));
                        });
                    }
                    response.context_menu(|ui| {
                        let is_movie = row.kind == engine::MediaKind::Movie;
                        let marked = self
                            .media_markers
                            .contains_key(&engine::media_marker_key(&row.source));
                        let mut labels = vec!["Mark as movie", "Mark as episode"];
                        if !is_movie {
                            labels.push("Edit episode title");
                        }
                        if marked {
                            labels.push("Use automatic detection");
                        }
                        let menu_font = FontId::proportional(12.5);
                        let max_lw = labels
                            .iter()
                            .map(|l| {
                                ui.painter()
                                    .layout_no_wrap(
                                        tr(ui.ctx(), l).into(),
                                        menu_font.clone(),
                                        p.text,
                                    )
                                    .size()
                                    .x
                            })
                            .fold(0.0_f32, f32::max);
                        let menu_w = (max_lw + 46.).clamp(168., 224.);
                        ui.set_width(menu_w);
                        ui.set_max_width(menu_w);
                        ui.spacing_mut().item_spacing.y = 2.;
                        if context_menu_item(ui, "Mark as movie", is_movie, p).clicked() {
                            marker_action = Some((index, Some(engine::MediaKind::Movie)));
                            ui.close();
                        }
                        if context_menu_item(ui, "Mark as episode", !is_movie, p).clicked() {
                            marker_action = Some((index, Some(engine::MediaKind::Episode)));
                            ui.close();
                        }
                        if !is_movie || marked {
                            context_menu_divider(ui, p);
                        }
                        if !is_movie
                            && context_menu_item(ui, "Edit episode title", false, p).clicked()
                        {
                            title_action = Some(index);
                            ui.close();
                        }
                        if marked
                            && context_menu_item(ui, "Use automatic detection", false, p).clicked()
                        {
                            marker_action = Some((index, None));
                            ui.close();
                        }
                    });
                    if response.secondary_clicked() && !row.highlighted {
                        action = Some((index, false, Modifiers::NONE));
                    }
                    if check.clicked() {
                        action = Some((index, true, ui.input(|i| i.modifiers)))
                    } else if response.clicked() {
                        action = Some((index, false, ui.input(|i| i.modifiers)))
                    }
                }
                // Paint each text column inside one shared clip rect so egui merges all
                // visible rows per column into 3 clipped primitives instead of 3 per row.
                if let Some(&(_, first_rect)) = visible.first() {
                    let clip = ui.clip_rect();
                    let left = first_rect.left();
                    let thumb_shift = if show_thumbs { thumb_w + 10. } else { 0. };
                    let col0_clip = Rect::from_min_max(
                        Pos2::new(left + offsets[0] + 10. + thumb_shift, clip.top()),
                        Pos2::new(left + offsets[1] - 10., clip.bottom()),
                    )
                    .intersect(clip);
                    let col0_painter = ui.painter().with_clip_rect(col0_clip);
                    let name_font = FontId::proportional(12.);
                    for &(index, rect) in &visible {
                        media_parts::paint_truncated_text(
                            &col0_painter,
                            Pos2::new(
                                rect.left() + offsets[0] + 10. + thumb_shift,
                                rect.center().y,
                            ),
                            offsets[1] - offsets[0] - 20. - thumb_shift,
                            &self.rows[index].original,
                            name_font.clone(),
                            p.text,
                        );
                    }
                    let col1_clip = Rect::from_min_max(
                        Pos2::new(left + offsets[1] + 10., clip.top()),
                        Pos2::new(left + offsets[2] - 10., clip.bottom()),
                    )
                    .intersect(clip);
                    let col1_painter = ui.painter().with_clip_rect(col1_clip);
                    for &(index, rect) in &visible {
                        let row = &self.rows[index];
                        // Without a new name this says why there is none.
                        let (text, color) = if row.target.is_some() {
                            (row.output.as_str(), p.text)
                        } else {
                            (tr(ui.ctx(), &row.output), p.muted)
                        };
                        media_parts::paint_truncated_text(
                            &col1_painter,
                            Pos2::new(rect.left() + offsets[1] + 10., rect.center().y),
                            offsets[2] - offsets[1] - 20.,
                            text,
                            name_font.clone(),
                            color,
                        );
                    }
                    if columns.status {
                        let col2_clip = Rect::from_min_max(
                            Pos2::new(left + offsets[2] + 10., clip.top()),
                            Pos2::new(left + offsets[3] - 10., clip.bottom()),
                        )
                        .intersect(clip);
                        let col2_painter = ui.painter().with_clip_rect(col2_clip);
                        let status_font = FontId::proportional(11.);
                        let ready_color = blend(p.accent_ink, p.text, 0.72);
                        for &(index, rect) in &visible {
                            let row = &self.rows[index];
                            col2_painter.text(
                                Pos2::new(rect.left() + offsets[2] + 10., rect.center().y),
                                Align2::LEFT_CENTER,
                                tr(ui.ctx(), row.status.as_ref()),
                                status_font.clone(),
                                if row.ready { ready_color } else { p.muted },
                            );
                        }
                    }
                }
            });
        let batch: Vec<_> = thumb_reqs.into_iter().map(|p| (p, None)).collect();
        self.media
            .request_thumbs_batch(batch, allow_thumb, ui.ctx());
        if let Some((i, c, m)) = action {
            self.select(i, c, m);
        }
        if let Some((index, kind)) = marker_action {
            self.set_media_marker(index, kind);
        }
        if let Some(index) = title_action {
            self.edit_episode_title(index);
        }
    }
    /// Opening title card: the quote alone, large, rising in line by line.
    /// The lines sink away, then the logo and the greeting drop into place on
    /// springs. Everything is sized from the page, so the composition takes up
    /// the same share of a small window and a full screen.
    pub(super) fn welcome_ui(&mut self, ui: &Ui) {
        use egui::emath::GuiRounding as _;
        // Title card timing, in seconds.
        const CARD_OUT: f32 = 3.4;
        const PAGE_AT: f32 = 3.95;
        // Spring entrance: when each piece starts, and when everything has settled.
        const DELAYS: [f32; 2] = [0.15, 0.27];
        const END: f32 = PAGE_AT + 1.3;
        // Allo's cap height as a share of the font size.
        const CAP: f32 = 0.73;
        // Sizes at the default window, whose page measures 884 by 702.
        const PAGE: Vec2 = Vec2::new(884., 702.);
        const QUOTE: f32 = 44.;
        const TITLE: f32 = 60.;
        const MARK: f32 = 84.;
        const GAP: f32 = 24.;
        // Tracking, as a share of the font size.
        const QUOTE_TRACK: f32 = -0.01;
        const TITLE_TRACK: f32 = -0.026;

        let p = self.palette();
        let ctx = ui.ctx().clone();
        // The whole panel, not the padded content box, so centred means centred.
        let area = ctx.available_rect();
        let ppp = ctx.pixels_per_point();

        // Elapsed time is accumulated with a capped step, so a slow first
        // frame (startup work) or a stalled window can't skip the opening.
        let now = ui.input(|i| i.time);
        let clock_id = Id::new("welcome_sequence_clock");
        let (mut t, last) = ctx.data(|d| d.get_temp::<(f32, f64)>(clock_id).unwrap_or((0., now)));
        t += ((now - last) as f32).clamp(0., 1. / 20.);
        let skip = ui.input(|i| {
            i.pointer.any_click()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|pos| area.contains(pos))
        });
        if skip {
            t = t.max(END);
        }
        ctx.data_mut(|d| d.insert_temp(clock_id, (t, now)));
        // Repaint only while something moves; the settled page costs nothing.
        if t < END {
            ctx.request_repaint();
        }
        let progress = |at: f32, dur: f32| ((t - at) / dur).clamp(0., 1.);
        let ease_out = |x: f32, power: i32| 1. - (1. - x).powi(power);
        // Damped spring from 0 to 1: overshoots slightly, then settles.
        let spring = |x: f32| {
            if x <= 0. {
                return 0.;
            }
            let (zeta, w) = (0.55f32, 14f32);
            let wd = w * (1. - zeta * zeta).sqrt();
            1. - (-zeta * w * x).exp() * ((wd * x).cos() + (zeta * w / wd) * (wd * x).sin())
        };

        let accent = p.accent_ink;
        // Words use the placeholder colour so each draw picks its own colour;
        // the quote marks keep the accent.
        let layout = |text: &str, open: bool, close: bool, family: &str, size: f32, track: f32| {
            let mut job = egui::text::LayoutJob::default();
            let fmt = |c: Color32| egui::text::TextFormat {
                font_id: FontId::new(size, egui::FontFamily::Name(family.into())),
                color: c,
                extra_letter_spacing: track * size,
                ..Default::default()
            };
            if open {
                job.append("\u{201C}", 0.0, fmt(accent));
            }
            job.append(text, 0.0, fmt(Color32::PLACEHOLDER));
            if close {
                job.append("\u{201D}", 0.0, fmt(accent));
            }
            ctx.fonts_mut(|f| f.layout_job(job))
        };
        // Distance from a galley's top to its first baseline.
        let baseline = |g: &egui::Galley| {
            g.rows
                .first()
                .and_then(|r| r.row.glyphs.first().map(|gl| r.pos.y + gl.pos.y))
                .unwrap_or(g.size().y * 0.8)
        };
        // Scale with the page's area, then hold back if the width runs out.
        let scale = (area.area() / (PAGE.x * PAGE.y)).sqrt().clamp(0.6, 3.5);
        let room = area.width() * 0.86;
        let fit = |width: f32| scale * (room / width.max(1.)).min(1.);
        let center = area.center();

        // Part 2 is measured first so the logo is ready before it is needed.
        let welcome = tr(&ctx, "Welcome to Ars!");
        let greeting = |s: f32| {
            let size = (TITLE * s).floor();
            let family = crate::i18n::FAMILY_BRAND;
            (
                size,
                layout(welcome, false, false, family, size, TITLE_TRACK),
            )
        };
        let lockup_w = |g: &egui::Galley, s: f32| (MARK + GAP) * s + g.mesh_bounds.width();
        let mut s = scale;
        let (mut title_size, mut title) = greeting(s);
        let width = lockup_w(&title, s);
        if width > room {
            s = fit(width);
            (title_size, title) = greeting(s);
        }
        self.prepare_welcome_logo(&ctx, MARK * s);

        // Part 1: the quote alone as a title card.
        if t < PAGE_AT {
            let segments = [
                ("Beauty is a waste,", true, false),
                ("when the beholder", false, false),
                ("has no taste", false, true),
            ];
            let lines = |size: f32| {
                segments.map(|(l, o, c)| {
                    layout(l, o, c, crate::i18n::FAMILY_SEMIBOLD, size, QUOTE_TRACK)
                })
            };
            let mut size = (QUOTE * scale).floor();
            let mut rows = lines(size);
            let widest = rows
                .iter()
                .map(|g| g.mesh_bounds.width())
                .fold(0., f32::max);
            if widest > room {
                size = (QUOTE * fit(widest)).floor();
                rows = lines(size);
            }
            let step = (size * 1.14).round();
            let first_base = center.y - (step * 2. + CAP * size) * 0.5 + CAP * size;
            for (i, g) in rows.into_iter().enumerate() {
                let base = first_base + step * i as f32;
                // Each line rises out of its own slot, holds, then sinks back.
                let rise = ease_out(progress(0.15 + 0.18 * i as f32, 0.9), 4);
                let sink = progress(CARD_OUT + 0.07 * i as f32, 0.4);
                let drop = ((1. - rise) + sink * sink * sink) * size * 1.35;
                let slot = Rect::from_min_max(
                    Pos2::new(area.left(), base - size * 1.05),
                    Pos2::new(area.right(), base + size * 0.32),
                );
                let painter = ui.painter().with_clip_rect(slot.intersect(ui.clip_rect()));
                let pos = Pos2::new(
                    center.x - g.mesh_bounds.center().x,
                    base + drop - baseline(&g),
                );
                painter.galley(pos.round_to_pixels(ppp), g, p.text);
            }
            return;
        }

        // Part 2: the logo and the greeting on one line, centred as a pair by
        // what is actually visible. The logo lines up with the capitals.
        let t = t - PAGE_AT;
        let left = center.x - lockup_w(&title, s) * 0.5;
        // Each piece drops in from slightly above and springs into place.
        let enter = |i: usize| {
            let x = t - DELAYS[i];
            ((x * 6.).clamp(0., 1.), (1. - spring(x)) * -26. * s)
        };

        let (alpha, dy) = enter(0);
        if alpha > 0.
            && let Some(logo) = &self.welcome_logo
        {
            let size = logo.size_vec2() / ppp;
            let pos = Pos2::new(left, center.y - MARK * s * 0.5 + dy)
                - WELCOME_LOGO_INK.min.to_vec2() * size.x;
            egui::Image::new((logo.id(), size))
                .tint(Color32::from_white_alpha((alpha * 255.) as u8))
                .paint_at(ui, Rect::from_min_size(pos.round_to_pixels(ppp), size));
        }

        let (alpha, dy) = enter(1);
        if alpha > 0. {
            let mut painter = ui.painter().clone();
            painter.multiply_opacity(alpha);
            let pos = Pos2::new(
                left + (MARK + GAP) * s - title.mesh_bounds.left(),
                center.y + CAP * title_size * 0.5 + dy - baseline(&title),
            );
            painter.galley(pos.round_to_pixels(ppp), title, p.text);
        }
    }
    /// Keeps the welcome logo at the exact pixel size it is drawn at, so it
    /// stays sharp at any window size. `mark` is the visible height in points.
    fn prepare_welcome_logo(&mut self, ctx: &Context, mark: f32) {
        let px = (mark * ctx.pixels_per_point() / WELCOME_LOGO_INK.height())
            .round()
            .clamp(16., 2048.) as usize;
        if self
            .welcome_logo
            .as_ref()
            .is_some_and(|l| l.size()[0] == px)
        {
            return;
        }
        let source = image::load_from_memory(include_bytes!("../../assets/welcome-logo.png"))
            .expect("Embedded welcome logo")
            .to_rgba8();
        let scaled = crate::resize_icon_lanczos(&source, px as u32);
        let image = egui::ColorImage::from_rgba_unmultiplied([px, px], scaled.as_raw());
        self.welcome_logo =
            Some(ctx.load_texture("ars-welcome-logo", image, egui::TextureOptions::LINEAR));
    }
    fn language_picker(&mut self, ui: &mut Ui, p: Palette) {
        let compact = is_compact_ui(ui.ctx());
        let trigger_h = if compact { 28. } else { 34. };
        let trigger_w = ui.available_width().min(320.);
        let (trigger_rect, trigger) =
            ui.allocate_exact_size(Vec2::new(trigger_w, trigger_h), Sense::click());
        let popup_id = egui::Popup::default_response_id(&trigger);
        let popup_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        let was_open_id = Id::new("lang_popup_was_open");
        let was_open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(was_open_id))
            .unwrap_or(false);
        if was_open && !popup_open {
            self.lang_search.clear();
        }
        ui.ctx()
            .data_mut(|d| d.insert_temp(was_open_id, popup_open));

        let hovered = trigger.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let fill = if popup_open {
            blend(p.accent_fill, p.button, 0.55)
        } else if hovered {
            blend(p.text, p.button, 0.08)
        } else {
            p.button
        };
        let border = if popup_open {
            p.accent_ink
        } else if hovered || trigger.has_focus() {
            blend(p.accent_ink, p.line, 0.35)
        } else {
            p.line
        };
        squircle::paint_squircle(
            ui.painter(),
            trigger_rect,
            11.0,
            fill,
            Stroke::new(1.0_f32, border),
        );
        let current_name = crate::i18n::language_name(&self.settings.language);
        ui.painter().text(
            Pos2::new(trigger_rect.left() + 12., trigger_rect.center().y),
            Align2::LEFT_CENTER,
            current_name,
            FontId::proportional(13.),
            p.text,
        );
        icons::chevron_down(
            ui.painter(),
            Pos2::new(trigger_rect.right() - 15., trigger_rect.center().y),
            if popup_open || hovered {
                p.accent_ink
            } else {
                p.muted
            },
        );
        trigger.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, current_name)
        });

        let mut scroll_target: Option<usize> = None;
        let mut close_popup = false;
        let can_type_ahead = popup_open || trigger.has_focus();
        if can_type_ahead {
            let mut events = Vec::new();
            ui.ctx().input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Text(text) => events.push((Some(text.clone()), None)),
                        egui::Event::Key {
                            key, pressed: true, ..
                        } if matches!(
                            key,
                            egui::Key::Backspace
                                | egui::Key::ArrowDown
                                | egui::Key::ArrowUp
                                | egui::Key::Enter
                                | egui::Key::Escape
                        ) =>
                        {
                            events.push((None, Some(*key)));
                        }
                        _ => {}
                    }
                }
            });
            for (text, key) in events {
                if let Some(text) = text {
                    let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !filtered.is_empty() {
                        if self.lang_search_at.elapsed() > Duration::from_millis(900) {
                            self.lang_search.clear();
                        }
                        self.lang_search.push_str(&filtered);
                        self.lang_search_at = Instant::now();
                        if let Some(idx) = match_language_query(&self.lang_search) {
                            self.settings.language = crate::i18n::LANGUAGES[idx].0.to_string();
                            scroll_target = Some(idx);
                        }
                    }
                } else if let Some(key) = key {
                    match key {
                        egui::Key::Backspace => {
                            self.lang_search.pop();
                            self.lang_search_at = Instant::now();
                            if !self.lang_search.is_empty()
                                && let Some(idx) = match_language_query(&self.lang_search)
                            {
                                self.settings.language = crate::i18n::LANGUAGES[idx].0.to_string();
                                scroll_target = Some(idx);
                            }
                        }
                        egui::Key::ArrowDown | egui::Key::ArrowUp => {
                            let len = crate::i18n::LANGUAGES.len();
                            if len > 0 {
                                let cur = crate::i18n::LANGUAGES
                                    .iter()
                                    .position(|(code, _)| *code == self.settings.language)
                                    .unwrap_or(0);
                                let next = if key == egui::Key::ArrowDown {
                                    (cur + 1) % len
                                } else {
                                    (cur + len - 1) % len
                                };
                                self.settings.language = crate::i18n::LANGUAGES[next].0.to_string();
                                scroll_target = Some(next);
                            }
                        }
                        egui::Key::Enter | egui::Key::Escape => {
                            if popup_open {
                                close_popup = true;
                            }
                            self.lang_search.clear();
                        }
                        _ => {}
                    }
                }
            }
        }

        if close_popup {
            egui::Popup::close_id(ui.ctx(), popup_id);
        }

        egui::Popup::menu(&trigger)
            .id(popup_id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(10)
                    .inner_margin(6.),
            )
            .show(|ui| {
                ui.set_width((trigger_w - 12.).max(180.));
                let mut picked = false;
                egui::ScrollArea::vertical()
                    .max_height(260.)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        let row_h = if compact { 26. } else { 30. };
                        for (idx, (code, name)) in crate::i18n::LANGUAGES.iter().enumerate() {
                            let selected = self.settings.language == *code;
                            let (row, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), row_h),
                                Sense::click(),
                            );
                            if scroll_target == Some(idx) {
                                resp.scroll_to_me(Some(egui::Align::Center));
                            }
                            let row_hov = resp.hovered();
                            if row_hov {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if selected || row_hov {
                                squircle::paint_squircle_filled(
                                    ui.painter(),
                                    row,
                                    7.0,
                                    if selected {
                                        p.selected
                                    } else {
                                        blend(p.text, p.surface, 0.06)
                                    },
                                );
                            }
                            ui.painter().text(
                                Pos2::new(row.left() + 10., row.center().y),
                                Align2::LEFT_CENTER,
                                *name,
                                FontId::proportional(13.),
                                if selected { p.accent_ink } else { p.text },
                            );
                            if resp.clicked() {
                                self.settings.language = (*code).to_string();
                                picked = true;
                            }
                        }
                    });
                if picked {
                    self.lang_search.clear();
                    ui.close();
                }
            });
    }
    pub(super) fn settings_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let area = ui.available_rect_before_wrap();
        let wide = area.width() >= 700.;
        let left_w = if wide {
            ((area.width() - 40.) * 0.555).round()
        } else {
            area.width()
        };
        let column = |ui: &mut Ui, x: f32, y: f32, w: f32| {
            let size = Vec2::new(w, area.height().max(100.));
            let mut column = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(Pos2::new(x, y), size))
                    .layout(Layout::top_down(egui::Align::Min)),
            );
            column.spacing_mut().item_spacing.y = 0.;
            column.add_space(8.);
            column
        };
        let mut left = column(ui, area.left(), area.top(), left_w);
        self.appearance_settings(&mut left, p);
        self.apply_preferences(ui.ctx());
        let (x, y) = if wide {
            (area.left() + left_w + 40., area.top())
        } else {
            (area.left(), left.min_rect().bottom() + 30.)
        };
        let mut right = column(ui, x, y, area.right() - x);
        self.system_settings(&mut right, p);
        if wide {
            let x = (area.left() + left_w + 20.).round() + 0.5;
            let bottom = ui.clip_rect().bottom() - 4.;
            ui.painter().line_segment(
                [Pos2::new(x, area.top()), Pos2::new(x, bottom)],
                Stroke::new(1.0_f32, p.line.gamma_multiply(0.5)),
            );
        }
        let used = left.min_rect().union(right.min_rect());
        ui.advance_cursor_after_rect(used);
    }

    /// Dark or light, the language and the size of everything.
    fn appearance_settings(&mut self, ui: &mut Ui, p: Palette) {
        let compact = is_compact_ui(ui.ctx());
        section_heading(ui, "Settings", p);
        ui.add_space(if compact { 14. } else { 22. });
        let gap = 22.;
        let card = Vec2::new(((ui.available_width() - gap) * 0.5).min(150.), 92.);
        let (cards, _) =
            ui.allocate_exact_size(Vec2::new(card.x * 2. + gap, card.y + 26.), Sense::hover());
        for (i, dark) in [true, false].into_iter().enumerate() {
            let at = cards.min + Vec2::new((card.x + gap) * i as f32, 0.);
            if theme_card(
                ui,
                Rect::from_min_size(at, card),
                dark,
                self.settings.dark_mode,
                p,
            ) {
                self.settings.dark_mode = dark;
            }
        }
        ui.add_space(if compact { 10. } else { 18. });
        let row_h = if compact { 38. } else { 46. };

        let row = settings_row(ui, "Language", row_h, 200., p);
        let picker = Rect::from_min_max(
            Pos2::new(
                row.right() - 190.,
                row.center().y - if compact { 14. } else { 16. },
            ),
            row.right_bottom(),
        );
        let mut place = ui.new_child(egui::UiBuilder::new().max_rect(picker));
        self.language_picker(&mut place, p);

        let row = settings_row(ui, "Text and button size", row_h, 120., p);
        let mut place = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(row.translate(Vec2::new(6., 0.)))
                .layout(Layout::right_to_left(egui::Align::Center)),
        );
        self.zoom_control(&mut place, p);

        let row = settings_row(ui, "Compact spacing", row_h, 60., p);
        let resp = ui.interact(row, Id::new("compact_spacing"), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            self.settings.compact_ui = !self.settings.compact_ui;
        }
        let track = Rect::from_center_size(
            Pos2::new(row.right() - 19., row.center().y),
            Vec2::new(38., 22.),
        );
        let on = self.settings.compact_ui;
        paint_switch(ui, track, resp.id, on, p);
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, "Compact spacing")
        });
    }

    fn zoom_control(&mut self, ui: &mut Ui, p: Palette) {
        let h = if is_compact_ui(ui.ctx()) { 26. } else { 32. };
        let size = Vec2::new(28., h);
        ui.spacing_mut().item_spacing.x = 2.;
        if symbol_button(ui, "zoom_in", "Zoom in", size, p, icons::plus).clicked() {
            self.settings.zoom_percent = (self.settings.zoom_percent + 10).min(200);
            self.sync_zoom(ui.ctx());
        }
        let label = format!("{}%", (self.effective_zoom * 100.).round());
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(50., h), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let fill = blend(p.text, p.bg, 0.08);
            squircle::paint_squircle_filled(ui.painter(), rect, 8.0, fill);
        }
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            &label,
            button_font(),
            p.text,
        );
        if resp.on_hover_text(tr(ui.ctx(), "Reset zoom")).clicked() {
            self.settings.zoom_percent = 100;
            self.sync_zoom(ui.ctx());
        }
        if symbol_button(ui, "zoom_out", "Zoom out", size, p, icons::minus).clicked() {
            self.settings.zoom_percent = self.settings.zoom_percent.saturating_sub(10).max(75);
            self.sync_zoom(ui.ctx());
        }
    }

    /// The right-click menu, repair and uninstall.
    fn system_settings(&mut self, ui: &mut Ui, p: Palette) {
        let idle = !self.busy && self.preview.is_none();
        if !cfg!(windows) {
            section_heading(ui, "Ars", p);
            ui.add_space(8.);
            let caption = "Reloads your settings and files.";
            if system_row(ui, "Repair Ars", Some(caption), "Repair", idle, p) {
                self.repair(ui.ctx());
            }
            ui.add_space(22.);
            self.updates_settings(ui, p);
            return;
        }
        section_heading(ui, "Windows", p);
        ui.add_space(8.);
        let folder = self.uninstaller.as_ref().and_then(|p| p.parent());
        let folder = folder.map(PathBuf::from);
        self.integration.poll(folder.clone(), ui.ctx());
        let pending = self.integration.pending;
        let on = self.integration.enabled;
        const NOT_INSTALLED: &str = "Available after installing Ars with setup.";

        let caption = if !self.integration.message.is_empty() {
            Some(self.integration.message.clone())
        } else if folder.is_none() {
            Some(NOT_INSTALLED.to_owned())
        } else if on {
            None
        } else {
            Some("Shows it at the top. Windows may ask for permission.".to_owned())
        };
        let button = if pending {
            "Working…"
        } else if on {
            "Turn off"
        } else {
            "Turn on"
        };
        let title = "Ars in the right-click menu";
        let can = folder.is_some() && !pending;
        if system_row(ui, title, caption.as_deref(), button, can, p)
            && let Some(folder) = &folder
        {
            self.integration.start(folder.clone(), Some(!on));
        }

        let enabled = folder.is_some() && idle && !pending;
        let caption = "Fixes the right-click menu and reloads your settings.";
        if system_row(ui, "Repair Ars", Some(caption), "Repair", enabled, p) {
            self.repair(ui.ctx());
        }
        let caption = "Your videos stay.";
        if system_row(ui, "Uninstall Ars", Some(caption), "Uninstall", enabled, p)
            && let Some(path) = &self.uninstaller
        {
            match uninstall::launch(path, std::process::id()) {
                Ok(()) => {
                    self.plan_due = None;
                    self.folder_due = None;
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
                Err(error) => self.uninstall_error = error,
            }
        }
        if !self.uninstall_error.is_empty() {
            ui.add_space(10.);
            let error = tr_message(ui.ctx(), &self.uninstall_error);
            ui.label(RichText::new(error).color(p.danger));
        }

        ui.add_space(22.);
        self.updates_settings(ui, p);

        #[cfg(windows)]
        {
            ui.add_space(22.);
            self.editor_plugins_settings(ui, folder.as_deref(), p);
        }
    }

    fn updates_settings(&mut self, ui: &mut Ui, p: Palette) {
        let compact = is_compact_ui(ui.ctx());
        let row_h = if compact { 38. } else { 46. };
        section_heading(ui, "Updates", p);
        ui.add_space(8.);

        let row = settings_row(ui, "Notify about new updates", row_h, 60., p);
        let resp = ui.interact(row, Id::new("auto_update_check"), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let on = self.updates.prefs.auto_check;
        if resp.clicked() {
            self.updates.set_auto_check(!on);
        }
        let track = Rect::from_center_size(
            Pos2::new(row.right() - 19., row.center().y),
            Vec2::new(38., 22.),
        );
        paint_switch(ui, track, resp.id, self.updates.prefs.auto_check, p);

        if let Some(info) = self.updates.available_update().cloned() {
            let title =
                tr(ui.ctx(), "Ars {version} is available.").replace("{version}", &info.version);
            let caption = if cfg!(windows) {
                "Includes Ars and the bundled editor plugins."
            } else {
                "A new release is ready on GitHub."
            };
            if system_row(ui, &title, Some(caption), "Download", true, p)
                && crate::updates::is_trusted_release_url(&info.url)
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&info.url));
            }
        } else {
            let title = format!("Ars v{APP_VERSION}");
            let checking = self.updates.is_checking();
            let caption = match self.updates.notice {
                crate::updates::UpdateNotice::Checking => "Checking for updates…",
                crate::updates::UpdateNotice::UpToDate => "You are up to date.",
                crate::updates::UpdateNotice::Failed => "Could not check for updates.",
                _ => "Checks GitHub releases automatically.",
            };
            let btn = if checking { "Checking…" } else { "Check" };
            if system_row(ui, &title, Some(caption), btn, !checking, p) {
                self.updates.check_now(ui.ctx());
            }
        }
    }

    #[cfg(windows)]
    fn editor_plugins_settings(&mut self, ui: &mut Ui, app_root: Option<&Path>, p: Palette) {
        self.editor_plugins.ensure_scanned(app_root);
        section_heading(ui, "Video editors", p);
        ui.add_space(8.);

        // After Effects
        let has_ae = self.editor_plugins.plugin_source.is_some();
        let ae_installs = self.editor_plugins.ae_installs.clone();
        if ae_installs.is_empty() {
            let caption = if has_ae {
                "No After Effects folder found automatically. Choose its Plug-ins folder to connect Ars."
            } else {
                "Ars.aex was not found beside Ars. Reinstall Ars to restore it."
            };
            if system_row(ui, "After Effects", Some(caption), "Browse", has_ae, p)
                && let Some(dir) = rfd::FileDialog::new()
                    .set_title(tr(ui.ctx(), "Select After Effects Plug-ins folder"))
                    .pick_folder()
            {
                self.editor_plugins.install_to(&dir);
            }
        } else {
            for inst in ae_installs {
                let (caption, btn, do_install) = if inst.installed && inst.installed_outdated {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Update available"),
                            inst.plugin_dir.display()
                        ),
                        "Update",
                        true,
                    )
                } else if inst.installed {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Installed"),
                            inst.plugin_dir.display()
                        ),
                        "Remove",
                        false,
                    )
                } else {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Not installed"),
                            inst.plugin_dir.display()
                        ),
                        "Install",
                        true,
                    )
                };
                if system_row(
                    ui,
                    &inst.label,
                    Some(&caption),
                    btn,
                    has_ae || inst.installed,
                    p,
                ) {
                    if do_install {
                        self.editor_plugins.install_to(&inst.plugin_dir);
                    } else {
                        self.editor_plugins.remove_from(&inst.plugin_dir);
                    }
                }
            }
        }

        // Premiere Pro & Media Encoder
        let has_pr = self.editor_plugins.premiere_sources.all_available();
        let pr_installs = self.editor_plugins.premiere_installs.clone();
        if pr_installs.is_empty() {
            let caption = if has_pr {
                "No Premiere Pro folder found automatically. Choose its MediaCore or Plug-ins folder to connect Ars."
            } else {
                "Premiere Pro plugins were not found beside Ars. Reinstall Ars to restore them."
            };
            if system_row(
                ui,
                "Premiere Pro & Media Encoder",
                Some(caption),
                "Browse",
                has_pr,
                p,
            ) && let Some(dir) = rfd::FileDialog::new()
                .set_title(tr(
                    ui.ctx(),
                    "Select Premiere Pro MediaCore or Plug-ins folder",
                ))
                .pick_folder()
            {
                self.editor_plugins.install_premiere_to(&dir);
            }
        } else {
            for inst in pr_installs {
                let (caption, btn, do_install) = if inst.installed && inst.installed_outdated {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Update available"),
                            inst.plugin_dir.display()
                        ),
                        "Update",
                        true,
                    )
                } else if inst.installed {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Installed"),
                            inst.plugin_dir.display()
                        ),
                        "Remove",
                        false,
                    )
                } else {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Not installed"),
                            inst.plugin_dir.display()
                        ),
                        "Install",
                        true,
                    )
                };
                if system_row(
                    ui,
                    &inst.label,
                    Some(&caption),
                    btn,
                    has_pr || inst.installed,
                    p,
                ) {
                    if do_install {
                        self.editor_plugins.install_premiere_to(&inst.plugin_dir);
                    } else {
                        self.editor_plugins.remove_premiere_from(&inst.plugin_dir);
                    }
                }
            }
        }

        // EffectCraft
        let has_ec = self.editor_plugins.effectcraft_source.is_some();
        let detected_ec: Vec<_> = self
            .editor_plugins
            .effectcraft_installs
            .iter()
            .filter(|i| i.detected || i.installed)
            .cloned()
            .collect();
        if detected_ec.is_empty() {
            let caption = if has_ec {
                "EffectCraft was not detected yet. Choose its helpers folder to connect Ars."
            } else {
                "Ars.exe was not found. Reinstall Ars to restore EffectCraft support."
            };
            if system_row(ui, "EffectCraft", Some(caption), "Browse", has_ec, p)
                && let Some(dir) = rfd::FileDialog::new()
                    .set_title(tr(ui.ctx(), "Select EffectCraft helpers folder"))
                    .pick_folder()
            {
                self.editor_plugins.install_effectcraft_to(&dir);
            }
        } else {
            for inst in detected_ec {
                let (caption, btn, do_install) = if inst.installed && inst.installed_outdated {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Update available"),
                            inst.helpers_dir.display()
                        ),
                        "Update",
                        true,
                    )
                } else if inst.installed {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Installed"),
                            inst.helpers_dir.display()
                        ),
                        "Remove",
                        false,
                    )
                } else {
                    (
                        format!(
                            "{} · {}",
                            tr(ui.ctx(), "Not installed"),
                            inst.helpers_dir.display()
                        ),
                        "Install",
                        true,
                    )
                };
                if system_row(
                    ui,
                    &inst.label,
                    Some(&caption),
                    btn,
                    has_ec || inst.installed,
                    p,
                ) {
                    if do_install {
                        self.editor_plugins
                            .install_effectcraft_to(&inst.helpers_dir);
                    } else {
                        self.editor_plugins
                            .remove_effectcraft_from(&inst.helpers_dir);
                    }
                }
            }
        }

        if has_ae || has_pr || has_ec {
            let caption = "Connect a portable After Effects, Premiere Pro, or EffectCraft folder.";
            if system_row(ui, "Custom editor folder", Some(caption), "Browse", true, p)
                && let Some(dir) = rfd::FileDialog::new()
                    .set_title(tr(ui.ctx(), "Select editor plugin folder"))
                    .pick_folder()
            {
                self.editor_plugins.install_custom_folder(&dir);
            }
        }

        if !self.editor_plugins.status.is_empty() {
            ui.add_space(8.);
            let col = if self.editor_plugins.error {
                p.danger
            } else {
                p.muted
            };
            ui.add(
                egui::Label::new(
                    RichText::new(&self.editor_plugins.status)
                        .size(12.)
                        .color(col),
                )
                .wrap(),
            );
        }
    }

    pub(super) fn configuration_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let input_h: f32 = if compact { 30. } else { 36. };
        let btn_h: f32 = if compact { 28. } else { 34. };
        let mut dragging = false;
        let mut open_faq = None;
        let tab_id = Id::new("naming_style_tab_movies");
        let mut show_movies = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(tab_id))
            .unwrap_or(false);
        let ns_heading_size = if compact { 15.5 } else { 17.5 };
        let ns_heading_font = FontId::new(
            ns_heading_size,
            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
        );
        let (ns_row, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), ns_heading_size + 2.),
            Sense::hover(),
        );
        let ns_galley =
            ui.painter()
                .layout_no_wrap(tr(ui.ctx(), "Name style").into(), ns_heading_font, p.text);
        ui.painter().galley(
            Pos2::new(ns_row.left(), ns_row.center().y - ns_galley.size().y * 0.5),
            ns_galley,
            p.text,
        );
        ui.add_space(6.);
        card(ui, p, |ui| {
            ui.spacing_mut().item_spacing.y = if compact { 6. } else { 8. };
            let rules = &self.settings.replace_rules;
            if self
                .format_cache
                .as_ref()
                .is_none_or(|(text, cached_rules, _)| {
                    text != &self.format_draft || cached_rules != &self.settings.replace_rules
                })
            {
                self.format_cache = Some((
                    self.format_draft.clone(),
                    self.settings.replace_rules.clone(),
                    naming::Format::parse_with_rules(&self.format_draft, rules),
                ));
            }
            let (episode_valid, episode_preview, episode_error) =
                match &self.format_cache.as_ref().unwrap().2 {
                    Ok(format) => {
                        let name = if self.series.trim().is_empty() {
                            "Ars"
                        } else {
                            self.series.trim()
                        };
                        let sample_meta = naming::MediaMeta::sample_episode();
                        let sample_orig = format!("[SubsPlease] {name} - 09 (1080p BluRay HEVC)");
                        let preview = format!(
                            "{}.mkv",
                            format.render_with_meta(
                                name,
                                "Beyond Journey's End",
                                &sample_orig,
                                1,
                                9,
                                &sample_meta,
                            )
                        );
                        (true, Some(preview), None)
                    }
                    Err(error) => (false, None, Some(error.clone())),
                };
            if self
                .movie_format_cache
                .as_ref()
                .is_none_or(|(text, cached_rules, _)| {
                    text != &self.movie_format_draft || cached_rules != &self.settings.replace_rules
                })
            {
                self.movie_format_cache = Some((
                    self.movie_format_draft.clone(),
                    self.settings.replace_rules.clone(),
                    naming::MovieFormat::parse_with_rules(&self.movie_format_draft, rules),
                ));
            }
            let (movie_valid, movie_preview, movie_error) =
                match &self.movie_format_cache.as_ref().unwrap().2 {
                    Ok(format) => {
                        let movie_name = if self.series.trim().is_empty() {
                            "Ars"
                        } else {
                            self.series.trim()
                        };
                        let sample_meta = naming::MediaMeta::sample_movie();
                        let sample_orig =
                            format!("{movie_name} (2001) [1080p BluRay HEVC Remastered]");
                        let preview = format!(
                            "{}.mkv",
                            format.render_with_meta(movie_name, &sample_orig, &sample_meta)
                        );
                        (true, Some(preview), None)
                    }
                    Err(error) => (false, None, Some(error.clone())),
                };

            let active_preview = if show_movies {
                movie_preview
            } else {
                episode_preview
            };
            let presets = if show_movies {
                naming::MOVIE_PRESETS
            } else {
                naming::EPISODE_PRESETS
            };
            let pending = (self.format_draft != self.settings.number_format
                || self.movie_format_draft != self.settings.movie_format)
                && episode_valid
                && movie_valid;
            let active_draft = if show_movies {
                &mut self.movie_format_draft
            } else {
                &mut self.format_draft
            };
            // Row 1: Episodes | Movies underline tabs + right-aligned live preview
            let tab_h = if compact { 26. } else { 30. };
            let tab_font = FontId::new(
                13.0,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            );
            let (bar, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), tab_h), Sense::hover());
            let hy = bar.bottom() - 0.5;
            ui.painter().line_segment(
                [Pos2::new(bar.left(), hy), Pos2::new(bar.right(), hy)],
                Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
            );
            let epi_lbl = tr(ui.ctx(), "Episodes");
            let mov_lbl = tr(ui.ctx(), "Movies");
            let epi_w = ui
                .painter()
                .layout_no_wrap(epi_lbl.into(), tab_font.clone(), p.text)
                .size()
                .x;
            let mov_w = ui
                .painter()
                .layout_no_wrap(mov_lbl.into(), tab_font.clone(), p.text)
                .size()
                .x;
            let epi_rect = Rect::from_min_size(bar.min, Vec2::new(epi_w, tab_h));
            let mov_rect = Rect::from_min_size(
                Pos2::new(epi_rect.right() + 18., bar.top()),
                Vec2::new(mov_w, tab_h),
            );
            let draw_ns_tab = |r: Rect, id: &str, text: &str, active: bool| -> bool {
                let resp = ui.interact(r, Id::new(id), Sense::click());
                let hovered = resp.hovered();
                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                ui.painter().text(
                    Pos2::new(r.left(), r.center().y - 1.),
                    Align2::LEFT_CENTER,
                    text,
                    tab_font.clone(),
                    if active || hovered { p.text } else { p.muted },
                );
                if active {
                    ui.painter().rect_filled(
                        Rect::from_min_max(
                            Pos2::new(r.left(), r.bottom() - 2.),
                            Pos2::new(r.right(), r.bottom()),
                        ),
                        1.0,
                        p.accent_control,
                    );
                }
                resp.clicked()
            };
            if draw_ns_tab(epi_rect, "naming_tab_episodes", epi_lbl, !show_movies) {
                show_movies = false;
                ui.ctx().data_mut(|d| d.insert_temp(tab_id, show_movies));
            }
            if draw_ns_tab(mov_rect, "naming_tab_movies", mov_lbl, show_movies) {
                show_movies = true;
                ui.ctx().data_mut(|d| d.insert_temp(tab_id, show_movies));
            }
            if let Some(preview) = active_preview {
                let left_end = mov_rect.right() + 14.;
                if bar.right() > left_end + 40. {
                    let max_preview_w = bar.right() - left_end;
                    let mut right = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(Rect::from_min_max(Pos2::new(left_end, bar.top()), bar.max))
                            .layout(Layout::right_to_left(egui::Align::Center)),
                    );
                    let resp = right.add(
                        egui::Label::new(
                            RichText::new(&preview).monospace().size(12.).color(p.muted),
                        )
                        .truncate(),
                    );
                    if resp.hovered()
                        && right
                            .painter()
                            .layout_no_wrap(preview.clone(), FontId::monospace(12.), p.muted)
                            .size()
                            .x
                            > max_preview_w
                    {
                        resp.on_hover_text(preview);
                    }
                }
            }
            ui.add_space(6.);

            // Row 2: format TextEdit + inline Apply & Reset
            let row3_h = input_h.max(btn_h);
            let gap3 = 8.;
            let button_w = |ui: &Ui, label| {
                let min = Vec2::new(72., 0.);
                squircle::button_size(ui.painter(), tr(ui.ctx(), label), button_font(), min).x
            };
            let apply_w = button_w(ui, "Apply");
            let reset_w = button_w(ui, "Reset");
            let avail_r3 = ui.available_width();
            let field_w = (avail_r3 - apply_w - reset_w - gap3 * 2.).max(120.);
            let mut apply_clicked = false;
            let mut reset_clicked = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap3;
                let (hint, id_str) = if show_movies {
                    (naming::DEFAULT_MOVIE_FORMAT, "movie_format")
                } else {
                    (naming::DEFAULT_FORMAT, "number_format")
                };
                squircle::squircle_text_box(
                    ui,
                    10.0,
                    p.input,
                    p.line,
                    p.accent_ink,
                    row3_h,
                    Some(field_w),
                    |ui| {
                        ui.add(
                            egui::TextEdit::singleline(active_draft)
                                .desired_width(f32::INFINITY)
                                .frame(false)
                                .min_size(Vec2::new(0., (row3_h - 2.).max(24.)))
                                .vertical_align(egui::Align::Center)
                                .margin(Vec2::new(10., 0.))
                                .id(Id::new(id_str))
                                .hint_text(hint),
                        )
                    },
                );
                apply_clicked = if pending {
                    primary_button(
                        ui,
                        tr(ui.ctx(), "Apply"),
                        Vec2::new(apply_w, row3_h),
                        p,
                        true,
                    )
                    .clicked()
                } else {
                    secondary_button(
                        ui,
                        tr(ui.ctx(), "Apply"),
                        Vec2::new(apply_w, row3_h),
                        p,
                        false,
                    )
                    .clicked()
                };
                reset_clicked = secondary_button(
                    ui,
                    tr(ui.ctx(), "Reset"),
                    Vec2::new(reset_w, row3_h),
                    p,
                    true,
                )
                .clicked();
            });

            // Row 3: one-click inline Preset pills
            ui.add_space(2.);
            let preset_h = if compact { 24. } else { 26. };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6., 6.);
                let lbl = tr(ui.ctx(), "Presets");
                let lbl_g =
                    ui.painter()
                        .layout_no_wrap(lbl.into(), FontId::proportional(12.), p.muted);
                let (lr, _) = ui
                    .allocate_exact_size(Vec2::new(lbl_g.size().x + 2., preset_h), Sense::hover());
                ui.painter().galley(
                    Pos2::new(lr.left(), lr.center().y - lbl_g.size().y * 0.5),
                    lbl_g,
                    p.muted,
                );
                for (name, pattern) in presets {
                    let text = tr(ui.ctx(), name);
                    let active = active_draft.trim() == pattern.trim();
                    let font = if active {
                        FontId::new(
                            12.,
                            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                        )
                    } else {
                        FontId::proportional(12.)
                    };
                    let tw = ui
                        .painter()
                        .layout_no_wrap(text.into(), font.clone(), p.text)
                        .size()
                        .x;
                    let (pr, resp) =
                        ui.allocate_exact_size(Vec2::new(tw + 18., preset_h), Sense::click());
                    let hov = resp.hovered();
                    if hov {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let (fill, border, fg) = if active {
                        (
                            blend(p.text, p.button, 0.14),
                            blend(p.text, p.line, 0.50),
                            p.text,
                        )
                    } else if hov {
                        (
                            blend(p.text, p.button, 0.08),
                            blend(p.text, p.line, 0.25),
                            p.text,
                        )
                    } else {
                        (p.button, p.line.gamma_multiply(0.55), p.muted)
                    };
                    squircle::paint_squircle(
                        ui.painter(),
                        pr,
                        7.0,
                        fill,
                        Stroke::new(1.0_f32, border),
                    );
                    ui.painter()
                        .text(pr.center(), Align2::CENTER_CENTER, text, font, fg);
                    if resp.clicked() {
                        *active_draft = (*pattern).to_owned();
                    }
                }
            });
            if apply_clicked && pending {
                self.settings.number_format = self.format_draft.clone();
                self.settings.movie_format = self.movie_format_draft.clone();
                self.save_settings();
                self.rebuild();
            }
            if reset_clicked {
                if show_movies {
                    self.movie_format_draft = naming::DEFAULT_MOVIE_FORMAT.into();
                } else {
                    self.format_draft = naming::DEFAULT_FORMAT.into();
                }
            }
            if !show_movies {
                if let Some(error) = episode_error {
                    let error = tr_message(ui.ctx(), &error);
                    ui.label(RichText::new(error).color(p.danger));
                }
                format_index(ui, false, &mut self.format_draft, p);
            } else {
                if let Some(error) = movie_error {
                    let error = tr_message(ui.ctx(), &error);
                    ui.label(RichText::new(error).color(p.danger));
                }
                format_index(ui, true, &mut self.movie_format_draft, p);
            }
        });
        let fr_heading_size = if compact { 15.5 } else { 17.5 };
        let fr_heading_font = FontId::new(
            fr_heading_size,
            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
        );
        let fr_btn_font = FontId::new(
            12.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let add_label = tr(ui.ctx(), "+ Add rule");
        let add_w = ui
            .painter()
            .layout_no_wrap(add_label.into(), fr_btn_font.clone(), p.text)
            .size()
            .x
            + 20.;
        let (fr_row, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), fr_heading_size.max(26.)),
            Sense::hover(),
        );
        let fr_galley = ui.painter().layout_no_wrap(
            tr(ui.ctx(), "Find & Replace").into(),
            fr_heading_font,
            p.text,
        );
        let fr_label_size = fr_galley.size();
        ui.painter().galley(
            Pos2::new(fr_row.left(), fr_row.center().y - fr_label_size.y * 0.5),
            fr_galley,
            p.text,
        );
        let info_rect = Rect::from_center_size(
            Pos2::new(fr_row.left() + fr_label_size.x + 14., fr_row.center().y),
            Vec2::splat(18.),
        );
        let info_resp = ui.interact(info_rect, Id::new("faq_info_find_replace"), Sense::click());
        let info_hovered = !egui::Popup::is_any_open(ui.ctx()) && info_resp.hovered();
        if info_hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        icons::info_circle(
            ui.painter(),
            info_rect.center(),
            6.0,
            if info_hovered { p.accent_ink } else { p.muted },
        );
        if info_resp
            .on_hover_text(tr(ui.ctx(), "Learn what this does"))
            .clicked()
        {
            open_faq = Some(FaqTopic::FindReplace);
        }
        if self.settings.replace_rules.len() < 32 {
            let add_rect = Rect::from_min_size(
                Pos2::new(fr_row.right() - add_w, fr_row.center().y - 13.),
                Vec2::new(add_w, 26.),
            );
            if squircle::squircle_button(
                ui,
                add_label,
                fr_btn_font,
                Vec2::new(add_w, 26.),
                8.0,
                p.button,
                blend(p.text, p.button, 0.08),
                blend(p.text, p.button, 0.12),
                p.line,
                blend(p.accent_ink, p.line, 0.35),
                p.text,
                true,
                Some(add_rect),
                Some(Id::new("add_find_replace_rule")),
            )
            .clicked()
            {
                self.settings
                    .replace_rules
                    .push(naming::ReplaceRule::default());
            }
        }
        ui.add_space(4.);
        card(ui, p, |ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            ui.label(
                RichText::new(tr(
                    ui.ctx(),
                    "Swap or remove text in new filenames. Leave the right box blank to remove it.",
                ))
                .size(12.)
                .color(p.muted),
            );
            if !self.settings.replace_rules.is_empty() {
                ui.add_space(4.);
                let mut remove_idx = None;
                let row_h = if compact { 28. } else { 32. };
                let avail_fr = ui.available_width();
                let trash_sz = row_h;
                let arrow_w = 18.;
                let gap = 8.;
                let field_w = ((avail_fr - arrow_w - trash_sz - gap * 3.) * 0.5).max(70.);
                for (i, rule) in self.settings.replace_rules.iter_mut().enumerate() {
                    ui.push_id(("fr_rule", i), |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            let find_changed = squircle::squircle_text_box(
                                ui,
                                9.0,
                                p.input,
                                p.line,
                                p.accent_ink,
                                row_h,
                                Some(field_w),
                                |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut rule.find)
                                            .desired_width(f32::INFINITY)
                                            .frame(false)
                                            .vertical_align(egui::Align::Center)
                                            .margin(Vec2::new(10., 0.))
                                            .hint_text(tr(ui.ctx(), "Text to find (e.g. space)")),
                                    )
                                },
                            )
                            .changed();
                            let (ar, _) =
                                ui.allocate_exact_size(Vec2::new(arrow_w, row_h), Sense::hover());
                            ui.painter().text(
                                ar.center(),
                                Align2::CENTER_CENTER,
                                "→",
                                FontId::proportional(13.),
                                p.muted,
                            );
                            let replace_changed = squircle::squircle_text_box(
                                ui,
                                9.0,
                                p.input,
                                p.line,
                                p.accent_ink,
                                row_h,
                                Some(field_w),
                                |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut rule.replace)
                                            .desired_width(f32::INFINITY)
                                            .frame(false)
                                            .vertical_align(egui::Align::Center)
                                            .margin(Vec2::new(10., 0.))
                                            .hint_text(tr(
                                                ui.ctx(),
                                                "Replace with (blank to remove)",
                                            )),
                                    )
                                },
                            )
                            .changed();
                            if find_changed || replace_changed {
                                rule.find = rule.find.chars().take(128).collect();
                                rule.replace = rule.replace.chars().take(128).collect();
                                dragging = true;
                            }
                            let (tr_rect, tr_resp) =
                                ui.allocate_exact_size(Vec2::splat(trash_sz), Sense::click());
                            let hovered = tr_resp.hovered();
                            if hovered {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let del_color = Color32::from_rgb(202, 56, 64);
                            squircle::paint_squircle(
                                ui.painter(),
                                tr_rect,
                                9.0,
                                if hovered {
                                    blend(del_color, p.button, 0.14)
                                } else {
                                    p.button
                                },
                                Stroke::new(1.0_f32, if hovered { del_color } else { p.line }),
                            );
                            icons::trash(
                                ui.painter(),
                                tr_rect.center(),
                                if hovered { del_color } else { p.muted },
                            );
                            if tr_resp.clicked() {
                                remove_idx = Some(i);
                            }
                        });
                    });
                }
                if let Some(i) = remove_idx {
                    self.settings.replace_rules.remove(i);
                }
            }
        });
        section_heading(ui, "Naming", p);
        card(ui, p, |ui| {
            if toggle_with_info(
                ui,
                "Find episode numbers automatically",
                &mut self.settings.auto_detect,
                p,
            ) {
                open_faq = Some(FaqTopic::AutoDetect);
            }
            row_divider(ui, p);
            if toggle_with_info(
                ui,
                "Use folder name as show name",
                &mut self.settings.auto_name,
                p,
            ) {
                open_faq = Some(FaqTopic::FolderShowName);
            }
            row_divider(ui, p);
            if toggle_with_info(
                ui,
                "Clear show name when folder is cleared",
                &mut self.settings.clear_series_on_empty,
                p,
            ) {
                open_faq = Some(FaqTopic::ClearShowName);
            }
            row_divider(ui, p);
            if setting_row_with_info(ui, "Default season number", p, |ui| {
                dragging |= ui
                    .add(egui::DragValue::new(&mut self.settings.default_season).range(0..=999))
                    .dragged();
            }) {
                open_faq = Some(FaqTopic::DefaultSeason);
            }
            row_divider(ui, p);
            if toggle_with_info(
                ui,
                "Number unmatched files in order",
                &mut self.settings.manual_numbering,
                p,
            ) {
                open_faq = Some(FaqTopic::SequentialUnmatched);
            }
            if self.settings.manual_numbering {
                row_divider(ui, p);
                if setting_row_with_info(ui, "Start numbering unmatched files at", p, |ui| {
                    dragging |= ui
                        .add(egui::DragValue::new(&mut self.settings.first_episode).range(0..=9999))
                        .dragged();
                }) {
                    open_faq = Some(FaqTopic::StartUnmatchedAt);
                }
            }
        });
        if let Some(topic) = open_faq {
            self.open_faq(topic, ui.ctx());
        }
        section_heading(ui, "Folders and files", p);
        card(ui, p, |ui| {
            toggle(ui, "Include subfolders", &mut self.settings.subfolders, p);
            ui.add_space(if compact { 6. } else { 8. });
            container_options(ui, &mut self.settings, p);
            ui.add_space(if compact { 8. } else { 12. });
            toggle(
                ui,
                "Reopen last folder on startup",
                &mut self.settings.remember_folder,
                p,
            );
        });
        ui.add_space(6.);
        let reset_label = tr(ui.ctx(), "Reset settings");
        let reset_font = FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let reset_w = (ui
            .painter()
            .layout_no_wrap(reset_label.into(), reset_font, p.text)
            .size()
            .x
            + 32.)
            .max(164.);
        if danger_button(
            ui,
            reset_label,
            Vec2::new(reset_w, if compact { 30. } else { 36. }),
            true,
        )
        .clicked()
        {
            let defaults = Settings::default();
            self.settings.auto_detect = defaults.auto_detect;
            self.settings.manual_numbering = defaults.manual_numbering;
            self.settings.auto_name = defaults.auto_name;
            self.settings.clear_series_on_empty = defaults.clear_series_on_empty;
            self.settings.number_format = defaults.number_format.clone();
            self.format_draft = defaults.number_format;
            self.settings.movie_format = defaults.movie_format.clone();
            self.movie_format_draft = defaults.movie_format;
            self.settings.replace_rules.clear();
            self.settings.default_season = defaults.default_season;
            self.settings.first_episode = defaults.first_episode;
            self.settings.subfolders = defaults.subfolders;
            self.settings.filter_extensions = defaults.filter_extensions;
            self.settings.home_filter_options = defaults.home_filter_options;
            self.container_anchor = None;
            self.settings.remember_folder = defaults.remember_folder;
        }
        ui.add_space(16.);
        self.dragging_setting = dragging;
        self.apply_preferences(ui.ctx());
    }
    pub(super) fn apply_preferences(&mut self, ctx: &Context) {
        if self.settings != self.last_applied_settings {
            let previous = self.last_applied_settings.clone();
            self.last_applied_settings = self.settings.clone();
            if self.settings.language != previous.language {
                crate::i18n::configure(ctx, &self.settings.language);
            }
            if self.settings.home_filter_options != previous.home_filter_options {
                self.container_anchor = None;
            }
            if self.settings.remember_folder {
                self.settings.last_folder = self.root.clone()
            }
            if self.dragging_setting {
                self.settings_save_due = Some(Instant::now() + Duration::from_millis(350));
                ctx.request_repaint_after(Duration::from_millis(350));
            } else {
                self.save_settings();
            }
            if self.settings.dark_mode != previous.dark_mode {
                self.theme(ctx);
            }
            let filters = self.settings.subfolders != previous.subfolders
                || self.settings.filter_extensions != previous.filter_extensions;
            if filters {
                if let Some(root) = self.root.clone() {
                    self.open(root, false, ctx)
                }
            } else if self.settings.auto_detect != previous.auto_detect
                || self.settings.manual_numbering != previous.manual_numbering
                || self.settings.default_season != previous.default_season
                || self.settings.first_episode != previous.first_episode
                || self.settings.number_format != previous.number_format
                || self.settings.movie_format != previous.movie_format
                || self.settings.replace_rules != previous.replace_rules
            {
                self.rebuild()
            }
        }
    }
    fn resize(&self, ctx: &Context) {
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) || self.player_is_fullscreen() {
            return;
        }
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
            return;
        };
        let r = ctx.input(eframe::egui::InputState::content_rect);
        // Caption buttons own these pixels, including the very top/right edge.
        if pos.y < r.top() + 34. && pos.x >= r.right() - 132. {
            return;
        }
        let l = pos.x < r.left() + 5.;
        let right = pos.x > r.right() - 5.;
        let t = pos.y < r.top() + 5.;
        let b = pos.y > r.bottom() - 5.;
        use egui::viewport::ResizeDirection::*;
        let direction = match (l, right, t, b) {
            (true, _, true, _) => Some(NorthWest),
            (true, _, _, true) => Some(SouthWest),
            (_, true, true, _) => Some(NorthEast),
            (_, true, _, true) => Some(SouthEast),
            (true, _, _, _) => Some(West),
            (_, true, _, _) => Some(East),
            (_, _, true, _) => Some(North),
            (_, _, _, true) => Some(South),
            _ => None,
        };
        if let Some(d) = direction {
            ctx.set_cursor_icon(match d {
                North | South => egui::CursorIcon::ResizeVertical,
                East | West => egui::CursorIcon::ResizeHorizontal,
                NorthEast | SouthWest => egui::CursorIcon::ResizeNeSw,
                _ => egui::CursorIcon::ResizeNwSe,
            });
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(d))
            }
        }
    }
    fn smoke_new_tools_tick(&mut self, ctx: &Context) -> bool {
        if std::env::var_os("ARS_SMOKE_NEW_TOOLS").is_none() {
            return false;
        }
        let Some(smoke) = &mut self.smoke else {
            return false;
        };
        let dir = smoke.dir.clone();
        for event in ctx.input(|i| i.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                let name = match smoke.snapshots {
                    0 => "trim_keep.png",
                    1 => "trim_cutout.png",
                    2 => "trim_join.png",
                    3 => "trim_min.png",
                    4 => "trim_light.png",
                    5 => "compress.png",
                    6 => "trim_zoom.png",
                    _ => "trim_zoom_min.png",
                };
                let bytes: Vec<u8> = image
                    .pixels
                    .iter()
                    .flat_map(eframe::egui::Color32::to_array)
                    .collect();
                let _ = image::save_buffer(
                    dir.join(name),
                    &bytes,
                    image.size[0] as u32,
                    image.size[1] as u32,
                    image::ColorType::Rgba8,
                );
                smoke.snapshots += 1;
            }
        }
        if smoke.last.elapsed() < Duration::from_millis(650) {
            ctx.request_repaint_after(Duration::from_millis(120));
            return true;
        }
        let stage = smoke.stage;
        if stage == 1
            && (self.media.is_busy() || self.media.trim_items.iter().any(|i| i.probe.is_none()))
        {
            ctx.request_repaint_after(Duration::from_millis(120));
            return true;
        }
        if stage == 2 {
            // Wait briefly for timeline frames + exact preview frame to load.
            let ready = self.media.trim_items.first().is_some_and(|i| {
                let p = &i.path;
                self.media
                    .timeline_textures(p)
                    .is_some_and(|fs| fs.iter().all(Option::is_some))
                    && self
                        .media
                        .scrub_frame
                        .as_ref()
                        .is_some_and(|(sp, ..)| sp == p)
            });
            if !ready && smoke.last.elapsed() < Duration::from_secs(6) {
                ctx.request_repaint_after(Duration::from_millis(150));
                return true;
            }
        }
        if stage == 6
            && (self.media.is_busy() || self.media.trim_items.iter().any(|i| i.probe.is_none()))
        {
            ctx.request_repaint_after(Duration::from_millis(120));
            return true;
        }
        if matches!(stage, 15 | 17) {
            let clip = dir.join("clip_a.mp4");
            let probe = self.media.trim_items.first().and_then(|i| i.probe.as_ref());
            let dur = probe.and_then(|p| p.duration_secs).unwrap_or(10.);
            let view = self.media.trim_view;
            let ffmpeg = self.media.ffmpeg_paths.as_ref();
            self.media.zoom_tiles.request(&clip, view, dur, ffmpeg, ctx);
            if !self.media.zoom_tiles.ready(view, dur)
                && smoke.last.elapsed() < Duration::from_secs(10)
            {
                ctx.request_repaint_after(Duration::from_millis(120));
                return true;
            }
        }
        smoke.last = Instant::now();
        match stage {
            0 => {
                self.settings.language = "en".into();
                crate::i18n::configure(ctx, "en");
                self.settings.dark_mode = true;
                self.theme(ctx);
                self.home_tool = HomeTool::TrimJoin;
                self.navigate(Page::Home, ctx);
                self.media.ensure_ffmpeg_checked(&self.data);
                self.load_files_for_trim(vec![dir.join("clip_a.mp4")], ctx);
            }
            1 => {
                if let Some(it) = self.media.trim_items.get_mut(0) {
                    it.start_secs = 2.0;
                    it.end_secs = 7.5;
                }
                self.media.trim_selected = Some(0);
                self.media.sync_trim_inputs_for_selected();
                self.media.trim_playhead_secs = 4.2;
                if let Some(it) = self.media.trim_items.first() {
                    let p = it.path.clone();
                    let dur = it
                        .probe
                        .as_ref()
                        .and_then(|pr| pr.duration_secs)
                        .unwrap_or(10.);
                    self.media.request_timeline_frames(&p, dur, true, ctx);
                    self.media.request_scrub_frame(&p, 4.2, true, true, ctx);
                }
            }
            2 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            3 => {
                self.media.trim_mode = media::trim::CutMode::CutOut;
            }
            4 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            5 => {
                self.media.trim_mode = media::trim::CutMode::Keep;
                self.load_files_for_trim(vec![dir.join("clip_b.mp4")], ctx);
                self.media.trim_join_tab = true;
                self.media.request_thumbs_batch(
                    vec![
                        (dir.join("clip_a.mp4"), Some(10.0)),
                        (dir.join("clip_b.mp4"), Some(4.0)),
                    ],
                    true,
                    ctx,
                );
            }
            6 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            7 => {
                self.media.trim_join_tab = false;
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(640., 460.)));
            }
            8 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            9 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(1080., 740.)));
                self.settings.dark_mode = false;
                self.theme(ctx);
            }
            10 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            11 => {
                self.home_tool = HomeTool::Compress;
                self.media.compress_preset = media::compress::CompressPreset::TargetSize;
                self.media.compress_target_text = "100 KB".into();
                self.load_files_for_compress(vec![dir.join("clip_a.mp4")], ctx);
            }
            12 => {
                if self.media.is_busy() {
                    ctx.request_repaint_after(Duration::from_millis(120));
                    return true;
                }
                self.media.recompute_compress_plans();
                self.media.compress_selected = Some(0);
            }
            13 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            14 => {
                self.home_tool = HomeTool::TrimJoin;
                self.settings.dark_mode = true;
                self.theme(ctx);
                self.media.trim_selected = Some(0);
                self.media.sync_trim_inputs_for_selected();
                let item = self.media.trim_items.first();
                if let Some(dur) = item.and_then(|i| i.probe.as_ref()?.duration_secs) {
                    // Close in on the start of the kept part.
                    self.media
                        .trim_view
                        .zoom((dur / 12.).max(1.5), 2.0 / dur, dur);
                }
            }
            15 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            16 => {
                self.settings.language = "de".into();
                crate::i18n::configure(ctx, "de");
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(480., 360.)));
            }
            17 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            18 => {
                if smoke.snapshots < 8 && smoke.last.elapsed() < Duration::from_secs(3) {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return true;
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return true;
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return true;
            }
        }
        if let Some(s) = &mut self.smoke {
            s.stage += 1;
        }
        ctx.request_repaint_after(Duration::from_millis(120));
        true
    }
    fn smoke_tick(&mut self, ctx: &Context) {
        if self.smoke_new_tools_tick(ctx) || self.smoke_player_tick(ctx) {
            return;
        }
        let Some(smoke) = &mut self.smoke else { return };
        let dir = smoke.dir.clone();
        for event in ctx.input(|i| i.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                let name = match smoke.snapshots {
                    0 => "home.png",
                    1 => "settings.png",
                    2 => "configuration.png",
                    3 => "minimum.png",
                    4 => "light.png",
                    5 => "about.png",
                    6 => "filters.png",
                    _ => "episode-marker.png",
                };
                let bytes: Vec<u8> = image
                    .pixels
                    .iter()
                    .flat_map(eframe::egui::Color32::to_array)
                    .collect();
                let _ = image::save_buffer(
                    dir.join(name),
                    &bytes,
                    image.size[0] as u32,
                    image.size[1] as u32,
                    image::ColorType::Rgba8,
                );
                smoke.snapshots += 1;
            }
        }
        if smoke.stage == 17 {
            if smoke.last.elapsed() < Duration::from_millis(1800) {
                return;
            }
            smoke.idle_frames = Some(self.frames - smoke.idle_start);
            smoke.stage = 18;
            smoke.last = Instant::now();
            if let Some(index) = self.rows.iter().position(|row| {
                row.source
                    .file_name()
                    .is_some_and(|name| name == "Unnumbered Movie clip.mp4")
            }) {
                self.set_media_marker(index, Some(engine::MediaKind::Episode));
            }
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if smoke.stage == 19 {
            if smoke.snapshots < 8 && smoke.last.elapsed() < Duration::from_secs(3) {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            let report = serde_json::json!({"language":"Rust","files":self.rows.len(),"screenshots":smoke.snapshots,"frames":self.frames,"max_visible_rows":self.max_visible_rows,"idle_repaints_1_8_seconds":smoke.idle_frames.unwrap_or(self.frames-smoke.idle_start),"mean_ui_work_ms":self.ui_micros as f64/self.frames.max(1)as f64/1000.,"window":"Ars","maximized_restore_verified":smoke.native_restore_verified});
            let _ = std::fs::write(
                dir.join("smoke.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        if smoke.last.elapsed() < Duration::from_millis(500) {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        smoke.last = Instant::now();
        let stage = smoke.stage;
        match stage {
            0 => {
                let fixtures = dir.join("fixtures");
                let _ = std::fs::create_dir_all(&fixtures);
                for i in 1..=500 {
                    let _ =
                        std::fs::write(fixtures.join(format!("Show S02E{i:03}.mkv")), b"fixture");
                }
                let _ = std::fs::write(
                    fixtures.join("[Group] Ars Movie [1080p].MOV"),
                    b"movie fixture",
                );
                let _ = std::fs::write(fixtures.join("Unnumbered Movie clip.mp4"), b"fixture");
                self.open(fixtures, true, ctx)
            }
            1 => {
                if self.busy {
                    return;
                }
                if self.series != "Ars" {
                    self.series = "Ars".into();
                    self.rebuild();
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
            }
            2 => self.navigate(Page::Settings, ctx),
            3 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            4 => self.navigate(Page::Configuration, ctx),
            5 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            6 => {
                self.settings.auto_detect = false;
                self.rebuild();
                self.navigate(Page::Home, ctx);
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(480., 360.)));
            }
            7 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            8 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(1080., 740.)));
                self.settings.dark_mode = false;
                self.theme(ctx)
            }
            9 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            10 => self.navigate(Page::About, ctx),
            11 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            12 => {
                self.navigate(Page::Home, ctx);
                if let Some(button) = ctx.read_response(Id::new("container_filters")) {
                    egui::Popup::open_id(ctx, egui::Popup::default_response_id(&button));
                }
            }
            13 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            14 => {
                if let Some(button) = ctx.read_response(Id::new("container_filters")) {
                    egui::Popup::close_id(ctx, egui::Popup::default_response_id(&button));
                }
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            15 => {
                let verified = self
                    .native_window
                    .is_some_and(window_drag::verify_maximized_restore);
                self.smoke.as_mut().unwrap().native_restore_verified = verified;
            }
            16 => {
                self.smoke.as_mut().unwrap().idle_start = self.frames;
                let context = ctx.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1850));
                    context.request_repaint();
                });
            }
            18 => ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default())),
            _ => {}
        }
        if let Some(s) = &mut self.smoke {
            s.stage += 1
        }
        if stage != 16 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}
impl App {
    pub(crate) fn update_ui(&mut self, ctx: &Context) {
        let measured = self.smoke.is_some().then(Instant::now);
        self.frames += 1;
        self.poll(ctx);
        self.poll_media(ctx);
        self.updates.poll();
        if self.close_requested && !self.busy && !self.media_busy() {
            self.close_requested = false;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        self.receive_activation(ctx);
        if self.integration.pending {
            self.integration.poll(None, ctx);
        }
        let now = Instant::now();
        if let Some(due) = self.folder_due {
            if now >= due {
                self.load_typed_folder(ctx);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(due) = self.plan_due {
            if now >= due {
                self.rebuild();
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if !self.dragging_setting
            && let Some(due) = self.settings_save_due
        {
            if now >= due {
                self.save_settings();
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if (self.busy || self.media_busy()) && ctx.input(|i| i.viewport().close_requested()) {
            if self.media_busy() {
                self.cancel_media_job();
            }
            self.close_requested = true;
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        self.sync_zoom(ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            if self.page == Page::Welcome {
                self.home_tool = HomeTool::Rename;
            }
            // Dropping files on Settings or About used to load them where nobody could see.
            self.navigate(Page::Home, ctx);
            match self.home_tool {
                HomeTool::Remux => self.load_files_for_remux(dropped, ctx),
                HomeTool::Compress => self.load_files_for_compress(dropped, ctx),
                HomeTool::TrimJoin => self.load_files_for_trim(dropped, ctx),
                HomeTool::Crop => self.load_files_for_crop(dropped, ctx),
                HomeTool::Diagnose => self.load_files_for_diagnose(dropped, ctx),
                HomeTool::Recover => self.load_files_for_recover(dropped, ctx),
                HomeTool::Tracks => self.load_files_for_tracks(dropped, ctx),
                HomeTool::Rename => self.load_files_for_rename(dropped, ctx),
                HomeTool::Player => self.play_files(dropped, ctx),
            }
        }
        self.player_tick(ctx);
        let editing_name =
            ctx.memory(|m| m.has_focus(Id::new("folder")) || m.has_focus(Id::new("series")));
        if self.page == Page::Home
            && self.table_focus
            && !editing_name
            && self.episode_dialog.is_none()
            && self.episode_title_dialog.is_none()
        {
            if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, egui::Key::A)) {
                self.counts.set(None);
                for r in &mut self.rows {
                    r.highlighted = true
                }
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, egui::Key::Space)) {
                self.mark(None)
            }
        }
        show_scrollbar_while_scrolling(ctx);
        let p = self.palette();
        let compact = self.settings.is_compact_ui();
        ctx.data_mut(|d| d.insert_temp(Id::new("compact_ui"), compact));
        let nav_h = if compact { 34_f32 } else { 38_f32 };
        let footer_h = if compact { 42_f32 } else { 50_f32 };
        let min_bar_h = if compact { 32. } else { 36. };
        if self.player_shows_picture() {
            self.player_picture_window(ctx);
        } else {
            self.window(ctx, nav_h, footer_h, min_bar_h, p);
        }
        self.resize(ctx);
        self.episode_marker_dialog(ctx);
        self.episode_title_modal(ctx);
        self.smoke_tick(ctx);
        if let Some(start) = measured {
            self.ui_micros += start.elapsed().as_micros();
        }
    }

    fn title_bar(&mut self, ctx: &Context, height: f32, p: Palette) {
        egui::TopBottomPanel::top("navigation")
            .exact_height(height)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(p.title_bar))
            .show(ctx, |ui| self.nav(ui));
    }

    fn update_banner(&mut self, ctx: &Context, info: &crate::updates::ReleaseInfo, p: Palette) {
        let compact = is_compact_ui(ctx);
        let h = if compact { 32. } else { 36. };
        let fill = blend(p.accent_fill, p.surface, 0.35);
        egui::TopBottomPanel::top("update_banner")
            .exact_height(h)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(fill).inner_margin(egui::Margin {
                left: if compact { 16 } else { 22 },
                right: if compact { 12 } else { 18 },
                top: 0,
                bottom: 0,
            }))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let line_y = rect.bottom().round() - 0.5;
                ui.painter().line_segment(
                    [
                        Pos2::new(rect.left() - 24., line_y),
                        Pos2::new(rect.right() + 24., line_y),
                    ],
                    Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
                );
                ui.horizontal_centered(|ui| {
                    let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(8.), Sense::hover());
                    ui.painter()
                        .circle_filled(dot_r.center(), 3.5, p.accent_ink);
                    ui.add_space(4.);
                    let msg =
                        tr(ctx, "Ars {version} is available.").replace("{version}", &info.version);
                    ui.label(RichText::new(msg).size(12.5).color(p.text));
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        let (close_r, _) = ui.allocate_exact_size(Vec2::splat(22.), Sense::hover());
                        if icon_button(
                            ui,
                            close_r,
                            "update_banner_dismiss",
                            ActionIcon::Close,
                            p,
                            true,
                            false,
                        )
                        .clicked()
                        {
                            self.updates.dismiss_banner();
                        }
                        ui.add_space(6.);
                        let lbl = tr(ctx, "Download");
                        let btn_size = squircle::button_size(
                            ui.painter(),
                            lbl,
                            button_font(),
                            Vec2::new(76., 24.),
                        );
                        if secondary_button(ui, lbl, btn_size, p, true).clicked()
                            && crate::updates::is_trusted_release_url(&info.url)
                        {
                            ctx.open_url(egui::OpenUrl::new_tab(info.url.clone()));
                        }
                    });
                });
            });
    }

    fn side_panel(&mut self, ctx: &Context, p: Palette) {
        let content_w = ctx.input(|i| i.content_rect().width());
        let sidebar_w = if content_w < 640. || self.settings.sidebar_collapsed {
            52.
        } else if is_compact_ui(ctx) {
            164.
        } else {
            196.
        };
        egui::SidePanel::left("sidebar")
            .exact_width(sidebar_w)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(p.title_bar))
            .show(ctx, |ui| self.sidebar(ui));
    }

    /// The picture lies below the interface, so this page has no background of its own.
    fn player_picture_window(&mut self, ctx: &Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| self.player_ui(ui));
    }

    fn window(&mut self, ctx: &Context, nav_h: f32, footer_h: f32, min_bar_h: f32, p: Palette) {
        let compact = is_compact_ui(ctx);
        self.title_bar(ctx, nav_h.max(min_bar_h / ctx.zoom_factor()), p);
        if !self.on_player_page() {
            self.side_panel(ctx, p);
        }
        if !self.on_player_page()
            && let Some(info) = self.updates.banner_update().cloned()
        {
            self.update_banner(ctx, &info, p);
        }
        if (self.page == Page::Home && self.home_tool == HomeTool::Rename)
            || self.page == Page::About
        {
            let is_about = self.page == Page::About;
            let bar_h = if is_about {
                if compact { 34_f32 } else { 36_f32 }
            } else {
                footer_h.max(min_bar_h / ctx.zoom_factor())
            };
            let margin = if is_about {
                egui::Margin {
                    left: 12,
                    right: 12,
                    top: 5,
                    bottom: 5,
                }
            } else {
                egui::Margin {
                    left: 12,
                    right: 12,
                    top: if compact { 4 } else { 6 },
                    bottom: if compact { 5 } else { 8 },
                }
            };
            egui::TopBottomPanel::bottom("footer")
                .exact_height(bar_h)
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(p.bg).inner_margin(margin))
                .show(ctx, |ui| {
                    if self.page == Page::Home {
                        self.footer(ui);
                    } else {
                        self.brand_label(ui);
                    }
                });
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.bg).inner_margin(egui::Margin {
                left: if compact { 16 } else { 22 },
                right: if compact { 16 } else { 22 },
                top: if compact { 12 } else { 16 },
                bottom: if compact { 10 } else { 14 },
            }))
            .show(ctx, |ui| {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(ui.max_rect())
                        .layout(Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(ui.clip_rect());
                let on_player = self.page == Page::Home && self.home_tool == HomeTool::Player;
                if self.busy && !on_player {
                    child.disable();
                }
                if (self.page == Page::Home && self.home_tool == HomeTool::Rename)
                    || self.page == Page::Configuration
                {
                    self.rename_subbar(&mut child);
                }
                if self.page == Page::Welcome {
                    self.welcome_ui(&child);
                } else if self.page == Page::Home {
                    match self.home_tool {
                        HomeTool::Rename => self.home(&mut child),
                        HomeTool::Remux => self.remux_ui(&mut child),
                        HomeTool::Compress => self.compress_ui(&mut child),
                        HomeTool::TrimJoin => self.trim_join_ui(&mut child),
                        HomeTool::Crop => self.crop_ui(&mut child),
                        HomeTool::Diagnose => self.diagnose_ui(&mut child),
                        HomeTool::Recover => self.recover_ui(&mut child),
                        HomeTool::Tracks => self.tracks_ui(&mut child),
                        HomeTool::Player => self.player_ui(&mut child),
                    }
                } else {
                    let own_layout = matches!(self.page, Page::Configuration | Page::Settings);
                    let pad_x = if own_layout {
                        0.
                    } else if compact {
                        16.
                    } else {
                        28.
                    };
                    if self.page == Page::Configuration {
                        child.add_space(if compact { 6. } else { 10. });
                    } else if self.page == Page::About {
                        self.about_header(&mut child);
                    }
                    if self.page == Page::Settings {
                        // The scrollbar goes into the margin, not over the buttons.
                        let wide = child.max_rect().expand2(Vec2::new(14., 0.));
                        child = child.new_child(
                            egui::UiBuilder::new()
                                .max_rect(wide.with_min_x(child.max_rect().left()))
                                .layout(Layout::top_down(egui::Align::Min)),
                        );
                    }
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(&mut child, |ui| {
                            let avail = ui.available_width();
                            let right_pad = if own_layout { 14. } else { pad_x };
                            let width = (avail - pad_x - right_pad).max(200.).min(avail);
                            let r = Rect::from_min_size(
                                ui.cursor().min + Vec2::new(pad_x, 0.),
                                Vec2::new(width, ui.available_height()),
                            );
                            ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
                                let top_sp = if own_layout {
                                    0.
                                } else if compact {
                                    10.
                                } else {
                                    14.
                                };
                                if top_sp > 0. {
                                    ui.add_space(top_sp);
                                }
                                match self.page {
                                    Page::Settings => self.settings_ui(ui),
                                    Page::Configuration => self.configuration_ui(ui),
                                    Page::About => self.about_ui(ui),
                                    Page::Home | Page::Welcome => {}
                                }
                                ui.add_space(if compact { 16. } else { 24. });
                            });
                        });
                }
            });
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.update_ui(ctx);
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cancel_media_job();
        self.save_settings();
    }
}

const FAQ_ANSWER_GAP: f32 = 6.;
const FAQ_EXAMPLE_GAP: f32 = 10.;
const FAQ_EX_PAD: Vec2 = Vec2::new(10., 6.);

fn faq_example_height(galley: &egui::Galley) -> f32 {
    galley.size().y + FAQ_EX_PAD.y * 2.
}
/// "Example: <text>" for the inset strip under an answer; `None` when there is no example.
fn faq_example_galley(
    ui: &Ui,
    prefix: &str,
    text: &str,
    max_w: f32,
    p: Palette,
) -> Option<std::sync::Arc<egui::Galley>> {
    if text.is_empty() {
        return None;
    }
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = (max_w - FAQ_EX_PAD.x * 2.).max(80.);
    job.append(
        prefix,
        0.0,
        egui::TextFormat {
            font_id: FontId::new(
                11.5,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            ),
            color: p.muted,
            ..Default::default()
        },
    );
    job.append(
        tr(ui.ctx(), text),
        0.0,
        egui::TextFormat {
            font_id: FontId::monospace(12.),
            color: p.text,
            ..Default::default()
        },
    );
    Some(ui.painter().layout_job(job))
}
/// Paints an example strip at `pos`.
fn paint_faq_example(
    ui: &Ui,
    pos: Pos2,
    galley: std::sync::Arc<egui::Galley>,
    max_w: f32,
    p: Palette,
) {
    let size = Vec2::new(
        (galley.size().x + FAQ_EX_PAD.x * 2.).min(max_w),
        faq_example_height(&galley),
    );
    let rect = Rect::from_min_size(pos, size);
    squircle::paint_squircle(
        ui.painter(),
        rect,
        6.,
        p.input,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.3)),
    );
    ui.painter().galley(rect.min + FAQ_EX_PAD, galley, p.text);
}

fn modal_number_field(
    ui: &mut Ui,
    id: &str,
    label: &str,
    value: &mut u32,
    max: u32,
    width: f32,
    p: Palette,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 0.),
        Layout::top_down(egui::Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            ui.label(
                RichText::new(label)
                    .font(FontId::new(
                        12.,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ))
                    .color(p.muted),
            );
            ui.add_space(5.);
            let box_h = 34.;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, box_h), Sense::hover());
            squircle::paint_squircle(
                ui.painter(),
                rect,
                8.0,
                p.input,
                Stroke::new(1.0_f32, p.line),
            );
            let btn_sz = 28.;
            let minus_r = Rect::from_center_size(
                Pos2::new(rect.left() + 17., rect.center().y),
                Vec2::splat(btn_sz),
            );
            let plus_r = Rect::from_center_size(
                Pos2::new(rect.right() - 17., rect.center().y),
                Vec2::splat(btn_sz),
            );
            let can_dec = *value > 0;
            let can_inc = *value < max;
            let dec = ui.interact(
                minus_r,
                Id::new((id, "dec")),
                if can_dec {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            let inc = ui.interact(
                plus_r,
                Id::new((id, "inc")),
                if can_inc {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            if can_dec && dec.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                squircle::paint_squircle_filled(
                    ui.painter(),
                    minus_r,
                    6.0,
                    blend(p.text, p.input, 0.08),
                );
            }
            if can_inc && inc.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                squircle::paint_squircle_filled(
                    ui.painter(),
                    plus_r,
                    6.0,
                    blend(p.text, p.input, 0.08),
                );
            }
            icons::minus(
                ui.painter(),
                minus_r.center(),
                if !can_dec {
                    p.muted.gamma_multiply(0.35)
                } else if dec.hovered() {
                    p.text
                } else {
                    p.muted
                },
            );
            icons::plus(
                ui.painter(),
                plus_r.center(),
                if !can_inc {
                    p.muted.gamma_multiply(0.35)
                } else if inc.hovered() {
                    p.text
                } else {
                    p.muted
                },
            );
            if can_dec && dec.clicked() {
                *value = value.saturating_sub(1);
            }
            if can_inc && inc.clicked() {
                *value = (*value + 1).min(max);
            }

            let center_r = Rect::from_min_max(
                Pos2::new(minus_r.right() + 2., rect.top() + 2.),
                Pos2::new(plus_r.left() - 2., rect.bottom() - 2.),
            );
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(center_r)
                    .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
                |ui| {
                    let style = ui.style_mut();
                    style.visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.inactive.bg_stroke = Stroke::NONE;
                    style.visuals.widgets.hovered.bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.hovered.bg_stroke = Stroke::NONE;
                    style.visuals.widgets.active.bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.active.weak_bg_fill = Color32::TRANSPARENT;
                    style.visuals.widgets.active.bg_stroke = Stroke::NONE;
                    ui.add(egui::DragValue::new(value).range(0..=max).min_decimals(0));
                },
            );
        },
    );
}

/// One right-click menu row: even height, full width, a check on the current choice.
fn context_menu_item(ui: &mut Ui, label: &str, checked: bool, p: Palette) -> Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(ui.painter(), rect, 6., blend(p.text, p.surface, 0.08));
    }
    ui.painter().text(
        Pos2::new(rect.left() + 10., rect.center().y),
        Align2::LEFT_CENTER,
        tr(ui.ctx(), label),
        FontId::proportional(12.5),
        p.text,
    );
    if checked {
        let mark = Rect::from_center_size(
            Pos2::new(rect.right() - 14., rect.center().y),
            Vec2::splat(14.),
        );
        icons::checkbox_mark(ui.painter(), mark, p.text);
    }
    resp
}
/// Thin line between groups of right-click menu rows.
fn context_menu_divider(ui: &mut Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 9.), Sense::hover());
    let y = rect.center().y.round() + 0.5;
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 6., y),
            Pos2::new(rect.right() - 6., y),
        ],
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.6)),
    );
}
/// Right-aligned Cancel / Apply row at the bottom of a small dialog: (cancel, apply).
fn dialog_buttons(ui: &mut Ui, p: Palette) -> (bool, bool) {
    let mut cancel = false;
    let mut apply = false;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 32.),
        Layout::right_to_left(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.;
            apply =
                primary_button(ui, tr(ui.ctx(), "Apply"), Vec2::new(80., 32.), p, true).clicked();
            cancel = secondary_button(ui, tr(ui.ctx(), "Cancel"), Vec2::new(80., 32.), p, true)
                .clicked();
        },
    );
    (cancel, apply)
}

/// A scrollbar beside other controls is one more thing to look at, so it only shows up for a
/// moment after scrolling, and when the mouse is on it.
fn show_scrollbar_while_scrolling(ctx: &Context) {
    const SHOWN_FOR: f64 = 0.9;
    let id = Id::new("last_scroll");
    let (now, moving) = ctx.input(|i| (i.time, i.smooth_scroll_delta != Vec2::ZERO));
    if moving {
        ctx.data_mut(|d| d.insert_temp(id, now));
    }
    let last = ctx.data(|d| d.get_temp::<f64>(id));
    let left = last.map_or(0., |at| SHOWN_FOR - (now - at));
    let opacity = if left > 0. { 0.4 } else { 0. };
    if left > 0. {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    }
    if ctx.style().spacing.scroll.active_handle_opacity != opacity {
        ctx.style_mut(|s| s.spacing.scroll.active_handle_opacity = opacity);
    }
}

/// A label with a control on its right, and a line below. Returns the row for the control, which
/// takes `reserve` of its width.
fn settings_row(ui: &mut Ui, label: &str, height: f32, reserve: f32, p: Palette) -> Rect {
    let width = ui.available_width();
    let font = FontId::proportional(13.);
    let max = (width - reserve - 12.).max(80.);
    let text = crate::i18n::tr_wrapped(ui.painter(), ui.ctx(), label, font, p.text, max);
    let height = height.max(text.size().y + 14.);
    let (row, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let y = row.center().y - text.size().y * 0.5;
    ui.painter().galley(Pos2::new(row.left(), y), text, p.text);
    row_line(ui, row, p);
    row
}

fn row_line(ui: &Ui, row: Rect, p: Palette) {
    let y = row.bottom().round() - 0.5;
    ui.painter().line_segment(
        [Pos2::new(row.left(), y), Pos2::new(row.right(), y)],
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
    );
}

/// A title with a caption and one button. Returns true when the button was pressed.
fn system_row(
    ui: &mut Ui,
    title: &str,
    caption: Option<&str>,
    button: &str,
    enabled: bool,
    p: Palette,
) -> bool {
    let compact = is_compact_ui(ui.ctx());
    let width = ui.available_width();
    let label = tr(ui.ctx(), button).to_owned();
    let min = Vec2::new(92., if compact { 28. } else { 34. });
    let size = squircle::button_size(ui.painter(), &label, button_font(), min);
    let text_w = (width - size.x - 16.).max(90.);
    let wrapped = |text: &str, font: FontId, color| {
        crate::i18n::tr_wrapped(ui.painter(), ui.ctx(), text, font, color, text_w)
    };
    let title = wrapped(title, button_font(), p.text);
    let caption = caption.map(|c| wrapped(c, FontId::proportional(12.), p.muted));
    let text_h = title.size().y + caption.as_ref().map_or(0., |c| c.size().y + 2.);
    let row_h = (text_h + 14.).max(if compact { 50. } else { 66. });
    let (row, _) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
    let top = row.center().y - text_h * 0.5;
    let below = top + title.size().y + 2.;
    ui.painter()
        .galley(Pos2::new(row.left(), top), title, p.text);
    if let Some(caption) = caption {
        ui.painter()
            .galley(Pos2::new(row.left(), below), caption, p.muted);
    }
    row_line(ui, row, p);
    let at = Rect::from_min_size(
        Pos2::new(row.right() - size.x, row.center().y - size.y * 0.5),
        size,
    );
    let mut place = ui.new_child(egui::UiBuilder::new().max_rect(at));
    secondary_button(&mut place, &label, size, p, enabled).clicked() && enabled
}

/// A small picture of the app in dark or light. Returns true when it was picked.
fn theme_card(ui: &Ui, card: Rect, dark: bool, dark_now: bool, p: Palette) -> bool {
    let (page, side, ink) = if dark {
        (
            Color32::from_gray(20),
            Color32::from_gray(32),
            Color32::from_gray(237),
        )
    } else {
        (
            Color32::from_rgb(0xEC, 0xE6, 0xDA),
            Color32::from_rgb(0xDF, 0xD6, 0xC5),
            Color32::from_rgb(0x23, 0x1F, 0x1A),
        )
    };
    let label = if dark { "Dark" } else { "Light" };
    let picked = dark == dark_now;
    let area = card.with_max_y(card.bottom() + 26.);
    let resp = ui.interact(area, Id::new(("theme_card", dark)), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    painter.rect_filled(card, 7., page);
    let left = egui::CornerRadius {
        nw: 7,
        sw: 7,
        ne: 0,
        se: 0,
    };
    painter.rect_filled(card.with_max_x(card.left() + 34.), left, side);
    let line = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(card.min + Vec2::new(x, y), Vec2::new(w, h))
    };
    painter.rect_filled(line(44., 12., 50., 6.), 3., blend(ink, page, 0.9));
    painter.rect_filled(line(44., 28., 52., 7.), 3., blend(ink, page, 0.22));
    painter.rect_filled(line(44., 42., 42., 7.), 3., blend(ink, page, 0.22));
    let button = Rect::from_min_size(card.max - Vec2::new(46., 22.), Vec2::new(36., 12.));
    painter.rect_filled(button, 3., DEFAULT_ACCENT);
    let (line, width) = if picked {
        (p.accent_control, 2.0_f32)
    } else if resp.hovered() {
        (p.muted, 1.)
    } else {
        (p.line, 1.)
    };
    painter.rect_stroke(
        card,
        7.,
        Stroke::new(width, line),
        egui::StrokeKind::Outside,
    );
    let (font, color) = if picked {
        (button_font(), p.text)
    } else {
        (FontId::proportional(13.), p.muted)
    };
    painter.text(
        Pos2::new(card.left(), card.bottom() + 17.),
        Align2::LEFT_CENTER,
        tr(ui.ctx(), label),
        font,
        color,
    );
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, picked, label)
    });
    resp.clicked() && !picked
}
