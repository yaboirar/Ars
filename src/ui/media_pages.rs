//! The pages of the four media tools: Change Format, Diagnose & Fix, Recover Video and
//! Audio & Subtitles. They share one layout, built from `media_parts`.
use super::media_parts::*;
use super::media_views::*;
use super::*;
use crate::i18n::tr_message;
use crate::media::{
    self, AdvisorySeverity, IssueSeverity, ScanMode, TargetContainer, format_bytes,
    format_duration, recover::RecoveryMode, tracks::TrackFilter,
};

/// Shown on a recovered video whose sound was stored in a way that cannot be found again.
const SOUND_LOST: &str = "The sound could not be recovered.";

/// Where a page puts its list and its panel.
pub(super) struct Page4 {
    pub(super) list: Rect,
    pub(super) panel: Rect,
    pub(super) layout: PaneLayout,
    pub(super) short: bool,
    /// A short window with no files: the drop area takes all of it.
    pub(super) only_list: bool,
}

impl App {
    pub(super) fn media_page(&mut self, ui: &mut Ui, id: &str, files: usize, p: Palette) -> Page4 {
        let avail = ui.available_size();
        let layout = pane_layout(avail);
        let origin = ui.cursor().min;
        let width = &mut self.media.inspector_width;
        let (list, panel) = split_media_panes(ui, id, avail, origin, files > 0, width, p);
        Page4 {
            list,
            panel,
            layout,
            short: layout == PaneLayout::Short && files > 0,
            only_list: layout == PaneLayout::Short && files == 0,
        }
    }

    /// Under an empty list in a short window there is only room for why nothing was loaded.
    pub(super) fn note_only(&self, ui: &mut Ui, tool: HomeTool, page: &Page4, p: Palette) {
        if let Some((text, color)) = self.bar_note(ui.ctx(), tool, p) {
            let mut place = ui.new_child(egui::UiBuilder::new().max_rect(page.panel));
            let text = RichText::new(text).size(11.5).color(color);
            place.add(egui::Label::new(text).truncate());
        }
    }

    /// The line above the main button: why files did not load, or that FFmpeg is still missing.
    pub(super) fn bar_note(
        &self,
        ctx: &Context,
        tool: HomeTool,
        p: Palette,
    ) -> Option<(String, Color32)> {
        if let Some(text) = self.media.notice_for(tool) {
            return Some((tr_message(ctx, text), p.text));
        }
        if self.media.ffmpeg_paths.is_some() {
            return None;
        }
        if self.media.ffmpeg_error.is_some() {
            let text = "Ars could not get FFmpeg. Check your internet connection.";
            return Some((tr(ctx, text).to_owned(), p.danger));
        }
        let status = &self.media.ffmpeg_status;
        (self.media.ffmpeg_downloading && !status.is_empty())
            .then(|| (tr_message(ctx, status), p.muted))
    }

