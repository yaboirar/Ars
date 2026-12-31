//! Pure-Rust Windows 64-bit Adobe `eFKT` PiPL binary resource builder (zero C++, zero PiPLTool).
//!
//! Shared between `build.rs` and the runtime crate so `eVER`, `eGLO`, and `eGL2` in the embedded
//! Win32 PiPL resources are guaranteed to match `PF_Cmd_GLOBAL_SETUP` bit-for-bit.

#![allow(dead_code)]

/// Effect plugin version: 1.0.0 Release build 1 (`(1 << 19) | (3 << 9) | 1`).
pub const SUB_FX_VERSION: u32 = (1 << 19) | (3 << 9) | 1;
/// `PF_OutFlag_NON_PARAM_VARY (4) | PF_OutFlag_SEQUENCE_DATA_NEEDS_FLATTENING (16)`.
pub const SUB_FX_OUT_FLAGS: u32 = 0x0000_0004 | 0x0000_0010;
/// `PF_OutFlag2_SUPPORTS_GET_FLATTENED_SEQUENCE_DATA (0x0080_0000)`.
pub const SUB_FX_OUT_FLAGS2: u32 = 0x0080_0000;

/// Effect plugin version: 1.0.0 Release build 1 (`(1 << 19) | (3 << 9) | 1`).
pub const CROP_FX_VERSION: u32 = (1 << 19) | (3 << 9) | 1;
/// `PF_OutFlag_SEQUENCE_DATA_NEEDS_FLATTENING (16)`.
pub const CROP_FX_OUT_FLAGS: u32 = 0x0000_0010;
/// `PF_OutFlag2_SUPPORTS_GET_FLATTENED_SEQUENCE_DATA (0x0080_0000)`.
pub const CROP_FX_OUT_FLAGS2: u32 = 0x0080_0000;

pub const SUB_DISPLAY_NAME: &str = "Ars Subtitles";
pub const SUB_MATCH_NAME: &str = "ARS Pr Subtitles";
pub const SUB_ENTRY_POINT: &[u8] = b"ArsSubEffectMain\0";

pub const CROP_DISPLAY_NAME: &str = "Ars Black Bar Crop";
pub const CROP_MATCH_NAME: &str = "ARS Pr Black Bar Crop";
pub const CROP_ENTRY_POINT: &[u8] = b"ArsCropEffectMain\0";

pub const EFFECT_CATEGORY: &str = "Ars";

fn push_prop(buf: &mut Vec<u8>, key: &[u8; 4], payload: &[u8]) {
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
}

fn pascal(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    assert!(b.len() <= u8::MAX as usize, "PiPL pascal string too long");
    let mut out = Vec::with_capacity(b.len() + 1);
    out.push(b.len() as u8);
    out.extend_from_slice(b);
    out
}

