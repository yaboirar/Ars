use super::*;
use crate::i18n::tr;
mod icons;
mod media_pages;
mod media_parts;
mod media_views;
mod squircle;
mod views;
use egui::{
    Align2, FontId, Id, Layout, Pos2, Rect, Response, RichText, Sense, Stroke, Ui, Vec2,
    ViewportCommand,
};
pub(crate) use media_views::{HomeTool, MediaState};

/// One About-page FAQ answer. Most answers are plain text; `example` is shown only
/// where a concrete before/after says more than words (empty = none).
pub(crate) struct FaqItem {
    pub(crate) question: &'static str,
    pub(crate) answer: &'static str,
    pub(crate) example: &'static str,
}

const fn faq(question: &'static str, answer: &'static str) -> FaqItem {
    FaqItem {
        question,
        answer,
        example: "",
    }
}

pub(crate) const FAQ_GROUPS: &[(&str, HomeTool, std::ops::Range<usize>)] = &[
    ("Rename Videos", HomeTool::Rename, 0..4),
    ("Change Format", HomeTool::Remux, 4..7),
    ("Diagnose & Fix", HomeTool::Diagnose, 7..10),
    ("Recover Video", HomeTool::Recover, 10..12),
    ("Audio & Subtitles", HomeTool::Tracks, 12..15),
];

/// Answers the Configuration (i) icons open; see `FaqTopic::item`.
pub(crate) const FAQ_SHOW_NAME: usize = 0;
pub(crate) const FAQ_EPISODE_NUMBERS: usize = 1;
pub(crate) const FAQ_FIND_REPLACE: usize = 2;
pub(crate) const FAQ_MISSING_NUMBERS: usize = 3;

pub(crate) const FAQ_ITEMS: &[FaqItem] = &[
    faq(
        "How does Show name work?",
        "Type a name, or let Use folder name as show name fill it in. Clear show name when folder is cleared empties it on Clear.",
    ),
    FaqItem {
        question: "How are episode numbers found?",
        answer: "Find episode numbers automatically reads season and episode numbers from messy filenames. Click Undo last batch anytime to revert.",
        example: "[SubsPlease] Frieren - 05 [1080p].mkv → Frieren S01E05.mkv",
    },
    FaqItem {
        question: "How do Naming rules and Find & Replace work?",
        answer: "Pick a Name style on Files, build your own in Naming rules, or use Find & Replace to swap or delete text (leave Replace blank to delete).",
        example: "Find '_' → Replace ' ' turns 'My_Show.mkv' into 'My Show.mkv'",
    },
    faq(
        "What if a file has no season or episode number?",
        "Missing seasons use Default season number. Unmatched files are skipped unless Number unmatched files in order is on (starting from Start numbering unmatched files at).",
    ),
    FaqItem {
        question: "Does Change Format lower quality?",
        answer: "No. It repacks the video into the new format in seconds with zero quality loss.",
        example: "'Episode 01.mkv' → 'Episode 01.mp4'",
    },
    faq(
        "Why do some subtitles change for MP4?",
        "MP4 only supports plain text subtitles. Styled subs become plain text, and picture subs are skipped.",
    ),
    faq(
        "Is Replace original safe?",
        "Yes. Ars verifies the new file first, then moves your original to the Recycle Bin.",
    ),
    faq(
        "Quick check vs. Deep Scan?",
        "Quick check finishes in a second. Deep Scan checks the entire video for hidden freezes or glitches.",
    ),
    faq(
        "What can Fix repair?",
        "Videos that freeze or jump, start with a blank moment, do not show their length, or have the wrong file type. The quality stays the same.",
    ),
    faq(
        "Diagnose & Fix vs. Recover Video?",
        "Use Diagnose & Fix if the video still plays. Use Recover Video if it won't open at all.",
    ),
    FaqItem {
        question: "How does Recover Video work?",
        answer: "It scans a broken recording and saves a new playable copy next to it. Your original file is never touched.",
        example: "'Recording.mkv' → 'Recording (recovered).mkv'",
    },
    faq(
        "When does Recover Video ask for another video?",
        "Some broken MP4/MOV files can only be rebuilt with a good video from the same camera. Ars looks for one in the same folder and only asks if there is none.",
    ),
    faq(
        "How do I change defaults or remove tracks?",
        "Untick a track to remove it. Point at a track and click Make default, or use All files to apply one rule to a whole season.",
    ),
    faq(
        "How do I add or extract subtitles?",
        "Click + Add for a subtitle file, More options → Extract to get them as files, or Match folder subtitles on All files.",
    ),
    faq(
        "What do the subtitle and file info options do?",
        "Subtitle timing moves early or late subtitles in 0.5s steps. Plain text subtitles drops custom fonts for TVs and phones. The two Remove switches clear leftover titles, tags, and chapters.",
    ),
];

#[cfg(test)]
mod title_bar_tests {
    use super::*;