    /// Draws the bar of a tool and does what does not depend on the tool. Returns the rest.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn media_bar(
        &mut self,
        ui: &mut Ui,
        tool: HomeTool,
        page: &Page4,
        bar: Rect,
        divider: bool,
        state: BarState,
        note: Option<(String, Color32)>,
        p: Palette,
    ) -> Option<BarEvent> {
        // Without FFmpeg nothing can start; after a failed try the button tries again.
        let failed = self.media.ffmpeg_paths.is_none() && self.media.ffmpeg_error.is_some();
        let state = if failed {
            BarState::Ready {
                replace: None,
                label: tr(ui.ctx(), "Try again").to_owned(),
                enabled: true,
            }
        } else {
            state
        };
        let note = note.as_ref().map(|(text, color)| (text.as_str(), *color));
        let event = bottom_bar(ui, bar, state, note, divider, page.short, p)?;
        match event {
            BarEvent::Start if failed => {
                self.start_ffmpeg_download(ui.ctx());
                return None;
            }
            BarEvent::Cancel => self.cancel_media_job(),
            BarEvent::OpenFolder => {
                let finished = self.media.finished.as_ref().filter(|f| f.tool == tool);
                if let Some(path) = finished.and_then(|f| f.folder.clone()) {
                    show_in_folder(&path);
                }
            }
            _ => return Some(event),
        }
        None
    }

    /// What the bar says after a job, and which words it uses for the files that worked.
    pub(super) fn finished_state(
        &self,
        ctx: &Context,
        tool: HomeTool,
    ) -> Option<BarState<'static>> {
        let done = self.media.finished.as_ref().filter(|f| f.tool == tool)?;
        let worked = match tool {
            HomeTool::Remux => "{count} converted",
            HomeTool::Compress => "{count} compressed",
            HomeTool::TrimJoin => "{count} saved",
            HomeTool::Diagnose => "{count} fixed",
            HomeTool::Recover => "{count} recovered",
            _ => "{count} done",
        };
        let count = |text, n: usize| tr(ctx, text).replace("{count}", &n.to_string());
        let mut title = Vec::new();
        if done.worked > 0 {
            title.push(count(worked, done.worked));
        }
        if done.failed > 0 {
            title.push(count("{count} failed", done.failed));
        }
        let sub = match tool {
            _ if done.worked == 0 => None,
            HomeTool::Recover => None,
            _ if done.replaced => Some("The originals are in the Recycle Bin."),
            _ => Some("Saved next to the originals."),
        };
        Some(BarState::Finished {
            title: title.join(", "),
            sub,
            some_worked: done.worked > 0,
            some_failed: done.failed > 0,
        })
    }

    /// "Converting 2 of 3", with the progress over all files and the time that is left.
    pub(super) fn running_state(
        &self,
        ctx: &Context,
        one: &str,
        many: &str,
        frac: Option<f32>,
        secs_left: Option<f64>,
    ) -> BarState<'static> {
        let part = frac.unwrap_or(0.);
        let Some(meter) = &self.media.meter else {
            return BarState::Running {
                label: tr(ctx, one).to_owned(),
                frac: part,
                percent: None,
                secs_left: None,
            };
        };
        let overall = meter.overall(part);
        let label = if meter.total() > 1 {
            tr(ctx, many)
                .replace("{current}", &meter.current().to_string())
                .replace("{total}", &meter.total().to_string())
        } else {
            tr(ctx, one).to_owned()
        };
        BarState::Running {
            label,
            frac: overall,
            percent: Some((overall * 100.).floor() as u32),
            secs_left: meter.secs_left(part, secs_left),
        }
    }

    /// What a waiting file says while others are worked on.
    pub(super) fn waiting_word(&self, ctx: &Context, idx: usize) -> Option<String> {
        let ahead = self.media.meter.as_ref()?.ahead_of(idx)?;
        Some(tr(ctx, if ahead == 0 { "Next" } else { "Queued" }).to_owned())
    }

    /// Handles what every list does the same way. Returns the video picked with "Add video".
    pub(super) fn list_events(
        &mut self,
        ui: &Ui,
        tool: HomeTool,
        ev: &ListEvents,
        allow_thumb: bool,
    ) {
        self.media
            .request_thumbs_batch(ev.thumbs.clone(), allow_thumb, ui.ctx());
        if let Some(idx) = ev.remove {
            self.remove_file(tool, idx);
        }
        if ev.clear {
            self.clear_files(tool);
        }
        let mut picked = Vec::new();
        if ev.pick_files {
            picked = rfd::FileDialog::new().pick_files().unwrap_or_default();
        } else if ev.pick_folder {
            picked.extend(rfd::FileDialog::new().pick_folder());
        }
        if !picked.is_empty() {
            let ctx = ui.ctx();
            match tool {
                HomeTool::Remux => self.load_files_for_remux(picked, ctx),
                HomeTool::Compress => self.load_files_for_compress(picked, ctx),
                HomeTool::TrimJoin => self.load_files_for_trim(picked, ctx),
                HomeTool::Diagnose => self.load_files_for_diagnose(picked, ctx),
                HomeTool::Tracks => self.load_files_for_tracks(picked, ctx),
                HomeTool::Recover => self.load_files_for_recover(picked, ctx),
                HomeTool::Player => self.play_files(picked, ctx),
                HomeTool::Rename => {}
            }
        }
    }

    pub(super) fn remux_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.remux_items.len();
        let page = self.media_page(ui, "remux_split", count, p);
        let busy = self.media.is_busy();
        let allow_thumb = self.smoke.is_none();
        let target = self.media.target();

        let spec = ListSpec {
            id: "remux",
            title: "Videos",
            empty: "Drop video files here",
            icon: icons::remux_tool,
            count,
            selected: self.media.remux_selected,
            busy,
            remove_on_all: false,
            short: page.short,
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.remux_row(&ctx, i, p),
            None,
            p,
        );
        if let Some(i) = ev.select {
            self.media.remux_selected = Some(i);
        }
        if let Some(i) = ev.tick {
            let item = &mut self.media.remux_items[i];
            item.ticked = !item.ticked;
            self.media.forget_finished(HomeTool::Remux);
        }
        self.list_events(ui, HomeTool::Remux, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Remux, &page, p);
            return;
        }

        let to_convert: Vec<usize> = (0..self.media.remux_items.len())
            .filter(|&i| {
                let item = &self.media.remux_items[i];
                item.ticked && self.media.remux_runnable(item)
            })
            .collect();
        let mut replace = self.media.remux_replace;
        let state = if self.media.remux_running {
            let active = self.media.remux_active_idx;
            let active = active.and_then(|i| self.media.remux_items.get(i));
            self.running_state(
                &ctx,
                "Converting…",
                "Converting {current} of {total}",
                active.and_then(|i| i.progress),
                active.and_then(|i| i.secs_left),
            )
        } else if self.media.is_checking() {
            BarState::Checking
        } else if let Some(done) = self.finished_state(&ctx, HomeTool::Remux) {
            done
        } else {
            BarState::Ready {
                replace: Some(&mut replace),
                label: files_label(
                    &ctx,
                    to_convert.len(),
                    "Convert",
                    "Convert 1 file",
                    "Convert {count} files",
                ),
                enabled: !busy && !to_convert.is_empty() && self.media.ffmpeg_paths.is_some(),
            }
        };
        let note = self.bar_note(&ctx, HomeTool::Remux, p);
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
            .remux_selected
            .filter(|&i| i < self.media.remux_items.len());
        let mut chosen = None;
        let format_first = page.layout != PaneLayout::SideBySide;
        let (bar, divider) = panel(ui, "remux", page.panel, bar_h, p, |ui, area| {
            let Some(idx) = sel else {
                format_picker(ui, target, !busy, &mut chosen, p);
                ui.add_space(12.);
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Select a video to preview its details.");
                inspector_empty_state(ui, h, icons::remux_tool, text, p);
                return false;
            };
            if format_first {
                format_picker(ui, target, !busy, &mut chosen, p);
                self.remux_notes(ui, idx, p);
                ui.add_space(14.);
            } else {
                ui.add_space(4.);
            }
            if !page.short {
                let item = &self.media.remux_items[idx];
                let path = item.now().to_path_buf();
                let duration = item.probe.as_ref().and_then(|pr| pr.duration_secs);
                preview(ui, &path, duration, &mut self.media, allow_thumb, p);
                ui.add_space(12.);
            }
            let item = &self.media.remux_items[idx];
            if let Some(err) = &item.probe_error {
                accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
                ui.add_space(6.);
            } else {
                section_caption(ui, tr(ui.ctx(), "Details"), p);
                ui.add_space(4.);
                let already = self.media.remux_already(item);
                let planned = item.plan.as_ref().filter(|p| !already && !p.blocked);
                let output = item.output_path.as_deref();
                if let Some(output) = output.or(planned.map(|plan| plan.output_path.as_path())) {
                    let name = output.file_name().unwrap_or_default();
                    detail_row(ui, tr(ui.ctx(), "Output"), &name.to_string_lossy(), p);
                }
                if let Some(probe) = &item.probe {
                    if let Some(res) = probe.resolution_label() {
                        detail_row(ui, tr(ui.ctx(), "Video"), &res, p);
                    }
                    let audio = track_summary(ui.ctx(), &probe.audio_summary());
                    detail_row(ui, tr(ui.ctx(), "Audio"), &audio, p);
                    let subs = track_summary(ui.ctx(), &probe.subtitle_summary());
                    detail_row(ui, tr(ui.ctx(), "Subtitles"), &subs, p);
                }
                if item.failed {
                    ui.add_space(8.);
                    accent_note(ui, p.danger, None, &tr_message(ui.ctx(), &item.status), p);
                }
            }
            if !format_first {
                ui.add_space(10.);
                panel_divider(ui, p);
                ui.add_space(13.);
                format_picker(ui, target, !busy, &mut chosen, p);
                self.remux_notes(ui, idx, p);
            }
            ui.add_space(12.);
            false
        });
        let event = self.media_bar(ui, HomeTool::Remux, &page, bar, divider, state, note, p);

        if let Some(target) = chosen.filter(|t| *t != self.media.target()) {
            self.media.remux_target = Some(target);
            // What was converted before can be converted again to the new format.
            for item in &mut self.media.remux_items {
                if item.done && !item.original_trashed {
                    item.done = false;
                    item.output_path = None;
                    item.status = tr(&ctx, "Ready").into();
                }
            }
            self.media.recompute_remux_plans();
            self.media.forget_finished(HomeTool::Remux);
        }
        match event {
            Some(BarEvent::Start) => self.start_remux_jobs(&to_convert, &ctx),
            Some(BarEvent::Retry) => {
                let items = self.media.remux_items.iter().enumerate();
                let failed: Vec<usize> = items.filter(|(_, i)| i.failed).map(|(i, _)| i).collect();
                self.start_remux_jobs(&failed, &ctx);
            }
            Some(BarEvent::ReplaceChanged) => {
                self.media.remux_replace = !self.media.remux_replace;
                self.media.recompute_remux_plans();
            }
            _ => {}
        }
    }

    fn remux_row(&self, ctx: &Context, i: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.remux_items[i];
        let already = self.media.remux_already(item);
        let blocked = item.plan.as_ref().is_some_and(|plan| plan.blocked);
        let tick = if item.done {
            Tick::Done
        } else if already || blocked || item.probe_error.is_some() {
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
        } else if let Some(word) = self
            .waiting_word(ctx, i)
            .filter(|_| self.media.remux_running)
        {
            RowEnd::Word(word, p.muted)
        } else if self.media.remux_running && self.media.remux_active_idx == Some(i) {
            RowEnd::Word(tr(ctx, "Converting…").to_owned(), p.accent_ink)
        } else if item.probe.is_none() && self.media.remux_probing && !item.failed {
            RowEnd::Word(tr(ctx, "Checking…").to_owned(), p.muted)
        } else if already && !item.failed {
            RowEnd::Word(already_label(ctx, self.media.target()), p.muted)
        } else if blocked && !item.failed && !item.done {
            RowEnd::Word(tr(ctx, "Can't convert").to_owned(), p.muted)
        } else {
            RowEnd::Word(word, color)
        };
        let error = item.probe_error.as_deref();
        let message = message.or_else(|| error.map(|e| open_error_line(ctx, e)));
        let sub_color = if message.is_some() { color } else { p.muted };
        // The reason a file cannot be converted comes first in its notes.
        let reason = item.plan.as_ref().filter(|_| blocked && !item.done);
        let reason = reason.and_then(|plan| plan.advisories.first());
        let message = message.or_else(|| reason.map(|why| tr_message(ctx, &why.message)));
        let meta = || {
            item.probe
                .as_ref()
                .map(super::super::media::MediaProbe::row_meta)
        };
        ListRow {
            path: &item.path,
            picture: item.now(),
            duration: item.probe.as_ref().and_then(|pr| pr.duration_secs),
            tick,
            sub: message.or_else(meta).unwrap_or_default(),
            sub_color,
            end,
        }
    }

    /// What changing the format does to the open file, under the format dropdown.
    fn remux_notes(&self, ui: &mut Ui, idx: usize, p: Palette) {
        let item = &self.media.remux_items[idx];
        if self.media.remux_already(item) {
            ui.add_space(7.);
            small_note(ui, &already_label(ui.ctx(), self.media.target()), p);
            return;
        }
        let Some(plan) = item.plan.as_ref().filter(|_| !item.done) else {
            return;
        };
        // When nothing will be made, only the reason matters. It comes first.
        let shown = if plan.blocked { 1 } else { usize::MAX };
        for advisory in plan.advisories.iter().take(shown) {
            let color = match advisory.severity {
                AdvisorySeverity::Info => {
                    ui.add_space(7.);
                    small_note(ui, &tr_message(ui.ctx(), &advisory.message), p);
                    continue;
                }
                AdvisorySeverity::Loss => p.danger,
                AdvisorySeverity::Warning => p.accent_ink,
            };
            ui.add_space(10.);
            accent_note(ui, color, None, &tr_message(ui.ctx(), &advisory.message), p);
        }
    }

    pub(super) fn diagnose_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.diagnose_items.len();
        let page = self.media_page(ui, "diagnose_split", count, p);
        let busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();
        let allow_thumb = self.smoke.is_none();
        let mut deep_scan = None;
        let mut fix_one = None;

        let spec = ListSpec {
            id: "diagnose",
            title: "Videos",
            empty: "Drop videos here to scan",
            icon: icons::diagnose_tool,
            count,
            selected: self.media.diagnose_selected,
            busy,
            remove_on_all: false,
            short: page.short,
        };
        let items = &self.media.diagnose_items;
        let mut menu = |ui: &mut Ui, i: usize| {
            let item = &items[i];
            let mut entry = |label: &str, can: bool, out: &mut Option<usize>| {
                let button = egui::Button::new(tr(ui.ctx(), label));
                if ui.add_enabled(!busy && has_ff && can, button).clicked() {
                    *out = Some(i);
                    ui.close();
                }
            };
            entry("Deep Scan", item.can_scan(), &mut deep_scan);
            entry("Fix file", item.can_fix(), &mut fix_one);
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.diagnose_row(&ctx, i, p),
            Some(&mut menu),
            p,
        );
        if let Some(i) = ev.select {
            self.media.diagnose_selected = Some(i);
            self.media.diagnose_batch_tab = false;
        }
        if let Some(i) = ev.tick {
            let item = &mut self.media.diagnose_items[i];
            item.ticked = !item.ticked;
            self.media.forget_finished(HomeTool::Diagnose);
        }
        self.list_events(ui, HomeTool::Diagnose, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Diagnose, &page, p);
            return;
        }

        let items = self.media.diagnose_items.iter().enumerate();
        let to_fix: Vec<usize> = items
            .filter(|(_, i)| i.ticked && i.can_fix())
            .map(|(i, _)| i)
            .collect();
        let mut replace = self.media.diagnose_replace;
        let state = if self.media.diagnose_running && self.media.meter.is_some() {
            let active = self.media.diagnose_active_idx;
            let active = active.and_then(|i| self.media.diagnose_items.get(i));
            let (one, many) = if active.is_some_and(|i| i.deep_scanning) {
                ("Deep scanning…", "Deep scanning…")
            } else {
                ("Fixing…", "Fixing {current} of {total}")
            };
            let frac = active.and_then(|i| i.progress);
            let secs = active.and_then(|i| i.secs_left);
            self.running_state(&ctx, one, many, frac, secs)
        } else if self.media.diagnose_running || self.media.is_checking() {
            BarState::Checking
        } else if let Some(done) = self.finished_state(&ctx, HomeTool::Diagnose) {
            done
        } else {
            BarState::Ready {
                replace: Some(&mut replace),
                label: files_label(&ctx, to_fix.len(), "Fix", "Fix 1 file", "Fix {count} files"),
                enabled: !busy && has_ff && !to_fix.is_empty(),
            }
        };
        let note = self.bar_note(&ctx, HomeTool::Diagnose, p);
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
            .diagnose_selected
            .filter(|&i| i < self.media.diagnose_items.len());
        let mut recover = None;
        let (bar, divider) = panel(ui, "diagnose", page.panel, bar_h, p, |ui, area| {
            if self.media.diagnose_items.len() > 1 {
                scope_tabs(ui, "diag_tab", &mut self.media.diagnose_batch_tab, p);
            } else {
                self.media.diagnose_batch_tab = false;
                ui.add_space(4.);
            }
            if self.media.diagnose_batch_tab {
                self.diagnose_summary(ui, p);
                return true;
            }
            let Some(idx) = sel else {
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Pick a video to view its scan report.");
                inspector_empty_state(ui, h, icons::diagnose_tool, text, p);
                return false;
            };
            if !page.short {
                let item = &self.media.diagnose_items[idx];
                let path = item.now().to_path_buf();
                let duration = item.report.as_ref().and_then(|r| r.probe.duration_secs);
                preview(ui, &path, duration, &mut self.media, allow_thumb, p);
                ui.add_space(8.);
            }
            let item = &self.media.diagnose_items[idx];
            if self.diagnose_details(ui, item, p) {
                recover = Some(item.path.clone());
            }
            ui.add_space(9.);
            let clean = item.report.as_ref();
            let clean = clean.is_some_and(|r| r.mode == ScanMode::Deep && r.issues.is_empty());
            let caption = if clean {
                "No problems found. The whole video played cleanly."
            } else {
                "Checks the whole video for hidden damage."
            };
            let can_scan = !busy && has_ff && item.can_scan();
            let caption = Some(tr(ui.ctx(), caption));
            let (title, button) = (tr(ui.ctx(), "Deep Scan"), tr(ui.ctx(), "Scan"));
            if action_row(ui, title, caption, button, can_scan, p) {
                deep_scan = Some(idx);
            }
            ui.add_space(8.);
            true
        });
        let event = self.media_bar(ui, HomeTool::Diagnose, &page, bar, divider, state, note, p);

        match event {
            Some(BarEvent::Start) => self.start_fix_items(to_fix, &ctx),
            Some(BarEvent::Retry) => {
                let items = self.media.diagnose_items.iter().enumerate();
                let failed = items.filter(|(_, i)| i.error.is_some() && i.can_fix());
                let failed = failed.map(|(i, _)| i).collect();
                self.start_fix_items(failed, &ctx);
            }
            Some(BarEvent::ReplaceChanged) => {
                self.media.diagnose_replace = !self.media.diagnose_replace;
            }
            _ => {}
        }
        if let Some(path) = recover {
            self.load_files_for_recover(vec![path], &ctx);
        }
        if let Some(idx) = deep_scan {
            self.start_deep_scan(idx, &ctx);
        }
        if let Some(idx) = fix_one {
            self.start_fix_items(vec![idx], &ctx);
        }
    }

    fn diagnose_row(&self, ctx: &Context, i: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.diagnose_items[i];
        let tick = match (item.fixed_output.is_some(), item.can_fix(), item.ticked) {
            (true, ..) => Tick::Done,
            (_, false, _) => Tick::Locked,
            (_, _, true) => Tick::On,
            _ => Tick::Off,
        };
        let report = item.report.as_ref();
        let color = if item.error.is_some()
            || report.is_some_and(super::super::media::ScanReport::has_errors)
        {
            p.danger
        } else if report.is_some_and(|r| r.has_fixable_issues() || r.has_warnings()) {
            p.accent_ink
        } else {
            p.muted
        };
        let outcome = item.fixed_output.is_some().then_some("Fixed");
        let (word, message) = row_status(ctx, &item.status, outcome);
        let working = item.deep_scanning || item.fixing;
        let end = if let Some(frac) = item.progress.filter(|_| working) {
            RowEnd::Bar(frac, percent_or_verify(ctx, frac, frac >= 0.995))
        } else if let Some(word) = self.waiting_word(ctx, i).filter(|_| item.fixing) {
            RowEnd::Word(word, p.muted)
        } else if working || item.scanning {
            let (word, color) = match (item.fixing, item.deep_scanning) {
                (true, _) => ("Fixing…", p.accent_ink),
                (_, true) => ("Deep scanning…", p.accent_ink),
                _ => ("Checking…", p.muted),
            };
            RowEnd::Word(tr(ctx, word).to_owned(), color)
        } else {
            RowEnd::Word(word, color)
        };
        let error = item.error.as_deref();
        let message = message.or_else(|| error.map(|e| open_error_line(ctx, e)));
        let sub_color = if item.error.is_some() {
            p.danger
        } else {
            p.muted
        };
        ListRow {
            path: &item.path,
            picture: item.now(),
            duration: report.and_then(|r| r.probe.duration_secs),
            tick,
            sub: message
                .or_else(|| report.map(|r| r.probe.row_meta()))
                .unwrap_or_default(),
            sub_color,
            end,
        }
    }

    /// The facts and the health report of the open file. Returns true when it should go to
    /// Recover Video.
    fn diagnose_details(&self, ui: &mut Ui, item: &DiagnoseItem, p: Palette) -> bool {
        let name = item.path.file_name().unwrap_or_default().to_string_lossy();
        let name = RichText::new(name).font(semibold(13.5)).color(p.text);
        ui.add(egui::Label::new(name).wrap());
        if let Some(report) = &item.report {
            let probe = &report.probe;
            ui.add_space(4.);
            detail_row(ui, tr(ui.ctx(), "Format"), &probe.container_label(), p);
            detail_row(ui, tr(ui.ctx(), "Size"), &format_bytes(probe.size_bytes), p);
            if let Some(d) = probe.duration_secs {
                detail_row(ui, tr(ui.ctx(), "Length"), &format_duration(d), p);
            }
            let status = if item.fixed_output.is_some() {
                "Fixed"
            } else {
                scan_result_label(report, ScanMode::Quick)
            };
            detail_row(ui, tr(ui.ctx(), "Status"), tr(ui.ctx(), status), p);
        }
        if let Some(out) = &item.fixed_output {
            let name = out.file_name().unwrap_or_default().to_string_lossy();
            detail_row(ui, tr(ui.ctx(), "Output"), &name, p);
        }
        ui.add_space(if item.report.is_some() { 6. } else { 12. });
        panel_divider(ui, p);

        if let Some(report) = item.report.as_ref().filter(|r| !r.issues.is_empty()) {
            ui.add_space(9.);
            section_caption(ui, tr(ui.ctx(), "Health report"), p);
            ui.add_space(5.);
            for issue in &report.issues {
                let color = match issue.severity {
                    IssueSeverity::Error => p.danger,
                    IssueSeverity::Warning => p.accent_ink,
                    IssueSeverity::Info => p.muted,
                };
                let caption = if issue.fixable && issue.severity == IssueSeverity::Info {
                    "Optional"
                } else if issue.fixable {
                    "Can be fixed"
                } else if issue.severity == IssueSeverity::Error {
                    "Can't be fixed"
                } else {
                    "Note"
                };
                let caption = Some(tr(ui.ctx(), caption));
                accent_note(ui, color, caption, &tr_message(ui.ctx(), &issue.message), p);
                ui.add_space(8.);
            }
            ui.add_space(2.);
            panel_divider(ui, p);
        }
        let mut recover = false;
        if let Some(err) = &item.error {
            ui.add_space(12.);
            let mut text = tr_message(ui.ctx(), err);
            if err == media::CANNOT_OPEN {
                let hint = tr(ui.ctx(), "Recovery may be able to rebuild it.");
                text = format!("{text}\n{hint}");
            }
            accent_note(ui, p.danger, None, &text, p);
            ui.add_space(12.);
            let h = if is_compact_ui(ui.ctx()) { 28. } else { 34. };
            let size = Vec2::new(ui.available_width(), h);
            let label = tr(ui.ctx(), "Recover Video");
            recover = secondary_button(ui, label, size, p, !self.media.is_busy()).clicked();
            ui.add_space(14.);
            panel_divider(ui, p);
        }
        recover
    }

    fn diagnose_summary(&self, ui: &mut Ui, p: Palette) {
        let items = &self.media.diagnose_items;
        let count = |test: &dyn Fn(&DiagnoseItem) -> bool| items.iter().filter(|i| test(i)).count();
        let report = |i: &DiagnoseItem, test: fn(&media::ScanReport) -> bool| {
            i.report.as_ref().is_some_and(test)
        };
        let healthy = count(&|i| {
            i.error.is_none()
                && report(i, |r| {
                    !r.has_fixable_issues() && !r.has_errors() && !r.has_warnings()
                })
        });
        let damaged = count(&|i| {
            i.error.is_some() || report(i, |r| r.has_errors() && !r.has_fixable_issues())
        });
        let fixed = count(&|i| i.fixed_output.is_some());
        section_caption(ui, tr(ui.ctx(), "Summary"), p);
        ui.add_space(6.);
        let rows = [
            ("Total", items.len(), true),
            ("Fixable", count(&|i| i.needs_fix()), true),
            ("Healthy", healthy, true),
            ("Damaged", damaged, damaged > 0),
            ("Fixed", fixed, fixed > 0),
        ];
        for (label, n, shown) in rows {
            if shown {
                detail_row(ui, tr(ui.ctx(), label), &n.to_string(), p);
            }
        }
    }

    pub(super) fn recover_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.recover_items.len();
        let page = self.media_page(ui, "recover_split", count, p);
        let busy = self.media.is_busy();
        let allow_thumb = self.smoke.is_none();

        let spec = ListSpec {
            id: "recover",
            title: "Broken videos",
            empty: "Drop broken videos here",
            icon: icons::recover_tool,
            count,
            selected: self.media.recover_selected,
            busy,
            remove_on_all: false,
            short: page.short,
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.recover_row(&ctx, i, p),
            None,
            p,
        );
        if let Some(i) = ev.select.or(ev.link) {
            self.media.recover_selected = Some(i);
        }
        if let Some(i) = ev.tick {
            let item = &mut self.media.recover_items[i];
            item.ticked = !item.ticked;
            self.media.forget_finished(HomeTool::Recover);
        }
        if ev.link.is_some()
            && let Some(good) = rfd::FileDialog::new().pick_file()
        {
            self.offer_reference(good, &ctx);
        }
        self.list_events(ui, HomeTool::Recover, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Recover, &page, p);
            return;
        }

        let items = self.media.recover_items.iter().enumerate();
        let to_recover: Vec<usize> = items
            .filter(|(_, i)| i.ticked && i.ready())
            .map(|(i, _)| i)
            .collect();
        let state = if self.media.recover_running {
            let mut active = self.media.recover_items.iter();
            let frac = active.find_map(|i| i.progress);
            self.running_state(
                &ctx,
                "Recovering video…",
                "Recovering {current} of {total}",
                frac,
                None,
            )
        } else if self.media.is_checking() {
            BarState::Checking
        } else if let Some(done) = self.finished_state(&ctx, HomeTool::Recover) {
            done
        } else {
            BarState::Ready {
                replace: None,
                label: files_label(
                    &ctx,
                    to_recover.len(),
                    "Recover",
                    "Recover 1 file",
                    "Recover {count} files",
                ),
                enabled: !busy && !to_recover.is_empty() && self.media.ffmpeg_paths.is_some(),
            }
        };
        let note = self.bar_note(&ctx, HomeTool::Recover, p);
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
            .recover_selected
            .filter(|&i| i < self.media.recover_items.len());
        let (bar, divider) = panel(ui, "recover", page.panel, bar_h, p, |ui, area| {
            let Some(idx) = sel else {
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Drop a broken video to check what it needs.");
                inspector_empty_state(ui, h, icons::recover_tool, text, p);
                return false;
            };
            ui.add_space(4.);
            let item = &self.media.recover_items[idx];
            let outcome = item.outcome.clone();
            if !page.short {
                let shown = outcome.as_ref().map_or(&item.path, |o| &o.output_path);
                let shown = shown.clone();
                let duration = outcome.as_ref().and_then(|o| o.duration_secs);
                preview(ui, &shown, duration, &mut self.media, allow_thumb, p);
                ui.add_space(12.);
            }
            let item = &self.media.recover_items[idx];
            let Some(needs) = &item.assessment else {
                return false;
            };
            section_caption(ui, tr(ui.ctx(), "Details"), p);
            ui.add_space(4.);
            let name = match &outcome {
                Some(o) => o
                    .output_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                None => {
                    let stem = item.path.file_stem().unwrap_or_default().to_string_lossy();
                    let ext = item
                        .path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("mp4");
                    format!("{stem} (recovered).{ext}")
                }
            };
            let method = match (&item.reference, needs.mode) {
                (Some(good), _) => {
                    let good = good.file_name().unwrap_or_default().to_string_lossy();
                    tr(ui.ctx(), "Rebuild with {file}").replace("{file}", &good)
                }
                (None, RecoveryMode::DirectSalvage) => tr(ui.ctx(), "Direct rebuild").to_owned(),
                (None, _) => tr(ui.ctx(), "Rebuild with another video").to_owned(),
            };
            detail_row(ui, tr(ui.ctx(), "New file"), &name, p);
            detail_row(ui, tr(ui.ctx(), "Saved in"), tr(ui.ctx(), "Same folder"), p);
            detail_row(
                ui,
                tr(ui.ctx(), "Original"),
                tr(ui.ctx(), "Kept untouched"),
                p,
            );
            detail_row(ui, tr(ui.ctx(), "Method"), &method, p);
            if let Some(err) = &item.error {
                ui.add_space(10.);
                accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
            }
            if outcome.is_some_and(|o| o.sound_lost) {
                ui.add_space(10.);
                accent_note(ui, p.accent_ink, None, tr(ui.ctx(), SOUND_LOST), p);
            }
            ui.add_space(12.);
            false
        });
        let event = self.media_bar(ui, HomeTool::Recover, &page, bar, divider, state, note, p);
        match event {
            Some(BarEvent::Start) => self.start_recover_jobs(&to_recover, &ctx),
            Some(BarEvent::Retry) => {
                let items = self.media.recover_items.iter().enumerate();
                let failed = items.filter(|(_, i)| i.error.is_some());
                let failed: Vec<usize> = failed.map(|(i, _)| i).collect();
                self.start_recover_jobs(&failed, &ctx);
            }
            _ => {}
        }
    }

    fn recover_row(&self, ctx: &Context, i: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.recover_items[i];
        let word = |text: &str, color| RowEnd::Word(tr(ctx, text).to_owned(), color);
        let tick = if item.outcome.is_some() {
            Tick::Done
        } else if !item.ready() {
            Tick::Locked
        } else if item.ticked {
            Tick::On
        } else {
            Tick::Off
        };
        let mut sub = String::new();
        let mut sub_color = p.muted;
        let end = if let Some(frac) = item.progress {
            RowEnd::Bar(frac, percent_or_verify(ctx, frac, frac >= 0.995))
        } else if item.outcome.is_some() {
            word("Done", p.accent_ink)
        } else if let Some(error) = &item.error {
            sub = tr_message(ctx, error);
            sub_color = p.danger;
            word("Error", p.danger)
        } else if let Some(text) = self.waiting_word(ctx, i).filter(|_| item.running) {
            RowEnd::Word(text, p.muted)
        } else if item.canceled {
            word("Canceled", p.muted)
        } else if item.needs_video() {
            sub = tr(
                ctx,
                if item.mismatch {
                    "That video does not match. Try another one."
                } else {
                    media::recover::NEEDS_GOOD_VIDEO
                },
            )
            .to_owned();
            RowEnd::Link("Add video")
        } else if let Some(checked) = &item.assessment {
            let healthy = checked.complete && !item.ticked;
            word(if healthy { "Healthy" } else { "Ready" }, p.muted)
        } else {
            let checking = self.media.recover_checking;
            word(if checking { "Checking…" } else { "" }, p.muted)
        };
        if sub.is_empty()
            && let Some(checked) = &item.assessment
        {
            sub = format!(
                "{}, {}",
                checked.format_label,
                format_bytes(checked.size_bytes)
            );
            if let Some(d) = item.outcome.as_ref().and_then(|o| o.duration_secs) {
                sub.push_str(", ");
                sub.push_str(&format_duration(d));
            }
        }
        let outcome = item.outcome.as_ref();
        if outcome.is_some_and(|o| o.sound_lost) {
            sub = tr(ctx, SOUND_LOST).to_owned();
            sub_color = p.accent_ink;
        }
        ListRow {
            path: &item.path,
            picture: outcome.map_or(&item.path, |o| &o.output_path),
            duration: outcome.and_then(|o| o.duration_secs),
            tick,
            sub,
            sub_color,
            end,
        }
    }

    pub(super) fn tracks_ui(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let count = self.media.tracks_items.len();
        if count < 2 {
            self.media.tracks_batch_tab = false;
        }
        let page = self.media_page(ui, "tracks_split", count, p);
        let busy = self.media.is_busy();
        let has_ff = self.media.ffmpeg_paths.is_some();
        let allow_thumb = self.smoke.is_none();

        let spec = ListSpec {
            id: "tracks",
            title: "Videos",
            empty: "Drop video files here",
            icon: icons::tracks_tool,
            count,
            selected: self.media.tracks_selected,
            busy,
            remove_on_all: true,
            short: page.short,
        };
        let ev = media_list(
            ui,
            page.list,
            &spec,
            &self.media.thumbs,
            |i| self.tracks_row(&ctx, i, p),
            None,
            p,
        );
        if let Some(i) = ev.select {
            self.media.tracks_selected = Some(i);
            self.media.tracks_batch_tab = false;
            self.media.forget_finished(HomeTool::Tracks);
        }
        if let Some(i) = ev.tick {
            let ticked = !self.media.tracks_ticked(i);
            let batch = self.media.tracks_batch_tab;
            let item = &mut self.media.tracks_items[i];
            if batch {
                item.ticked = ticked;
                self.apply_tracks_batch_rules();
            } else {
                item.ticked_here = Some(ticked);
            }
            self.media.forget_finished(HomeTool::Tracks);
        }
        self.list_events(ui, HomeTool::Tracks, &ev, allow_thumb);
        if page.only_list {
            self.note_only(ui, HomeTool::Tracks, &page, p);
            return;
        }

        let to_apply: Vec<usize> = (0..self.media.tracks_items.len())
            .filter(|&i| {
                self.media.tracks_ticked(i)
                    && MediaState::tracks_editable(&self.media.tracks_items[i])
            })
            .collect();
        let mut replace = self.media.tracks_replace;
        let state = if self.media.tracks_running {
            let active = self.media.tracks_active_idx;
            let active = active.and_then(|i| self.media.tracks_items.get(i));
            let one = if self.media.meter.is_some() {
                "Applying changes…"
            } else {
                "Extracting…"
            };
            self.running_state(
                &ctx,
                one,
                "Applying {current} of {total}",
                active.and_then(|i| i.progress),
                active.and_then(|i| i.secs_left),
            )
        } else if self.media.is_checking() {
            BarState::Checking
        } else if let Some(done) = self.finished_state(&ctx, HomeTool::Tracks) {
            done
        } else {
            BarState::Ready {
                replace: Some(&mut replace),
                label: files_label(
                    &ctx,
                    to_apply.len(),
                    "Apply",
                    "Apply to 1 file",
                    "Apply to {count} files",
                ),
                enabled: !busy && has_ff && !to_apply.is_empty(),
            }
        };
        let note = self.bar_note(&ctx, HomeTool::Tracks, p);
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
            .tracks_selected
            .filter(|&i| i < self.media.tracks_items.len());
        let mut asked = TracksAsked::default();
        let mut rules_changed = false;
        let (bar, divider) = panel(ui, "tracks", page.panel, bar_h, p, |ui, area| {
            if self.media.tracks_items.len() > 1 {
                scope_tabs(ui, "tracks_tab", &mut self.media.tracks_batch_tab, p);
            } else {
                ui.add_space(4.);
            }
            if self.media.tracks_batch_tab {
                rules_changed = batch_rules(ui, &mut self.media.tracks_batch, !busy, p);
                return true;
            }
            let Some(idx) = sel else {
                let h = area.bottom() - ui.cursor().top() - 12.;
                let text = tr(ui.ctx(), "Pick a video to manage its audio and subtitles.");
                inspector_empty_state(ui, h, icons::tracks_tool, text, p);
                return false;
            };
            if !page.short {
                let item = &self.media.tracks_items[idx];
                let path = item.now().to_path_buf();
                let duration = item.probe.as_ref().and_then(|pr| pr.duration_secs);
                preview(ui, &path, duration, &mut self.media, allow_thumb, p);
                ui.add_space(11.);
            }
            let item = &mut self.media.tracks_items[idx];
            if let Some(err) = &item.probe_error {
                accent_note(ui, p.danger, None, &tr_message(ui.ctx(), err), p);
            } else if item.probe.is_none() {
                small_note(ui, tr(ui.ctx(), "Reading tracks…"), p);
            } else {
                asked = file_tracks(ui, idx, item, !busy, has_ff, p);
            }
            ui.add_space(8.);
            true
        });
        let event = self.media_bar(ui, HomeTool::Tracks, &page, bar, divider, state, note, p);

        if rules_changed {
            self.apply_tracks_batch_rules();
            self.media.forget_finished(HomeTool::Tracks);
        }
        if asked.edited
            && let Some(item) = sel.and_then(|i| self.media.tracks_items.get_mut(i))
        {
            item.edited_by_hand();
            item.failed = false;
            if item.done {
                item.done = false;
                item.status = tr(&ctx, "Ready").into();
            }
            self.media.forget_finished(HomeTool::Tracks);
        }
        match event {
            Some(BarEvent::Start) => self.start_tracks_jobs(&to_apply, &ctx),
            Some(BarEvent::Retry) => {
                let items = self.media.tracks_items.iter().enumerate();
                let failed: Vec<usize> = items.filter(|(_, i)| i.failed).map(|(i, _)| i).collect();
                self.start_tracks_jobs(&failed, &ctx);
            }
            Some(BarEvent::ReplaceChanged) => {
                self.media.tracks_replace = !self.media.tracks_replace;
            }
            _ => {}
        }
        let Some(idx) = sel else { return };
        if asked.extract {
            self.start_extract_subs(idx, &ctx);
        }
        if asked.add
            && let Some(files) = rfd::FileDialog::new()
                .add_filter("Subtitles", &["srt", "ass", "ssa", "vtt"])
                .pick_files()
            && let Some(item) = self.media.tracks_items.get_mut(idx)
        {
            let known = item.external_subs.iter().map(|s| engine::key(&s.path));
            let mut seen: std::collections::HashSet<String> = known.collect();
            for path in files {
                if !seen.insert(engine::key(&path)) {
                    continue;
                }
                let language = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|stem| stem.rsplit('.').next())
                    .and_then(media::tracks::normalize_lang)
                    .map(str::to_owned);
                item.external_subs.push(media::tracks::ExternalSub {
                    path,
                    language,
                    is_default: false,
                });
                item.edited_by_hand();
            }
            self.media.forget_finished(HomeTool::Tracks);
        }
    }

    fn tracks_row(&self, ctx: &Context, i: usize, p: Palette) -> ListRow<'_> {
        let item = &self.media.tracks_items[i];
        let ticked = self.media.tracks_ticked(i);
        let tick = if item.done
            && (item.ticked_here != Some(true) || !MediaState::tracks_editable(item))
        {
            Tick::Done
        } else if item.probe_error.is_some() {
            Tick::Locked
        } else if ticked {
            Tick::On
        } else {
            Tick::Off
        };
        let word = |text: &str, color| RowEnd::Word(tr(ctx, text).to_owned(), color);
        let end = if let Some(frac) = item.progress {
            RowEnd::Bar(frac, percent_or_verify(ctx, frac, frac >= 0.985))
        } else if let Some(text) = self
            .waiting_word(ctx, i)
            .filter(|_| self.media.tracks_running)
        {
            RowEnd::Word(text, p.muted)
        } else if self.media.tracks_running && self.media.tracks_active_idx == Some(i) {
            word("Applying changes…", p.accent_ink)
        } else if item.failed {
            word("Error", p.danger)
        } else if item.done {
            word("Done", p.accent_ink)
        } else if item.probe.is_none() && self.media.tracks_probing {
            word("Checking…", p.muted)
        } else {
            RowEnd::Word(String::new(), p.muted)
        };
        let color = if item.failed { p.danger } else { p.muted };
        let outcome = outcome_word(item.failed, item.done);
        let (_, message) = row_status(ctx, &item.status, outcome);
        let error = item.probe_error.as_deref();
        let message = message.or_else(|| error.map(|e| open_error_line(ctx, e)));
        let sub_color = if message.is_some() { color } else { p.muted };
        let sub = message.unwrap_or_else(|| {
            if item.probe.is_none() {
                return tr(ctx, "Waiting…").to_owned();
            }
            let audio = item.audio.iter().filter(|t| t.keep).count();
            let kept = item.subtitles.iter().filter(|t| t.keep).count();
            let subs = kept + item.external_subs.len();
            let unit = if subs == 1 { "sub" } else { "subs" };
            format!("{audio} {} · {subs} {}", tr(ctx, "audio"), tr(ctx, unit))
        });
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

