//! Pure-Rust Windows 64-bit Premiere Pro / AME `eFKT` PiPL resource builder (zero C++, zero AEGP).
//!
//! Embeds ONLY two `eFKT` effect PiPL resources:
//! - `16000 PiPL` -> `ArsSubEffectMain` ("Ars Subtitles", category "Ars")
//! - `16001 PiPL` -> `ArsCropEffectMain` ("Ars Black Bar Crop", category "Ars")

#[cfg(target_os = "windows")]
#[path = "src/pipl.rs"]
mod pipl;

fn main() {
    println!("cargo:rerun-if-changed=src/pipl.rs");
    #[cfg(target_os = "windows")]
    build_windows_pipl();
}

#[cfg(target_os = "windows")]
fn build_windows_pipl() {
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR not set");
    let out_path = std::path::Path::new(&out_dir);

    std::fs::write(out_path.join("pipl_sub_fx.bin"), pipl::sub_effect_pipl())
        .expect("failed to write pipl_sub_fx.bin");
    std::fs::write(out_path.join("pipl_crop_fx.bin"), pipl::crop_effect_pipl())
        .expect("failed to write pipl_crop_fx.bin");

    let out_slash = out_dir.replace('\\', "/");
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Ars Video Effects for Premiere Pro")
        .set(
            "FileDescription",
            "Ars native Subtitle and Black Bar Crop effects for Premiere Pro and Media Encoder",
        )
        .set("LegalCopyright", "Copyright (c) Ars Contributors")
        .append_rc_content(&format!(
            "16000 PiPL DISCARDABLE \"{out_slash}/pipl_sub_fx.bin\"\n\
             16001 PiPL DISCARDABLE \"{out_slash}/pipl_crop_fx.bin\""
        ));
    res.compile()
        .expect("failed to compile Windows PiPL resources");
}