    fn drag_commands(start: Pos2) -> Vec<ViewportCommand> {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-drag-test")));
        let mut frame = |events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 700.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::TopBottomPanel::top("navigation")
                        .exact_height(38.)
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| app.nav(ui));
                },
            )
        };
        let _ = frame(vec![]);
        let pressed = frame(vec![
            egui::Event::PointerMoved(start),
            egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        let output = frame(vec![egui::Event::PointerMoved(start + Vec2::new(16., 0.))]);
        let mut commands = pressed.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .clone();
        commands.extend(
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .clone(),
        );
        assert!(
            !pressed.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|c| matches!(c, ViewportCommand::StartDrag)),
            "a click without movement must not restore or drag the window"
        );
        let continued = frame(vec![egui::Event::PointerMoved(start + Vec2::new(30., 0.))]);
        assert!(
            !continued.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|c| matches!(c, ViewportCommand::StartDrag)),
            "a held gesture must start the native move only once"
        );
        commands
    }

    #[test]
    fn stationary_navigation_hover_finishes_animating() {
        for y in [70, 110, 150, 640, 680] {
            let ctx = Context::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-hover-settle")));
            let mut delay = Duration::ZERO;
            for frame in 0..90 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 700.))),
                        time: Some(frame as f64 / 60.),
                        events: if frame == 1 {
                            vec![egui::Event::PointerMoved(Pos2::new(98., y as f32))]
                        } else {
                            vec![]
                        },
                        ..Default::default()
                    },
                    |ctx| {
                        egui::SidePanel::left("sidebar")
                            .exact_width(196.)
                            .show(ctx, |ui| app.sidebar(ui));
                    },
                );
                delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            }
            assert!(
                delay > Duration::from_millis(100),
                "hover at y={y} keeps repainting: {delay:?}"
            );
        }
    }
    #[test]
    fn title_bar_drags_on_both_sides_and_tabs() {
        for point in [
            Pos2::new(100., 20.),
            Pos2::new(450., 20.),
            Pos2::new(750., 20.),
        ] {
            assert!(
                drag_commands(point)
                    .iter()
                    .any(|c| matches!(c, ViewportCommand::StartDrag)),
                "{point:?}"
            );
        }
        assert!(
            !drag_commands(Pos2::new(974., 15.))
                .iter()
                .any(|c| matches!(c, ViewportCommand::StartDrag))
        );
    }
    #[test]
    fn light_mode_uses_warm_parchment_and_high_contrast_neon_accent() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx);
        let mut app = App::new(
            &cc,
            Some(std::env::temp_dir().join(format!("ars-palette-{}", std::process::id()))),
        );
        app.settings.dark_mode = false;
        let p = app.palette();
        assert_eq!(p.bg, Color32::from_rgb(0xEC, 0xE6, 0xDA));
        assert!(contrast_ratio(p.accent_ink, p.bg) >= 4.5);
        assert!(contrast_ratio(p.on_control, p.accent_control) >= 4.2);
        assert!(rel_luminance(p.on_control) > 0.85);
    }
    #[test]
    fn error_text_is_readable_in_both_themes() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx);
        let mut app = App::new(
            &cc,
            Some(std::env::temp_dir().join(format!("ars-danger-{}", std::process::id()))),
        );
        for dark in [true, false] {
            app.settings.dark_mode = dark;
            let p = app.palette();
            // `button` is the fill of a selected row.
            for behind in [p.bg, p.button] {
                assert!(contrast_ratio(p.danger, behind) >= 4.5, "dark: {dark}");
            }
        }
    }
    #[test]
    fn default_accent_matches_brand_logo() {
        assert_eq!(DEFAULT_ACCENT, Color32::from_rgb(0xF4, 0xA5, 0x24));
    }
    #[test]
    fn sidebar_buttons_stay_static_on_hover_and_collapse_when_narrow() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-menu-test")));
        let mut first_rects = None;
        for step in 0..3 {
            let events = if step == 0 {
                vec![]
            } else {
                vec![egui::Event::PointerMoved(app.sidebar_rects[1].center())]
            };
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 700.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::SidePanel::left("sidebar")
                        .exact_width(196.)
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| app.sidebar(ui));
                },
            );
            if let Some(prev) = first_rects {
                assert_eq!(app.sidebar_rects, prev);
            } else {
                first_rects = Some(app.sidebar_rects);
            }
        }
        assert!(app.sidebar_rects[..5].iter().all(|r| r.width() > 120.));
        assert!(app.sidebar_rects[5..7].iter().all(|r| r.width() > 60.));
        app.navigate(Page::Configuration, &ctx);
        assert!(app.page == Page::Configuration);
        // Narrow viewport collapses to icon-only rail.
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(560., 700.))),
                ..Default::default()
            },
            |ctx| {
                egui::SidePanel::left("sidebar")
                    .exact_width(52.)
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| app.sidebar(ui));
            },
        );
        assert!(app.sidebar_rects.iter().all(|r| r.width() < 50.));
    }
    #[test]
    fn header_checkbox_toggles_all_files_without_changing_readiness() {
        fn render(ctx: &Context, app: &mut App, events: Vec<egui::Event>) {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 500.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.table(ui, app.palette()));
                },
            );
        }
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-header-test")));
        let root = std::env::temp_dir().join("ars-header-files");
        app.rows = engine::plan(
            &root,
            "Show",
            &[root.join("E01.mkv"), root.join("Movie.mkv")],
            &Settings::default(),
        )
        .unwrap();
        render(&ctx, &mut app, vec![]);
        let pos = ctx
            .read_response(Id::new("include_all_header"))
            .unwrap()
            .rect
            .center();
        for expected in [false, true] {
            for pressed in [true, false] {
                render(
                    &ctx,
                    &mut app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(app.rows[0].included, expected);
            assert_eq!(app.rows[1].included, expected);
        }
    }
    #[test]
    fn folder_placeholder_is_vertically_centered() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let app = App::new(&cc, Some(std::env::temp_dir().join("ars-field-test")));
        let rect = Rect::from_min_size(Pos2::new(20., 20.), Vec2::new(400., 40.));
        let mut text = String::new();
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 500.))),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = App::field(ui, rect, &mut text, "folder", "Browse", app.palette());
                });
            },
        );
        let center = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == "Paste a folder path" => {
                    Some(t.pos.y + t.galley.size().y / 2.)
                }
                _ => None,
            })
            .expect("placeholder should be drawn");
        assert!((center - rect.center().y).abs() <= 1., "center={center}");
    }
    #[test]
    fn info_icon_jumps_to_about_faq_and_labels_are_not_selectable() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-about-test")));
        assert!(!ctx.style().interaction.selectable_labels);
        assert_eq!(ctx.style().animation_time, 0.0);
        app.open_faq(FaqTopic::FindReplace, &ctx);
        assert!(app.page == Page::About);
        assert!(app.faq_expanded[FAQ_FIND_REPLACE]);
        assert_eq!(app.faq_highlight, Some(FaqTopic::FindReplace));
        app.open_faq(FaqTopic::DefaultSeason, &ctx);
        assert!(app.page == Page::About);
        assert!(app.faq_expanded[FAQ_MISSING_NUMBERS]);
        assert_eq!(app.faq_highlight, Some(FaqTopic::DefaultSeason));
        app.navigate(Page::Home, &ctx);
        assert_eq!(app.faq_highlight, None);
    }
    #[test]
    fn every_info_icon_opens_the_answer_that_names_its_setting() {
        let labels = [
            (FaqTopic::FindReplace, "Find & Replace"),
            (FaqTopic::AutoDetect, "Find episode numbers automatically"),
            (FaqTopic::FolderShowName, "Use folder name as show name"),
            (
                FaqTopic::ClearShowName,
                "Clear show name when folder is cleared",
            ),
            (FaqTopic::DefaultSeason, "Default season number"),
            (
                FaqTopic::SequentialUnmatched,
                "Number unmatched files in order",
            ),
            (
                FaqTopic::StartUnmatchedAt,
                "Start numbering unmatched files at",
            ),
        ];
        assert_eq!(labels.len(), FaqTopic::ALL.len());
        for (topic, label) in labels {
            let answer = FAQ_ITEMS[topic.item()].answer;
            assert!(
                answer.contains(label),
                "{label:?} is not explained in {answer:?}"
            );
        }
        let covered: usize = FAQ_GROUPS.iter().map(|g| g.2.len()).sum();
        assert_eq!(covered, FAQ_ITEMS.len());
    }
    #[test]
    fn home_zoom_scales_independently_and_multiplies_global_zoom() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-zoom-test")));
        let run = |ctx: &Context, app: &mut App| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280., 800.))),
                    ..Default::default()
                },
                |ctx| app.update_ui(ctx),
            );
        };
        app.settings.zoom_percent = 100;
        app.settings.home_zoom_percent = 120;
        app.page = Page::Home;
        run(&ctx, &mut app);
        assert!((app.effective_zoom - 1.2).abs() < 0.01);

        app.page = Page::Settings;
        run(&ctx, &mut app);
        assert!((app.effective_zoom - 1.0).abs() < 0.01);

        app.settings.zoom_percent = 110;
        run(&ctx, &mut app);
        assert!((app.effective_zoom - 1.1).abs() < 0.01);

        app.page = Page::Home;
        run(&ctx, &mut app);
        assert!((app.effective_zoom - 1.32).abs() < 0.01);
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("ars-zoom-test"));
    }
    #[test]
    fn switching_between_all_pages_tools_and_rename_tabs_never_panics() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let data = std::env::temp_dir().join(format!("ars-nav-crash-test-{}", std::process::id()));
        let mut app = App::new(&cc, Some(data.clone()));
        let run = |ctx: &Context, app: &mut App, events: Vec<egui::Event>| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1080., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| app.update_ui(ctx),
            );
        };
        let click_at = |ctx: &Context, app: &mut App, pos: Pos2| {
            run(
                ctx,
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            run(
                ctx,
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        };
        let click_id = |ctx: &Context, app: &mut App, id: &str| {
            let rect = ctx
                .read_response(Id::new(id))
                .unwrap_or_else(|| panic!("missing response for {id}"))
                .rect;
            click_at(ctx, app, rect.center());
        };

        // Start on Rename Videos -> Naming rules -> Files (exact user crash repro)
        run(&ctx, &mut app, vec![]);
        assert!(app.page == Page::Home);
        click_id(&ctx, &mut app, "rename_tab_rules");
        assert!(app.page == Page::Configuration);
        click_id(&ctx, &mut app, "rename_tab_files");
        assert!(app.page == Page::Home);

        // Cycle every sidebar item and return through Rename -> Naming rules -> Files
        for idx in 0..app.sidebar_rects.len() {
            let center = app.sidebar_rects[idx].center();
            click_at(&ctx, &mut app, center);
            run(&ctx, &mut app, vec![]);
        }
        let rename_btn = app.sidebar_rects[0].center();
        click_at(&ctx, &mut app, rename_btn);
        assert!(app.page == Page::Home && app.home_tool == HomeTool::Rename);
        click_id(&ctx, &mut app, "rename_tab_rules");
        assert!(app.page == Page::Configuration);

        // Open FAQ directly from Naming rules, render About, and return to Home
        app.open_faq(FaqTopic::FindReplace, &ctx);
        run(&ctx, &mut app, vec![]);
        assert!(app.page == Page::About);
        click_at(&ctx, &mut app, rename_btn);
        run(&ctx, &mut app, vec![]);
        assert!(app.page == Page::Home);
        let _ = std::fs::remove_dir_all(data);
    }
    #[test]
    fn mark_as_episode_modal_aligns_season_and_episode_steppers() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(
            &cc,
            Some(std::env::temp_dir().join(format!("ars-ep-modal-test-{}", std::process::id()))),
        );
        app.episode_dialog = Some(EpisodeMarkDialog {
            entries: vec![EpisodeEntry {
                path: PathBuf::from(r"C:\Videos\2026-03-24 04-16-17.mp4"),
                numbering: None,
            }],
            unknown_count: 1,
            season: 1,
            first_episode: 1,
            format: naming::Format::parse(naming::DEFAULT_FORMAT).unwrap(),
            error: None,
        });
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1080., 720.))),
                ..Default::default()
            },
            |ctx| app.update_ui(ctx),
        );
        let a = ctx
            .read_response(Id::new(("ep_dialog_season", "dec")))
            .expect("season dec response")
            .rect;
        let b = ctx
            .read_response(Id::new(("ep_dialog_episode", "dec")))
            .expect("episode dec response")
            .rect;
        assert!(
            (a.top() - b.top()).abs() < 0.5,
            "Season ({}) and Episode ({}) steppers are misaligned",
            a.top(),
            b.top()
        );
    }
    #[test]
    fn fresh_launch_starts_on_welcome_page_and_cannot_return_via_sidebar() {
        let ctx = Context::default();
        let mut app = App::initialize_core(&ctx, None, true, None);
        assert!(app.page == Page::Welcome);
        let run = |ctx: &Context, app: &mut App, events: Vec<egui::Event>| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1080., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| app.update_ui(ctx),
            );
        };
        run(&ctx, &mut app, vec![]);
        assert!(app.page == Page::Welcome);
        for idx in 0..app.sidebar_rects.len() {
            let pos = app.sidebar_rects[idx].center();
            run(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            run(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            run(&ctx, &mut app, vec![]);
            assert!(
                app.page != Page::Welcome,
                "sidebar item {idx} navigated back to Welcome"
            );
        }
    }
    #[test]
    fn right_click_marks_a_skipped_file_as_movie_without_renaming_it() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let root = std::env::temp_dir().join(format!("ars-context-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Unmarked film.mp4");
        std::fs::write(&file, b"fixture").unwrap();
        let mut app = App::new(&cc, Some(root.join("app")));
        app.data = root.join("data");
        app.root = Some(root.clone());
        app.series = "Show".into();
        app.media_markers = std::sync::Arc::new(engine::MediaMarkers::new());
        app.files = std::sync::Arc::new(vec![file.clone()]);
        app.rebuild();
        assert!(!app.rows[0].ready);
        fn render(ctx: &Context, app: &mut App, events: Vec<egui::Event>) -> egui::FullOutput {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900., 500.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.table(ui, app.palette()));
                },
            )
        }
        let _ = render(&ctx, &mut app, vec![]);
        let row = ctx
            .read_response(Id::new(("file_row", &file)))
            .unwrap()
            .rect
            .center();
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(row),
                    egui::Event::PointerButton {
                        pos: row,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let menu = render(&ctx, &mut app, vec![]);
        let button = menu
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == "Mark as movie" => {
                    Some(t.pos + Vec2::new(10., t.galley.size().y / 2.))
                }
                _ => None,
            })
            .expect("right-click movie action");
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(app.rows[0].kind, engine::MediaKind::Movie);
        assert_eq!(app.rows[0].output, "Unmarked film.mp4");
        assert!(file.exists());
        assert!(!root.join("Unmarked film Movie.mp4").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn header_dividers_resize_columns_and_status_text_aligns() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let root = std::env::temp_dir().join(format!("ars-column-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Show S01E19.mp4");
        std::fs::write(&file, b"fixture").unwrap();
        let mut app = App::new(&cc, Some(root.join("app")));
        app.data = root.join("data");
        app.root = Some(root.clone());
        app.series = "Show".into();
        app.files = std::sync::Arc::new(vec![file]);
        app.rebuild();
        fn render(
            ctx: &Context,
            app: &mut App,
            width: f32,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 500.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.table(ui, app.palette()));
                },
            )
        }
        fn drag(ctx: &Context, app: &mut App, divider: usize, delta: f32) {
            let start = ctx
                .read_response(Id::new(("column_divider", divider)))
                .unwrap()
                .rect
                .center();
            let end = start + Vec2::new(delta, 0.);
            let _ = render(
                ctx,
                app,
                1000.,
                vec![
                    egui::Event::PointerMoved(start),
                    egui::Event::PointerButton {
                        pos: start,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            let _ = render(ctx, app, 1000., vec![egui::Event::PointerMoved(end)]);
            let _ = render(
                ctx,
                app,
                1000.,
                vec![egui::Event::PointerButton {
                    pos: end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        let _ = render(&ctx, &mut app, 1000., vec![]);
        let width = 984.;
        let before = FileColumns::new(
            width,
            app.settings.table_name_ratio,
            app.settings.table_status_width,
        );
        drag(&ctx, &mut app, 0, 80.);
        let after = FileColumns::new(
            width,
            app.settings.table_name_ratio,
            app.settings.table_status_width,
        );
        assert!((after.widths[0] - before.widths[0] - 80.).abs() < 0.5);
        assert!((after.widths[2] - before.widths[2]).abs() < 0.5);
        drag(&ctx, &mut app, 1, -40.);
        let resized = FileColumns::new(
            width,
            app.settings.table_name_ratio,
            app.settings.table_status_width,
        );
        assert!((resized.widths[2] - after.widths[2] - 40.).abs() < 0.5);
        assert!((resized.widths[0] - after.widths[0]).abs() < 0.5);
        let output = render(&ctx, &mut app, 1000., vec![]);
        let position = |text: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text == text => Some(t.pos.x),
                    _ => None,
                })
                .unwrap()
        };
        assert!((position("Status") - position("No change")).abs() < 0.1);
        assert!(!app.rows[0].included && !app.rows[0].highlighted);
        let saved = Settings::load(&app.data.join("settings.json"));
        assert!((saved.table_name_ratio - app.settings.table_name_ratio).abs() < 0.001);
        assert!((saved.table_status_width - app.settings.table_status_width).abs() < 0.1);
        let original_ratio = app.settings.table_name_ratio;
        let _ = render(&ctx, &mut app, 480., vec![]);
        assert_eq!(app.settings.table_name_ratio, original_ratio);
        for width in [0., 100., 480., 700., 1000., 1920.] {
            let columns = FileColumns::new(width, 0.95, 10000.);
            assert!(columns.widths.iter().all(|v| v.is_finite() && *v >= 0.));
            assert!((columns.widths.iter().sum::<f32>() - (width - 52.).max(0.)).abs() < 0.01);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn right_click_episode_action_opens_numbering_and_apply_updates_only_preview() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let root = std::env::temp_dir().join(format!("ars-episode-context-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Unnumbered Movie clip.mp4");
        std::fs::write(&file, b"fixture").unwrap();
        let mut app = App::new(&cc, Some(root.join("app")));
        app.data = root.join("data");
        app.root = Some(root.clone());
        app.series = "Show".into();
        app.settings.auto_detect = false;
        app.media_markers = std::sync::Arc::new(engine::MediaMarkers::new());
        app.files = std::sync::Arc::new(vec![file.clone()]);
        app.rebuild();
        fn render(ctx: &Context, app: &mut App, events: Vec<egui::Event>) -> egui::FullOutput {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900., 500.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.table(ui, app.palette()));
                    app.episode_marker_dialog(ctx);
                },
            )
        }
        let _ = render(&ctx, &mut app, vec![]);
        let row = ctx
            .read_response(Id::new(("file_row", &file)))
            .unwrap()
            .rect
            .center();
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(row),
                    egui::Event::PointerButton {
                        pos: row,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let output = render(&ctx, &mut app, vec![]);
        let point = |output: &egui::FullOutput, text: &str| {
            output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == text => {
                        Some(t.pos + Vec2::new(10., t.galley.size().y / 2.))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let button = point(&output, "Mark as episode");
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let dialog = app.episode_dialog.as_mut().unwrap();
        dialog.season = 2;
        dialog.first_episode = 23;
        let output = render(&ctx, &mut app, vec![]);
        let button = point(&output, "Apply");
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut app,
                vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(app.episode_dialog.is_none());
        assert_eq!(app.rows[0].kind, engine::MediaKind::Episode);
        assert_eq!(app.rows[0].output, "Show S02E23.mp4");
        assert!(file.exists());
        assert!(!root.join("Show S02E23.mp4").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn table_actions_are_icons_on_the_right() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(std::env::temp_dir().join("ars-actions-test")));
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 700.))),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.home(ui));
            },
        );
        let filter = ctx
            .read_response(Id::new("container_filters"))
            .unwrap()
            .rect;
        let refresh = ctx.read_response(Id::new("refresh_files")).unwrap().rect;
        assert!(filter.right() > 950.);
        assert!((filter.left() - refresh.right() - 6.).abs() < 0.01);
        assert!(output.shapes.iter().all(|s| !matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "Filters" || t.galley.job.text == "Refresh")));
    }
}
#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    title_bar: Color32,
    surface: Color32,
    input: Color32,
    text: Color32,
    muted: Color32,
    line: Color32,
    button: Color32,
    accent_ink: Color32,
    accent_control: Color32,
    on_control: Color32,
    accent_fill: Color32,
    selected: Color32,
    danger: Color32,
}