/// What was asked for in the "This file" tab of Audio & Subtitles.
#[derive(Default)]
struct TracksAsked {
    add: bool,
    extract: bool,
    edited: bool,
}

/// The tracks of one file.
fn file_tracks(
    ui: &mut Ui,
    idx: usize,
    item: &mut TracksItem,
    enabled: bool,
    has_ff: bool,
    p: Palette,
) -> TracksAsked {
    let mut asked = TracksAsked::default();
    section_title(ui, tr(ui.ctx(), "Audio"), p);
    ui.add_space(2.);
    if item.audio.is_empty() {
        small_note(ui, tr(ui.ctx(), "No audio in this file."), p);
        ui.add_space(8.);
    }
    let (edited, _) = track_list(ui, ("audio", idx), &mut item.audio, enabled, p);
    asked.edited |= edited;

    ui.add_space(14.);
    let title = section_title(ui, tr(ui.ctx(), "Subtitles"), p);
    let id = Id::new(("tracks_add", idx));
    let label = tr(ui.ctx(), "+ Add");
    asked.add = text_link(ui, id, title.right_center(), label, false, enabled, p).0;
    ui.add_space(2.);

    let mp4 = item
        .path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "mp4" | "mov" | "m4v" | "3gp"
            )
        });
    let pictures =
        |t: &media::tracks::TrackEntry| t.keep && media::tracks::is_bitmap_subtitle(&t.codec);
    if mp4 && item.subtitles.iter().any(pictures) {
        let text = "Picture subtitles cannot be saved in MP4 and will be skipped.";
        ui.add_space(4.);
        accent_note(ui, p.accent_ink, None, tr(ui.ctx(), text), p);
        ui.add_space(4.);
    }
    if item.subtitles.is_empty() && item.external_subs.is_empty() {
        small_note(ui, tr(ui.ctx(), "No subtitles in this file."), p);
        ui.add_space(8.);
    }
    let (edited, new_default) = track_list(ui, ("subtitle", idx), &mut item.subtitles, enabled, p);
    asked.edited |= edited;
    if new_default {
        for added in &mut item.external_subs {
            added.is_default = false;
        }
    }
    let mut remove = None;
    let mut make_default = None;
    for (i, added) in item.external_subs.iter().enumerate() {
        let name = added.path.file_name().unwrap_or_default().to_string_lossy();
        let id = ("added", idx, i);
        let (gone, default) = added_file_row(ui, id, &name, added.is_default, enabled, p);
        if gone {
            remove = Some(i);
        }
        if default {
            make_default = Some(i);
        }
    }
    if let Some(i) = make_default {
        let was = item.external_subs[i].is_default;
        for (n, added) in item.external_subs.iter_mut().enumerate() {
            added.is_default = n == i && !was;
        }
        if !was {
            for track in &mut item.subtitles {
                track.is_default = false;
            }
        }
        asked.edited = true;
    }
    if let Some(i) = remove {
        item.external_subs.remove(i);
        asked.edited = true;
    }
    if let Some(text) = &item.extract_status {
        ui.add_space(6.);
        let color = if item.extract_failed {
            p.danger
        } else {
            p.accent_ink
        };
        accent_note(ui, color, None, &tr_message(ui.ctx(), text), p);
        ui.add_space(4.);
    }

    ui.add_space(11.);
    panel_divider(ui, p);
    ui.add_space(5.);
    let open_id = Id::new("tracks_more_options");
    let mut open = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
    let caption = "Timing, plain text, file info, extract";
    let toggled = more_options_row(ui, &mut open, caption, p);
    ui.data_mut(|d| d.insert_temp(open_id, open));
    if !open {
        return asked;
    }
    let top = ui.cursor().top();
    let gap = if is_compact_ui(ui.ctx()) { 6. } else { 16. };
    ui.add_space(6.);
    let shift = &mut item.subtitle_shift_ms;
    asked.edited |= subtitle_timing_row(ui, "tracks_single_shift", shift, enabled, p);
    ui.add_space(gap);
    asked.edited |= switches(
        ui,
        enabled,
        enabled,
        gap,
        &mut item.strip_subtitle_styling,
        &mut item.remove_tags,
        &mut item.remove_chapters,
        false,
        p,
    );
    ui.add_space(gap - 4.);
    let can_extract = enabled && has_ff && item.subtitles.iter().any(|t| t.keep);
    let title = tr(ui.ctx(), "Extract subtitles");
    asked.extract = action_row(ui, title, None, tr(ui.ctx(), "Extract"), can_extract, p);
    if toggled {
        let opened = Rect::from_min_max(
            Pos2::new(ui.min_rect().left(), top),
            ui.cursor().left_top() + Vec2::new(10., 10.),
        );
        ui.scroll_to_rect(opened, Some(egui::Align::Max));
    }
    asked
}

