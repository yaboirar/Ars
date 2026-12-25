//! A tour through the player in a real window, for looking at the pictures it takes:
//! `ARS_SMOKE_PLAYER=<video> ars --smoke-test <folder>`
use super::*;

#[derive(Default)]
pub(super) struct Tour {
    step: usize,
    since: Option<Instant>,
    asked: bool,
    file: Option<PathBuf>,
}

/// What each picture is called, and how long to wait before it is taken.
const STEPS: [(&str, u64); 11] = [
    ("empty", 400),
    ("playing", 2500),
    ("menu", 700),
    ("playlist", 700),
    ("fullscreen", 1500),
    ("fullscreen_hidden", 3500),
    ("window_again", 1500),
    ("light", 700),
    ("minimum_german", 1500),
    ("arabic", 1500),
    ("ended", 2500),
];

impl App {
    /// Returns true while the tour is on.
    pub(in super::super) fn smoke_player_tick(&mut self, ctx: &Context) -> bool {
        let Some(dir) = self.smoke.as_ref().map(|s| s.dir.clone()) else {
            return false;
        };
        if self.player.tour.file.is_none() {
            let Some(file) = std::env::var_os("ARS_SMOKE_PLAYER") else {
                return false;
            };
            self.player.tour.file = Some(file.into());
        }
        let shot = ctx.input(|i| {
            i.events.iter().rev().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(Arc::clone(image)),
                _ => None,
            })
        });
        let step = self.player.tour.step;
        if step != 5 {
            // Only one picture is about controls that went away.
            self.player.mouse_moved = ctx.input(|i| i.time);
        }
        if let Some(image) = shot {
            let bytes: Vec<u8> = image
                .pixels
                .iter()
                .flat_map(eframe::egui::Color32::to_array)
                .collect();
            let [w, h] = image.size.map(|v| v as u32);
            let path = dir.join(format!("player_{}.png", STEPS[step].0));
            let _ = image::save_buffer(path, &bytes, w, h, image::ColorType::Rgba8);
            self.player.tour.step += 1;
            self.player.tour.since = None;
            self.player.tour.asked = false;
        }
        let step = self.player.tour.step;
        let Some((_, wait)) = STEPS.get(step) else {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return true;
        };
        let since = self.player.tour.since.unwrap_or_else(|| {
            self.smoke_player_step(step, ctx);
            Instant::now()
        });
        self.player.tour.since = Some(since);
        if since.elapsed() >= Duration::from_millis(*wait) && !self.player.tour.asked {
            self.player.tour.asked = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        }
        ctx.request_repaint_after(Duration::from_millis(50));
        true
    }

    fn smoke_player_step(&mut self, step: usize, ctx: &Context) {
        let speak = |app: &mut Self, code: &str| {
            app.settings.language = code.into();
            app.last_applied_settings = app.settings.clone();
            i18n::configure(ctx, code);
        };
        let size = |w: f32, h: f32| {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(w, h)));
        };
        match step {
            0 => {
                self.settings.dark_mode = true;
                self.theme(ctx);
                speak(self, "en-US");
                self.home_tool = HomeTool::Player;
                self.navigate(Page::Home, ctx);
            }
            1 => {
                let file = self.player.tour.file.clone();
                self.play_files(file.into_iter().collect(), ctx);
            }
            2 => {
                self.player_act(Act::Toggle, ctx);
                egui::Popup::open_id(ctx, menus::popup_id("player_more"));
            }
            3 => {
                egui::Popup::close_all(ctx);
                self.player.list_open = true;
                self.player_act(Act::Toggle, ctx);
            }
            4 => {
                self.player.list_open = false;
                // That would jump onto the screen.
                if std::env::var_os("ARS_SMOKE_AWAY").is_none() {
                    self.player_act(Act::Fullscreen, ctx);
                }
            }
            6 => self.player_act(Act::LeaveFullscreen, ctx),
            7 => {
                self.settings.dark_mode = false;
                self.theme(ctx);
            }
            8 => {
                self.settings.dark_mode = true;
                self.theme(ctx);
                speak(self, "de");
                size(480., 360.);
            }
            9 => {
                speak(self, "ar");
                size(1080., 740.);
            }
            10 => {
                speak(self, "en-US");
                self.player_act(Act::End, ctx);
                self.player_act(Act::Toggle, ctx);
            }
            _ => {}
        }
        ctx.request_repaint();
    }
}