fn rel_luminance(c: Color32) -> f32 {
    let linear = |n: u8| {
        let n = n as f32 / 255.;
        if n <= 0.04045 {
            n / 12.92
        } else {
            ((n + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = rel_luminance(a);
    let lb = rel_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn darken_for_contrast(c: Color32, bg: Color32, min_ratio: f32) -> Color32 {
    if contrast_ratio(c, bg) >= min_ratio {
        return c;
    }
    let mut hsv = egui::ecolor::Hsva::from(c);
    for _ in 0..48 {
        hsv.v = (hsv.v * 0.93).max(0.08);
        if hsv.s > 0.15 {
            hsv.s = (hsv.s * 1.02).min(0.95);
        }
        let candidate = Color32::from(hsv);
        if contrast_ratio(candidate, bg) >= min_ratio {
            return candidate;
        }
    }
    Color32::from(hsv)
}

fn lighten_for_contrast(c: Color32, bg: Color32, min_ratio: f32) -> Color32 {
    if contrast_ratio(c, bg) >= min_ratio {
        return c;
    }
    let mut hsv = egui::ecolor::Hsva::from(c);
    for _ in 0..48 {
        hsv.v = (hsv.v + 0.04).min(1.0);
        if hsv.v >= 0.99 {
            hsv.s = (hsv.s * 0.94).max(0.0);
        }
        let candidate = Color32::from(hsv);
        if contrast_ratio(candidate, bg) >= min_ratio {
            return candidate;
        }
    }
    Color32::from(hsv)
}

impl App {
    fn palette(&self) -> Palette {
        let d = self.settings.dark_mode;
        let accent = DEFAULT_ACCENT;
        if d {
            let bg = Color32::from_gray(20);
            let surface = Color32::from_gray(29);
            Palette {
                bg,
                title_bar: Color32::from_gray(32),
                surface,
                input: Color32::from_gray(24),
                text: Color32::from_gray(237),
                muted: Color32::from_gray(160),
                line: Color32::from_gray(54),
                button: Color32::from_gray(43),
                accent_ink: lighten_for_contrast(accent, bg, 4.5),
                accent_control: accent,
                on_control: on_color(accent),
                accent_fill: blend(accent, surface, 0.16),
                selected: blend(accent, surface, 0.23),
                danger: Color32::from_rgb(242, 158, 152),
            }
        } else {
            // Warm brownish Mondstadt parchment light palette anchored at #ECE6DA.
            let bg = Color32::from_rgb(0xEC, 0xE6, 0xDA);
            let surface = Color32::from_rgb(0xE3, 0xDA, 0xC9);
            let input = Color32::from_rgb(0xF3, 0xEE, 0xE4);
            let on_control = Color32::from_rgb(0xFC, 0xFA, 0xF5);
            let accent_control = darken_for_contrast(accent, on_control, 4.2);
            let accent_ink = darken_for_contrast(accent, bg, 4.6);
            Palette {
                bg,
                title_bar: Color32::from_rgb(0xDF, 0xD6, 0xC5),
                surface,
                input,
                text: Color32::from_rgb(0x23, 0x1F, 0x1A),
                muted: Color32::from_rgb(0x66, 0x5C, 0x4E),
                line: Color32::from_rgb(0xC2, 0xB5, 0x9E),
                button: Color32::from_rgb(0xDC, 0xD3, 0xC1),
                accent_ink,
                accent_control,
                on_control,
                accent_fill: blend(accent_control, input, 0.14),
                selected: blend(accent_control, input, 0.16),
                danger: Color32::from_rgb(0xA9, 0x24, 0x1D),
            }
        }
    }
    pub(super) fn theme(&self, ctx: &Context) {
        let p = self.palette();
        let mut v = if self.settings.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        v.panel_fill = p.bg;
        v.window_fill = p.surface;
        v.extreme_bg_color = p.input;
        v.faint_bg_color = p.surface;
        v.override_text_color = Some(p.text);
        v.selection.bg_fill = p.selected;
        v.selection.stroke = Stroke::new(1.0_f32, p.accent_ink);
        v.widgets.noninteractive.bg_fill = p.surface;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
        v.widgets.inactive.bg_fill = p.button;
        v.widgets.inactive.weak_bg_fill = p.button;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.line);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, blend(p.accent_ink, p.line, 0.35));
        v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent_ink);
        v.widgets.hovered.bg_fill = blend(p.text, p.button, 0.08);
        v.widgets.active.bg_fill = blend(p.text, p.button, 0.12);
        v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
        v.widgets.inactive.corner_radius = 7.into();
        v.widgets.hovered.corner_radius = 7.into();
        v.widgets.active.corner_radius = 7.into();
        v.widgets.noninteractive.corner_radius = 7.into();
        v.widgets.open.corner_radius = 7.into();
        v.window_corner_radius = 9.into();
        v.menu_corner_radius = 7.into();
        ctx.set_visuals(v);
        let mut style = (*ctx.style()).clone();
        style.spacing.button_padding = Vec2::new(12., 8.);
        style.spacing.item_spacing = Vec2::new(10., 10.);
        style.spacing.scroll = egui::style::ScrollStyle {
            floating: true,
            bar_width: 6.0,
            floating_width: 3.0,
            floating_allocated_width: 0.0,
            bar_inner_margin: 2.0,
            bar_outer_margin: 2.0,
            handle_min_length: 28.0,
            foreground_color: true,
            dormant_background_opacity: 0.0,
            active_background_opacity: 0.0,
            interact_background_opacity: 0.08,
            dormant_handle_opacity: 0.0,
            active_handle_opacity: 0.0,
            interact_handle_opacity: 0.55,
        };
        style.interaction.selectable_labels = false;
        style.animation_time = 0.0;
        style.text_styles.insert(
            egui::TextStyle::Heading,
            FontId::new(
                20.,
                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
            ),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            FontId::new(
                13.,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            ),
        );
        ctx.set_style(style);
    }
    fn nav(&mut self, ui: &mut Ui) {
        let primary_down = ui.ctx().input(|i| i.pointer.primary_down());
        if !primary_down {
            self.caption_drag_started = false;
        }
        let p = self.palette();
        let rect = ui.max_rect();
        let logo_rect = Rect::from_min_size(
            Pos2::new((rect.left() + 14.).round(), (rect.center().y - 9.).round()),
            Vec2::splat(18.),
        );
        ui.painter().image(
            self.logo.id(),
            logo_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        let font = FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        ui.painter().text(
            Pos2::new(logo_rect.right() + 8., rect.center().y),
            Align2::LEFT_CENTER,
            APP_NAME,
            font,
            p.text,
        );
        let div_y = rect.bottom().round() - 0.5;
        ui.painter().line_segment(
            [
                Pos2::new(rect.left(), div_y),
                Pos2::new(rect.right(), div_y),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        );

        let title = Rect::from_min_max(rect.min + Vec2::new(5., 3.), rect.max - Vec2::new(5., 0.));
        let controls = Rect::from_min_size(
            Pos2::new(rect.right() - 132., rect.top()),
            Vec2::new(132., rect.height().min(34.)),
        );
        let drag = ui.ctx().input(|i| {
            i.pointer
                .press_origin()
                .is_some_and(|pos| title.contains(pos) && !controls.contains(pos))
        });
        if drag && self.episode_dialog.is_none() && self.episode_title_dialog.is_none() {
            if ui.ctx().input(|i| {
                i.pointer
                    .button_double_clicked(egui::PointerButton::Primary)
            }) {
                let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                ui.ctx()
                    .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if !self.caption_drag_started
                && ui
                    .ctx()
                    .input(|i| i.pointer.primary_down() && i.pointer.is_decidedly_dragging())
            {
                self.start_window_drag(ui.ctx());
            }
        }
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        let ctrl_h = rect.height().min(34.);
        for i in 0..3 {
            let r = Rect::from_min_size(
                Pos2::new(rect.right() - 132. + i as f32 * 44., rect.top()),
                Vec2::new(44., ctrl_h),
            );
            let response = ui.interact(r, Id::new(("window_control", i)), Sense::click());
            let hovered = response.hovered();
            if hovered {
                ui.painter().rect_filled(
                    r,
                    0,
                    if i == 2 {
                        Color32::from_rgb(196, 43, 49)
                    } else {
                        p.button
                    },
                );
            }
            let ink = if hovered && i == 2 {
                Color32::WHITE
            } else {
                p.text
            };
            let c = r.center();
            match i {
                0 => icons::window_minimize(ui.painter(), c, ink),
                1 if maximized => icons::window_restore(ui.painter(), c, ink),
                1 => icons::window_maximize(ui.painter(), c, ink),
                _ => icons::window_close(ui.painter(), c, ink),
            }
            let response = response.on_hover_text(tr(
                ui.ctx(),
                match i {
                    0 => "Minimize",
                    1 if maximized => "Restore",
                    1 => "Maximize",
                    _ => "Close",
                },
            ));
            if response.clicked() {
                match i {
                    0 => ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true)),
                    1 => ui
                        .ctx()
                        .send_viewport_cmd(ViewportCommand::Maximized(!maximized)),
                    _ => ui.ctx().send_viewport_cmd(ViewportCommand::Close),
                }
            }
        }
    }
    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let rect = ui.max_rect();
        let icon_only = rect.width() < 100.;
        let div_x = rect.right().round() - 0.5;
        ui.painter().line_segment(
            [
                Pos2::new(div_x, rect.top()),
                Pos2::new(div_x, rect.bottom()),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.55)),
        );

        let pad_x = if icon_only { 6. } else { 8. };
        let row_h = if compact { 32. } else { 36. };
        let gap = 4.;
        let header_y = rect.top() + if compact { 16. } else { 19. };
        if !icon_only {
            ui.painter().text(
                Pos2::new(rect.left() + pad_x + 12., header_y),
                Align2::LEFT_CENTER,
                tr(ui.ctx(), "Tools").to_uppercase(),
                FontId::new(
                    10.,
                    egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                ),
                p.muted.gamma_multiply(0.68),
            );
        }
        let toggle_center = if icon_only {
            Pos2::new(rect.center().x, header_y)
        } else {
            Pos2::new(rect.right() - 22., header_y)
        };
        let toggle_rect = Rect::from_center_size(toggle_center, Vec2::splat(26.));
        let toggle_resp = ui
            .interact(toggle_rect, Id::new("sidebar_collapse_btn"), Sense::click())
            .on_hover_text(tr(
                ui.ctx(),
                if self.settings.sidebar_collapsed || icon_only {
                    "Expand sidebar"
                } else {
                    "Collapse sidebar"
                },
            ));
        let toggle_hov = toggle_resp.hovered();
        if toggle_hov {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            squircle::paint_squircle_filled(
                ui.painter(),
                toggle_rect,
                6.0,
                blend(p.text, p.title_bar, 0.08),
            );
        }
        icons::sidebar_toggle(
            ui.painter(),
            toggle_rect.center(),
            if toggle_hov { p.text } else { p.muted },
        );
        if toggle_resp.clicked() {
            self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
            self.save_settings();
            ui.ctx().request_repaint();
        }
        let top_pad = if compact { 32. } else { 38. };
        let row_w = (rect.width() - pad_x * 2.).max(24.);

        let draw_row = |ui: &mut Ui,
                        r: Rect,
                        idx: usize,
                        label: &str,
                        active: bool,
                        font_size: f32,
                        draw_icon: &dyn Fn(&egui::Painter, Pos2, Color32)|
         -> bool {
            let font = FontId::new(
                font_size,
                egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
            );
            let label_tr = tr(ui.ctx(), label);
            let resp = ui.interact(r, Id::new(("sidebar_item", idx)), Sense::click());
            let resp = if icon_only {
                resp.on_hover_text(label_tr)
            } else {
                resp
            };
            let hovered = resp.hovered();
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if active {
                squircle::paint_squircle_filled(ui.painter(), r, 9.0, p.button);
                let pill_h = (r.height() * 0.46).clamp(11., 16.);
                let pill = Rect::from_center_size(
                    Pos2::new(r.left() + 4.5, r.center().y),
                    Vec2::new(3.0, pill_h),
                );
                ui.painter().rect_filled(pill, 1.5, p.accent_control);
            } else if hovered {
                squircle::paint_squircle_filled(
                    ui.painter(),
                    r,
                    9.0,
                    blend(p.text, p.title_bar, 0.05),
                );
            }
            let icon_color = if active {
                p.accent_ink
            } else if hovered {
                p.text
            } else {
                p.muted
            };
            let icon_pos = if icon_only {
                r.center()
            } else {
                Pos2::new(r.left() + 22., r.center().y)
            };
            draw_icon(ui.painter(), icon_pos, icon_color);
            if !icon_only {
                let text_color = if active || hovered { p.text } else { p.muted };
                let room = r.right() - 4. - (r.left() + 38.);
                let mut galley =
                    ui.painter()
                        .layout_no_wrap(label_tr.to_owned(), font.clone(), text_color);
                if galley.size().x > room {
                    let size = (font.size * room / galley.size().x).max(11.);
                    let font = FontId::new(size, font.family);
                    galley = ui
                        .painter()
                        .layout_no_wrap(label_tr.to_owned(), font, text_color);
                }
                let clip = Rect::from_min_max(Pos2::new(r.left() + 36., r.top()), r.max);
                ui.painter().with_clip_rect(clip).galley(
                    Pos2::new(r.left() + 38., r.center().y - galley.size().y * 0.5),
                    galley,
                    text_color,
                );
            }
            resp.clicked()
        };

        let mut clicked = None;
        let top_items: [(usize, &str, bool); 5] = [
            (
                0,
                "Rename Videos",
                (self.page == Page::Home && self.home_tool == HomeTool::Rename)
                    || self.page == Page::Configuration,
            ),
            (
                1,
                "Change Format",
                self.page == Page::Home && self.home_tool == HomeTool::Remux,
            ),
            (
                2,
                "Diagnose & Fix",
                self.page == Page::Home && self.home_tool == HomeTool::Diagnose,
            ),
            (
                3,
                "Recover Video",
                self.page == Page::Home && self.home_tool == HomeTool::Recover,
            ),
            (
                4,
                "Audio & Subtitles",
                self.page == Page::Home && self.home_tool == HomeTool::Tracks,
            ),
        ];
        for (i, (idx, label, active)) in top_items.into_iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(
                    rect.left() + pad_x,
                    rect.top() + top_pad + (row_h + gap) * i as f32,
                ),
                Vec2::new(row_w, row_h),
            );
            self.sidebar_rects[idx] = r;
            let hit = draw_row(
                ui,
                r,
                idx,
                label,
                active,
                13.0,
                &|painter, c, col| match idx {
                    0 => icons::rename_tool(painter, c, col),
                    1 => icons::remux_tool(painter, c, col),
                    2 => icons::diagnose_tool(painter, c, col),
                    3 => icons::recover_tool(painter, c, col),
                    _ => icons::tracks_tool(painter, c, col),
                },
            );
            if hit {
                clicked = Some(idx);
            }
        }

        let util_h = if compact { 24. } else { 26. };
        let bottom_pad = 5.;
        let bottom_y = rect.bottom() - bottom_pad;
        let util_font = FontId::new(
            11.5,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let draw_util = |ui: &mut Ui,
                         r: Rect,
                         idx: usize,
                         label: &str,
                         page: Page,
                         active: bool,
                         show_text: bool|
         -> bool {
            let label_tr = tr(ui.ctx(), label);
            let resp = ui.interact(r, Id::new(("sidebar_item", idx)), Sense::click());
            let resp = if !show_text {
                resp.on_hover_text(label_tr)
            } else {
                resp
            };
            let hovered = resp.hovered();
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if active {
                squircle::paint_squircle_filled(ui.painter(), r, 7.0, p.button);
            } else if hovered {
                squircle::paint_squircle_filled(
                    ui.painter(),
                    r,
                    7.0,
                    blend(p.text, p.title_bar, 0.05),
                );
            }
            let icon_color = if active {
                p.accent_ink
            } else if hovered {
                p.text
            } else {
                p.muted
            };
            let text_color = if active || hovered { p.text } else { p.muted };
            if show_text {
                let text_g =
                    ui.painter()
                        .layout_no_wrap(label_tr.into(), util_font.clone(), text_color);
                let icon_slot = 15.;
                let total_w = icon_slot + text_g.size().x;
                let start_x = r.center().x - total_w * 0.5;
                icons::nav_small(
                    ui.painter(),
                    Pos2::new(start_x + 5.5, r.center().y),
                    page,
                    icon_color,
                );
                ui.painter().galley(
                    Pos2::new(start_x + icon_slot, r.center().y - text_g.size().y * 0.5),
                    text_g,
                    text_color,
                );
            } else {
                icons::nav_small(ui.painter(), r.center(), page, icon_color);
            }
            resp.clicked()
        };
        let (settings_rect, about_rect, show_util_text) = if icon_only {
            let about_r = Rect::from_min_size(
                Pos2::new(rect.left() + pad_x, bottom_y - util_h),
                Vec2::new(row_w, util_h),
            );
            let settings_r = Rect::from_min_size(
                Pos2::new(rect.left() + pad_x, about_r.top() - 2. - util_h),
                Vec2::new(row_w, util_h),
            );
            (settings_r, about_r, false)
        } else {
            let half_w = ((row_w - 4.) * 0.5).max(16.);
            let row_top = bottom_y - util_h;
            let settings_r = Rect::from_min_size(
                Pos2::new(rect.left() + pad_x, row_top),
                Vec2::new(half_w, util_h),
            );
            let about_r = Rect::from_min_size(
                Pos2::new(settings_r.right() + 4., row_top),
                Vec2::new(half_w, util_h),
            );
            let s_w = ui
                .painter()
                .layout_no_wrap(tr(ui.ctx(), "Settings").into(), util_font.clone(), p.text)
                .size()
                .x;
            let a_w = ui
                .painter()
                .layout_no_wrap(tr(ui.ctx(), "About").into(), util_font.clone(), p.text)
                .size()
                .x;
            let fits = s_w <= half_w - 28. && a_w <= half_w - 28.;
            (settings_r, about_r, fits)
        };
        let div_y = (settings_rect.top() - 4.).round() + 0.5;
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + 12., div_y),
                Pos2::new(rect.right() - 12., div_y),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.45)),
        );
        self.sidebar_rects[5] = settings_rect;
        self.sidebar_rects[6] = about_rect;
        if draw_util(
            ui,
            settings_rect,
            5,
            "Settings",
            Page::Settings,
            self.page == Page::Settings,
            show_util_text,
        ) {
            clicked = Some(5);
        }
        if draw_util(
            ui,
            about_rect,
            6,
            "About",
            Page::About,
            self.page == Page::About,
            show_util_text,
        ) {
            clicked = Some(6);
        }

        match clicked {
            Some(0) => {
                self.home_tool = HomeTool::Rename;
                self.navigate(Page::Home, ui.ctx());
            }
            Some(1) => {
                self.home_tool = HomeTool::Remux;
                self.media.ensure_ffmpeg_checked(&self.data);
                self.navigate(Page::Home, ui.ctx());
            }
            Some(2) => {
                self.home_tool = HomeTool::Diagnose;
                self.media.ensure_ffmpeg_checked(&self.data);
                self.navigate(Page::Home, ui.ctx());
            }
            Some(3) => {
                self.home_tool = HomeTool::Recover;
                self.media.ensure_ffmpeg_checked(&self.data);
                self.navigate(Page::Home, ui.ctx());
            }
            Some(4) => {
                self.home_tool = HomeTool::Tracks;
                self.media.ensure_ffmpeg_checked(&self.data);
                self.navigate(Page::Home, ui.ctx());
            }
            Some(5) => self.navigate(Page::Settings, ui.ctx()),
            Some(6) => self.navigate(Page::About, ui.ctx()),
            _ => {}
        }
    }
    pub(super) fn rename_subbar(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let bar_h = if compact { 26. } else { 30. };
        let (bar, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), bar_h), Sense::hover());
        let hy = bar.bottom() - 0.5;
        ui.painter().line_segment(
            [Pos2::new(bar.left(), hy), Pos2::new(bar.right(), hy)],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.35)),
        );
        let tab_font = FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let files_label = tr(ui.ctx(), "Files");
        let rules_label = tr(ui.ctx(), "Naming rules");
        let files_w = ui
            .painter()
            .layout_no_wrap(files_label.into(), tab_font.clone(), p.text)
            .size()
            .x;
        let rules_w = ui
            .painter()
            .layout_no_wrap(rules_label.into(), tab_font.clone(), p.text)
            .size()
            .x;
        let files_rect = Rect::from_min_size(bar.min, Vec2::new(files_w, bar_h));
        let rules_rect = Rect::from_min_size(
            Pos2::new(files_rect.right() + 18., bar.top()),
            Vec2::new(rules_w, bar_h),
        );
        let draw_tab = |ui: &mut Ui, r: Rect, id: &str, text: &str, active: bool| -> bool {
            let resp = ui.interact(r, Id::new(id), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let color = if active || hovered { p.text } else { p.muted };
            ui.painter().text(
                Pos2::new(r.left(), r.center().y - 1.),
                Align2::LEFT_CENTER,
                text,
                tab_font.clone(),
                color,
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
            resp.clicked()
        };
        if draw_tab(
            ui,
            files_rect,
            "rename_tab_files",
            files_label,
            self.page == Page::Home,
        ) {
            self.home_tool = HomeTool::Rename;
            self.navigate(Page::Home, ui.ctx());
        }
        if draw_tab(
            ui,
            rules_rect,
            "rename_tab_rules",
            rules_label,
            self.page == Page::Configuration,
        ) {
            self.navigate(Page::Configuration, ui.ctx());
        }
        ui.add_space(if compact { 6. } else { 10. });
    }
    fn brand_label(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let rect = ui.max_rect();
        let zoom = ui.ctx().zoom_factor();
        let prefix_font = FontId::proportional(11.5);
        let link_font = FontId::new(
            11.5,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let prefix = format!("{} ", tr(ui.ctx(), "Created by"));
        let prefix_galley = ui.painter().layout_no_wrap(prefix, prefix_font, p.muted);
        let prefix_origin = Pos2::new(
            rect.left() + 10. / zoom,
            rect.center().y - prefix_galley.size().y * 0.5,
        );
        let link_x = prefix_origin.x + prefix_galley.size().x;
        ui.painter().galley(prefix_origin, prefix_galley, p.muted);
        let link_galley = ui
            .painter()
            .layout_no_wrap("@yaboirar".into(), link_font, p.accent_ink);
        let icon_sz = 12.;
        let icon_gap = 4.5;
        let link_total_w = link_galley.size().x + icon_gap + icon_sz;
        let link_h = link_galley.size().y.max(icon_sz);
        let link_rect = Rect::from_min_size(
            Pos2::new(link_x, rect.center().y - link_h * 0.5),
            Vec2::new(link_total_w, link_h),
        );
        let link_resp = ui.interact(link_rect, Id::new("footer_author_link"), Sense::click());
        let link_color = if link_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            blend(p.text, p.accent_ink, 0.2)
        } else {
            p.accent_ink
        };
        let text_pos = Pos2::new(
            link_rect.left(),
            link_rect.center().y - link_galley.size().y * 0.5,
        );
        let icon_rect = Rect::from_center_size(
            Pos2::new(
                link_rect.left() + link_galley.size().x + icon_gap + icon_sz * 0.5,
                link_rect.center().y,
            ),
            Vec2::splat(icon_sz),
        );
        ui.painter().galley(text_pos, link_galley, link_color);
        ui.painter().image(
            self.github_icon.id(),
            icon_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            link_color,
        );
        if link_resp.clicked() {
            ui.ctx()
                .open_url(egui::OpenUrl::new_tab("https://github.com/yaboirar/Ars"));
        }
    }
    fn footer(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let rect = ui.max_rect();
        let compact = is_compact_ui(ui.ctx());
        let btn_h = if compact { 30. } else { 36. };
        let (_, count, _, _) = self.row_counts();
        let y = rect.center().y - btn_h * 0.5;
        let rename_label = media_pages::files_label(
            ui.ctx(),
            count,
            "Rename",
            "Rename 1 file",
            "Rename {count} files",
        );
        let undo_label = tr(ui.ctx(), "Undo last batch");
        let rename_font = FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
        );
        let undo_font = FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        let max_buttons_w = (rect.width() - 36.).max(180.);
        let raw_rename_w = ui
            .painter()
            .layout_no_wrap(rename_label.clone(), rename_font.clone(), p.text)
            .size()
            .x
            + 28.;
        let raw_undo_w = ui
            .painter()
            .layout_no_wrap(undo_label.into(), undo_font.clone(), p.text)
            .size()
            .x
            + 28.;
        let gap = 10.;
        // The bar is wider than the page above it. Its ends line up with the list.
        let inset = if compact { 4. } else { 10. };
        let mut rename_w = raw_rename_w.max(136.);
        let mut undo_w = raw_undo_w.max(136.);
        if rename_w + undo_w + gap > max_buttons_w {
            let scale = ((max_buttons_w - gap) / (rename_w + undo_w)).clamp(0.45, 1.0);
            rename_w *= scale;
            undo_w *= scale;
        }
        let rename = Rect::from_min_size(
            Pos2::new(rect.right() - inset - rename_w, y),
            Vec2::new(rename_w, btn_h),
        );
        let undo = Rect::from_min_size(
            Pos2::new(rename.left() - gap - undo_w, y),
            Vec2::new(undo_w, btn_h),
        );
        let zoom_sz = if compact { 28. } else { 32. };
        let zoom_rect = Rect::from_center_size(
            Pos2::new(rect.left() + inset + 6.5, rect.center().y),
            Vec2::splat(zoom_sz),
        );
        let zoom_modified = self.settings.home_zoom_percent != 100;
        let zoom_btn = icon_button(
            ui,
            zoom_rect,
            "home_zoom_button",
            ActionIcon::Zoom,
            p,
            true,
            zoom_modified,
        );
        if zoom_modified {
            ui.painter().text(
                Pos2::new(zoom_rect.right() + 6., rect.center().y),
                Align2::LEFT_CENTER,
                format!("{}%", self.settings.home_zoom_percent),
                FontId::proportional(12.),
                p.muted,
            );
        }
        let prev_home_zoom = self.settings.home_zoom_percent;
        egui::Popup::menu(&zoom_btn)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(9)
                    .inner_margin(egui::Margin::symmetric(12, 10)),
            )
            .show(|ui| {
                ui.label(
                    RichText::new(tr(ui.ctx(), "Home zoom"))
                        .font(FontId::new(
                            12.5,
                            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                        ))
                        .color(p.muted),
                );
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    let (minus_rect, minus_resp) =
                        ui.allocate_exact_size(Vec2::new(28., 28.), Sense::click());
                    let minus_hov = minus_resp.hovered();
                    if minus_hov {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        squircle::paint_squircle_filled(
                            ui.painter(),
                            minus_rect,
                            7.0,
                            blend(p.text, p.surface, 0.08),
                        );
                    }
                    icons::minus(
                        ui.painter(),
                        minus_rect.center(),
                        if minus_hov { p.accent_ink } else { p.text },
                    );
                    if minus_resp.on_hover_text(tr(ui.ctx(), "Zoom out")).clicked() {
                        self.settings.home_zoom_percent =
                            self.settings.home_zoom_percent.saturating_sub(10).max(70);
                    }

                    let (pct_rect, pct_resp) =
                        ui.allocate_exact_size(Vec2::new(48., 28.), Sense::click());
                    let pct_hov = pct_resp.hovered();
                    if pct_hov {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    ui.painter().text(
                        pct_rect.center(),
                        Align2::CENTER_CENTER,
                        format!("{}%", self.settings.home_zoom_percent),
                        FontId::new(
                            13.5,
                            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                        ),
                        if pct_hov { p.accent_ink } else { p.text },
                    );
                    if pct_resp.on_hover_text(tr(ui.ctx(), "Reset zoom")).clicked() {
                        self.settings.home_zoom_percent = 100;
                    }

                    let (plus_rect, plus_resp) =
                        ui.allocate_exact_size(Vec2::new(28., 28.), Sense::click());
                    let plus_hov = plus_resp.hovered();
                    if plus_hov {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        squircle::paint_squircle_filled(
                            ui.painter(),
                            plus_rect,
                            7.0,
                            blend(p.text, p.surface, 0.08),
                        );
                    }
                    icons::plus(
                        ui.painter(),
                        plus_rect.center(),
                        if plus_hov { p.accent_ink } else { p.text },
                    );
                    if plus_resp.on_hover_text(tr(ui.ctx(), "Zoom in")).clicked() {
                        self.settings.home_zoom_percent =
                            (self.settings.home_zoom_percent + 10).min(200);
                    }
                });
            });
        if prev_home_zoom != self.settings.home_zoom_percent {
            self.sync_zoom(ui.ctx());
            self.save_settings();
        }
        let status_left = if zoom_modified { 88. } else { 44. };
        let text = Rect::from_min_max(
            rect.min + Vec2::new(status_left, 10.),
            Pos2::new(undo.left() - 12., rect.bottom() - 8.),
        );
        if self.error && text.width() > 40. {
            let status = crate::i18n::tr_message(ui.ctx(), &self.status);
            let cut = media_parts::paint_truncated_text(
                ui.painter(),
                text.left_center(),
                text.width(),
                &status,
                FontId::proportional(12.),
                p.danger,
            );
            if cut {
                ui.interact(text, Id::new("footer_status"), Sense::hover())
                    .on_hover_text(status);
            }
        }
        if squircle::squircle_button(
            ui,
            undo_label,
            undo_font,
            undo.size(),
            11.0,
            p.button,
            blend(p.text, p.button, 0.08),
            blend(p.text, p.button, 0.12),
            p.line,
            blend(p.accent_ink, p.line, 0.35),
            p.text,
            !self.busy && self.undo_available,
            Some(undo),
            Some(Id::new("undo_last_batch_btn")),
        )
        .clicked()
        {
            self.execute(true, ui.ctx())
        }
        let rename_enabled = !self.busy && !self.dirty && count > 0;
        if squircle::squircle_button(
            ui,
            &rename_label,
            rename_font,
            rename.size(),
            11.0,
            if rename_enabled {
                p.accent_control
            } else {
                p.button
            },
            if rename_enabled {
                blend(Color32::WHITE, p.accent_control, 0.08)
            } else {
                p.button
            },
            if rename_enabled {
                blend(Color32::BLACK, p.accent_control, 0.08)
            } else {
                p.button
            },
            if rename_enabled {
                p.accent_control
            } else {
                p.line
            },
            if rename_enabled {
                p.accent_control
            } else {
                p.line
            },
            if rename_enabled {
                p.on_control
            } else {
                p.muted
            },
            rename_enabled,
            Some(rename),
            Some(Id::new("rename_files_btn")),
        )
        .clicked()
        {
            self.execute(false, ui.ctx())
        }
    }
    fn field(
        ui: &mut Ui,
        rect: Rect,
        text: &mut String,
        id: &str,
        kind: &str,
        p: Palette,
    ) -> (Response, bool) {
        squircle::paint_squircle(
            ui.painter(),
            rect,
            12.0,
            p.input,
            Stroke::new(1.0_f32, p.line),
        );
        let bw = if kind == "Browse" {
            (ui.painter()
                .layout_no_wrap(
                    tr(ui.ctx(), "Browse").into(),
                    FontId::proportional(13.),
                    p.text,
                )
                .size()
                .x
                + 24.)
                .max(68.)
                .min(rect.width() * 0.45)
        } else {
            36.
        };
        let input = Rect::from_min_max(
            rect.min + Vec2::new(2., 1.),
            Pos2::new(rect.right() - bw, rect.bottom() - 1.),
        );
        // The end of a long path says which folder it is, so that part is shown until it is edited.
        let font = egui::TextStyle::Body.resolve(ui.style());
        let editing = ui.memory(|m| m.has_focus(Id::new(id)));
        let tail = (kind == "Browse" && !editing)
            .then(|| path_tail(ui.painter(), text, &font, input.width() - 20.))
            .flatten();
        let color = if tail.is_some() {
            Color32::TRANSPARENT
        } else {
            p.text
        };
        let edit = ui.put(
            input,
            egui::TextEdit::singleline(text)
                .id(Id::new(id))
                .text_color(color)
                .hint_text(
                    RichText::new(tr(
                        ui.ctx(),
                        if kind == "Browse" {
                            "Paste a folder path"
                        } else {
                            ""
                        },
                    ))
                    .color(p.muted),
                )
                .frame(false)
                .vertical_align(egui::Align::Center)
                .min_size(input.size())
                .margin(Vec2::new(10., 0.)),
        );
        if let Some(tail) = tail.filter(|_| !edit.has_focus()) {
            let at = Pos2::new(input.left() + 10., input.center().y);
            ui.painter()
                .text(at, Align2::LEFT_CENTER, tail, font, p.text);
        }
        let r = Rect::from_min_max(
            Pos2::new(rect.right() - bw + 2., rect.top() + 3.),
            rect.max - Vec2::new(3., 3.),
        );
        let button = if kind == "Browse" {
            ui.put(r, egui::Button::new(tr(ui.ctx(), "Browse")).frame(false))
        } else {
            let response = ui.interact(r, Id::new("refresh_series"), Sense::click());
            let c = r.center();
            icons::refresh(ui.painter(), c, 6.2, p.muted);
            response.on_hover_text(tr(ui.ctx(), "Restore detected show name"))
        };
        (edit, button.clicked())
    }
    /// The dropdown that picks how new names are built, each with an example.
    fn name_style(&mut self, ui: &mut Ui, rect: Rect, p: Palette) {
        // A folder with only movies is named by the movie style.
        let movies =
            !self.rows.is_empty() && self.rows.iter().all(|r| r.kind == engine::MediaKind::Movie);
        let (styles, current) = if movies {
            (naming::MOVIE_PRESETS, &self.settings.movie_format)
        } else {
            (naming::EPISODE_PRESETS, &self.settings.number_format)
        };
        let picked = styles.iter().find(|(_, f)| f.trim() == current.trim());
        let shown = tr(ui.ctx(), picked.map_or("Your own", |(name, _)| *name));
        let enabled = !self.busy;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let trigger = ui.interact(rect, Id::new("name_style"), sense);
        let popup_id = Id::new("name_style_popup");
        let open = enabled && egui::Popup::is_id_open(ui.ctx(), popup_id);
        let hov = enabled && trigger.hovered();
        if hov {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        media_parts::dropdown_box(ui, rect, shown, enabled, open, hov, p);
        trigger.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, enabled, "Name style")
        });
        if !enabled {
            return;
        }
        let mut chosen = None;
        let mut make_own = false;
        let width = ui.ctx().content_rect().width().min(324.) - 12.;
        egui::Popup::menu(&trigger)
            .id(popup_id)
            .align(egui::RectAlign::BOTTOM_END)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(media_parts::menu_frame(p))
            .show(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.;
                let semibold = media_parts::semibold;
                let show = self.series.trim();
                let show = if show.is_empty() {
                    tr(ui.ctx(), "Show name")
                } else {
                    show
                };
                for (name, format) in styles {
                    let active = picked.is_some_and(|(n, _)| n == name);
                    let (row, resp) = ui.allocate_exact_size(Vec2::new(width, 50.), Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if active || resp.hovered() {
                        let fill = if active {
                            p.selected
                        } else {
                            blend(p.text, p.surface, 0.06)
                        };
                        squircle::paint_squircle_filled(ui.painter(), row, 7.0, fill);
                    }
                    let example =
                        naming::style_example(format, movies, show, tr(ui.ctx(), "Episode title"));
                    let color = if active { p.accent_ink } else { p.text };
                    let lines = [
                        (-8., tr(ui.ctx(), name), semibold(13.), color),
                        (9., &*example, FontId::proportional(12.), p.muted),
                    ];
                    for (dy, text, font, color) in lines {
                        let at = Pos2::new(row.left() + 12., row.center().y + dy);
                        let room = width - 24.;
                        media_parts::paint_truncated_text(
                            ui.painter(),
                            at,
                            room,
                            text,
                            font,
                            color,
                        );
                    }
                    if resp.clicked() {
                        chosen = Some((*format).to_owned());
                        ui.close();
                    }
                }
                ui.add_space(4.);
                media_parts::panel_divider(ui, p);
                ui.add_space(4.);
                let (row, resp) = ui.allocate_exact_size(Vec2::new(width, 38.), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    let fill = blend(p.text, p.surface, 0.06);
                    squircle::paint_squircle_filled(ui.painter(), row, 7.0, fill);
                }
                let label = ui.painter().text(
                    Pos2::new(row.left() + 12., row.center().y),
                    Align2::LEFT_CENTER,
                    tr(ui.ctx(), "Make your own"),
                    semibold(13.),
                    p.text,
                );
                let hint = ui.painter().layout_no_wrap(
                    tr(ui.ctx(), "Opens Naming rules").to_owned(),
                    FontId::proportional(12.),
                    p.muted,
                );
                let at = Pos2::new(
                    row.right() - 12. - hint.size().x,
                    row.center().y - hint.size().y * 0.5,
                );
                if at.x > label.right() + 10. {
                    ui.painter().galley(at, hint, p.muted);
                }
                if resp.clicked() {
                    make_own = true;
                    ui.close();
                }
            });
        if let Some(format) = chosen {
            if movies {
                self.movie_format_draft = format.clone();
                self.settings.movie_format = format;
            } else {
                self.format_draft = format.clone();
                self.settings.number_format = format;
            }
            self.apply_preferences(ui.ctx());
        }
        if make_own {
            let tab = Id::new("naming_style_tab_movies");
            ui.data_mut(|d| d.insert_temp(tab, movies));
            self.navigate(Page::Configuration, ui.ctx());
        }
    }
    fn home(&mut self, ui: &mut Ui) {
        let p = self.palette();
        let compact = is_compact_ui(ui.ctx());
        let field_h = if compact { 32. } else { 40. };
        let label_offset = if compact { 20. } else { 24. };
        let width = ui.available_width();
        let top = ui.cursor().min;
        // Three fields in one row. A narrow window has no room for that, so the style goes below
        // the other two, unless it is short as well.
        let two_rows = width < 560. && ui.available_height() > 330.;
        let row_h = label_offset + field_h + if compact { 6. } else { 10. };
        let gap = if width < 560. { 10. } else { 16. };
        let place = |x: f32, row: f32, w: f32| {
            let at = top + Vec2::new(x, label_offset + row * row_h);
            Rect::from_min_size(at, Vec2::new(w, field_h))
        };
        let (fr, sr, style_rect) = if two_rows {
            let left = ((width - gap) * 0.6).round();
            (
                place(0., 0., left),
                place(left + gap, 0., width - left - gap),
                place(0., 1., width),
            )
        } else {
            let room = width - gap * 2.;
            let (left, middle) = ((room * 0.46).round(), (room * 0.255).round());
            (
                place(0., 0., left),
                place(left + gap, 0., middle),
                place(left + middle + gap * 2., 0., room - left - middle),
            )
        };
        let name_font = FontId::new(
            12.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        );
        for (rect, name) in [
            (fr, "Folder"),
            (sr, "Show name"),
            (style_rect, "Name style"),
        ] {
            media_parts::paint_truncated_text(
                ui.painter(),
                rect.left_top() - Vec2::new(0., label_offset - 8.),
                rect.width(),
                tr(ui.ctx(), name),
                name_font.clone(),
                p.muted,
            );
        }
        self.name_style(ui, style_rect, p);
        let (fe, browse) = Self::field(ui, fr, &mut self.folder, "folder", "Browse", p);
        let (se, refresh) = Self::field(ui, sr, &mut self.series, "series", "Refresh", p);
        if fe.has_focus() || se.has_focus() {
            self.table_focus = false
        }
        if fe.changed() {
            self.folder_edited(ui.ctx());
        }
        if browse && !self.busy {
            let mut dialog = rfd::FileDialog::new();
            if let Some(root) = &self.root {
                dialog = dialog.set_directory(root);
            }
            if let Some(path) = dialog.pick_folder() {
                self.open(path, true, ui.ctx())
            }
        }
        if (fe.has_focus() || fe.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.load_typed_folder(ui.ctx())
        }
        if se.changed() {
            self.series_suggested = false;
            self.dirty = true;
            self.plan_due = Some(Instant::now() + Duration::from_millis(280));
            ui.ctx().request_repaint_after(Duration::from_millis(280));
        }
        if refresh {
            self.refresh_series()
        } else if se.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.rebuild()
        }
        ui.advance_cursor_after_rect(Rect::from_min_size(
            top,
            Vec2::new(width, if two_rows { row_h * 2. } else { row_h }),
        ));
        let (_, _, selected, _) = self.row_counts();
        let heading_h = if compact { 28. } else { 36. };
        let icon_sz = if compact { 28. } else { 32. };
        let icon_gap = 6.;
        let divider_gap = 12.;
        let (heading, _) = ui.allocate_exact_size(Vec2::new(width, heading_h), Sense::hover());
        let filter_rect = Rect::from_center_size(
            Pos2::new(heading.right() - icon_sz * 0.5, heading.center().y),
            Vec2::splat(icon_sz),
        );
        let refresh_rect = filter_rect.translate(Vec2::new(-(icon_sz + icon_gap), 0.));
        let compact_rect = refresh_rect.translate(Vec2::new(-(icon_sz + icon_gap), 0.));
        let divider_x = compact_rect.left() - divider_gap * 0.5;
        let select_rect = compact_rect.translate(Vec2::new(-(icon_sz + divider_gap), 0.));
        let exclude_rect = select_rect.translate(Vec2::new(-(icon_sz + icon_gap), 0.));
        let include_rect = exclude_rect.translate(Vec2::new(-(icon_sz + icon_gap), 0.));
        let files_font = FontId::new(
            16.,
            egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
        );
        let files_galley =
            ui.painter()
                .layout_no_wrap(tr(ui.ctx(), "Files").into(), files_font, p.text);
        let files_w = files_galley.size().x;
        ui.painter().galley(
            Pos2::new(
                heading.left(),
                heading.center().y - files_galley.size().y * 0.5,
            ),
            files_galley,
            p.text,
        );
        let counts_left = heading.left() + files_w + 14.;
        let counts_right = include_rect.left() - 12.;
        let counts_avail = counts_right - counts_left;
        if counts_avail > 16. {
            let counts_font = FontId::proportional(12.);
            let unit = if self.rows.len() == 1 {
                "file"
            } else {
                "files"
            };
            let short_counts = format!("{} {}", self.rows.len(), tr(ui.ctx(), unit));
            // "0 selected" next to ticked files would only be confusing.
            let full_counts = if selected == 0 {
                short_counts.clone()
            } else {
                format!("{short_counts}  |  {selected} {}", tr(ui.ctx(), "selected"))
            };
            let full_galley =
                ui.painter()
                    .layout_no_wrap(full_counts, counts_font.clone(), p.muted);
            let chosen = if full_galley.size().x <= counts_avail {
                Some(full_galley)
            } else {
                let short_galley = ui
                    .painter()
                    .layout_no_wrap(short_counts, counts_font, p.muted);
                (short_galley.size().x <= counts_avail).then_some(short_galley)
            };
            if let Some(galley) = chosen {
                ui.painter().galley(
                    Pos2::new(counts_left, heading.center().y - galley.size().y * 0.5),
                    galley,
                    p.muted,
                );
            }
        }
        let rows_enabled = !self.busy && !self.rows.is_empty();
        if icon_button(
            ui,
            include_rect,
            "include_files_btn",
            ActionIcon::Include,
            p,
            rows_enabled,
            false,
        )
        .clicked()
        {
            self.mark(Some(true));
        }
        if icon_button(
            ui,
            exclude_rect,
            "exclude_files_btn",
            ActionIcon::Exclude,
            p,
            rows_enabled,
            false,
        )
        .clicked()
        {
            self.mark(Some(false));
        }
        let all_selected = self.all_files_selected();
        if icon_button(
            ui,
            select_rect,
            "select_all_files_btn",
            if all_selected {
                ActionIcon::UnselectAll
            } else {
                ActionIcon::SelectAll
            },
            p,
            rows_enabled,
            all_selected,
        )
        .clicked()
        {
            self.toggle_all_files();
        }
        ui.painter().line_segment(
            [
                Pos2::new(divider_x, heading.center().y - 8.),
                Pos2::new(divider_x, heading.center().y + 8.),
            ],
            Stroke::new(1.0_f32, p.line.gamma_multiply(0.8)),
        );
        if icon_button(
            ui,
            compact_rect,
            "compact_list_btn",
            ActionIcon::CompactList,
            p,
            true,
            self.settings.compact,
        )
        .clicked()
        {
            self.settings.compact = !self.settings.compact;
            self.save_settings();
        }
        let refresh = icon_button(
            ui,
            refresh_rect,
            "refresh_files",
            ActionIcon::Refresh,
            p,
            !self.busy && self.root.is_some(),
            false,
        );
        if refresh.clicked()
            && let Some(root) = self.root.clone()
        {
            self.open(root, false, ui.ctx());
        }
        let previous = self.settings.container_mask();
        let filtered = !self.settings.filter_extensions.is_empty();
        let filter = icon_button(
            ui,
            filter_rect,
            "container_filters",
            ActionIcon::Filter,
            p,
            !self.busy,
            filtered,
        );
        egui::Popup::menu(&filter)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(9)
                    .inner_margin(12.),
            )
            .show(|ui| {
                ui.set_width(248.);
                let (header_row, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.), Sense::hover());
                ui.painter().text(
                    Pos2::new(header_row.left(), header_row.center().y),
                    Align2::LEFT_CENTER,
                    tr(ui.ctx(), "File types"),
                    FontId::new(
                        13.,
                        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
                    ),
                    p.text,
                );
                if !self.settings.home_filter_options.is_empty() {
                    let all = self.settings.filter_extensions.len()
                        == self.settings.home_filter_options.len();
                    let label = tr(ui.ctx(), if all { "Unselect all" } else { "Select all" });
                    let mut right = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(header_row)
                            .layout(Layout::right_to_left(egui::Align::Center)),
                    );
                    if underlined_action_link(&mut right, label, p).clicked() {
                        self.settings.toggle_all_containers();
                        self.container_anchor = None;
                    }
                }
                ui.add_space(6.);
                egui::ScrollArea::vertical()
                    .max_height((ui.ctx().content_rect().height() * 0.5).min(230.))
                    .show(ui, |ui| {
                        container_filters(ui, &mut self.settings, &mut self.container_anchor, p);
                    });
            });
        if previous != self.settings.container_mask() {
            self.save_settings();
            if let Some(root) = self.root.clone() {
                self.open(root, false, ui.ctx());
            }
        }
        ui.add_space(4.);
        self.table(ui, p);
    }
}
#[derive(Clone, Copy)]
enum ActionIcon {
    Close,
    Filter,
    Refresh,
    Include,
    Exclude,
    SelectAll,
    UnselectAll,
    CompactList,
    Zoom,
}