/// "Plain text subtitles" and the two switches for what is stored next to the video.
#[allow(clippy::too_many_arguments)]
fn switches(
    ui: &mut Ui,
    enabled: bool,
    subs_enabled: bool,
    gap: f32,
    plain: &mut bool,
    tags: &mut bool,
    chapters: &mut bool,
    line: bool,
    p: Palette,
) -> bool {
    let before = (*plain, *tags, *chapters);
    ui.add_enabled_ui(subs_enabled, |ui| {
        toggle_with_caption(
            ui,
            "Plain text subtitles",
            "Strip custom subtitle fonts and styling.",
            plain,
            p,
        );
    });
    if line {
        ui.add_space(gap);
        panel_divider(ui, p);
    }
    ui.add_enabled_ui(enabled, |ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        ui.add_space(gap - 2.);
        toggle(ui, "Remove titles and tags", tags, p);
        ui.add_space(gap - 4.);
        toggle(ui, "Remove chapters", chapters, p);
    });
    before != (*plain, *tags, *chapters)
}

/// The rows of one kind of track. Returns whether anything changed, and whether another track
/// became the default one.
fn track_list(
    ui: &mut Ui,
    id: (&str, usize),
    tracks: &mut [media::tracks::TrackEntry],
    enabled: bool,
    p: Palette,
) -> (bool, bool) {
    let count = tracks.len();
    let mut edited = false;
    let mut swap = None;
    let mut make_default = None;
    for (i, track) in tracks.iter_mut().enumerate() {
        let label = track_name_in(ui.ctx(), &media::tracks::track_label(track, i));
        let was_kept = track.keep;
        let ev = track_row(
            ui,
            (id, i),
            &label,
            &mut track.keep,
            track.is_default,
            i > 0,
            i + 1 < count,
            enabled,
            p,
        );
        if !track.keep {
            track.is_default = false;
        }
        edited |= track.keep != was_kept;
        if ev.default_clicked {
            make_default = Some(i);
        }
        if ev.move_up {
            swap = Some((i, i - 1));
        } else if ev.move_down {
            swap = Some((i, i + 1));
        }
    }
    let mut new_default = false;
    if let Some(chosen) = make_default {
        let was = tracks[chosen].is_default;
        for (i, track) in tracks.iter_mut().enumerate() {
            track.is_default = i == chosen && !was;
        }
        if !was {
            tracks[chosen].keep = true;
            new_default = true;
        }
        edited = true;
    }
    if let Some((a, b)) = swap {
        tracks.swap(a, b);
        edited = true;
    }
    (edited, new_default)
}

