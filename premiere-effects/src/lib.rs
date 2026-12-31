//! Native pure-Rust Adobe Premiere Pro & Media Encoder Video Effects plugin (`ArsPremiereEffects.aex`).
//!
//! Provides two pure `eFKT` effects (zero C++, zero AEGP PiPL) compatible with Premiere Pro
//! CS6 / CC 2014 through 2026+ and Adobe Media Encoder:
//! - [`ArsSubEffectMain`]: `Ars Subtitles` (`ARS Pr Subtitles`, category `Ars`)
//! - [`ArsCropEffectMain`]: `Ars Black Bar Crop` (`ARS Pr Black Bar Crop`, category `Ars`)

mod crop_effect;
mod pipl;
mod pixel;
mod pr_host;
mod sub_effect;
mod sub_render;

pub use crop_effect::ArsCropEffectMain;
pub use sub_effect::ArsSubEffectMain;