fn button_font() -> FontId {
    FontId::new(
        13.,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    )
}

fn secondary_button(
    ui: &mut Ui,
    label: &str,
    min_size: Vec2,
    p: Palette,
    enabled: bool,
) -> Response {
    squircle::squircle_button(
        ui,
        label,
        FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        min_size,
        11.0,
        p.button,
        blend(p.text, p.button, 0.08),
        blend(p.text, p.button, 0.12),
        p.line,
        blend(p.accent_ink, p.line, 0.35),
        p.text,
        enabled,
        None,
        None,
    )
}

fn primary_button(ui: &mut Ui, label: &str, min_size: Vec2, p: Palette, enabled: bool) -> Response {
    let font = FontId::new(
        13.,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    );
    if !enabled {
        return squircle::squircle_button(
            ui, label, font, min_size, 11.0, p.button, p.button, p.button, p.line, p.line, p.muted,
            false, None, None,
        );
    }
    squircle::squircle_button(
        ui,
        label,
        font,
        min_size,
        11.0,
        p.accent_control,
        blend(Color32::WHITE, p.accent_control, 0.08),
        blend(Color32::BLACK, p.accent_control, 0.08),
        p.accent_control,
        p.accent_control,
        p.on_control,
        true,
        None,
        None,
    )
}