/// The rules of the "All files" tab. Returns whether one changed.
fn batch_rules(
    ui: &mut Ui,
    rules: &mut media::tracks::BatchTrackRules,
    enabled: bool,
    p: Palette,
) -> bool {
    let ctx = ui.ctx().clone();
    let t = |text| tr(&ctx, text);
    let filters = [
        (TrackFilter::KeepAll, t("Keep all")),
        (TrackFilter::KeepPreferredOnly, t("Preferred only")),
        (TrackFilter::RemoveAll, t("Remove all")),
    ];
    let languages = |none: bool| {
        let mut list = vec![(None, t("Leave as is"))];
        if none {
            list.push((Some("none".to_owned()), t("No default")));
        }
        let known = media::tracks::COMMON_LANGUAGES;
        list.extend(known.map(|(code, name)| (Some(code.to_owned()), t(name))));
        list
    };
    let gap = if is_compact_ui(&ctx) { 6. } else { 12. };
    let mut changed = false;

    section_title(ui, t("Audio"), p);
    ui.add_space(4.);
    let id = "tracks_batch_audio_filter";
    if let Some(v) = dropdown_row(
        ui,
        id,
        t("Tracks"),
        &filters,
        &rules.audio_filter,
        enabled,
        p,
    ) {
        rules.audio_filter = v;
        changed = true;
    }
    ui.add_space(4.);
    let id = "tracks_batch_audio_lang";
    let on = enabled && rules.audio_filter != TrackFilter::RemoveAll;
    let label = t("Default language");
    let list = languages(false);
    if let Some(v) = dropdown_row(ui, id, label, &list, &rules.preferred_audio_lang, on, p) {
        rules.preferred_audio_lang = v;
        changed = true;
    }
    if rules.audio_filter == TrackFilter::KeepPreferredOnly && rules.preferred_audio_lang.is_none()
    {
        ui.add_space(4.);
        small_note(ui, t("Choose the default language to keep."), p);
    }
    ui.add_space(12.);
    panel_divider(ui, p);
    ui.add_space(11.);

    section_title(ui, t("Subtitles"), p);
    ui.add_space(4.);
    let id = "tracks_batch_sub_filter";
    if let Some(v) = dropdown_row(ui, id, t("Tracks"), &filters, &rules.sub_filter, enabled, p) {
        rules.sub_filter = v;
        changed = true;
    }
    ui.add_space(4.);
    let subs = enabled && (rules.sub_filter != TrackFilter::RemoveAll || rules.auto_pair_subs);
    let id = "tracks_batch_sub_lang";
    let list = languages(true);
    if let Some(v) = dropdown_row(ui, id, label, &list, &rules.preferred_sub_lang, subs, p) {
        rules.preferred_sub_lang = v;
        changed = true;
    }
    let chosen = rules
        .preferred_sub_lang
        .as_deref()
        .is_some_and(|l| l != "none");
    if rules.sub_filter == TrackFilter::KeepPreferredOnly && !chosen {
        ui.add_space(4.);
        small_note(ui, t("Choose the default language to keep."), p);
    }
    ui.add_space(gap);
    let before = rules.auto_pair_subs;
    ui.add_enabled_ui(enabled, |ui| {
        toggle_with_caption(
            ui,
            "Match folder subtitles",
            "Adds matching subtitle files next to each video.",
            &mut rules.auto_pair_subs,
            p,
        );
    });
    changed |= rules.auto_pair_subs != before;
    ui.add_space(gap);
    let shift = &mut rules.subtitle_shift_ms;
    changed |= subtitle_timing_row(ui, "tracks_batch_shift", shift, subs, p);
    ui.add_space(gap);
    changed |= switches(
        ui,
        enabled,
        subs,
        gap,
        &mut rules.strip_subtitle_styling,
        &mut rules.remove_tags,
        &mut rules.remove_chapters,
        true,
        p,
    );
    ui.add_space(8.);
    changed
}

