//! Compress page: High, Medium, Small, or a target size with live estimate and bad-target refusal.
use super::media_pages::*;
use super::media_parts::*;
use super::media_views::*;
use super::*;
use crate::i18n::tr_message;
use crate::media::{
    compress::{self, CompressPreset, EncodeAccel, VideoCodec},
    format_bytes,
};

impl App {
    pub(super) fn compress_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.compress_items.len();
        let page = self.media_page(ui, "compress_split", count, p);
        let busy = self.media.is_busy();
        let allow_thumb = self.smoke.is_none();
        if allow_thumb {
            self.media.ensure_encoders_probed(&ctx);
        }

        let spec = ListSpec {
            id: "compress",
            title: "Videos",
            empty: "Drop video files here",
            icon: icons::compress_tool,
            count,
            selected: self.media.compress_selected,
            busy,
            remove_on_all: false,
            short: page.short,
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.compress_row(&ctx, i, p),
            None,
            p,
        );
        if let Some(i) = ev.select {
            self.media.compress_selected = Some(i);
        }
        if let Some(i) = ev.tick {
            let item = &mut self.media.compress_items[i];
            item.ticked = !item.ticked;
            self.media.forget_finished(HomeTool::Compress);
        }
        self.list_events(ui, HomeTool::Compress, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Compress, &page, p);
            return;
        }

        let to_run: Vec<usize> = (0..self.media.compress_items.len())
            .filter(|&i| {
                let item = &self.media.compress_items[i];
                item.ticked && MediaState::compress_runnable(item)
            })
            .collect();
        let mut replace = self.media.compress_replace;
        let state = if self.media.compress_running {
            let active = self
                .media
                .compress_active_idx
                .and_then(|i| self.media.compress_items.get(i));
            self.running_state(
                &ctx,
                "Compressing…",
                "Compressing {current} of {total}",
                active.and_then(|i| i.progress),
                active.and_then(|i| i.secs_left),
            )
        } else if self.media.is_checking() {
            BarState::Checking
        } else if let Some(done) = self.finished_state(&ctx, HomeTool::Compress) {
            done
        } else {
            BarState::Ready {
                replace: Some(&mut replace),
                label: files_label(
                    &ctx,
                    to_run.len(),
                    "Compress",
                    "Compress 1 file",
                    "Compress {count} files",
                ),
                enabled: !busy
                    && !to_run.is_empty()
                    && self.media.ffmpeg_paths.is_some()
                    && self.media.compress_parse_error.is_none(),
            }
        };
        let note = self.bar_note(&ctx, HomeTool::Compress, p);
        let width = page.panel.width() - 10.;
        let bar_h = bar_height(
            ui,
            &state,
            note.as_ref().map(|n| n.0.as_str()),
            width,
            page.short,
        );
        let sel = self
            .media
            .compress_selected
            .filter(|&i| i < self.media.compress_items.len());
        if allow_thumb && let Some(idx) = sel {
            self.media.ensure_compress_sample(idx, &ctx);
        }
        let mut preset_changed = false;
        let mut target_changed = false;
        let mut codec_changed = false;
        let mut accel_changed = false;
        let preset_now = self.media.compress_preset;
        let codec_now = self.media.compress_codec;
        let accel_now = self.media.compress_accel;
        let sampling_sel = sel.is_some_and(|i| self.media.is_compress_sampling(i));

        let (bar, divider) = panel(ui, "compress", page.panel, bar_h, p, |ui, area| {
            let Some(idx) = sel else {
                self.compress_controls(
                    ui,
                    preset_now,
                    codec_now,
                    accel_now,
                    !busy,
                    &mut preset_changed,
                    &mut target_changed,
                    &mut codec_changed,
                    &mut accel_changed,
                    p,
                );
                ui.add_space(12.);
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Select a video to see its size estimate.");
                inspector_empty_state(ui, h, icons::compress_tool, text, p);
                return false;
            };
            if !page.short {
                let item = &self.media.compress_items[idx];
                let path = item.now().to_path_buf();
                let dur = item.probe.as_ref().and_then(|pr| pr.duration_secs);
                preview(ui, &path, dur, &mut self.media, allow_thumb, p);
                ui.add_space(12.);
            }
            self.compress_controls(
                ui,
                preset_now,
                codec_now,
                accel_now,
                !busy,
                &mut preset_changed,
                &mut target_changed,
                &mut codec_changed,
                &mut accel_changed,
                p,
            );
            ui.add_space(10.);
            panel_divider(ui, p);
            ui.add_space(11.);

            let item = &self.media.compress_items[idx];
            if let Some(err) = &item.probe_error {
                accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
                ui.add_space(6.);
            } else {
                section_caption(ui, tr(ui.ctx(), "Estimate"), p);
                ui.add_space(4.);
                if let Some(probe) = &item.probe {
                    detail_row(
                        ui,
                        tr(ui.ctx(), "Original"),
                        &format_bytes(probe.size_bytes),
                        p,
                    );
                }
                if let Some(plan) = &item.plan {
                    if sampling_sel && !plan.estimated_from_sample {
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Estimated size"),
                            tr(ui.ctx(), "Estimating…"),
                            p,
                        );
                    } else if let Some(est) = plan.estimated_bytes {
                        let pct = item.probe.as_ref().and_then(|pr| {
                            (pr.size_bytes > 0 && est < pr.size_bytes).then(|| {
                                ((1.0 - est as f64 / pr.size_bytes as f64) * 100.0).round() as u32
                            })
                        });
                        let val = match pct {
                            Some(n) => format!("~{} (-{n}%)", format_bytes(est)),
                            None => format!("~{}", format_bytes(est)),
                        };
                        detail_row(ui, tr(ui.ctx(), "Estimated size"), &val, p);
                    }
                    if let (Some(w), Some(h)) = (plan.out_width, plan.out_height) {
                        let res = if plan.downscaled {
                            format!("{w}×{h} ({})", tr(ui.ctx(), "scaled"))
                        } else {
                            format!("{w}×{h}")
                        };
                        detail_row(ui, tr(ui.ctx(), "Resolution"), &res, p);
                    }
                    if let Some(bps) = plan.video_bitrate_bps {
                        let kbps = (bps / 1000).max(1);
                        detail_row(
                            ui,
                            tr(ui.ctx(), "Video bitrate"),
                            &format!("{kbps} kbps"),
                            p,
                        );
                    }
                    if plan.audio_stream_count > 0 && plan.audio_bitrate_bps > 0 {
                        let kbps = plan.audio_bitrate_bps / 1000;
                        detail_row(ui, tr(ui.ctx(), "Audio"), &format!("{kbps} kbps"), p);
                    }
                    let name = item
                        .output_path
                        .as_deref()
                        .unwrap_or(&plan.output_path)
                        .file_name()
                        .unwrap_or_default();
                    detail_row(ui, tr(ui.ctx(), "Output"), &name.to_string_lossy(), p);
                    if let Some(err) = &plan.error {
                        ui.add_space(10.);
                        accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
                    } else if let Some(warn) = &plan.warning {
                        ui.add_space(10.);
                        accent_note(ui, p.accent_ink, None, &tr_message(ui.ctx(), warn), p);
                    }
                }
                if item.failed {
                    ui.add_space(8.);
                    accent_note(ui, p.danger, None, &tr_message(ui.ctx(), &item.status), p);
                }
            }
            ui.add_space(12.);
            false
        });
        let event = self.media_bar(ui, HomeTool::Compress, &page, bar, divider, state, note, p);
        self.media.compress_replace = replace;

        if preset_changed || target_changed || codec_changed || accel_changed {
            self.media.cancel_compress_sample();
            self.media.recompute_compress_plans();
            self.media.forget_finished(HomeTool::Compress);
            if allow_thumb && let Some(idx) = sel {
                self.media.ensure_compress_sample(idx, &ctx);
            }
        }
        match event {
            Some(BarEvent::Start) => self.start_compress_jobs(&to_run, &ctx),
            Some(BarEvent::Retry) => {
                let failed: Vec<usize> = self
                    .media
                    .compress_items
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.failed)
                    .map(|(i, _)| i)
                    .collect();
                self.start_compress_jobs(&failed, &ctx);
            }
            Some(BarEvent::ReplaceChanged) => {
                self.media.recompute_compress_plans();
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compress_controls(
        &mut self,
        ui: &mut Ui,
        current: CompressPreset,
        current_codec: VideoCodec,
        current_accel: EncodeAccel,
        enabled: bool,
        preset_changed: &mut bool,
        target_changed: &mut bool,
        codec_changed: &mut bool,
        accel_changed: &mut bool,
        p: Palette,
    ) {
        let reset_done = |items: &mut [CompressItem]| {
            for item in items {
                if item.done && !item.original_trashed {
                    item.done = false;
                    item.output_path = None;
                    item.output_size_bytes = None;
                    item.status = "Ready".into();
                } else if !item.done {
                    item.output_size_bytes = None;
                }
            }
        };

        section_caption(ui, tr(ui.ctx(), "Quality"), p);
        ui.add_space(6.);
        let options = [
            (CompressPreset::High, "High"),
            (CompressPreset::Medium, "Medium"),
            (CompressPreset::Small, "Small"),
            (CompressPreset::TargetSize, "Target"),
        ];
        let picked = segmented_row(ui, "compress_preset", &options, &current, enabled, p);
        if let Some(next) = picked
            && next != current
        {
            self.media.compress_preset = next;
            *preset_changed = true;
            reset_done(&mut self.media.compress_items);
        }
        if self.media.compress_preset == CompressPreset::TargetSize {
            ui.add_space(10.);
            section_caption(ui, tr(ui.ctx(), "Target size"), p);
            ui.add_space(5.);
            let w = ui.available_width().max(120.);
            let before = self.media.compress_target_text.clone();
            let resp = ui.add_enabled(
                enabled,
                egui::TextEdit::singleline(&mut self.media.compress_target_text)
                    .id(Id::new("compress_target_input"))
                    .desired_width(w)
                    .margin(egui::Margin::symmetric(10, 7))
                    .hint_text(tr(ui.ctx(), "e.g. 25 MB")),
            );
            if resp.changed() || self.media.compress_target_text != before {
                *target_changed = true;
                reset_done(&mut self.media.compress_items);
            }
            if let Some(err) = &self.media.compress_parse_error {
                ui.add_space(6.);
                accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
            } else if compress::parse_target_size_bytes(&self.media.compress_target_text).is_ok() {
                ui.add_space(5.);
                small_note(ui, tr(ui.ctx(), "Example: under 10 MB or 1.5 GB."), p);
            }
        } else {
            ui.add_space(6.);
            let hint = match self.media.compress_preset {
                CompressPreset::High => "Best picture quality with moderate size savings.",
                CompressPreset::Medium => "Balanced quality and file size for everyday use.",
                CompressPreset::Small => "Smaller sharing size, capped at 720p.",
                CompressPreset::TargetSize => "",
            };
            small_note(ui, tr(ui.ctx(), hint), p);
        }

        ui.add_space(12.);
        let codecs = [
            (VideoCodec::H264, "H.264"),
            (VideoCodec::H265, "H.265"),
            (VideoCodec::Av1, "AV1"),
        ];
        if let Some(next) = dropdown_row(
            ui,
            "compress_codec",
            tr(ui.ctx(), "Codec"),
            &codecs,
            &current_codec,
            enabled,
            p,
        ) && next != current_codec
        {
            self.media.compress_codec = next;
            *codec_changed = true;
            reset_done(&mut self.media.compress_items);
        }

        ui.add_space(6.);
        let accel_note = match current_accel {
            EncodeAccel::Cpu => {
                tr(ui.ctx(), "Software encoding. Smaller files, slower.").to_owned()
            }
            EncodeAccel::Gpu => match &self.media.encoder_caps {
                Some(caps) => {
                    if let Some(hw) = caps.hw_for(self.media.compress_codec) {
                        format!("{} ({})", hw.vendor_label(), hw.ffmpeg_name())
                    } else if self.media.compress_codec == VideoCodec::Av1 && caps.has_any_hw() {
                        tr(
                            ui.ctx(),
                            "Hardware AV1 is unavailable on this GPU. Using CPU.",
                        )
                        .to_owned()
                    } else {
                        tr(ui.ctx(), "No GPU encoder detected. Using CPU.").to_owned()
                    }
                }
                None => tr(ui.ctx(), "Checking…").to_owned(),
            },
        };
        let mut use_gpu = current_accel == EncodeAccel::Gpu;
        if switch_row_with_caption(
            ui,
            "compress_gpu",
            tr(ui.ctx(), "Hardware acceleration"),
            &accel_note,
            &mut use_gpu,
            enabled,
            p,
        ) {
            self.media.compress_accel = if use_gpu {
                EncodeAccel::Gpu
            } else {
                EncodeAccel::Cpu
            };
            *accel_changed = true;
            reset_done(&mut self.media.compress_items);
        }
    }

    fn compress_row(&self, ctx: &Context, i: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.compress_items[i];
        let blocked = item.plan.as_ref().is_some_and(|plan| plan.blocked);
        let tick = if item.done {
            Tick::Done
        } else if blocked || item.probe_error.is_some() {
            Tick::Locked
        } else if item.ticked {
            Tick::On
        } else {
            Tick::Off
        };
        let color = if item.failed {
            p.danger
        } else if item.done {
            p.accent_ink
        } else {
            p.muted
        };
        let outcome = outcome_word(item.failed, item.done);
        let (word, message) = row_status(ctx, &item.status, outcome);
        let end = if let Some(frac) = item.progress {
            let checking = frac >= 0.995 || item.status.to_ascii_lowercase().contains("verify");
            RowEnd::Bar(frac, percent_or_verify(ctx, frac, checking))
        } else if let Some(w) = self
            .waiting_word(ctx, i)
            .filter(|_| self.media.compress_running)
        {
            RowEnd::Word(w, p.muted)
        } else if self.media.compress_running && self.media.compress_active_idx == Some(i) {
            RowEnd::Word(tr(ctx, "Compressing…").to_owned(), p.accent_ink)
        } else if item.probe.is_none() && self.media.compress_probing && !item.failed {
            RowEnd::Word(tr(ctx, "Checking…").to_owned(), p.muted)
        } else if blocked && !item.failed && !item.done {
            RowEnd::Word(tr(ctx, "Too small").to_owned(), p.danger)
        } else {
            RowEnd::Word(word, color)
        };
        let sub = if let Some(m) = message {
            m
        } else if let Some(e) = &item.probe_error {
            open_error_line(ctx, e)
        } else if blocked && !item.done {
            item.plan
                .as_ref()
                .and_then(|pl| pl.error.as_deref())
                .map(|e| tr_message(ctx, e))
                .unwrap_or_default()
        } else if let Some(probe) = &item.probe {
            let sampling = self.media.is_compress_sampling(i)
                && item
                    .plan
                    .as_ref()
                    .is_some_and(|pl| !pl.estimated_from_sample);
            match (
                item.output_size_bytes,
                item.plan.as_ref().and_then(|pl| pl.estimated_bytes),
            ) {
                (Some(actual), _) => format!(
                    "{} → {}",
                    format_bytes(probe.size_bytes),
                    format_bytes(actual)
                ),
                (None, _) if sampling => format!(
                    "{} → {}",
                    format_bytes(probe.size_bytes),
                    tr(ctx, "Estimating…")
                ),
                (None, Some(est)) => format!(
                    "{} → ~{}",
                    format_bytes(probe.size_bytes),
                    format_bytes(est)
                ),
                (None, None) => probe.row_meta(),
            }
        } else {
            String::new()
        };
        let sub_color = if item.failed || (blocked && !item.done) {
            p.danger
        } else if item.done {
            p.accent_ink
        } else {
            p.muted
        };
        ListRow {
            path: &item.path,
            picture: item.now(),
            duration: item.probe.as_ref().and_then(|pr| pr.duration_secs),
            tick,
            sub,
            sub_color,
            end,
        }
    }
}

