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
    c.shoot("settings");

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