/// The format to convert to, with the common ones first.
fn format_picker(
    ui: &mut Ui,
    current: TargetContainer,
    enabled: bool,
    chosen: &mut Option<TargetContainer>,
    p: Palette,
) {
    const COMMON: [TargetContainer; 5] = [
        TargetContainer::Mp4,
        TargetContainer::Mkv,
        TargetContainer::Mov,
        TargetContainer::WebM,
        TargetContainer::Avi,
    ];
    const MORE: [TargetContainer; 9] = [
        TargetContainer::M4v,
        TargetContainer::Flv,
        TargetContainer::Wmv,
        TargetContainer::Ts,
        TargetContainer::M2ts,
        TargetContainer::Mpg,
        TargetContainer::Ogv,
        TargetContainer::ThreeGp,
        TargetContainer::Mxf,
    ];
    section_caption(ui, tr(ui.ctx(), "Output format"), p);
    ui.add_space(6.);
    let h = if is_compact_ui(ui.ctx()) { 28. } else { 34. };
    let w = ui.available_width().max(120.);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, trigger) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let popup_id = Id::new("remux_target_popup");
    let open = enabled && egui::Popup::is_id_open(ui.ctx(), popup_id);
    let hov = enabled && trigger.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    dropdown_box(ui, rect, current.label(), enabled, open, hov, p);
    trigger.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, enabled, current.label())
    });
    if !enabled {
        return;
    }
    egui::Popup::menu(&trigger)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(menu_frame(p))
        .show(|ui| {
            ui.set_width((w - 12.).max(140.));
            ui.spacing_mut().item_spacing.y = 2.;
            let more_id = Id::new("remux_formats_show_more");
            let mut expanded = ui
                .data(|d| d.get_temp::<bool>(more_id))
                .unwrap_or_else(|| MORE.contains(&current));
            let mut pick = |ui: &mut Ui, format: TargetContainer| {
                if menu_item(ui, format.label(), format == current, p) {
                    *chosen = Some(format);
                    ui.data_mut(|d| d.remove::<bool>(more_id));
                    ui.close();
                }
            };
            for format in COMMON {
                pick(ui, format);
            }
            ui.add_space(2.);
            panel_divider(ui, p);
            ui.add_space(2.);
            if expanded {
                egui::ScrollArea::vertical()
                    .id_salt("remux_more_formats")
                    .max_height(210.)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        for format in MORE {
                            pick(ui, format);
                        }
                    });
            }
            let label = if expanded { "Show less" } else { "Show more" };
            if menu_item(ui, tr(ui.ctx(), label), false, p) {
                expanded = !expanded;
                ui.data_mut(|d| d.insert_temp(more_id, expanded));
            }
        });
}