/// Clean horizontal segmented choice row sharing Ars's squircle palette.
pub(super) fn segmented_row<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    options: &[(T, &str)],
    current: &T,
    enabled: bool,
    p: Palette,
) -> Option<T> {
    let w = ui.available_width().max(120.);
    let h = if is_compact_ui(ui.ctx()) { 28. } else { 32. };
    segmented_row_sized(ui, id_salt, options, current, enabled, w, h, p)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn segmented_row_sized<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    options: &[(T, &str)],
    current: &T,
    enabled: bool,
    width: f32,
    height: f32,
    p: Palette,
) -> Option<T> {
    let (bar, _) = ui.allocate_exact_size(Vec2::new(width.max(80.), height), Sense::hover());
    squircle::paint_squircle(
        ui.painter(),
        bar,
        9.0,
        p.input,
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
    );
    let n = options.len().max(1);
    let pad = 3.0_f32;
    let seg_w = (bar.width() - pad * 2.) / n as f32;
    let dark = p.bg.r() < 128;
    let active_fill = if dark {
        blend(p.text, p.button, 0.14)
    } else {
        Color32::from_rgb(0xFC, 0xFA, 0xF5)
    };
    let active_border = if dark {
        p.line.gamma_multiply(1.1)
    } else {
        p.line
    };
    let mut picked = None;
    for (i, (val, label)) in options.iter().enumerate() {
        let sr = Rect::from_min_size(
            Pos2::new(bar.left() + pad + seg_w * i as f32, bar.top() + pad),
            Vec2::new(seg_w, (bar.height() - pad * 2.).max(16.)),
        );
        let resp = ui.interact(
            sr,
            Id::new((id_salt, i)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let active = val == current;
        let hov = enabled && resp.hovered();
        if hov {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if active {
            squircle::paint_squircle(
                ui.painter(),
                sr,
                6.5,
                active_fill,
                Stroke::new(1.0_f32, active_border),
            );
        } else if hov {
            squircle::paint_squircle_filled(ui.painter(), sr, 6.5, blend(p.text, p.input, 0.06));
        }
        let fg = if !enabled {
            p.muted.gamma_multiply(0.45)
        } else if active || hov {
            p.text
        } else {
            p.muted
        };
        let font = if active {
            FontId::new(
                12.5,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            )
        } else {
            FontId::proportional(12.5)
        };
        let mut g = ui
            .painter()
            .layout_no_wrap(tr(ui.ctx(), label).to_owned(), font.clone(), fg);
        if g.size().x > sr.width() - 8. {
            let shrunk = (font.size * (sr.width() - 8.) / g.size().x).max(10.0);
            g = ui.painter().layout_no_wrap(
                tr(ui.ctx(), label).to_owned(),
                FontId::new(shrunk, font.family),
                fg,
            );
        }
        ui.painter().galley(sr.center() - g.size() * 0.5, g, fg);
        if enabled && resp.clicked() {
            picked = Some(*val);
        }
    }
    picked
}
