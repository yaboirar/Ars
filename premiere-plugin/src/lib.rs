//! Native pure-Rust Adobe Premiere Pro & Adobe Media Encoder plugin (`ArsPremiere.prm`).
//!
//! Exports two standard Premiere Pro entry points in a single binary (zero C++, zero PiPL):
//! - `xImportEntry`: Native container importer (MKV, WebM, FLV, OGV, TS, M2TS, etc.) with
//!   hardware-accelerated FFmpeg decode and native multi-track timeline audio.
//! - `xSDKExport`: Native `Ars Render` exporter (MP4 H.264/H.265/AV1, WebM VP9/AV1, MKV,
//!   MOV ProRes, GIF) with NVENC/QSV/AMF GPU acceleration and CPU fallback.
#![allow(non_snake_case, non_upper_case_globals, non_camel_case_types)]

pub mod exporter;
pub mod importer;
pub mod media_engine;
pub mod pr_abi;

use std::ffi::c_void;

/// Adobe Premiere Pro Importer entry point.
///
/// # Safety
/// Must only be invoked by Adobe Premiere Pro / Media Encoder following the `xImportEntry` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xImportEntry(
    selector: i32,
    std_parms: *mut pr_abi::imStdParms,
    param1: *mut c_void,
    param2: *mut c_void,
) -> i32 {
    std::panic::catch_unwind(|| unsafe { importer::dispatch(selector, std_parms, param1, param2) })
        .unwrap_or(pr_abi::imOtherErr)
}

/// Adobe Premiere Pro / Media Encoder Exporter entry point.
///
/// # Safety
/// Must only be invoked by Adobe Premiere Pro / Media Encoder following the `xSDKExport` ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xSDKExport(
    selector: i32,
    std_parms: *mut pr_abi::exportStdParms,
    param1: *mut c_void,
    param2: *mut c_void,
) -> i32 {
    std::panic::catch_unwind(|| unsafe { exporter::dispatch(selector, std_parms, param1, param2) })
        .unwrap_or(pr_abi::exportReturn_InternalError)
}