/// The name of a track with its language in the language of the app. Its own title stays as it is.
fn track_name_in(ctx: &Context, label: &str) -> String {
    match label.split_once(" · ") {
        Some((first, rest)) => format!("{} · {rest}", tr_message(ctx, first)),
        None => tr_message(ctx, label),
    }
}

/// The languages of the tracks, or how many there are, in the language of the app.
fn track_summary(ctx: &Context, summary: &str) -> String {
    if let Some(count) = summary.strip_suffix(" tracks") {
        return tr(ctx, "{count} tracks").replace("{count}", count);
    }
    let parts: Vec<&str> = summary.split(", ").map(|part| tr(ctx, part)).collect();
    parts.join(", ")
}

/// "Convert", "Convert 1 file" or "Convert 3 files".
pub(super) fn files_label(
    ctx: &Context,
    count: usize,
    none: &str,
    one: &str,
    many: &str,
) -> String {
    match count {
        0 => tr(ctx, none).to_owned(),
        1 => tr(ctx, one).to_owned(),
        n => tr(ctx, many).replace("{count}", &n.to_string()),
    }
}

pub(super) fn percent_or_verify(ctx: &Context, frac: f32, verifying: bool) -> String {
    if verifying {
        tr(ctx, "Verifying…").to_owned()
    } else {
        format!("{}%", (frac.clamp(0.0, 1.0) * 100.).round() as u32)
    }
}