fn danger_button(ui: &mut Ui, label: &str, min_size: Vec2, enabled: bool) -> Response {
    let red = Color32::from_rgb(202, 56, 64);
    squircle::squircle_button(
        ui,
        label,
        FontId::new(
            13.,
            egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
        ),
        min_size,
        11.0,
        red,
        Color32::from_rgb(220, 70, 78),
        Color32::from_rgb(178, 44, 52),
        red,
        Color32::from_rgb(232, 92, 98),
        Color32::WHITE,
        enabled,
        None,
        None,
    )
}

fn is_compact_ui(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("compact_ui")))
        .unwrap_or(false)
}

fn row_hovered(ui: &Ui, row: Rect, resp: &Response) -> bool {
    !egui::Popup::is_any_open(ui.ctx()) && (resp.hovered() || ui.rect_contains_pointer(row))
}

fn underlined_action_link(ui: &mut Ui, label: &str, p: Palette) -> Response {
    let font = FontId::new(
        12.5,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    );
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), font, p.accent_ink);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(galley.size().x + 8., 22.), Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if hovered { p.text } else { p.accent_ink };
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    let line_y = (text_pos.y + galley.size().y + 0.5).round() + 0.5;
    let line_left = text_pos.x;
    let line_right = text_pos.x + galley.size().x;
    ui.painter()
        .galley_with_override_text_color(text_pos, galley, color);
    ui.painter().line_segment(
        [Pos2::new(line_left, line_y), Pos2::new(line_right, line_y)],
        Stroke::new(1.0_f32, color),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
}