fn finish_pipl(count: u32, body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Builds a pure `eFKT` effect PiPL binary blob (compatible with Premiere Pro CS6..2026+ and AME).
pub fn build_effect_pipl(
    name: &str,
    catg: &str,
    entry_z: &[u8],
    match_name: &str,
    version: u32,
    out_flags: u32,
    out_flags2: u32,
) -> Vec<u8> {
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
    esvr.extend_from_slice(&13u16.to_le_bytes()); // PF_PLUG_IN_VERSION=13 (CS5..2026+)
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
}

/// `16000 PiPL`: Ars Subtitles (`eFKT` -> `ArsSubEffectMain`).
pub fn sub_effect_pipl() -> Vec<u8> {
    build_effect_pipl(
        SUB_DISPLAY_NAME,
        EFFECT_CATEGORY,
        SUB_ENTRY_POINT,
        SUB_MATCH_NAME,
        SUB_FX_VERSION,
        SUB_FX_OUT_FLAGS,
        SUB_FX_OUT_FLAGS2,
    )
}

/// `16001 PiPL`: Ars Black Bar Crop (`eFKT` -> `ArsCropEffectMain`).
pub fn crop_effect_pipl() -> Vec<u8> {
    build_effect_pipl(
        CROP_DISPLAY_NAME,
        EFFECT_CATEGORY,
        CROP_ENTRY_POINT,
        CROP_MATCH_NAME,
        CROP_FX_VERSION,
        CROP_FX_OUT_FLAGS,
        CROP_FX_OUT_FLAGS2,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use premiere_sys::{
        PF_OutFlag_NON_PARAM_VARY, PF_OutFlag_SEQUENCE_DATA_NEEDS_FLATTENING,
        PF_OutFlag2_SUPPORTS_GET_FLATTENED_SEQUENCE_DATA,
    };

    #[derive(Debug)]
    struct ParsedProp {
        key: [u8; 4],
        payload: Vec<u8>,
    }

    fn parse_pipl(bytes: &[u8]) -> (u16, u32, u32, Vec<ParsedProp>) {
        assert!(bytes.len() >= 10);
        let ver = u16::from_le_bytes([bytes[0], bytes[1]]);
        let reserved = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let count = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        let mut props = Vec::new();
        let mut off = 10usize;
        for _ in 0..count {
            assert!(off + 16 <= bytes.len(), "truncated PiPL property header");
            assert_eq!(&bytes[off..off + 4], b"MIB8", "expected 8BIM vendor tag");
            let key = [
                bytes[off + 7],
                bytes[off + 6],
                bytes[off + 5],
                bytes[off + 4],
            ];
            let prop_id = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap());
            assert_eq!(prop_id, 0);
            let len = u32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap()) as usize;
            assert_eq!(len % 4, 0, "PiPL payload length must be 4-byte aligned");
            off += 16;
            assert!(off + len <= bytes.len(), "truncated PiPL property payload");
            props.push(ParsedProp {
                key,
                payload: bytes[off..off + len].to_vec(),
            });
            off += len;
        }
        assert_eq!(off, bytes.len(), "trailing bytes in PiPL blob");
        (ver, reserved, count, props)
    }

    fn find_prop<'a>(props: &'a [ParsedProp], key: &[u8; 4]) -> &'a [u8] {
        &props
            .iter()
            .find(|p| &p.key == key)
            .expect("missing PiPL property")
            .payload
    }

    fn decode_pascal(payload: &[u8]) -> &str {
        let len = payload[0] as usize;
        std::str::from_utf8(&payload[1..1 + len]).expect("valid utf8 pascal")
    }

    #[test]
    fn pipl_flags_match_sdk_constants() {
        assert_eq!(
            SUB_FX_OUT_FLAGS,
            (PF_OutFlag_NON_PARAM_VARY as u32) | (PF_OutFlag_SEQUENCE_DATA_NEEDS_FLATTENING as u32)
        );
        assert_eq!(
            SUB_FX_OUT_FLAGS2,
            PF_OutFlag2_SUPPORTS_GET_FLATTENED_SEQUENCE_DATA as u32
        );
        assert_eq!(
            CROP_FX_OUT_FLAGS,
            PF_OutFlag_SEQUENCE_DATA_NEEDS_FLATTENING as u32
        );
        assert_eq!(
            CROP_FX_OUT_FLAGS2,
            PF_OutFlag2_SUPPORTS_GET_FLATTENED_SEQUENCE_DATA as u32
        );
    }

    #[test]
    fn sub_and_crop_pipls_are_pure_efkt_with_exact_metadata() {
        let sub_blob = sub_effect_pipl();
        let (ver, reserved, count, props) = parse_pipl(&sub_blob);
        assert_eq!((ver, reserved, count), (1, 0, 13));
        assert_eq!(find_prop(&props, b"kind"), b"TKFe");
        assert_eq!(decode_pascal(find_prop(&props, b"name")), "Ars Subtitles");
        assert_eq!(decode_pascal(find_prop(&props, b"catg")), "Ars");
        assert_eq!(
            decode_pascal(find_prop(&props, b"eMNA")),
            "ARS Pr Subtitles"
        );
        assert!(find_prop(&props, b"8664").starts_with(b"ArsSubEffectMain\0"));
        assert_eq!(
            u32::from_le_bytes(find_prop(&props, b"eGLO")[..4].try_into().unwrap()),
            SUB_FX_OUT_FLAGS
        );
        assert_eq!(
            u32::from_le_bytes(find_prop(&props, b"eGL2")[..4].try_into().unwrap()),
            SUB_FX_OUT_FLAGS2
        );

        let crop_blob = crop_effect_pipl();
        let (ver, reserved, count, props) = parse_pipl(&crop_blob);
        assert_eq!((ver, reserved, count), (1, 0, 13));
        assert_eq!(find_prop(&props, b"kind"), b"TKFe");
        assert_eq!(
            decode_pascal(find_prop(&props, b"name")),
            "Ars Black Bar Crop"
        );
        assert_eq!(decode_pascal(find_prop(&props, b"catg")), "Ars");
        assert_eq!(
            decode_pascal(find_prop(&props, b"eMNA")),
            "ARS Pr Black Bar Crop"
        );
        assert!(find_prop(&props, b"8664").starts_with(b"ArsCropEffectMain\0"));
        assert_eq!(
            u32::from_le_bytes(find_prop(&props, b"eGLO")[..4].try_into().unwrap()),
            CROP_FX_OUT_FLAGS
        );
        assert_eq!(
            u32::from_le_bytes(find_prop(&props, b"eGL2")[..4].try_into().unwrap()),
            CROP_FX_OUT_FLAGS2
        );
    }
}