pub(super) fn already_label(ctx: &Context, target: TargetContainer) -> String {
    tr(ctx, "Already {format}").replace("{format}", target.label())
}

/// Splits a finished row's status into the short word for the status column and, when the
/// status is a whole message, that message. Messages are too long for the column, so they are
/// shown under the file name. `outcome` is the short word, or `None` while nothing finished.
pub(super) fn row_status(
    ctx: &Context,
    status: &str,
    outcome: Option<&str>,
) -> (String, Option<String>) {
    let short_ones = [
        "Error",
        "Done",
        "Fixed",
        "Ready",
        "Queued",
        "Canceled",
        "Fix failed",
    ];
    match outcome {
        Some(word) if !status.is_empty() && !short_ones.contains(&status) => {
            (tr(ctx, word).to_owned(), Some(tr_message(ctx, status)))
        }
        _ => (tr_message(ctx, status), None),
    }
}

/// Why a file did not open, short enough for its row in the list.
pub(super) fn open_error_line(ctx: &Context, error: &str) -> String {
    if error == media::CANNOT_OPEN {
        tr(ctx, "Damaged, can't be opened").to_owned()
    } else {
        tr_message(ctx, error)
    }
}

pub(super) fn outcome_word(failed: bool, done: bool) -> Option<&'static str> {
    if failed {
        Some("Error")
    } else {
        done.then_some("Done")
    }
}

pub(super) fn scan_result_label(report: &media::ScanReport, mode: ScanMode) -> &'static str {
    if report.has_errors() {
        "Damaged"
    } else if report.has_fixable_issues() {
        "Fixable"
    } else if report.has_warnings() {
        "Warning"
    } else if mode == ScanMode::Deep {
        "Healthy (deep)"
    } else {
        "Healthy"
    }
}

/// Opens the folder of a new file, with the file selected where the system can do that. The
/// folder can be on a computer that does not answer, so nobody waits for it.
pub(super) fn show_in_folder(path: &Path) {
    use std::process::{Command, Stdio};
    let path = path.to_owned();
    std::thread::spawn(move || {
        let Some(folder) = path.parent().filter(|dir| dir.is_dir()) else {
            return;
        };
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut command = Command::new(media::process::windows_program("explorer.exe"));
            if path.is_file() {
                // Explorer reads its command line by itself, so the quotes go around the path only.
                command.raw_arg(format!("/select,\"{}\"", path.display()));
            } else {
                command.arg(folder);
            }
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = Command::new("xdg-open");
            command.arg(folder);
            command
        };
        let _ = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}