fn match_language_query(query: &str) -> Option<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    crate::i18n::LANGUAGES
        .iter()
        .position(|(_, name)| name.to_lowercase().starts_with(&q))
        .or_else(|| {
            crate::i18n::LANGUAGES
                .iter()
                .position(|(code, _)| code.to_lowercase().starts_with(&q))
        })
        .or_else(|| {
            crate::i18n::LANGUAGES
                .iter()
                .position(|(_, name)| name.to_lowercase().contains(&q))
        })
}

fn insert_naming_tag(draft: &mut String, tag: &str) {
    if let Some(last) = draft.chars().last()
        && !last.is_whitespace()
        && !matches!(last, '[' | '(' | '{' | '-')
    {
        draft.push(' ');
    }
    draft.push_str(tag);
}

fn section_heading(ui: &mut Ui, title: &str, p: Palette) {
    let size = if is_compact_ui(ui.ctx()) { 15.5 } else { 17.5 };
    ui.label(
        RichText::new(tr(ui.ctx(), title))
            .font(FontId::new(
                size,
                egui::FontFamily::Name(crate::i18n::FAMILY_HEADING.into()),
            ))
            .color(p.text),
    );
}

fn symbol_button(
    ui: &mut Ui,
    id: &str,
    a11y_label: &str,
    min_size: Vec2,
    p: Palette,
    draw: impl FnOnce(&egui::Painter, Pos2, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(min_size, Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.is_pointer_button_down_on() {
        squircle::paint_squircle_filled(ui.painter(), rect, 8.0, blend(p.text, p.bg, 0.13));
    } else if hovered {
        squircle::paint_squircle_filled(ui.painter(), rect, 8.0, blend(p.text, p.bg, 0.08));
    }
    draw(
        ui.painter(),
        rect.center(),
        if hovered { p.text } else { p.muted },
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, a11y_label));
    let _ = id;
    response
}

fn icon_button(
    ui: &Ui,
    rect: Rect,
    id: &str,
    icon: ActionIcon,
    p: Palette,
    enabled: bool,
    active: bool,
) -> Response {
    let response = ui.interact(
        rect,
        Id::new(id),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if active {
        squircle::paint_squircle(
            ui.painter(),
            rect,
            10.0,
            p.button,
            Stroke::new(1.0_f32, p.line),
        );
    } else if response.hovered() && enabled {
        squircle::paint_squircle_filled(ui.painter(), rect, 10.0, blend(p.text, p.bg, 0.06));
    }
    let color = if !enabled {
        p.muted.gamma_multiply(0.4)
    } else if active || response.hovered() {
        p.text
    } else {
        p.muted
    };
    let c = rect.center();
    match icon {
        ActionIcon::Close => icons::close(ui.painter(), c, 4.8, 1.55, color),
        ActionIcon::Filter => icons::filter(ui.painter(), c, color),
        ActionIcon::Refresh => icons::refresh(ui.painter(), c, 6.8, color),
        ActionIcon::Include => icons::include_files(ui.painter(), c, color),
        ActionIcon::Exclude => icons::exclude_files(ui.painter(), c, color),
        ActionIcon::SelectAll => icons::select_all(ui.painter(), c, false, color),
        ActionIcon::UnselectAll => icons::select_all(ui.painter(), c, true, color),
        ActionIcon::CompactList => icons::compact_list(ui.painter(), c, color),
        ActionIcon::Zoom => icons::magnifier(ui.painter(), c, color),
    }
    let label = match icon {
        ActionIcon::Close => "Close",
        ActionIcon::Filter => "Filter file types",
        ActionIcon::Refresh => "Refresh files",
        ActionIcon::Include => "Include",
        ActionIcon::Exclude => "Exclude",
        ActionIcon::SelectAll => "Select all",
        ActionIcon::UnselectAll => "Unselect all",
        ActionIcon::CompactList => "Compact file list",
        ActionIcon::Zoom => "Home zoom",
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response.on_hover_text(tr(ui.ctx(), label))
}

fn select_container(
    settings: &mut Settings,
    anchor: &mut Option<(usize, bool)>,
    index: usize,
    shift: bool,
) {
    if shift && let Some((start, selected)) = *anchor {
        for (extension, _) in &engine::VIDEO_CONTAINERS[start.min(index)..=start.max(index)] {
            if settings.container_visible(extension) {
                settings.set_container_selected(extension, selected);
            }
        }
    } else {
        let extension = engine::VIDEO_CONTAINERS[index].0;
        settings.toggle_container(extension);
        *anchor = Some((index, settings.container_selected(extension)));
    }
}
#[cfg(test)]
mod filter_range_tests {
    use super::*;
    #[test]
    fn ranges_add_and_remove_without_restricting_other_choices() {
        let mut settings = Settings::default();
        let mut anchor = None;
        select_container(&mut settings, &mut anchor, 0, false);
        select_container(&mut settings, &mut anchor, 2, true);
        assert_eq!(settings.container_mask(), 0b111);
        select_container(&mut settings, &mut anchor, 1, false);
        select_container(&mut settings, &mut anchor, 0, true);
        assert_eq!(settings.container_mask(), 0b100);
        settings.toggle_all_containers();
        assert_eq!(
            settings.filter_extensions.len(),
            settings.home_filter_options.len()
        );
        settings.toggle_all_containers();
        assert_eq!(settings.container_mask(), 0);
        assert!(settings.container_enabled("mov") && settings.container_enabled("mkv"));
    }
}

#[cfg(test)]
mod wave2_ui_tests {
    use super::*;

    #[test]
    fn match_language_query_prioritizes_name_then_code_then_substring() {
        assert_eq!(
            match_language_query("hin").map(|i| crate::i18n::LANGUAGES[i].0),
            Some("hi")
        );
        assert_eq!(
            match_language_query("jap").map(|i| crate::i18n::LANGUAGES[i].0),
            Some("ja")
        );
        assert_eq!(
            match_language_query("zh").map(|i| crate::i18n::LANGUAGES[i].0),
            Some("zh-Hans")
        );
        assert_eq!(
            match_language_query("simp").map(|i| crate::i18n::LANGUAGES[i].0),
            Some("zh-Hans")
        );
        assert_eq!(match_language_query(""), None);
        assert_eq!(match_language_query("   "), None);
    }

    #[test]
    fn insert_naming_tag_handles_separators_cleanly() {
        let mut s = String::new();
        insert_naming_tag(&mut s, "[Show]");
        assert_eq!(s, "[Show]");
        insert_naming_tag(&mut s, "[S01E01]");
        assert_eq!(s, "[Show] [S01E01]");
        s.push(' ');
        insert_naming_tag(&mut s, "[Title]");
        assert_eq!(s, "[Show] [S01E01] [Title]");
        for prefix in ["[", "(", "{", "-"] {
            let mut d = prefix.to_owned();
            insert_naming_tag(&mut d, "[Quality]");
            assert_eq!(d, format!("{prefix}[Quality]"));
        }
    }

    #[test]
    fn setting_row_and_toggle_suppress_hover_when_popup_is_open() {
        let ctx = Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let app = App::new(
            &cc,
            Some(std::env::temp_dir().join(format!("ars-occlusion-{}", std::process::id()))),
        );
        let p = app.palette();
        let hover_fill = blend(p.text, p.bg, 0.04);
        let mut toggle_val = false;
        let run = |open_popup: bool, pointer: Pos2, val: &mut bool| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600., 300.))),
                    events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                },
                |ctx| {
                    if open_popup {
                        egui::Popup::open_id(ctx, Id::new("occlusion_test_popup"));
                    } else {
                        egui::Popup::close_id(ctx, Id::new("occlusion_test_popup"));
                    }
                    egui::CentralPanel::default().show(ctx, |ui| {
                        setting_row_with_info(ui, "Default season number", p, |ui| {
                            let _ = ui.label("1");
                        });
                        toggle(ui, "Compact mode", val, p);
                        let (anchor, _) =
                            ui.allocate_exact_size(Vec2::new(10., 10.), Sense::hover());
                        egui::Popup::new(
                            Id::new("occlusion_test_popup"),
                            ctx.clone(),
                            anchor,
                            ui.layer_id(),
                        )
                        .show(|ui| {
                            ui.label("popup");
                        });
                    });
                },
            )
        };
        let has_hover_fill = |output: &egui::FullOutput| {
            output.shapes.iter().any(|cs| match &cs.shape {
                egui::Shape::Path(path) => path.fill == hover_fill,
                egui::Shape::Mesh(m) => m.vertices.iter().any(|v| v.color == hover_fill),
                egui::Shape::Rect(r) => r.fill == hover_fill,
                _ => false,
            })
        };
        for (name, pos) in [
            ("setting_row", Pos2::new(100., 22.)),
            ("toggle", Pos2::new(100., 62.)),
        ] {
            let closed = run(false, pos, &mut toggle_val);
            assert!(
                has_hover_fill(&closed),
                "closed popup must allow hover fill on {name}"
            );
            let open = run(true, pos, &mut toggle_val);
            assert!(
                !has_hover_fill(&open),
                "open popup must suppress underlying hover fill on {name}"
            );
        }
    }
}

