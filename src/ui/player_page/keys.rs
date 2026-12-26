//! What the keyboard does in the player.
use super::super::*;
use egui::Key;

/// Everything that can be asked of the player, from the keyboard, the buttons or a menu.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    Toggle,
    /// Seconds forward, or back below 0.
    Jump(f64),
    /// A place in the video, from 0 to 1.
    Part(f64),
    Start,
    End,
    Step(bool),
    Louder(f32),
    Mute,
    Fullscreen,
    LeaveFullscreen,
    Next,
    Previous,
    Faster(bool),
    Speed(f64),
    SavePicture,
    NextSubtitle,
    NextAudio,
    SubtitleTiming(f64),
    AudioTiming(f64),
    /// Sets the first mark, then the second one, and then removes both.
    RepeatPart,
    StopRepeating,
}

/// The speeds that `[`, `]` and the menu go through.
pub(super) const SPEEDS: [f64; 10] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0];

pub(super) fn next_speed(now: f64, faster: bool) -> f64 {
    let found = if faster {
        SPEEDS.iter().find(|s| **s > now + 0.01)
    } else {
        SPEEDS.iter().rev().find(|s| **s < now - 0.01)
    };
    found.copied().unwrap_or(now)
}

/// `held` is true for the presses a key sends while it is held down.
pub(super) fn act_for(key: Key, m: Modifiers, held: bool) -> Option<Act> {
    let ctrl = m.ctrl || m.command;
    if m.alt || (ctrl && !matches!(key, Key::ArrowLeft | Key::ArrowRight)) {
        return None;
    }
    let far = if ctrl { 60.0 } else { 5.0 };
    let act = match key {
        Key::ArrowLeft => Act::Jump(-far),
        Key::ArrowRight => Act::Jump(far),
        Key::J => Act::Jump(-10.0),
        Key::L => Act::Jump(10.0),
        Key::ArrowUp => Act::Louder(0.05),
        Key::ArrowDown => Act::Louder(-0.05),
        Key::Comma => Act::Step(false),
        Key::Period => Act::Step(true),
        Key::G => Act::SubtitleTiming(-0.1),
        Key::H => Act::SubtitleTiming(0.1),
        // Holding one of these down must not go back and forth.
        _ if held => return None,
        Key::Space | Key::K => Act::Toggle,
        Key::M => Act::Mute,
        Key::F | Key::F11 => Act::Fullscreen,
        Key::Escape => Act::LeaveFullscreen,
        Key::N => Act::Next,
        Key::P => Act::Previous,
        Key::OpenBracket => Act::Faster(false),
        Key::CloseBracket => Act::Faster(true),
        Key::Backspace => Act::Speed(1.0),
        Key::S => Act::SavePicture,
        Key::V => Act::NextSubtitle,
        Key::B => Act::NextAudio,
        Key::A => Act::RepeatPart,
        Key::Home => Act::Start,
        Key::End => Act::End,
        Key::Num0 => Act::Part(0.0),
        Key::Num1 => Act::Part(0.1),
        Key::Num2 => Act::Part(0.2),
        Key::Num3 => Act::Part(0.3),
        Key::Num4 => Act::Part(0.4),
        Key::Num5 => Act::Part(0.5),
        Key::Num6 => Act::Part(0.6),
        Key::Num7 => Act::Part(0.7),
        Key::Num8 => Act::Part(0.8),
        Key::Num9 => Act::Part(0.9),
        _ => return None,
    };
    Some(act)
}

/// The list in the menu: what a key does and its name.
pub(super) const SHORTCUTS: [(&str, &str); 18] = [
    ("Play or pause", "Space  K"),
    ("Back or forward 5 s", "←  →"),
    ("Back or forward 10 s", "J  L"),
    ("Back or forward 60 s", "Ctrl ←  →"),
    ("One picture back or forward", ",  ."),
    ("Jump into the video", "0 – 9"),
    ("Start or end", "Home  End"),
    ("Volume", "↑  ↓"),
    ("Mute", "M"),
    ("Full screen", "F  Esc"),
    ("Next or previous video", "N  P"),
    ("Slower or faster", "[  ]"),
    ("Normal speed", "Backspace"),
    ("Next subtitles", "V"),
    ("Subtitle timing", "G  H"),
    ("Next audio track", "B"),
    ("Repeat a part", "A"),
    ("Save picture", "S"),
];
