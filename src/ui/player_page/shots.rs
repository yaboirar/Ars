//! Pictures of the page for looking at, drawn without a window:
//! `ARS_SHOTS=<folder> cargo test player_shots -- --ignored`
use super::tests::Stage;
use super::*;
use egui::Key;
use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};

struct Camera {
    stage: Stage,
    screen: EguiSoftwareRender,
    folder: PathBuf,
    scale: f32,
}

impl Camera {
    fn run(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        let output = self.stage.frame(events);
        self.screen.render(
            &mut BufferMutRef::new(&mut [[0; 4]; 4], 2, 2),
            &[],
            &output.textures_delta,
            output.pixels_per_point,
        );
        output
    }

    fn wait(&mut self) {
        for _ in 0..400 {
            let _ = self.run(vec![]);
            if self.stage.app.player.jobs.running == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            let _ = self.run(vec![]);
        }
    }

    fn play(&mut self, names: &[&str]) {
        let files = self.stage.files(names);
        self.stage.app.play_files(files, &self.stage.ctx.clone());
        self.wait();
        self.stage.app.player.note = None;
        self.decorate();
    }

    /// Pictures from `ARS_SHOTS_PICTURES` (01.png to 16.png), so it looks like a real video.
    fn decorate(&mut self) {
        let Some(folder) = std::env::var_os("ARS_SHOTS_PICTURES").map(PathBuf::from) else {
            return;
        };
        let read = |n: usize| {
            let path = folder.join(format!("{n:02}.png"));
            image::open(path).unwrap().to_rgba8()
        };
        let ctx = self.stage.ctx.clone();
        let texture = |n: usize| {
            let small = image::imageops::thumbnail(&read(n), 160, 90);
            let pixels = egui::ColorImage::from_rgba_unmultiplied([160, 90], small.as_raw());
            ctx.load_texture(format!("shot:{n}"), pixels, egui::TextureOptions::LINEAR)
        };
        let textures: Vec<_> = (1..=16).map(texture).collect();
        let app = &mut self.stage.app;
        let paths: Vec<PathBuf> = {
            let saved = app
                .player
                .memory
                .saved
                .recent
                .iter()
                .map(|r| r.path.clone());
            let list = app.player.list.items().iter().map(|i| i.path.clone());
            saved.chain(list).collect()
        };
        for path in paths {
            // The same picture for the same file, wherever it is listed.
            let sum: usize = path.to_string_lossy().bytes().map(usize::from).sum();
            let picture = textures[sum % 16].clone();
            app.media.thumbs.insert(path, ThumbState::Ready(picture));
        }
        let Some(session) = &mut app.player.session else {
            return;
        };
        if session.info.as_ref().is_some_and(|i| i.video.is_some()) {
            let big = read(11);
            let (width, height) = big.dimensions();
            let mut pixels = big.into_raw();
            pixels.chunks_mut(4).for_each(|p| p.swap(0, 2));
            session.frame = Some(VideoFrame {
                id: 77,
                width,
                height,
                pixels: Arc::new(pixels),
                gpu: None,
            });
        }
    }

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            let _ = self.run(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn point(&mut self, pos: Pos2) {
        let _ = self.run(vec![egui::Event::PointerMoved(pos)]);
        let _ = self.run(vec![]);
    }

    fn click(&mut self, id: &str, button: egui::PointerButton) {
        self.wait();
        let pos = self.stage.ctx.read_response(Id::new(id)).unwrap().rect;
        for pressed in [true, false] {
            let _ = self.run(vec![
                egui::Event::PointerMoved(pos.center()),
                egui::Event::PointerButton {
                    pos: pos.center(),
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        self.wait();
    }

    fn close_menus(&mut self) {
        egui::Popup::close_all(&self.stage.ctx);
        self.point(Pos2::new(300., 200.));
        self.stage.app.player.note = None;
    }

    fn shoot(&mut self, name: &str) {
        // `ARS_SHOTS_ONLY=playing,list` draws only those.
        let only = std::env::var("ARS_SHOTS_ONLY").unwrap_or_default();
        if !only.is_empty() && only.split(',').all(|wanted| wanted != name) {
            return;
        }
        for _ in 0..3 {
            let _ = self.run(vec![]);
        }
        let output = self.run(vec![]);
        let ppp = output.pixels_per_point;
        let size = self.stage.size * ppp;
        let (w, h) = (size.x.round() as usize, size.y.round() as usize);
        let mut pixels = vec![[90_u8, 40, 90, 255]; w * h];
        let shapes = self.stage.ctx.tessellate(output.shapes, ppp);
        let mut buffer = BufferMutRef::new(&mut pixels, w, h);
        self.screen
            .render(&mut buffer, &shapes, &output.textures_delta, ppp);
        let rgb: Vec<u8> = pixels.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        let path = self.folder.join(format!("{name}.png"));
        image::save_buffer(
            path,
            &rgb,
            w as u32,
            h as u32,
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    }

    fn language(&mut self, code: &str) {
        self.stage.app.settings.language = code.into();
        self.stage.app.last_applied_settings = self.stage.app.settings.clone();
        i18n::configure(&self.stage.ctx, code);
        self.wait();
    }

    fn dark(&mut self, dark: bool) {
        self.stage.app.settings.dark_mode = dark;
        self.stage.app.theme(&self.stage.ctx.clone());
    }

    fn resize(&mut self, w: f32, h: f32) {
        self.stage.size = Vec2::new(w, h) / self.scale;
        self.wait();
    }
}

#[test]
#[ignore = "draws pictures for looking at"]
fn player_shots() {
    let Some(folder) = std::env::var_os("ARS_SHOTS").map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    let wanted = std::env::var("ARS_SHOTS_ONLY").unwrap_or_default();
    let mut c = Camera {
        stage: Stage::start("shots"),
        screen: EguiSoftwareRender::new(ColorFieldOrder::Bgra).with_caching(false),
        folder,
        scale: 1.0,
    };
    let secondary = egui::PointerButton::Secondary;
    let primary = egui::PointerButton::Primary;
    let season = [
        "[SubsPlease] Frieren - 01 (1080p) [F02B9CEE].mkv",
        "[SubsPlease] Frieren - 02 (1080p) [A2B9CEE1].mkv",
        "[SubsPlease] Frieren - 03 (1080p) [B7419CEE].mkv",
        "[SubsPlease] Frieren - 04 (1080p) [0DD19CEE].mkv",
        "葬送のフリーレン 第05話.mkv",
        "[SubsPlease] Frieren - 06 (1080p) [77419CEE].mkv",
        "[SubsPlease] Frieren - 07 (1080p) [D1A19CEE].mkv",
    ];
    // The bar of the tools, which has a button for the player, on common kinds of screens.
    c.stage.app.home_tool = HomeTool::Rename;
    for scale in [1.0, 1.25, 1.5, 2.0] {
        c.scale = scale;
        c.stage.scale = scale;
        for (dark, look) in [(true, "dark"), (false, "light")] {
            c.dark(dark);
            c.resize(1080. * scale, 608. * scale);
            c.shoot(&format!("bar_{look}_{:.0}", scale * 100.));
        }
    }
    (c.scale, c.stage.scale) = (1.0, 1.0);
    c.dark(true);
    c.stage.app.home_tool = HomeTool::Player;
    c.stage.app.is_player = true;
    c.resize(1080., 608.);
    c.shoot("empty_new");
    let videos = c.stage.files(&season);
    for (i, video) in videos.iter().enumerate().rev() {
        let at = [2530., 0., 312., 0., 1340., 0., 0.][i];
        let memory = &mut c.stage.app.player.memory.saved;
        memory.note(video, at, Some(4100.));
    }
    c.decorate();
    c.shoot("empty");
    c.point(Pos2::new(600., 560.));
    c.shoot("empty_hover");
    c.dark(false);
    c.shoot("empty_light");
    c.dark(true);
    c.resize(480., 360.);
    c.shoot("empty_min");
    c.resize(1080., 608.);

    c.play(&season);
    c.stage.engine().at = 2712.0;
    c.key(Key::V);
    c.point(Pos2::new(600., 300.));
    c.shoot("playing_note");
    c.stage.app.player.note = None;
    c.shoot("playing");
    c.dark(false);
    c.shoot("playing_light");
    c.dark(true);
    let seek = c.stage.rect("player_seek");
    c.point(Pos2::new(
        seek.left() + seek.width() * 0.62,
        seek.center().y,
    ));
    c.shoot("seek_hover");
    c.key(Key::Space);
    c.stage.app.player.note = None;
    c.click("player_more", primary);
    c.shoot("menu");
    for (page, name) in [
        (MenuPage::Picture, "menu_picture"),
        (MenuPage::Chapters, "menu_chapters"),
        (MenuPage::Tools, "menu_tools"),
        (MenuPage::Shortcuts, "menu_shortcuts"),
    ] {
        c.stage.app.player.menu = page;
        c.shoot(name);
    }
    c.close_menus();
    c.click("player_volume", primary);
    c.shoot("volume");
    c.close_menus();
    c.click("player_tracks", primary);
    c.shoot("tracks");
    c.close_menus();
    let ctx = c.stage.ctx.clone();
    c.stage.app.player_act(Act::Speed(1.5), &ctx);
    c.click("player_speed", primary);
    c.shoot("speed");
    c.close_menus();
    c.stage.app.player_act(Act::Speed(1.0), &ctx);
    c.click("player_picture", secondary);
    c.shoot("context");
    c.close_menus();
    c.click("player_list", primary);
    c.point(Pos2::new(950., 210.));
    c.wait();
    c.shoot("list");
    c.dark(false);
    c.shoot("list_light");
    c.click("player_tracks", primary);
    c.shoot("tracks_light");
    c.close_menus();
    c.dark(true);

    c.key(Key::F);
    c.resize(1920., 1080.);
    c.point(Pos2::new(700., 500.));
    c.shoot("full_list");
    c.click("player_list", primary);
    c.shoot("full");
    c.stage.app.player.audio_tab = true;
    c.click("player_tracks", primary);
    c.shoot("full_tracks");
    c.stage.app.player.audio_tab = false;
    c.close_menus();
    c.stage.time += 5.;
    c.key(Key::Space);
    c.point(Pos2::new(701., 500.));
    c.stage.time += 5.;
    c.stage.app.player.note = None;
    let _ = c.run(vec![]);
    c.stage.time += 1.;
    c.shoot("full_hidden");
    c.key(Key::Space);
    c.key(Key::F);

    c.resize(480., 360.);
    c.language("de");
    c.point(Pos2::new(300., 200.));
    c.shoot("min_de");
    c.click("player_more", primary);
    c.shoot("min_de_menu");
    c.close_menus();
    c.click("player_more", primary);
    c.stage.app.player.menu = MenuPage::Tracks;
    c.shoot("min_de_tracks");
    c.close_menus();
    c.stage.app.player.list_open = true;
    c.shoot("min_de_list");
    c.stage.app.player.list_open = false;
    c.resize(1080., 608.);
    c.language("ar");
    c.shoot("arabic");
    c.click("player_more", primary);
    c.shoot("arabic_menu");
    c.close_menus();
    c.language("en-US");
    c.stage.engine().at = 7200.0;
    c.shoot("ended");
    c.play(&["broken.mkv", "b.mkv"]);
    c.shoot("failed");
    c.play(&["01 music.mp3", "02 music.mp3"]);
    c.shoot("music");
    if wanted.contains("2x") {
        c.scale = 2.0;
        c.stage.scale = 2.0;
        c.play(&season);
        c.stage.engine().at = 2712.0;
        c.resize(1600., 1000.);
        c.shoot("playing_2x");
    }
}

/// The pictures of the README, with landscapes from `ARS_LANDSCAPES` (01.png to 08.png):
/// `ARS_SHOTS=<folder> cargo test readme_shots -- --ignored`
#[test]
#[ignore = "draws the pictures of the README"]
fn readme_shots() {
    let path = |name| std::env::var_os(name).map(PathBuf::from);
    let (Some(folder), Some(pictures)) = (path("ARS_SHOTS"), path("ARS_LANDSCAPES")) else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    let read = |n: usize| {
        let picture = image::open(pictures.join(format!("{n:02}.png")));
        picture.unwrap().to_rgba8()
    };
    let mut c = Camera {
        stage: Stage::start("readme"),
        screen: EguiSoftwareRender::new(ColorFieldOrder::Bgra).with_caching(false),
        folder,
        scale: 1.0,
    };
    let ctx = c.stage.ctx.clone();
    let names: Vec<String> = (1..=12)
        .map(|n| format!("[SubsPlease] Sousou no Frieren - {n:02} (1080p) [A1B2C3D4].mkv"))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let videos = std::env::temp_dir().join(format!("ars-readme-{}", std::process::id()));
    let season = videos.join("Frieren").join("Season 01");
    std::fs::create_dir_all(&season).unwrap();
    for name in &names {
        std::fs::write(season.join(name), b"x").unwrap();
    }
    c.resize(1080., 740.);
    let app = &mut c.stage.app;
    app.home_tool = HomeTool::Rename;
    app.page = crate::Page::Home;
    app.series = "Frieren".into();
    // The pictures come from here.
    let ffmpeg = app.media.ffmpeg_paths.take();
    app.open(season, false, &ctx);
    for _ in 0..400 {
        let _ = c.run(vec![]);
        if !c.stage.app.busy && c.stage.app.rows.len() == names.len() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let app = &mut c.stage.app;
    assert_eq!(app.rows.len(), names.len());
    app.folder = r"D:\Videos\Frieren\Season 01".into();
    for (n, row) in app.rows.iter().enumerate() {
        let small = image::imageops::thumbnail(&read([2, 1, 4, 3, 6, 5, 7, 8][n % 8]), 160, 90);
        let pixels = egui::ColorImage::from_rgba_unmultiplied([160, 90], small.as_raw());
        let texture = ctx.load_texture(format!("shot:{n}"), pixels, egui::TextureOptions::LINEAR);
        let thumb = ThumbState::Ready(texture);
        app.media.thumbs.insert(row.source.clone(), thumb);
    }
    c.shoot("home");
    c.dark(false);
    c.shoot("light");
    c.dark(true);
    c.stage.app.page = crate::Page::Configuration;
    c.shoot("naming-rules");
    c.stage.app.page = crate::Page::Settings;
    #[cfg(windows)]
    {
        let ep = &mut c.stage.app.editor_plugins;
        ep.scanned = true;
        ep.plugin_source = Some(PathBuf::from(r"C:\Program Files\Ars\plugins\Ars.aex"));
        ep.premiere_sources = crate::editor_plugins::PremierePluginBinaries {
            importer_exporter: Some(PathBuf::from(
                r"C:\Program Files\Ars\plugins\ArsPremiere.prm",
            )),
            effects: Some(PathBuf::from(
                r"C:\Program Files\Ars\plugins\ArsPremiereEffects.aex",
            )),
        };
        ep.effectcraft_source = Some(PathBuf::from(r"C:\Program Files\Ars\Ars.exe"));
        ep.ae_installs = vec![crate::editor_plugins::AeInstallation {
            label: "Adobe After Effects 2024".into(),
            plugin_dir: PathBuf::from(
                r"C:\Program Files\Adobe\Adobe After Effects 2024\Support Files\Plug-ins",
            ),
            installed: true,
            installed_bytes: Some(4_128_256),
            installed_outdated: false,
        }];
        ep.premiere_installs = vec![crate::editor_plugins::PremiereInstallation {
            label: "Premiere Pro & Media Encoder".into(),
            plugin_dir: PathBuf::from(r"C:\Program Files\Adobe\Common\Plug-ins\7.0\MediaCore"),
            installed: true,
            prm_installed: true,
            effects_installed: true,
            installed_outdated: false,
        }];
        ep.effectcraft_installs = vec![crate::editor_plugins::EffectCraftInstallation {
            label: "EffectCraft".into(),
            helpers_dir: PathBuf::from(r"%APPDATA%\EffectCraft\helpers"),
            detected: true,
            installed: true,
            installed_bytes: Some(16_889_856),
            installed_outdated: false,
        }];
    }
    c.resize(1080., 840.);
    c.shoot("settings");
    c.resize(1080., 740.);

    // 0.0.3 Compress screenshot
    {
        use crate::media::compress::{
            CompressPreset, EncodeAccel, EncoderCaps, VideoCodec, VideoEncoder,
            plan_compress_with_options,
        };
        use crate::media::{MediaProbe, StreamInfo, StreamKind};
        use crate::ui::media_views::{CompressItem, PreviewFramesState};

        let app = &mut c.stage.app;
        app.page = crate::Page::Home;
        app.home_tool = HomeTool::Compress;
        app.media.ffmpeg_checked = true;
        app.media.ffmpeg_downloading = false;
        app.media.ffmpeg_status.clear();
        app.media.ffmpeg_error = None;
        app.media.ffmpeg_paths = Some(crate::media::install::FfmpegPaths {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        });
        app.media.encoder_caps = Some(EncoderCaps {
            libx264: true,
            libx265: true,
            libsvtav1: true,
            h264_nvenc: true,
            hevc_nvenc: true,
            av1_nvenc: true,
            hw_h264: Some(VideoEncoder::H264Nvenc),
            hw_h265: Some(VideoEncoder::HevcNvenc),
            hw_av1: Some(VideoEncoder::Av1Nvenc),
            cuda_scale: true,
            aac: true,
            libopus: true,
            ..Default::default()
        });
        app.media.compress_preset = CompressPreset::Medium;
        app.media.compress_codec = VideoCodec::H265;
        app.media.compress_accel = EncodeAccel::Gpu;
        app.media.compress_items.clear();
        for n in 1..=4usize {
            let p = PathBuf::from(format!(r"D:\Videos\Frieren\Frieren S01E{n:02}.mkv"));
            let probe = MediaProbe {
                path: p.clone(),
                format_name: "matroska,webm".into(),
                duration_secs: Some(1451.0),
                size_bytes: 1_450_000_000 - (n as u64 - 1) * 45_000_000,
                start_time_secs: Some(0.0),
                streams: vec![
                    StreamInfo {
                        index: 0,
                        kind: StreamKind::Video,
                        codec: "h264".into(),
                        language: None,
                        title: None,
                        width: Some(1920),
                        height: Some(1080),
                        channels: None,
                        fps: Some((24000, 1001)),
                        pix_fmt: Some("yuv420p".into()),
                        sample_rate: None,
                        bit_rate: Some(7_600_000),
                        is_attached_pic: false,
                        is_default: true,
                        is_forced: false,
                    },
                    StreamInfo {
                        index: 1,
                        kind: StreamKind::Audio,
                        codec: "aac".into(),
                        language: Some("jpn".into()),
                        title: None,
                        width: None,
                        height: None,
                        channels: Some(2),
                        fps: None,
                        pix_fmt: None,
                        sample_rate: Some(48_000),
                        bit_rate: Some(192_000),
                        is_attached_pic: false,
                        is_default: true,
                        is_forced: false,
                    },
                ],
                mp4_faststart: None,
            };
            let plan = plan_compress_with_options(
                &probe,
                CompressPreset::Medium,
                None,
                false,
                None,
                VideoCodec::H265,
                EncodeAccel::Gpu,
                Some(362_000_000 - (n as u64 - 1) * 12_000_000),
            );
            let small = image::imageops::thumbnail(&read([2, 1, 4, 3][n - 1]), 160, 90);
            let pixels = egui::ColorImage::from_rgba_unmultiplied([160, 90], small.as_raw());
            let tex = ctx.load_texture(
                format!("shot:compress:{n}"),
                pixels,
                egui::TextureOptions::LINEAR,
            );
            app.media
                .thumbs
                .insert(p.clone(), ThumbState::Ready(tex.clone()));
            let mut frames = Vec::new();
            for fi in 0..5usize {
                let fimg = image::imageops::thumbnail(&read(((n + fi - 1) % 8) + 1), 320, 180);
                let ci = egui::ColorImage::from_rgba_unmultiplied([320, 180], fimg.as_raw());
                frames.push(ctx.load_texture(
                    format!("shot:cprev:{n}:{fi}"),
                    ci,
                    egui::TextureOptions::LINEAR,
                ));
            }
            app.media
                .previews
                .insert(p.clone(), PreviewFramesState::Ready { frames, active: 0 });
            app.media.compress_items.push(CompressItem {
                path: p,
                ticked: true,
                probe: Some(probe),
                probe_error: None,
                plan: Some(plan),
                progress: None,
                secs_left: None,
                status: String::new(),
                done: false,
                failed: false,
                output_path: None,
                output_size_bytes: None,
                original_trashed: false,
            });
        }
        app.media.compress_selected = Some(0);
    }
    c.resize(1080., 800.);
    c.shoot("compress");
    c.resize(1080., 740.);

    // 0.0.3 Crop screenshot
    {
        use crate::media::crop::{CropBox, CropMode};
        use crate::media::{MediaProbe, StreamInfo, StreamKind};
        use crate::ui::crop_page::CropItem;
        use crate::ui::media_views::PreviewFramesState;

        let app = &mut c.stage.app;
        app.page = crate::Page::Home;
        app.home_tool = HomeTool::Crop;
        app.media.crop.mode = CropMode::Exact;
        app.media.crop.items.clear();
        for n in 1..=3usize {
            let p = PathBuf::from(format!(r"D:\Videos\Cinema\Horizon Clip {n:02}.mkv"));
            let probe = MediaProbe {
                path: p.clone(),
                format_name: "matroska,webm".into(),
                duration_secs: Some(320.0 + n as f64 * 45.0),
                size_bytes: 580_000_000 - (n as u64 - 1) * 60_000_000,
                start_time_secs: Some(0.0),
                streams: vec![StreamInfo {
                    index: 0,
                    kind: StreamKind::Video,
                    codec: "hevc".into(),
                    language: None,
                    title: None,
                    width: Some(1920),
                    height: Some(1080),
                    channels: None,
                    fps: Some((24000, 1001)),
                    pix_fmt: Some("yuv420p".into()),
                    sample_rate: None,
                    bit_rate: Some(12_000_000),
                    is_attached_pic: false,
                    is_default: true,
                    is_forced: false,
                }],
                mp4_faststart: None,
            };
            let mut img = image::imageops::thumbnail(&read([1, 3, 5][n - 1]), 640, 360);
            let bar = 44u32;
            for y in 0..360u32 {
                if y < bar || y >= 360 - bar {
                    for x in 0..640u32 {
                        img.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
                    }
                }
            }
            let thumb_img = image::imageops::thumbnail(&img, 160, 90);
            let t_tex = ctx.load_texture(
                format!("shot:crop:t:{n}"),
                egui::ColorImage::from_rgba_unmultiplied([160, 90], thumb_img.as_raw()),
                egui::TextureOptions::LINEAR,
            );
            let mut frames = Vec::new();
            for fi in 0..5usize {
                let mut fimg = image::imageops::thumbnail(&read(((n + fi - 1) % 8) + 1), 640, 360);
                for y in 0..360u32 {
                    if y < bar || y >= 360 - bar {
                        for x in 0..640u32 {
                            fimg.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
                        }
                    }
                }
                let p_tex = ctx.load_texture(
                    format!("shot:crop:p:{n}:{fi}"),
                    egui::ColorImage::from_rgba_unmultiplied([640, 360], fimg.as_raw()),
                    egui::TextureOptions::LINEAR,
                );
                frames.push(p_tex);
            }
            app.media.thumbs.insert(p.clone(), ThumbState::Ready(t_tex));
            app.media
                .previews
                .insert(p.clone(), PreviewFramesState::Ready { frames, active: 0 });
            app.media.crop.items.push(CropItem {
                path: p,
                ticked: true,
                probe: Some(probe),
                display_dims: Some((1920, 1080)),
                probe_error: None,
                crop: Some(CropBox {
                    x: 0,
                    y: 132,
                    w: 1920,
                    h: 816,
                    src_w: 1920,
                    src_h: 1080,
                }),
                detecting: false,
                progress: None,
                status: "1920x816 (top 132, bottom 132)".into(),
                done: false,
                failed: false,
                output_path: None,
                original_trashed: false,
            });
        }
        app.media.crop.selected = Some(0);
    }
    c.shoot("crop");

    let _ = std::fs::remove_dir_all(&videos);

    c.stage.app.page = crate::Page::Home;
    c.stage.app.home_tool = HomeTool::Player;
    c.stage.app.is_player = true;
    c.stage.app.media.ffmpeg_paths = ffmpeg;
    // As high as a wide video and the bar of the window.
    c.resize(1080., 642.);
    c.play(&names);
    let engine = c.stage.engine();
    engine.at = 812.0;
    engine.set_subtitle(Some(0));
    engine.info.duration = Some(1451.0);
    let starts = [0.0, 131.0, 221.0, 760.0, 1330.0];
    engine
        .info
        .chapters
        .resize_with(starts.len(), Default::default);
    for (chapter, start) in engine.info.chapters.iter_mut().zip(starts) {
        chapter.start = start;
    }
    let info = engine.info.clone();
    c.stage.app.player.session.as_mut().unwrap().info = Some(Arc::new(info));
    let big = read(1);
    let (width, height) = big.dimensions();
    let mut pixels = big.into_raw();
    pixels.chunks_mut(4).for_each(|p| p.swap(0, 2));
    c.stage.app.player.session.as_mut().unwrap().frame = Some(VideoFrame {
        id: 77,
        width,
        height,
        pixels: Arc::new(pixels),
        gpu: None,
    });
    c.point(Pos2::new(600., 300.));
    c.shoot("player");
}