fn container_filters(
    ui: &mut Ui,
    settings: &mut Settings,
    anchor: &mut Option<(usize, bool)>,
    p: Palette,
) {
    if settings.home_filter_options.is_empty() {
        ui.label(RichText::new(tr(ui.ctx(), "No file types enabled")).color(p.muted));
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6., 4.);
        for (index, (extension, label)) in engine::VIDEO_CONTAINERS.iter().enumerate() {
            if !settings.container_visible(extension) {
                continue;
            }
            if container_choice(ui, label, settings.container_selected(extension), p).clicked() {
                select_container(settings, anchor, index, ui.input(|i| i.modifiers.shift));
            }
        }
    });
}
fn container_options(ui: &mut Ui, settings: &mut Settings, p: Palette) {
    let all = settings.home_filter_options.len() == engine::VIDEO_CONTAINERS.len();
    let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.), Sense::hover());
    ui.painter().text(
        Pos2::new(row.left(), row.center().y),
        Align2::LEFT_CENTER,
        tr(ui.ctx(), "File types shown on Home"),
        FontId::proportional(13.),
        p.text,
    );
    let mut right = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(row)
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    let label = tr(right.ctx(), if all { "Unselect all" } else { "Select all" });
    if underlined_action_link(&mut right, label, p).clicked() {
        settings.home_filter_options = if all {
            Vec::new()
        } else {
            engine::VIDEO_CONTAINERS
                .iter()
                .map(|(ext, _)| (*ext).to_owned())
                .collect()
        };
        settings
            .filter_extensions
            .retain(|ext| settings.home_filter_options.contains(ext));
    }
    ui.add_space(4.);
    ui.push_id("home_filter_visibility", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6., 4.);
            for (extension, label) in engine::VIDEO_CONTAINERS {
                if container_choice(ui, label, settings.container_visible(extension), p).clicked() {
                    settings.toggle_container_visibility(extension);
                }
            }
        });
    });
}

/// The last folders of a path that is wider than its field, or `None` when all of it fits.
fn path_tail(painter: &egui::Painter, path: &str, font: &FontId, max_w: f32) -> Option<String> {
    let fits = |text: &str| {
        let text = painter.layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE);
        text.size().x <= max_w
    };
    if path.is_empty() || fits(path) {
        return None;
    }
    let mut starts = path.match_indices(['\\', '/']).map(|(at, _)| at);
    let folder = starts.find_map(|at| {
        let tail = format!("…{}", &path[at..]);
        (tail.len() > 4 && fits(&tail)).then_some(tail)
    });
    folder.or_else(|| {
        let mut chars = path.char_indices().map(|(at, _)| at);
        chars.find_map(|at| {
            let tail = format!("…{}", &path[at..]);
            fits(&tail).then_some(tail)
        })
    })
}
fn container_choice(ui: &mut Ui, label: &str, selected: bool, p: Palette) -> Response {
    let text_width = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(13.), p.text)
        .size()
        .x;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(text_width + 24., 30.), Sense::click());
    let t = if selected { 1. } else { 0. };
    let r = rect.shrink2(Vec2::new(1., 2.));
    let fill = blend(p.accent_fill, p.input, t);
    let border_off = if response.hovered() {
        p.muted.gamma_multiply(0.5)
    } else {
        p.line.gamma_multiply(0.5)
    };
    let border = blend(p.accent_ink, border_off, t);
    squircle::paint_squircle(ui.painter(), r, 10.0, fill, Stroke::new(1.0_f32, border));
    ui.painter().text(
        r.left_center() + Vec2::new(10., 0.),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.),
        blend(p.accent_ink, p.text, t),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    response
}

