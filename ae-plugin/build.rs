//! Pure-Rust Windows 64-bit After Effects PiPL resource builder (zero C++, zero PiPLTool).
//! Emits all 3 PiPL resources in Adobe-required order (AEGP first, then Effects):
//! - `16000 PiPL` (`AEgx` -> `EntryPointFunc`): Ars dockable panel + AEIO MKV/AV1/WebM/Export
//! - `16001 PiPL` (`eFKT` -> `ArsAudioEffectMain`): Native `Effect -> Audio -> Ars Audio Track`
//! - `16002 PiPL` (`eFKT` -> `ArsSubEffectMain`): Native `Effect -> Ars -> Ars Subtitles`

fn main() {
    #[cfg(target_os = "windows")]
    build_windows_pipl();
}

#[cfg(target_os = "windows")]
fn build_windows_pipl() {
    let push_prop = |buf: &mut Vec<u8>, key: &[u8; 4], payload: &[u8]| {
        // Vendor '8BIM' reversed on little-endian Windows -> 'MIB8'
        buf.extend_from_slice(b"MIB8");
        // 4CC key reversed on little-endian Windows
        buf.extend_from_slice(&[key[3], key[2], key[1], key[0]]);
        // Property ID (0)
        buf.extend_from_slice(&0u32.to_le_bytes());
        // 4-byte padded payload length
        let padded_len = (payload.len() + 3) & !3;
        buf.extend_from_slice(&(padded_len as u32).to_le_bytes());
        buf.extend_from_slice(payload);
        buf.resize(buf.len() + (padded_len - payload.len()), 0);
    };

    let pascal = |s: &str| -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len() + 1);
        out.push(b.len() as u8);
        out.extend_from_slice(b);
        out
    };

    let finish_pipl = |count: u32, body: Vec<u8>| -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + body.len());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&body);
        out
    };

    let build_effect_pipl = |name: &str,
                             catg: &str,
                             entry_z: &[u8],
                             match_name: &str,
                             version: u32,
                             out_flags: u32,
                             out_flags2: u32| {
        let mut fx = Vec::new();
        push_prop(&mut fx, b"kind", b"TKFe"); // 'eFKT'
        push_prop(&mut fx, b"name", &pascal(name));
        push_prop(&mut fx, b"catg", &pascal(catg));
        push_prop(&mut fx, b"8664", entry_z);
        let mut epvr = Vec::with_capacity(4);
        epvr.extend_from_slice(&2u16.to_le_bytes()); // AE_PiPL_Version major=2
        epvr.extend_from_slice(&0u16.to_le_bytes()); // minor=0
        push_prop(&mut fx, b"ePVR", &epvr);
        let mut esvr = Vec::with_capacity(4);
        esvr.extend_from_slice(&13u16.to_le_bytes()); // PF_PLUG_IN_VERSION=13 (CS5..2027+)
        esvr.extend_from_slice(&0u16.to_le_bytes()); // subvers=0
        push_prop(&mut fx, b"eSVR", &esvr);
        push_prop(&mut fx, b"eVER", &version.to_le_bytes());
        push_prop(&mut fx, b"eINF", &0u32.to_le_bytes());
        push_prop(&mut fx, b"eGLO", &out_flags.to_le_bytes());
        push_prop(&mut fx, b"eGL2", &out_flags2.to_le_bytes());
        push_prop(&mut fx, b"eMNA", &pascal(match_name));
        push_prop(&mut fx, b"aeRD", &0u32.to_le_bytes());
        push_prop(&mut fx, b"aeFL", &0u32.to_le_bytes());
        finish_pipl(13, fx)
    };

    // 1) 16000 PiPL: AEGP ('AEgx') -> EntryPointFunc
    let mut aegp = Vec::new();
    push_prop(&mut aegp, b"kind", b"xgEA");
    push_prop(&mut aegp, b"name", &pascal("Ars"));
    push_prop(&mut aegp, b"catg", &pascal("General Plugin"));
    push_prop(&mut aegp, b"vers", &0x0001_0000u32.to_le_bytes());
    push_prop(&mut aegp, b"8664", b"EntryPointFunc\0");
    let pipl_aegp = finish_pipl(5, aegp);

    // 2) 16001 PiPL: Native AE Audio Effect ('eFKT') -> ArsAudioEffectMain
    // Matches audio_fx.rs: AUDIO_EFFECT_ONLY | I_SYNTHESIZE_AUDIO | AUDIO_FLOAT_ONLY
    const FX_VERSION: u32 = (1 << 19) | (3 << 9) | 1;
    const AUDIO_OUT_FLAGS: u32 = 0x8000_0000 | 0x2000_0000 | 0x0800_0000;
    let pipl_audio_fx = build_effect_pipl(
        "Ars Audio Track",
        "Audio",
        b"ArsAudioEffectMain\0",
        "ARS Audio Track",
        FX_VERSION,
        AUDIO_OUT_FLAGS,
        0,
    );

    // 3) 16002 PiPL: Native AE Video Effect ('eFKT') -> ArsSubEffectMain
    // Matches sub_fx.rs: NON_PARAM_VARY (4) | DEEP_COLOR_AWARE (1 << 25)
    // + eGL2: SUPPORTS_THREADED_RENDERING (0x0800_0000) for AE 2022–2027+ MFR
    const SUB_OUT_FLAGS: u32 = 0x0200_0004;
    const SUB_OUT_FLAGS2: u32 = 0x0800_0000;
    let pipl_sub_fx = build_effect_pipl(
        "Ars Subtitles",
        "Ars",
        b"ArsSubEffectMain\0",
        "ARS Subtitles",
        FX_VERSION,
        SUB_OUT_FLAGS,
        SUB_OUT_FLAGS2,
    );

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR not set");
    std::fs::write(
        std::path::Path::new(&out_dir).join("pipl_aegp.bin"),
        &pipl_aegp,
    )
    .expect("failed to write pipl_aegp.bin");
    std::fs::write(
        std::path::Path::new(&out_dir).join("pipl_audio_fx.bin"),
        &pipl_audio_fx,
    )
    .expect("failed to write pipl_audio_fx.bin");
    std::fs::write(
        std::path::Path::new(&out_dir).join("pipl_sub_fx.bin"),
        &pipl_sub_fx,
    )
    .expect("failed to write pipl_sub_fx.bin");

    let out_slash = out_dir.replace('\\', "/");
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Ars for After Effects")
        .set(
            "FileDescription",
            "Ars native video, audio & subtitle plugin for After Effects",
        )
        .set("LegalCopyright", "Copyright (c) Ars Contributors")
        .append_rc_content(&format!(
            "16000 PiPL DISCARDABLE \"{out_slash}/pipl_aegp.bin\"\n\
             16001 PiPL DISCARDABLE \"{out_slash}/pipl_audio_fx.bin\"\n\
             16002 PiPL DISCARDABLE \"{out_slash}/pipl_sub_fx.bin\""
        ));
    res.compile()
        .expect("failed to compile Windows PiPL resources");
}