fn card(ui: &mut Ui, _p: Palette, f: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        ui.set_width(ui.available_width());
        f(ui);
    });
    ui.add_space(if is_compact_ui(ui.ctx()) { 20. } else { 34. });
}
fn row_divider(ui: &mut Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.), Sense::hover());
    let y = rect.center().y.round() + 0.5;
    ui.painter().line_segment(
        [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
        Stroke::new(1.0_f32, p.line.gamma_multiply(0.36)),
    );
}
fn setting_row_with_info(
    ui: &mut Ui,
    label: &str,
    p: Palette,
    right: impl FnOnce(&mut Ui),
) -> bool {
    setting_row_inner(ui, label, true, p, right)
}
fn setting_row_inner(
    ui: &mut Ui,
    label: &str,
    show_info: bool,
    p: Palette,
    right: impl FnOnce(&mut Ui),
) -> bool {
    let info_reserve = if show_info { 24. } else { 0. };
    let max_label_w = (ui.available_width() - 165. - info_reserve).max(80.);
    let galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        label,
        FontId::proportional(13.),
        p.text,
        max_label_w,
    );
    let label_size = galley.size();
    let min_h = if is_compact_ui(ui.ctx()) {
        28_f32
    } else {
        36_f32
    };
    let row_h = min_h.max(label_size.y + 10.);
    let (row, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::hover());
    if row_hovered(ui, row, &resp) {
        squircle::paint_squircle_filled(
            ui.painter(),
            row.expand2(Vec2::new(6., 0.)),
            8.0,
            blend(p.text, p.bg, 0.04),
        );
    }
    ui.painter().galley(
        Pos2::new(row.left(), row.center().y - label_size.y * 0.5),
        galley,
        p.text,
    );
    let info_clicked = if show_info {
        let info_rect = Rect::from_center_size(
            Pos2::new(row.left() + label_size.x + 15., row.center().y),
            Vec2::splat(18.),
        );
        let info_resp = ui.interact(
            info_rect,
            Id::new(("faq_info_setting", label)),
            Sense::click(),
        );
        let hovered = !egui::Popup::is_any_open(ui.ctx()) && info_resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        icons::info_circle(
            ui.painter(),
            info_rect.center(),
            6.0,
            if hovered { p.accent_ink } else { p.muted },
        );
        info_resp
            .on_hover_text(tr(ui.ctx(), "Learn what this does"))
            .clicked()
    } else {
        false
    };
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(row)
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    right(&mut child);
    info_clicked
}
fn toggle(ui: &mut Ui, label: &str, value: &mut bool, p: Palette) {
    let _ = toggle_inner(ui, label, value, false, p);
}
fn paint_switch(ui: &Ui, track: Rect, id: Id, on: bool, p: Palette) {
    let t = ui.ctx().animate_bool_with_time(id, on, 0.12);
    let off_track = if p.bg.r() < 128 {
        Color32::from_gray(76)
    } else {
        Color32::from_rgb(0xC2, 0xB7, 0xA4)
    };
    let knob_off = if p.bg.r() < 128 {
        p.text
    } else {
        Color32::from_rgb(0xFC, 0xFA, 0xF5)
    };
    ui.painter()
        .rect_filled(track, 11, blend(p.accent_control, off_track, t));
    ui.painter().circle_filled(
        Pos2::new(
            egui::lerp((track.left() + 11.)..=(track.right() - 11.), t),
            track.center().y,
        ),
        7.8,
        blend(p.on_control, knob_off, t),
    );
}
fn toggle_with_caption(ui: &mut Ui, label: &str, caption: &str, value: &mut bool, p: Palette) {
    let max_w = (ui.available_width() - 48.).max(80.);
    let title_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        label,
        FontId::proportional(13.),
        p.text,
        max_w,
    );
    let title_h = title_galley.size().y;
    let cap_color = if *value {
        p.muted
    } else {
        p.muted.gamma_multiply(0.85)
    };
    let cap_galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        caption,
        FontId::proportional(11.5),
        cap_color,
        max_w,
    );
    let cap_h = cap_galley.size().y;
    let gap = 1.0_f32;
    let text_h = title_h + gap + cap_h;
    let total_h = (text_h + 8.0).max(38.0);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), total_h), Sense::click());
    let popup_open = egui::Popup::is_any_open(ui.ctx());
    if !popup_open && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        squircle::paint_squircle_filled(
            ui.painter(),
            rect.expand2(Vec2::new(6., 0.)),
            8.0,
            blend(p.text, p.bg, 0.04),
        );
    }
    if !popup_open && response.clicked() {
        *value = !*value;
    }
    let title_y = rect.top() + (rect.height() - text_h) * 0.5;
    ui.painter()
        .galley(Pos2::new(rect.left(), title_y), title_galley, p.text);
    ui.painter().galley(
        Pos2::new(rect.left(), title_y + title_h + gap),
        cap_galley,
        cap_color,
    );
    let track = Rect::from_center_size(
        Pos2::new(rect.right() - 19., rect.center().y),
        Vec2::new(38., 22.),
    );
    paint_switch(ui, track, response.id, *value, p);
}
fn toggle_with_info(ui: &mut Ui, label: &str, value: &mut bool, p: Palette) -> bool {
    toggle_inner(ui, label, value, true, p)
}
fn toggle_inner(ui: &mut Ui, label: &str, value: &mut bool, show_info: bool, p: Palette) -> bool {
    let info_reserve = if show_info { 24. } else { 0. };
    let galley = crate::i18n::tr_wrapped(
        ui.painter(),
        ui.ctx(),
        label,
        FontId::proportional(13.),
        p.text,
        (ui.available_width() - 56. - info_reserve).max(80.),
    );
    let label_size = galley.size();
    let min_h = if is_compact_ui(ui.ctx()) {
        28_f32
    } else {
        36_f32
    };
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), min_h.max(label_size.y + 10.)),
        Sense::click(),
    );
    let popup_open = egui::Popup::is_any_open(ui.ctx());
    let info_clicked = if show_info {
        let info_rect = Rect::from_center_size(
            Pos2::new(rect.left() + label_size.x + 15., rect.center().y),
            Vec2::splat(18.),
        );
        let info_resp = ui.interact(
            info_rect,
            Id::new(("faq_info_toggle", label)),
            Sense::click(),
        );
        let hovered = !popup_open && info_resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !popup_open && (response.hovered() || hovered) {
            squircle::paint_squircle_filled(
                ui.painter(),
                rect.expand2(Vec2::new(6., 0.)),
                8.0,
                blend(p.text, p.bg, 0.04),
            );
        }
        ui.painter().galley(
            Pos2::new(rect.left(), rect.center().y - label_size.y / 2.),
            galley,
            p.text,
        );
        icons::info_circle(
            ui.painter(),
            info_rect.center(),
            6.0,
            if hovered { p.accent_ink } else { p.muted },
        );
        info_resp
            .on_hover_text(tr(ui.ctx(), "Learn what this does"))
            .clicked()
    } else {
        if !popup_open && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            squircle::paint_squircle_filled(
                ui.painter(),
                rect.expand2(Vec2::new(6., 0.)),
                8.0,
                blend(p.text, p.bg, 0.04),
            );
        }
        ui.painter().galley(
            Pos2::new(rect.left(), rect.center().y - label_size.y / 2.),
            galley,
            p.text,
        );
        false
    };
    if !popup_open && !info_clicked && response.clicked() {
        *value = !*value
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *value, 0.12);
    let track = Rect::from_center_size(
        Pos2::new(rect.right() - 19., rect.center().y),
        Vec2::new(38., 22.),
    );
    let off_track = if p.bg.r() < 128 {
        Color32::from_gray(76)
    } else {
        Color32::from_rgb(0xC2, 0xB7, 0xA4)
    };
    let knob_off = if p.bg.r() < 128 {
        p.text
    } else {
        Color32::from_rgb(0xFC, 0xFA, 0xF5)
    };
    // True circular semicircular pill ends for toggle switches.
    ui.painter()
        .rect_filled(track, 11, blend(p.accent_control, off_track, t));
    ui.painter().circle_filled(
        Pos2::new(
            egui::lerp((track.left() + 11.)..=(track.right() - 11.), t),
            track.center().y,
        ),
        7.8,
        blend(p.on_control, knob_off, t),
    );
    info_clicked
}

#[derive(Clone, Copy)]
struct FileColumns {
    widths: [f32; 3],
    status: bool,
    minimum_name: f32,
}
impl FileColumns {
    fn new(width: f32, ratio: f32, status_width: f32) -> Self {
        let available = (width - 52.).max(0.);
        let status = width >= 700.;
        let minimum_name = (available * 0.25).min(120.);
        let status_width = if status {
            status_width.clamp(
                90_f32.min(available - 2. * minimum_name),
                (available - 2. * minimum_name).max(0.),
            )
        } else {
            0.
        };
        let names = (available - status_width).max(0.);
        let original = (names * ratio).clamp(minimum_name, names - minimum_name);
        Self {
            widths: [original, names - original, status_width],
            status,
            minimum_name,
        }
    }
    fn offsets(self) -> [f32; 4] {
        [
            42.,
            42. + self.widths[0],
            42. + self.widths[0] + self.widths[1],
            42. + self.widths.iter().sum::<f32>(),
        ]
    }
}
fn paint_left_font(ui: &Ui, rect: Rect, text: &str, color: Color32, font: FontId) {
    let text = tr(ui.ctx(), text);
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .text(rect.left_center(), Align2::LEFT_CENTER, text, font, color);
}
fn format_index(ui: &mut Ui, movie: bool, draft: &mut String, p: Palette) {
    let state_id = Id::new(if movie {
        "movie_index_open"
    } else {
        "episode_index_open"
    });
    let mut open = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(state_id))
        .unwrap_or(false);
    let label = tr(ui.ctx(), "Naming tags");
    let font = FontId::new(
        13.,
        egui::FontFamily::Name(crate::i18n::FAMILY_SEMIBOLD.into()),
    );
    let galley = ui.painter().layout_no_wrap(label.into(), font, p.text);
    let (row, resp) =
        ui.allocate_exact_size(Vec2::new(14. + galley.size().x + 8., 24.), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        open = !open;
        ui.ctx().data_mut(|d| d.insert_temp(state_id, open));
    }
    let ink = if resp.hovered() { p.accent_ink } else { p.text };
    let cx = row.left() + 4.5;
    let cy = row.center().y;
    let tri = if open {
        vec![
            Pos2::new(cx - 4.0, cy - 2.2),
            Pos2::new(cx + 4.0, cy - 2.2),
            Pos2::new(cx, cy + 2.8),
        ]
    } else {
        vec![
            Pos2::new(cx - 2.2, cy - 4.0),
            Pos2::new(cx + 2.8, cy),
            Pos2::new(cx - 2.2, cy + 4.0),
        ]
    };
    ui.painter()
        .add(egui::Shape::convex_polygon(tri, ink, Stroke::NONE));
    ui.painter().galley_with_override_text_color(
        Pos2::new(row.left() + 14., row.center().y - galley.size().y * 0.5),
        galley,
        ink,
    );
    if open {
        ui.label(
            RichText::new(tr(ui.ctx(), "Click a tag to add it"))
                .size(11.5)
                .color(p.muted),
        );
        ui.add_space(2.);
        ui.push_id(
            if movie {
                "movie_index_grid"
            } else {
                "episode_index_grid"
            },
            |ui| {
                let builtin = if movie {
                    crate::naming::MOVIE_TAGS
                } else {
                    crate::naming::EPISODE_TAGS
                };
                egui::Grid::new("index")
                    .num_columns(2)
                    .spacing([14., 6.])
                    .show(ui, |ui| {
                        let mono = FontId::monospace(12.);
                        for (tag, meaning) in builtin {
                            let tag_galley = ui.painter().layout_no_wrap(
                                (*tag).to_owned(),
                                mono.clone(),
                                p.text,
                            );
                            let chip_size =
                                Vec2::new(tag_galley.size().x + 14., tag_galley.size().y + 6.);
                            let (chip_rect, chip_resp) =
                                ui.allocate_exact_size(chip_size, Sense::click());
                            let hovered = chip_resp.hovered();
                            if hovered {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            squircle::paint_squircle(
                                ui.painter(),
                                chip_rect,
                                7.0,
                                if hovered { p.accent_fill } else { p.button },
                                Stroke::new(1.0_f32, if hovered { p.accent_ink } else { p.line }),
                            );
                            ui.painter().galley_with_override_text_color(
                                chip_rect.center() - tag_galley.size() * 0.5,
                                tag_galley,
                                if hovered { p.accent_ink } else { p.text },
                            );
                            if chip_resp.clicked() {
                                insert_naming_tag(draft, tag);
                            }
                            ui.label(
                                RichText::new(tr(ui.ctx(), meaning))
                                    .size(12.5)
                                    .color(p.muted),
                            );
                            ui.end_row();
                        }
                    });
            },
        );
    }
}
