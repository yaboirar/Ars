//! Native Premiere Pro & Adobe Media Encoder Exporter (`xSDKExport` -> `Ars Render`).
//!
//! Exposes `Ars Render` natively inside Premiere Pro (`Ctrl+M`) and Adobe Media Encoder with:
//! - Containers: MP4, WebM, MKV, MOV, GIF
//! - Video Codecs: H.264, H.265, AV1, VP9, ProRes 422 HQ, ProRes 4444
//! - Hardware Acceleration: Auto GPU (NVIDIA NVENC / Intel QSV / AMD AMF) or CPU
//! - Rate Control: Quality (CQ), Bitrate (Mbps), Target Size (MB)
//! - Audio: AAC, Opus, PCM (128-320 kbps), pulled directly from Premiere's Sequence Audio Suite
//! - Bounded 2-frame async FFmpeg pipe writer + immediate PPix disposal (flat RAM usage)
//! - Capped FFmpeg worker threads on GPU encodes (`-filter_threads 2 -threads 4`)
//! - Live progress reporting, pause/resume, clean abort & temp-file RAII cleanup.
use crate::media_engine::{GpuVendor, HwEncoders, cached_ffmpeg_pair, cached_hw_encoders};
use crate::pr_abi::*;
use premiere_sys::{
    PPixHand, PrAudioChannelType_kPrAudioChannelType_51,
    PrAudioChannelType_kPrAudioChannelType_Mono, PrAudioChannelType_kPrAudioChannelType_Stereo,
    PrAudioSampleType_kPrAudioSampleType_32BitFloat,
    PrPPixBufferAccess_PrPPixBufferAccess_ReadOnly, PrPixelFormat_PrPixelFormat_BGRA_4444_8u,
    PrRenderQuality_kPrRenderQuality_High, PrRenderQuality_kPrRenderQuality_Max, PrSDKPPixSuite,
    PrSDKSequenceRenderSuite, PrSDKTimeSuite, SPBasicSuite, SequenceRender_GetFrameReturnRec,
    SequenceRender_ParamsRec, suiteError_CompilerCompileAbort,
};
use std::ffi::c_void;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

static AUDIO_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const ARS_EXP_FOURCC: u32 = fourcc(b"ArsR");
const ARS_PARAM_VERSION: u32 = 1;

// Container IDs
const CONT_MP4: i32 = 0;
const CONT_WEBM: i32 = 1;
const CONT_MKV: i32 = 2;
const CONT_MOV: i32 = 3;
const CONT_GIF: i32 = 4;

// Codec IDs
const CODEC_H264: i32 = 0;
const CODEC_H265: i32 = 1;
const CODEC_AV1: i32 = 2;
const CODEC_VP9: i32 = 3;
const CODEC_PRORES_422: i32 = 4;
const CODEC_PRORES_4444: i32 = 5;

// Encoder mode
const ENC_AUTO_GPU: i32 = 0;
const ENC_CPU: i32 = 1;

// Rate mode
const RATE_CQ: i32 = 0;
const RATE_BITRATE: i32 = 1;
const RATE_TARGET_MB: i32 = 2;

// Color depth
const PIX_8BIT_420: i32 = 0;
const PIX_10BIT_420: i32 = 1;
const PIX_8BIT_444: i32 = 2;

// Audio codec
const AUD_AAC: i32 = 0;
const AUD_OPUS: i32 = 1;
const AUD_PCM: i32 = 2;

// Standard Premiere parameter IDs
const P_TOP_GROUP: &[u8] = b"ADBETopParamGroup\0";
const P_VIDEO_TAB: &[u8] = b"ADBEVideoTabGroup\0";
const P_AUDIO_TAB: &[u8] = b"ADBEAudioTabGroup\0";
const P_BASIC_VIDEO: &[u8] = b"ADBEBasicVideoGroup\0";
const P_ARS_VIDEO: &[u8] = b"ArsRenderVideoGroup\0";
const P_BASIC_AUDIO: &[u8] = b"ADBEBasicAudioGroup\0";

const P_WIDTH: &[u8] = b"ADBEVideoWidth\0";
const P_HEIGHT: &[u8] = b"ADBEVideoHeight\0";
const P_FPS: &[u8] = b"ADBEVideoFPS\0";
const P_ASPECT: &[u8] = b"ADBEVideoAspect\0";
const P_FIELD: &[u8] = b"ADBEVideoFieldType\0";
const P_AUD_RATE: &[u8] = b"ADBEAudioRatePerSecond\0";
const P_AUD_CH: &[u8] = b"ADBEAudioNumChannels\0";

// Ars custom parameter IDs
const P_CONTAINER: &[u8] = b"ArsContainer\0";
const P_CODEC: &[u8] = b"ArsVideoCodec\0";
const P_ENCODER: &[u8] = b"ArsEncoderMode\0";
const P_RATE_MODE: &[u8] = b"ArsRateMode\0";
const P_CQ: &[u8] = b"ArsQualityCQ\0";
const P_BITRATE: &[u8] = b"ArsBitrateMbps\0";
const P_TARGET_MB: &[u8] = b"ArsTargetMB\0";
const P_COLOR: &[u8] = b"ArsColorDepth\0";
const P_FASTSTART: &[u8] = b"ArsFaststart\0";
const P_AUD_CODEC: &[u8] = b"ArsAudioCodec\0";
const P_AUD_KBPS: &[u8] = b"ArsAudioKbps\0";

struct ExportInstance {
    basic: *mut SPBasicSuite,
    param_suite: *const PrSDKExportParamSuite,
    file_suite: *const PrSDKExportFileSuite,
    info_suite: *const PrSDKExportInfoSuite,
    progress_suite: *const PrSDKExportProgressSuite,
    render_suite: *const PrSDKSequenceRenderSuite,
    audio_suite: *const PrSDKSequenceAudioSuite,
    ppix_suite: *const PrSDKPPixSuite,
    time_suite: *const PrSDKTimeSuite,
}

impl ExportInstance {
    unsafe fn acquire(basic: *mut SPBasicSuite) -> Option<Box<Self>> {
        if basic.is_null() {
            return None;
        }
        let acq = unsafe { (*basic).AcquireSuite }?;
        let get = |name: &[u8], ver: i32| -> *const c_void {
            let mut p: *const c_void = ptr::null();
            let _ = unsafe { acq(name.as_ptr().cast(), ver, &mut p) };
            p
        };
        let inst = Box::new(Self {
            basic,
            param_suite: get(kPrSDKExportParamSuite, kPrSDKExportParamSuiteVersion).cast(),
            file_suite: get(kPrSDKExportFileSuite, kPrSDKExportFileSuiteVersion).cast(),
            info_suite: get(kPrSDKExportInfoSuite, kPrSDKExportInfoSuiteVersion).cast(),
            progress_suite: get(kPrSDKExportProgressSuite, kPrSDKExportProgressSuiteVersion).cast(),
            render_suite: get(kPrSDKSequenceRenderSuite, kPrSDKSequenceRenderSuiteVersion).cast(),
            audio_suite: get(kPrSDKSequenceAudioSuite, kPrSDKSequenceAudioSuiteVersion).cast(),
            ppix_suite: get(kPrSDKPPixSuite, kPrSDKPPixSuiteVersion).cast(),
            time_suite: get(kPrSDKTimeSuite, kPrSDKTimeSuiteVersion).cast(),
        });
        if inst.param_suite.is_null() || inst.file_suite.is_null() {
            return None;
        }
        Some(inst)
    }

    unsafe fn release(&mut self) {
        if self.basic.is_null() {
            return;
        }
        if let Some(rel) = unsafe { (*self.basic).ReleaseSuite } {
            let drop_s = |p: *const c_void, name: &[u8], ver: i32| {
                if !p.is_null() {
                    let _ = unsafe { rel(name.as_ptr().cast(), ver) };
                }
            };
            drop_s(
                self.param_suite.cast(),
                kPrSDKExportParamSuite,
                kPrSDKExportParamSuiteVersion,
            );
            drop_s(
                self.file_suite.cast(),
                kPrSDKExportFileSuite,
                kPrSDKExportFileSuiteVersion,
            );
            drop_s(
                self.info_suite.cast(),
                kPrSDKExportInfoSuite,
                kPrSDKExportInfoSuiteVersion,
            );
            drop_s(
                self.progress_suite.cast(),
                kPrSDKExportProgressSuite,
                kPrSDKExportProgressSuiteVersion,
            );
            drop_s(
                self.render_suite.cast(),
                kPrSDKSequenceRenderSuite,
                kPrSDKSequenceRenderSuiteVersion,
            );
            drop_s(
                self.audio_suite.cast(),
                kPrSDKSequenceAudioSuite,
                kPrSDKSequenceAudioSuiteVersion,
            );
            drop_s(
                self.ppix_suite.cast(),
                kPrSDKPPixSuite,
                kPrSDKPPixSuiteVersion,
            );
            drop_s(
                self.time_suite.cast(),
                kPrSDKTimeSuite,
                kPrSDKTimeSuiteVersion,
            );
        }
    }

    unsafe fn get_param(&self, ex_id: u32, id: &[u8]) -> exParamValues {
        let mut val = exParamValues::default();
        if let Some(f) = unsafe { (*self.param_suite).GetParamValue } {
            let _ = unsafe { f(ex_id, 0, id.as_ptr().cast(), &mut val) };
        }
        val
    }

    unsafe fn set_param(&self, ex_id: u32, id: &[u8], val: &exParamValues) {
        if let Some(f) = unsafe { (*self.param_suite).ChangeParam } {
            let _ = unsafe { f(ex_id, 0, id.as_ptr().cast(), val) };
        }
    }

    unsafe fn add_group(&self, ex_id: u32, parent: &[u8], id: &[u8], title: &str) {
        if let Some(f) = unsafe { (*self.param_suite).AddParamGroup } {
            let mut w = [0u16; 128];
            write_utf16_fixed(&mut w, title);
            let _ = unsafe {
                f(
                    ex_id,
                    0,
                    parent.as_ptr().cast(),
                    id.as_ptr().cast(),
                    w.as_ptr(),
                    0,
                    0,
                    0,
                )
            };
        }
    }

    unsafe fn add_param(&self, ex_id: u32, parent: &[u8], info: &exNewParamInfo) {
        if let Some(f) = unsafe { (*self.param_suite).AddParam } {
            let _ = unsafe { f(ex_id, 0, parent.as_ptr().cast(), info) };
        }
    }

    unsafe fn set_name(&self, ex_id: u32, id: &[u8], name: &str) {
        if let Some(f) = unsafe { (*self.param_suite).SetParamName } {
            let mut w = [0u16; 128];
            write_utf16_fixed(&mut w, name);
            let _ = unsafe { f(ex_id, 0, id.as_ptr().cast(), w.as_ptr()) };
        }
    }

    unsafe fn set_choices_i32(&self, ex_id: u32, id: &[u8], items: &[(i32, &str)]) {
        if let Some(clear) = unsafe { (*self.param_suite).ClearConstrainedValues } {
            let _ = unsafe { clear(ex_id, 0, id.as_ptr().cast()) };
        }
        if let Some(add) = unsafe { (*self.param_suite).AddConstrainedValuePair } {
            for &(v, lbl) in items {
                let pair = exOneParamValueRec::from_i32(v);
                let mut w = [0u16; 128];
                write_utf16_fixed(&mut w, lbl);
                let _ = unsafe { add(ex_id, 0, id.as_ptr().cast(), &pair, w.as_ptr()) };
            }
        }
    }

    unsafe fn set_choices_f64(&self, ex_id: u32, id: &[u8], items: &[(f64, &str)]) {
        if let Some(clear) = unsafe { (*self.param_suite).ClearConstrainedValues } {
            let _ = unsafe { clear(ex_id, 0, id.as_ptr().cast()) };
        }
        if let Some(add) = unsafe { (*self.param_suite).AddConstrainedValuePair } {
            for &(v, lbl) in items {
                let pair = exOneParamValueRec::from_f64(v);
                let mut w = [0u16; 128];
                write_utf16_fixed(&mut w, lbl);
                let _ = unsafe { add(ex_id, 0, id.as_ptr().cast(), &pair, w.as_ptr()) };
            }
        }
    }

    unsafe fn set_choices_i64(&self, ex_id: u32, id: &[u8], items: &[(i64, &str)]) {
        if let Some(clear) = unsafe { (*self.param_suite).ClearConstrainedValues } {
            let _ = unsafe { clear(ex_id, 0, id.as_ptr().cast()) };
        }
        if let Some(add) = unsafe { (*self.param_suite).AddConstrainedValuePair } {
            for &(v, lbl) in items {
                let pair = exOneParamValueRec::from_i64(v);
                let mut w = [0u16; 128];
                write_utf16_fixed(&mut w, lbl);
                let _ = unsafe { add(ex_id, 0, id.as_ptr().cast(), &pair, w.as_ptr()) };
            }
        }
    }

    unsafe fn set_choices_ratio(&self, ex_id: u32, id: &[u8], items: &[((i32, i32), &str)]) {
        if let Some(clear) = unsafe { (*self.param_suite).ClearConstrainedValues } {
            let _ = unsafe { clear(ex_id, 0, id.as_ptr().cast()) };
        }
        if let Some(add) = unsafe { (*self.param_suite).AddConstrainedValuePair } {
            for &((n, d), lbl) in items {
                let pair = exOneParamValueRec::from_ratio(n, d);
                let mut w = [0u16; 128];
                write_utf16_fixed(&mut w, lbl);
                let _ = unsafe { add(ex_id, 0, id.as_ptr().cast(), &pair, w.as_ptr()) };
            }
        }
    }
}

/// Dispatches an `xSDKExport` selector from Premiere Pro or Adobe Media Encoder.
///
/// # Safety
/// `std_parms`, `param1`, and `_param2` must match the Premiere Pro Exporter SDK contract for `selector`.
pub unsafe fn dispatch(
    selector: i32,
    std_parms: *mut exportStdParms,
    param1: *mut c_void,
    _param2: *mut c_void,
) -> i32 {
    match selector {
        exSelStartup => unsafe { on_startup(std_parms, param1.cast()) },
        exSelShutdown => exportReturn_ErrNone,
        exSelBeginInstance => unsafe { on_begin_instance(std_parms, param1.cast()) },
        exSelEndInstance => unsafe { on_end_instance(param1.cast()) },
        exSelGenerateDefaultParams => unsafe { on_generate_default_params(param1.cast()) },
        exSelPostProcessParams => unsafe { on_post_process_params(param1.cast()) },
        exSelValidateParamChanged => unsafe { on_validate_param_changed(param1.cast()) },
        exSelGetParamSummary => unsafe { on_get_param_summary(param1.cast()) },
        exSelQueryExportFileExtension => unsafe { on_query_extension(param1.cast()) },
        exSelQueryOutputSettings => unsafe { on_query_output_settings(param1.cast()) },
        exSelValidateOutputSettings => exportReturn_ErrNone,
        exSelExport => unsafe { on_export(param1.cast()) },
        _ => exportReturn_Unsupported,
    }
}

unsafe fn on_startup(std_parms: *mut exportStdParms, info: *mut exExporterInfoRec) -> i32 {
    if std_parms.is_null() || info.is_null() {
        return exportReturn_InternalError;
    }
    if let Some(get_basic) = unsafe { (*std_parms).getSPBasicSuite } {
        let basic = unsafe { get_basic() };
        if unsafe { is_after_effects(basic) } {
            return exportReturn_IterateExporterDone;
        }
    }
    unsafe {
        if (*info).exportReqIndex > 0 {
            return exportReturn_IterateExporterDone;
        }
        (*info).fileType = ARS_EXP_FOURCC;
        let mut name = [0u16; 256];
        write_utf16_fixed(&mut name, "Ars Render");
        (*info).fileTypeName = name;
        let mut ext = [0u16; 256];
        write_utf16_fixed(&mut ext, "mp4");
        (*info).fileTypeDefaultExtension = ext;
        (*info).classID = ARS_EXP_FOURCC;
        (*info).exportReqIndex = 0;
        (*info).wantsNoProgressBar = 0;
        (*info).hideInUI = 0;
        (*info).doesNotSupportAudioOnly = 1;
        (*info).canExportVideo = 1;
        (*info).canExportAudio = 1;
        (*info).singleFrameOnly = 0;
        (*info).interfaceVersion = EXPORTMOD_VERSION;
        (*info).isCacheable = 0;
        (*info).canConformToMatchParams = 0;
    }
    sweep_stale_pr_temps();
    log_line("ArsPremiere Exporter (Ars Render) started");
    exportReturn_ErrNone
}

unsafe fn on_begin_instance(
    std_parms: *mut exportStdParms,
    rec: *mut exExporterInstanceRec,
) -> i32 {
    if std_parms.is_null() || rec.is_null() {
        return exportReturn_InternalError;
    }
    let Some(get_basic) = (unsafe { (*std_parms).getSPBasicSuite }) else {
        return exportReturn_InternalError;
    };
    let basic = unsafe { get_basic() };
    let Some(inst) = (unsafe { ExportInstance::acquire(basic) }) else {
        return exportReturn_InternalError;
    };
    unsafe {
        (*rec).privateData = Box::into_raw(inst).cast();
    }
    exportReturn_ErrNone
}

unsafe fn on_end_instance(rec: *mut exExporterInstanceRec) -> i32 {
    if rec.is_null() {
        return exportReturn_ErrNone;
    }
    let p = unsafe { (*rec).privateData };
    if !p.is_null() {
        let mut inst = unsafe { Box::from_raw(p as *mut ExportInstance) };
        unsafe { inst.release() };
        unsafe { (*rec).privateData = ptr::null_mut() };
    }
    exportReturn_ErrNone
}

fn make_int_param(id: &[u8], val: i32, min: i32, max: i32, slider: bool) -> exNewParamInfo {
    let mut p = exNewParamInfo::default();
    write_cstr_fixed(
        &mut p.identifier,
        std::str::from_utf8(&id[..id.len() - 1]).unwrap_or(""),
    );
    p.paramType = exParamType_int;
    p.flags = if slider {
        exParamFlag_slider
    } else {
        exParamFlag_none
    };
    p.paramValues.set_i32(val);
    p.paramValues.set_min_i32(min);
    p.paramValues.set_max_i32(max);
    p
}

fn make_bool_param(id: &[u8], val: bool) -> exNewParamInfo {
    let mut p = exNewParamInfo::default();
    write_cstr_fixed(
        &mut p.identifier,
        std::str::from_utf8(&id[..id.len() - 1]).unwrap_or(""),
    );
    p.paramType = exParamType_bool;
    p.paramValues.set_i32(i32::from(val));
    p
}

fn make_float_param(id: &[u8], val: f64, min: f64, max: f64) -> exNewParamInfo {
    let mut p = exNewParamInfo::default();
    write_cstr_fixed(
        &mut p.identifier,
        std::str::from_utf8(&id[..id.len() - 1]).unwrap_or(""),
    );
    p.paramType = exParamType_float;
    p.paramValues.set_f64(val);
    p.paramValues.set_min_f64(min);
    p.paramValues.set_max_f64(max);
    p
}

unsafe fn query_source_i32(inst: &ExportInstance, ex_id: u32, sel: i32, default_val: i32) -> i32 {
    if inst.info_suite.is_null() {
        return default_val;
    }
    let Some(get_info) = (unsafe { (*inst.info_suite).GetExportSourceInfo }) else {
        return default_val;
    };
    let mut p: PrParam = unsafe { std::mem::zeroed() };
    if unsafe { get_info(ex_id, sel, &mut p) } == 0 {
        let v = unsafe { p.__bindgen_anon_1.mInt32 };
        if v > 0 {
            return v;
        }
    }
    default_val
}

unsafe fn query_source_i64(inst: &ExportInstance, ex_id: u32, sel: i32, default_val: i64) -> i64 {
    if inst.info_suite.is_null() {
        return default_val;
    }
    let Some(get_info) = (unsafe { (*inst.info_suite).GetExportSourceInfo }) else {
        return default_val;
    };
    let mut p: PrParam = unsafe { std::mem::zeroed() };
    if unsafe { get_info(ex_id, sel, &mut p) } == 0 {
        let v = unsafe { p.__bindgen_anon_1.mInt64 };
        if v > 0 {
            return v;
        }
    }
    default_val
}

unsafe fn query_source_f64(inst: &ExportInstance, ex_id: u32, sel: i32, default_val: f64) -> f64 {
    if inst.info_suite.is_null() {
        return default_val;
    }
    let Some(get_info) = (unsafe { (*inst.info_suite).GetExportSourceInfo }) else {
        return default_val;
    };
    let mut p: PrParam = unsafe { std::mem::zeroed() };
    if unsafe { get_info(ex_id, sel, &mut p) } == 0 {
        let v = unsafe { p.__bindgen_anon_1.mFloat64 };
        if v > 0.0 {
            return v;
        }
    }
    default_val
}

unsafe fn on_generate_default_params(rec: *mut exGenerateDefaultParamRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };

    if let Some(set_ver) = unsafe { (*inst.param_suite).SetParamsVersion } {
        let _ = unsafe { set_ver(ex_id, ARS_PARAM_VERSION) };
    }
    if let Some(add_mg) = unsafe { (*inst.param_suite).AddMultiGroup } {
        let mut gidx = 0u32;
        let _ = unsafe { add_mg(ex_id, &mut gidx) };
    }

    unsafe {
        inst.add_group(ex_id, P_TOP_GROUP, P_VIDEO_TAB, "Video");
        inst.add_group(ex_id, P_TOP_GROUP, P_AUDIO_TAB, "Audio");
        inst.add_group(ex_id, P_VIDEO_TAB, P_ARS_VIDEO, "Ars Render");
        inst.add_group(ex_id, P_VIDEO_TAB, P_BASIC_VIDEO, "Basic Video Settings");
        inst.add_group(ex_id, P_AUDIO_TAB, P_BASIC_AUDIO, "Audio Settings");

        // Ars Render settings
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_int_param(P_CONTAINER, CONT_MP4, 0, 4, false),
        );
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_int_param(P_CODEC, CODEC_H264, 0, 5, false),
        );
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_int_param(P_ENCODER, ENC_AUTO_GPU, 0, 1, false),
        );
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_int_param(P_RATE_MODE, RATE_CQ, 0, 2, false),
        );
        inst.add_param(ex_id, P_ARS_VIDEO, &make_int_param(P_CQ, 18, 0, 51, true));
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_float_param(P_BITRATE, 20.0, 1.0, 400.0),
        );
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_float_param(P_TARGET_MB, 25.0, 1.0, 16384.0),
        );
        inst.add_param(
            ex_id,
            P_ARS_VIDEO,
            &make_int_param(P_COLOR, PIX_8BIT_420, 0, 2, false),
        );
        inst.add_param(ex_id, P_ARS_VIDEO, &make_bool_param(P_FASTSTART, true));

        // Standard video settings initialized from sequence source
        let src_w = query_source_i32(inst, ex_id, kExportInfo_VideoWidth, 1920).clamp(16, 8192);
        let src_h = query_source_i32(inst, ex_id, kExportInfo_VideoHeight, 1080).clamp(16, 8192);
        let mut tps: i64 = 254_016_000_000;
        if !inst.time_suite.is_null()
            && let Some(get_tps) = (*inst.time_suite).GetTicksPerSecond
        {
            let _ = get_tps(&mut tps);
        }
        let default_fps = tps / 30;
        let src_fps = query_source_i64(inst, ex_id, kExportInfo_VideoFrameRate, default_fps);
        let src_par_n = query_source_i32(inst, ex_id, kExportInfo_PixelAspectNumerator, 1);
        let src_par_d = query_source_i32(inst, ex_id, kExportInfo_PixelAspectDenominator, 1);

        inst.add_param(
            ex_id,
            P_BASIC_VIDEO,
            &make_int_param(P_WIDTH, src_w, 16, 8192, false),
        );
        inst.add_param(
            ex_id,
            P_BASIC_VIDEO,
            &make_int_param(P_HEIGHT, src_h, 16, 8192, false),
        );

        let mut fps_p = exNewParamInfo::default();
        write_cstr_fixed(&mut fps_p.identifier, "ADBEVideoFPS");
        fps_p.paramType = exParamType_ticksFrameRate;
        fps_p.paramValues.set_i64(src_fps);
        fps_p.paramValues.set_min_i64(1);
        fps_p.paramValues.set_max_i64(tps);
        inst.add_param(ex_id, P_BASIC_VIDEO, &fps_p);

        let mut par_p = exNewParamInfo::default();
        write_cstr_fixed(&mut par_p.identifier, "ADBEVideoAspect");
        par_p.paramType = exParamType_ratio;
        par_p.paramValues.set_ratio(src_par_n, src_par_d);
        par_p.paramValues.set_min_ratio(1, 4);
        par_p.paramValues.set_max_ratio(4, 1);
        inst.add_param(ex_id, P_BASIC_VIDEO, &par_p);

        inst.add_param(
            ex_id,
            P_BASIC_VIDEO,
            &make_int_param(P_FIELD, 0, 0, 2, false),
        );

        // Audio settings
        let src_sr = query_source_f64(inst, ex_id, kExportInfo_AudioSampleRate, 48000.0);
        let src_ch = query_source_i32(
            inst,
            ex_id,
            kExportInfo_AudioChannelsType,
            PrAudioChannelType_kPrAudioChannelType_Stereo,
        );
        inst.add_param(
            ex_id,
            P_BASIC_AUDIO,
            &make_int_param(P_AUD_CODEC, AUD_AAC, 0, 2, false),
        );
        inst.add_param(
            ex_id,
            P_BASIC_AUDIO,
            &make_int_param(P_AUD_KBPS, 256, 64, 512, false),
        );
        inst.add_param(
            ex_id,
            P_BASIC_AUDIO,
            &make_float_param(P_AUD_RATE, src_sr, 8000.0, 96000.0),
        );
        inst.add_param(
            ex_id,
            P_BASIC_AUDIO,
            &make_int_param(P_AUD_CH, src_ch, 1, 3, false),
        );
    }

    exportReturn_ErrNone
}

unsafe fn sync_param_visibility_and_choices(inst: &ExportInstance, ex_id: u32) {
    let cont = unsafe { inst.get_param(ex_id, P_CONTAINER) }.get_i32();
    let mut codec_p = unsafe { inst.get_param(ex_id, P_CODEC) };
    let mut codec = codec_p.get_i32();

    let valid_codecs: &[(i32, &str)] = match cont {
        CONT_MP4 => &[
            (CODEC_H264, "H.264"),
            (CODEC_H265, "H.265 (HEVC)"),
            (CODEC_AV1, "AV1"),
        ],
        CONT_WEBM => &[(CODEC_VP9, "VP9"), (CODEC_AV1, "AV1")],
        CONT_MKV => &[
            (CODEC_H264, "H.264"),
            (CODEC_H265, "H.265 (HEVC)"),
            (CODEC_AV1, "AV1"),
            (CODEC_VP9, "VP9"),
        ],
        CONT_MOV => &[
            (CODEC_PRORES_422, "ProRes 422 HQ"),
            (CODEC_PRORES_4444, "ProRes 4444 (Alpha)"),
            (CODEC_H264, "H.264"),
            (CODEC_H265, "H.265 (HEVC)"),
        ],
        _ => &[(CODEC_H264, "GIF Palette")],
    };
    unsafe { inst.set_choices_i32(ex_id, P_CODEC, valid_codecs) };
    if !valid_codecs.iter().any(|(c, _)| *c == codec) {
        codec = valid_codecs[0].0;
        codec_p.set_i32(codec);
    }
    codec_p.hidden = i32::from(cont == CONT_GIF);
    unsafe { inst.set_param(ex_id, P_CODEC, &codec_p) };

    let is_prores = matches!(codec, CODEC_PRORES_422 | CODEC_PRORES_4444);
    let is_gif = cont == CONT_GIF;
    let supports_gpu = !is_gif && matches!(codec, CODEC_H264 | CODEC_H265 | CODEC_AV1);

    let mut enc_p = unsafe { inst.get_param(ex_id, P_ENCODER) };
    enc_p.hidden = i32::from(!supports_gpu);
    unsafe { inst.set_param(ex_id, P_ENCODER, &enc_p) };

    let mut rm_p = unsafe { inst.get_param(ex_id, P_RATE_MODE) };
    rm_p.hidden = i32::from(is_gif || is_prores);
    let rm = rm_p.get_i32();
    unsafe { inst.set_param(ex_id, P_RATE_MODE, &rm_p) };

    let mut cq_p = unsafe { inst.get_param(ex_id, P_CQ) };
    cq_p.hidden = i32::from(is_gif || is_prores || rm != RATE_CQ);
    unsafe { inst.set_param(ex_id, P_CQ, &cq_p) };

    let mut br_p = unsafe { inst.get_param(ex_id, P_BITRATE) };
    br_p.hidden = i32::from(is_gif || is_prores || rm != RATE_BITRATE);
    unsafe { inst.set_param(ex_id, P_BITRATE, &br_p) };

    let mut tgt_p = unsafe { inst.get_param(ex_id, P_TARGET_MB) };
    tgt_p.hidden = i32::from(is_gif || is_prores || rm != RATE_TARGET_MB);
    unsafe { inst.set_param(ex_id, P_TARGET_MB, &tgt_p) };

    let mut col_p = unsafe { inst.get_param(ex_id, P_COLOR) };
    col_p.hidden = i32::from(is_gif || is_prores);
    unsafe { inst.set_param(ex_id, P_COLOR, &col_p) };

    let mut fs_p = unsafe { inst.get_param(ex_id, P_FASTSTART) };
    fs_p.hidden = i32::from(cont != CONT_MP4 && cont != CONT_MOV);
    unsafe { inst.set_param(ex_id, P_FASTSTART, &fs_p) };

    let valid_aud: &[(i32, &str)] = match cont {
        CONT_WEBM => &[(AUD_OPUS, "Opus")],
        CONT_MKV => &[
            (AUD_AAC, "AAC"),
            (AUD_OPUS, "Opus"),
            (AUD_PCM, "PCM (Lossless)"),
        ],
        CONT_MOV => &[(AUD_PCM, "PCM (Lossless)"), (AUD_AAC, "AAC")],
        _ => &[(AUD_AAC, "AAC")],
    };
    let mut ac_p = unsafe { inst.get_param(ex_id, P_AUD_CODEC) };
    let mut ac = ac_p.get_i32();
    unsafe { inst.set_choices_i32(ex_id, P_AUD_CODEC, valid_aud) };
    if !valid_aud.iter().any(|(a, _)| *a == ac) {
        ac = valid_aud[0].0;
        ac_p.set_i32(ac);
    }
    ac_p.hidden = i32::from(is_gif);
    unsafe { inst.set_param(ex_id, P_AUD_CODEC, &ac_p) };

    let mut ak_p = unsafe { inst.get_param(ex_id, P_AUD_KBPS) };
    ak_p.hidden = i32::from(is_gif || ac == AUD_PCM);
    unsafe { inst.set_param(ex_id, P_AUD_KBPS, &ak_p) };
}

unsafe fn on_post_process_params(rec: *mut exPostProcessParamsRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };
    let hw = cached_hw_encoders();
    let gpu_label = match hw.h264_gpu.or(hw.h265_gpu).or(hw.av1_gpu) {
        Some(v) => format!("GPU ({})", v.label()),
        None => "GPU (Auto)".to_owned(),
    };

    let mut tps: i64 = 254_016_000_000;
    if !inst.time_suite.is_null()
        && let Some(get_tps) = unsafe { (*inst.time_suite).GetTicksPerSecond }
    {
        let _ = unsafe { get_tps(&mut tps) };
    }

    unsafe {
        inst.set_name(ex_id, P_ARS_VIDEO, "Ars Render");
        inst.set_name(ex_id, P_BASIC_VIDEO, "Basic Video Settings");
        inst.set_name(ex_id, P_BASIC_AUDIO, "Audio Settings");

        inst.set_name(ex_id, P_CONTAINER, "Container");
        inst.set_choices_i32(
            ex_id,
            P_CONTAINER,
            &[
                (CONT_MP4, "MP4"),
                (CONT_WEBM, "WebM"),
                (CONT_MKV, "MKV"),
                (CONT_MOV, "MOV"),
                (CONT_GIF, "GIF"),
            ],
        );

        inst.set_name(ex_id, P_CODEC, "Codec");
        inst.set_name(ex_id, P_ENCODER, "Encoder");
        inst.set_choices_i32(
            ex_id,
            P_ENCODER,
            &[(ENC_AUTO_GPU, &gpu_label), (ENC_CPU, "CPU")],
        );

        inst.set_name(ex_id, P_RATE_MODE, "Rate Control");
        inst.set_choices_i32(
            ex_id,
            P_RATE_MODE,
            &[
                (RATE_CQ, "Quality (CQ)"),
                (RATE_BITRATE, "Bitrate (Mbps)"),
                (RATE_TARGET_MB, "Target Size (MB)"),
            ],
        );

        inst.set_name(ex_id, P_CQ, "Quality (CQ)");
        inst.set_name(ex_id, P_BITRATE, "Bitrate (Mbps)");
        inst.set_name(ex_id, P_TARGET_MB, "Target Size (MB)");
        inst.set_name(ex_id, P_COLOR, "Color Depth");
        inst.set_choices_i32(
            ex_id,
            P_COLOR,
            &[
                (PIX_8BIT_420, "8-bit 4:2:0"),
                (PIX_10BIT_420, "10-bit 4:2:0"),
                (PIX_8BIT_444, "8-bit 4:4:4"),
            ],
        );
        inst.set_name(ex_id, P_FASTSTART, "Faststart (Web streaming)");

        inst.set_name(ex_id, P_WIDTH, "Width");
        inst.set_name(ex_id, P_HEIGHT, "Height");
        inst.set_name(ex_id, P_FPS, "Frame Rate");
        inst.set_choices_i64(
            ex_id,
            P_FPS,
            &[
                ((tps as f64 / 23.976).round() as i64, "23.976"),
                (tps / 24, "24"),
                (tps / 25, "25"),
                ((tps as f64 / 29.97).round() as i64, "29.97"),
                (tps / 30, "30"),
                (tps / 50, "50"),
                ((tps as f64 / 59.94).round() as i64, "59.94"),
                (tps / 60, "60"),
            ],
        );
        inst.set_name(ex_id, P_ASPECT, "Aspect");
        inst.set_choices_ratio(
            ex_id,
            P_ASPECT,
            &[
                ((1, 1), "Square Pixels (1.0)"),
                ((4, 3), "4:3"),
                ((16, 9), "16:9"),
            ],
        );
        inst.set_name(ex_id, P_FIELD, "Field Order");
        inst.set_choices_i32(ex_id, P_FIELD, &[(0, "Progressive")]);

        inst.set_name(ex_id, P_AUD_CODEC, "Audio Codec");
        inst.set_name(ex_id, P_AUD_KBPS, "Audio Bitrate");
        inst.set_choices_i32(
            ex_id,
            P_AUD_KBPS,
            &[
                (128, "128 kbps"),
                (192, "192 kbps"),
                (256, "256 kbps"),
                (320, "320 kbps"),
            ],
        );
        inst.set_name(ex_id, P_AUD_RATE, "Sample Rate");
        inst.set_choices_f64(
            ex_id,
            P_AUD_RATE,
            &[(44100.0, "44100 Hz"), (48000.0, "48000 Hz")],
        );
        inst.set_name(ex_id, P_AUD_CH, "Channels");
        inst.set_choices_i32(
            ex_id,
            P_AUD_CH,
            &[
                (PrAudioChannelType_kPrAudioChannelType_Mono, "Mono"),
                (PrAudioChannelType_kPrAudioChannelType_Stereo, "Stereo"),
                (PrAudioChannelType_kPrAudioChannelType_51, "5.1"),
            ],
        );

        sync_param_visibility_and_choices(inst, ex_id);
    }

    exportReturn_ErrNone
}

unsafe fn on_validate_param_changed(rec: *mut exParamChangedRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };
    let changed = read_cstr_slice(unsafe { &(*rec).changedParamIdentifier });
    if matches!(
        changed.as_str(),
        "ArsContainer" | "ArsVideoCodec" | "ArsRateMode" | "ArsAudioCodec"
    ) {
        unsafe {
            sync_param_visibility_and_choices(inst, ex_id);
            (*rec).rebuildAllParams = 1;
        }
    }
    exportReturn_ErrNone
}

unsafe fn on_query_extension(rec: *mut exQueryExportFileExtensionRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };
    let cont = unsafe { inst.get_param(ex_id, P_CONTAINER) }.get_i32();
    let ext = match cont {
        CONT_WEBM => "webm",
        CONT_MKV => "mkv",
        CONT_MOV => "mov",
        CONT_GIF => "gif",
        _ => "mp4",
    };
    let mut out = [0u16; 256];
    write_utf16_fixed(&mut out, ext);
    unsafe {
        (*rec).outFileExtension = out;
    }
    exportReturn_ErrNone
}

unsafe fn on_get_param_summary(rec: *mut exParamSummaryRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };
    let hw = cached_hw_encoders();
    let cont = unsafe { inst.get_param(ex_id, P_CONTAINER) }.get_i32();
    let codec = unsafe { inst.get_param(ex_id, P_CODEC) }.get_i32();
    let enc = unsafe { inst.get_param(ex_id, P_ENCODER) }.get_i32();
    let w = unsafe { inst.get_param(ex_id, P_WIDTH) }.get_i32();
    let h = unsafe { inst.get_param(ex_id, P_HEIGHT) }.get_i32();
    let rm = unsafe { inst.get_param(ex_id, P_RATE_MODE) }.get_i32();
    let cq = unsafe { inst.get_param(ex_id, P_CQ) }.get_i32();
    let br = unsafe { inst.get_param(ex_id, P_BITRATE) }.get_f64();
    let tgt = unsafe { inst.get_param(ex_id, P_TARGET_MB) }.get_f64();

    let cont_s = match cont {
        CONT_WEBM => "WebM",
        CONT_MKV => "MKV",
        CONT_MOV => "MOV",
        CONT_GIF => "GIF",
        _ => "MP4",
    };
    let codec_s = match codec {
        CODEC_H265 => "H.265",
        CODEC_AV1 => "AV1",
        CODEC_VP9 => "VP9",
        CODEC_PRORES_422 => "ProRes 422 HQ",
        CODEC_PRORES_4444 => "ProRes 4444",
        _ => "H.264",
    };
    let badge = resolved_encoder_badge(codec, enc, hw);
    let rate_s = match rm {
        RATE_BITRATE => format!("{br:.0} Mbps"),
        RATE_TARGET_MB => format!("~{tgt:.0} MB"),
        _ => format!("CQ {cq}"),
    };
    let vs = if cont == CONT_GIF {
        format!("Animated GIF, {w}x{h}")
    } else if matches!(codec, CODEC_PRORES_422 | CODEC_PRORES_4444) {
        format!("{cont_s} {codec_s}, {w}x{h}")
    } else {
        format!("{cont_s} {codec_s} ({badge}), {w}x{h}, {rate_s}")
    };

    let ac = unsafe { inst.get_param(ex_id, P_AUD_CODEC) }.get_i32();
    let ak = unsafe { inst.get_param(ex_id, P_AUD_KBPS) }.get_i32();
    let sr = unsafe { inst.get_param(ex_id, P_AUD_RATE) }.get_f64() as i32;
    let as_ = if cont == CONT_GIF {
        String::new()
    } else if ac == AUD_PCM {
        format!("PCM 16-bit, {sr} Hz")
    } else {
        let name = if ac == AUD_OPUS { "Opus" } else { "AAC" };
        format!("{name} {ak} kbps, {sr} Hz")
    };

    let mut vw = [0u16; 256];
    let mut aw = [0u16; 256];
    let mut bw = [0u16; 256];
    write_utf16_fixed(&mut vw, &vs);
    write_utf16_fixed(&mut aw, &as_);
    write_utf16_fixed(&mut bw, "");
    unsafe {
        (*rec).videoSummary = vw;
        (*rec).audioSummary = aw;
        (*rec).bitrateSummary = bw;
    }
    exportReturn_ErrNone
}

unsafe fn on_query_output_settings(rec: *mut exQueryOutputSettingsRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };

    if unsafe { (*rec).inExportVideo } != 0 {
        let w = unsafe { inst.get_param(ex_id, P_WIDTH) }
            .get_i32()
            .clamp(16, 8192);
        let h = unsafe { inst.get_param(ex_id, P_HEIGHT) }
            .get_i32()
            .clamp(16, 8192);
        let fps = unsafe { inst.get_param(ex_id, P_FPS) }.get_i64().max(1);
        let (an, ad) = unsafe { inst.get_param(ex_id, P_ASPECT) }.get_ratio();
        let field = unsafe { inst.get_param(ex_id, P_FIELD) }.get_i32();
        unsafe {
            (*rec).outVideoWidth = w;
            (*rec).outVideoHeight = h;
            (*rec).outVideoFrameRate = fps;
            (*rec).outVideoAspectNum = an.max(1);
            (*rec).outVideoAspectDen = ad.max(1);
            (*rec).outVideoFieldType = field;
        }
    }
    if unsafe { (*rec).inExportAudio } != 0 {
        let sr = unsafe { inst.get_param(ex_id, P_AUD_RATE) }.get_f64();
        let ch = unsafe { inst.get_param(ex_id, P_AUD_CH) }.get_i32();
        unsafe {
            (*rec).outAudioSampleRate = if sr > 0.0 { sr } else { 48000.0 };
            (*rec).outAudioSampleType = PrAudioSampleType_kPrAudioSampleType_32BitFloat;
            (*rec).outAudioChannelType = if ch > 0 {
                ch
            } else {
                PrAudioChannelType_kPrAudioChannelType_Stereo
            };
        }
    }
    unsafe {
        (*rec).outBitratePerSecond = 0;
    }
    exportReturn_ErrNone
}

fn resolved_encoder_badge(codec: i32, enc_mode: i32, hw: HwEncoders) -> &'static str {
    if enc_mode == ENC_CPU {
        return "CPU";
    }
    let gpu = match codec {
        CODEC_H264 => hw.h264_gpu,
        CODEC_H265 => hw.h265_gpu,
        CODEC_AV1 => hw.av1_gpu,
        _ => None,
    };
    gpu.map_or("CPU", GpuVendor::label)
}

struct TempFileGuard(Option<PathBuf>);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Ensures spawned FFmpeg child is always killed & reaped on early error/panic.
struct ChildGuard(Option<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

unsafe fn on_export(rec: *mut exDoExportRec) -> i32 {
    if rec.is_null() {
        return exportReturn_InternalError;
    }
    let ex_id = unsafe { (*rec).exporterPluginID };
    let priv_ptr = unsafe { (*rec).privateData };
    if priv_ptr.is_null() {
        return exportReturn_InternalError;
    }
    let inst = unsafe { &*(priv_ptr as *const ExportInstance) };
    let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
        log_line("Ars Render export failed: ffmpeg.exe not found");
        return exportReturn_InternalError;
    };

    // Validate render & PPix suites before doing any work or spawning processes
    if inst.render_suite.is_null() || inst.ppix_suite.is_null() {
        return exportReturn_InternalError;
    }
    let Some(make_vid) = (unsafe { (*inst.render_suite).MakeVideoRenderer }) else {
        return exportReturn_InternalError;
    };
    let Some(rel_vid) = (unsafe { (*inst.render_suite).ReleaseVideoRenderer }) else {
        return exportReturn_InternalError;
    };
    let Some(render_frame) = (unsafe { (*inst.render_suite).RenderVideoFrame }) else {
        return exportReturn_InternalError;
    };
    let Some(get_pixels) = (unsafe { (*inst.ppix_suite).GetPixels }) else {
        return exportReturn_InternalError;
    };
    let Some(get_rowbytes) = (unsafe { (*inst.ppix_suite).GetRowBytes }) else {
        return exportReturn_InternalError;
    };
    let Some(dispose_ppix) = (unsafe { (*inst.ppix_suite).Dispose }) else {
        return exportReturn_InternalError;
    };

    // 1. Resolve output path from Premiere's fileObject
    let mut path_buf = [0u16; 1024];
    let mut path_len: i32 = path_buf.len() as i32;
    let Some(get_path) = (unsafe { (*inst.file_suite).GetPlatformPath }) else {
        return exportReturn_InternalError;
    };
    let file_obj = unsafe { (*rec).fileObject };
    if unsafe { get_path(file_obj, &mut path_len, path_buf.as_mut_ptr()) } != 0 {
        return exportReturn_InternalError;
    }
    let out_path = PathBuf::from(unsafe { read_utf16_ptr(path_buf.as_ptr()) });
    if out_path.as_os_str().is_empty() {
        return exportReturn_InternalError;
    }

    // 2. Read export parameters
    let cont = unsafe { inst.get_param(ex_id, P_CONTAINER) }.get_i32();
    let codec = unsafe { inst.get_param(ex_id, P_CODEC) }.get_i32();
    let enc_mode = unsafe { inst.get_param(ex_id, P_ENCODER) }.get_i32();
    let rate_mode = unsafe { inst.get_param(ex_id, P_RATE_MODE) }.get_i32();
    let cq = unsafe { inst.get_param(ex_id, P_CQ) }
        .get_i32()
        .clamp(0, 51);
    let bitrate_mbps = unsafe { inst.get_param(ex_id, P_BITRATE) }
        .get_f64()
        .clamp(0.5, 400.0);
    let target_mb = unsafe { inst.get_param(ex_id, P_TARGET_MB) }
        .get_f64()
        .clamp(0.5, 16384.0);
    let color_depth = unsafe { inst.get_param(ex_id, P_COLOR) }.get_i32();
    let faststart = unsafe { inst.get_param(ex_id, P_FASTSTART) }.get_i32() != 0;
    let w = (unsafe { inst.get_param(ex_id, P_WIDTH) }
        .get_i32()
        .clamp(16, 8192)
        & !1) as u32;
    let h = (unsafe { inst.get_param(ex_id, P_HEIGHT) }
        .get_i32()
        .clamp(16, 8192)
        & !1) as u32;
    let ticks_per_frame = unsafe { inst.get_param(ex_id, P_FPS) }.get_i64().max(1);
    let (par_n, par_d) = unsafe { inst.get_param(ex_id, P_ASPECT) }.get_ratio();
    let field_type = unsafe { inst.get_param(ex_id, P_FIELD) }.get_i32();
    let aud_codec = unsafe { inst.get_param(ex_id, P_AUD_CODEC) }.get_i32();
    let aud_kbps = unsafe { inst.get_param(ex_id, P_AUD_KBPS) }
        .get_i32()
        .clamp(64, 512);
    let aud_sr = (unsafe { inst.get_param(ex_id, P_AUD_RATE) }.get_f64() as u32).clamp(8000, 96000);
    let raw_aud_ch_type = unsafe { inst.get_param(ex_id, P_AUD_CH) }.get_i32();
    let (aud_ch_type, aud_ch): (i32, u32) = match raw_aud_ch_type {
        PrAudioChannelType_kPrAudioChannelType_Mono => {
            (PrAudioChannelType_kPrAudioChannelType_Mono, 1)
        }
        PrAudioChannelType_kPrAudioChannelType_51 => (PrAudioChannelType_kPrAudioChannelType_51, 6),
        _ => (PrAudioChannelType_kPrAudioChannelType_Stereo, 2),
    };

    let mut tps: i64 = 254_016_000_000;
    if !inst.time_suite.is_null()
        && let Some(get_tps) = unsafe { (*inst.time_suite).GetTicksPerSecond }
    {
        let _ = unsafe { get_tps(&mut tps) };
    }
    let fps = (tps as f64 / ticks_per_frame as f64).clamp(1.0, 240.0);
    let start_time = unsafe { (*rec).startTime };
    let end_time = unsafe { (*rec).endTime };
    let total_ticks = (end_time - start_time).max(ticks_per_frame);
    let duration_secs = (total_ticks as f64 / tps as f64).max(0.05);
    let total_frames = ((total_ticks + ticks_per_frame - 1) / ticks_per_frame).max(1) as u64;
    let want_audio =
        unsafe { (*rec).exportAudio } != 0 && cont != CONT_GIF && !inst.audio_suite.is_null();

    // 3. Render audio into an RAII-guarded temp f32le file (if audio enabled)
    let mut temp_audio = TempFileGuard(None);
    if want_audio
        && let Some(make_aud) = unsafe { (*inst.audio_suite).MakeAudioRenderer }
        && let Some(rel_aud) = unsafe { (*inst.audio_suite).ReleaseAudioRenderer }
        && let Some(get_aud) = unsafe { (*inst.audio_suite).GetAudio }
        && let Some(get_blip) = unsafe { (*inst.audio_suite).GetMaxBlip }
    {
        let mut aud_id = 0u32;
        if unsafe {
            make_aud(
                ex_id,
                start_time,
                aud_ch_type,
                PrAudioSampleType_kPrAudioSampleType_32BitFloat,
                aud_sr as f32,
                &mut aud_id,
            )
        } == 0
        {
            let seq = AUDIO_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_path = std::env::temp_dir().join(format!(
                "ars-pr-aud-{}-{}-{}.f32",
                std::process::id(),
                ex_id,
                seq
            ));
            let mut audio_ok = false;
            if let Ok(file) = std::fs::File::create(&tmp_path) {
                temp_audio.0 = Some(tmp_path);
                let mut writer = BufWriter::with_capacity(256 * 1024, file);
                let mut max_blip = 4096u32;
                let _ = unsafe { get_blip(aud_id, ticks_per_frame, &mut max_blip) };
                let chunk = max_blip.clamp(512, 16384) as usize;
                let mut planes: Vec<Vec<f32>> =
                    (0..aud_ch as usize).map(|_| vec![0.0f32; chunk]).collect();
                let mut ptrs: Vec<*mut f32> = planes.iter_mut().map(|v| v.as_mut_ptr()).collect();
                let mut remaining = (duration_secs * aud_sr as f64).round() as usize;
                let mut interleaved = Vec::<u8>::with_capacity(chunk * aud_ch as usize * 4);
                let mut write_err = false;
                while remaining > 0 {
                    let n = remaining.min(chunk);
                    if unsafe { get_aud(aud_id, n as u32, ptrs.as_mut_ptr(), 1) } != 0 {
                        write_err = true;
                        break;
                    }
                    interleaved.clear();
                    for s in 0..n {
                        for plane in &planes {
                            interleaved.extend_from_slice(&plane[s].to_le_bytes());
                        }
                    }
                    if writer.write_all(&interleaved).is_err() {
                        write_err = true;
                        break;
                    }
                    remaining -= n;
                }
                if !write_err && writer.flush().is_ok() {
                    audio_ok = true;
                }
            }
            let _ = unsafe { rel_aud(ex_id, aud_id) };
            if !audio_ok {
                drop(temp_audio);
                temp_audio = TempFileGuard(None);
            }
        }
    }

    // 4. Create Premiere video renderer BEFORE spawning FFmpeg so failures never spawn orphans
    let mut vid_id = 0u32;
    if unsafe { make_vid(ex_id, &mut vid_id, ticks_per_frame) } != 0 {
        return exportReturn_InternalError;
    }

    // 5. Trim idle importer VRAM/DRAM caches before spawning FFmpeg so NVENC/Mercury gets headroom
    crate::media_engine::trim_all_idle_caches();
    let hw = cached_hw_encoders();
    let args = build_ffmpeg_args(
        w,
        h,
        fps,
        duration_secs,
        cont,
        codec,
        enc_mode,
        rate_mode,
        cq,
        bitrate_mbps,
        target_mb,
        color_depth,
        faststart,
        aud_codec,
        aud_kbps,
        aud_sr,
        aud_ch,
        temp_audio.0.as_deref(),
        &out_path,
        hw,
    );

    let mut cmd = Command::new(ffmpeg);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(ars::media::vram_cache::BACKGROUND_PROCESS_FLAGS);
    let Ok(mut child) = cmd.spawn() else {
        let _ = unsafe { rel_vid(ex_id, vid_id) };
        log_line("Ars Render failed to spawn ffmpeg");
        return exportReturn_InternalError;
    };
    let Some(ff_stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = unsafe { rel_vid(ex_id, vid_id) };
        return exportReturn_InternalError;
    };
    let mut child_guard = ChildGuard(Some(child));

    // 6. Double-buffered async 2 MB BufWriter thread + 2-frame recycler (flat RAM, minimal syscalls!)
    let frame_bytes = (w as usize) * (h as usize) * 4;
    let (tx_frame, rx_frame) = mpsc::sync_channel::<Vec<u8>>(1);
    let (tx_recycle, rx_recycle) = mpsc::sync_channel::<Vec<u8>>(2);
    for _ in 0..2 {
        let _ = tx_recycle.try_send(vec![0u8; frame_bytes]);
    }
    let writer_handle = std::thread::spawn(move || -> bool {
        let mut writer = BufWriter::with_capacity(2 * 1024 * 1024, ff_stdin);
        let mut ok = true;
        while let Ok(buf) = rx_frame.recv() {
            if ok && writer.write_all(&buf).is_err() {
                ok = false;
            }
            let _ = tx_recycle.try_send(buf);
        }
        let _ = writer.flush();
        ok
    });

    // 7. Render frames from Premiere Pro via SequenceRenderSuite
    let pix_fmt = PrPixelFormat_PrPixelFormat_BGRA_4444_8u;
    let max_qual = unsafe { (*rec).maximumRenderQuality } != 0;
    let mut render_params = SequenceRender_ParamsRec {
        inRequestedPixelFormatArray: &pix_fmt,
        inRequestedPixelFormatArrayCount: 1,
        inWidth: w as i32,
        inHeight: h as i32,
        inPixelAspectRatioNumerator: par_n.max(1),
        inPixelAspectRatioDenominator: par_d.max(1),
        inRenderQuality: if max_qual {
            PrRenderQuality_kPrRenderQuality_Max
        } else {
            PrRenderQuality_kPrRenderQuality_High
        },
        inFieldType: field_type,
        inDeinterlace: 0,
        inDeinterlaceQuality: PrRenderQuality_kPrRenderQuality_High,
        inCompositeOnBlack: i32::from(codec != CODEC_PRORES_4444),
    };

    let mut aborted = false;
    let mut failed = false;

    for f in 0..total_frames {
        let t = start_time + (f as i64) * ticks_per_frame;
        let mut ret_rec: SequenceRender_GetFrameReturnRec = unsafe { std::mem::zeroed() };
        let r_err = unsafe {
            render_frame(
                vid_id,
                t,
                &mut render_params,
                kRenderCacheType_None,
                &mut ret_rec,
            )
        };
        if r_err == exportReturn_Abort || r_err == suiteError_CompilerCompileAbort {
            aborted = true;
            break;
        }
        if r_err != 0 || ret_rec.outFrame.is_null() {
            failed = true;
            break;
        }

        let ppix: PPixHand = ret_rec.outFrame;
        let mut src_ptr: *mut i8 = ptr::null_mut();
        let mut rb: i32 = 0;
        let _ = unsafe {
            get_pixels(
                ppix,
                PrPPixBufferAccess_PrPPixBufferAccess_ReadOnly,
                &mut src_ptr,
            )
        };
        let _ = unsafe { get_rowbytes(ppix, &mut rb) };

        let mut buf = rx_recycle.recv().unwrap_or_else(|_| vec![0u8; frame_bytes]);
        let copied = unsafe {
            copy_ppix_to_bgra_top_down(src_ptr.cast::<u8>(), &mut buf, w as usize, h as usize, rb)
        };
        // Dispose Premiere's PPix immediately to keep host RAM flat!
        let _ = unsafe { dispose_ppix(ppix) };

        if !copied || tx_frame.send(buf).is_err() {
            failed = true;
            break;
        }

        if !inst.progress_suite.is_null()
            && let Some(update_prog) = unsafe { (*inst.progress_suite).UpdateProgressPercent }
        {
            let pct = ((f + 1) as f32 / total_frames as f32).clamp(0.0, 1.0);
            let p_err = unsafe { update_prog(ex_id, pct) };
            if p_err == suiteError_ExporterSuspended {
                if let Some(wait_res) = unsafe { (*inst.progress_suite).WaitForResume } {
                    let _ = unsafe { wait_res(ex_id) };
                }
            } else if p_err == exportReturn_Abort || p_err == suiteError_CompilerCompileAbort {
                aborted = true;
                break;
            }
        }
    }

    let _ = unsafe { rel_vid(ex_id, vid_id) };
    drop(tx_frame);
    let write_ok = writer_handle.join().unwrap_or(false);

    if aborted {
        drop(child_guard);
        let _ = std::fs::remove_file(&out_path);
        return exportReturn_Abort;
    }

    let status_ok = child_guard
        .0
        .take()
        .is_some_and(|mut c| c.wait().is_ok_and(|s| s.success()));
    if failed || !write_ok || !status_ok {
        log_line("Ars Render export finished with FFmpeg/render error");
        return exportReturn_InternalError;
    }
    exportReturn_ErrNone
}

#[allow(clippy::too_many_arguments)]
fn build_ffmpeg_args(
    w: u32,
    h: u32,
    fps: f64,
    duration_secs: f64,
    cont: i32,
    codec: i32,
    enc_mode: i32,
    rate_mode: i32,
    cq: i32,
    bitrate_mbps: f64,
    target_mb: f64,
    color_depth: i32,
    faststart: bool,
    aud_codec: i32,
    aud_kbps: i32,
    aud_sr: u32,
    aud_ch: u32,
    audio_file: Option<&Path>,
    out_path: &Path,
    hw: HwEncoders,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "bgra".into(),
        "-s".into(),
        format!("{w}x{h}"),
        "-r".into(),
        format!("{fps:.6}"),
        "-i".into(),
        "pipe:0".into(),
    ];

    if let Some(af) = audio_file {
        a.extend([
            "-f".into(),
            "f32le".into(),
            "-ar".into(),
            aud_sr.to_string(),
            "-ac".into(),
            aud_ch.to_string(),
            "-i".into(),
            ars::media::ffmpeg::ffmpeg_file_arg(af)
                .to_string_lossy()
                .into_owned(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "1:a:0".into(),
        ]);
    } else {
        a.extend(["-map".into(), "0:v:0".into(), "-an".into()]);
    }

    if cont == CONT_GIF {
        a.extend([
            "-vf".into(),
            "split[s0][s1];[s0]palettegen=max_colors=256[p];[s1][p]paletteuse=dither=sierra2_4a"
                .into(),
            "-loop".into(),
            "0".into(),
            ars::media::ffmpeg::ffmpeg_file_arg(out_path)
                .to_string_lossy()
                .into_owned(),
        ]);
        return a;
    }

    // Exact BT.709 RGB->YUV matrix conversion and color metadata tagging (prevents gamma washout).
    let bt709_vf = if codec == CODEC_PRORES_4444 {
        "scale=out_color_matrix=bt709:out_range=tv:flags=bilinear+accurate_rnd,format=yuva444p10le"
    } else {
        "scale=out_color_matrix=bt709:out_range=tv:flags=bilinear+accurate_rnd"
    };
    a.extend([
        "-vf".into(),
        bt709_vf.into(),
        "-colorspace".into(),
        "bt709".into(),
        "-color_primaries".into(),
        "bt709".into(),
        "-color_trc".into(),
        "bt709".into(),
        "-color_range".into(),
        "tv".into(),
    ]);

    let eff_kbps = match rate_mode {
        RATE_BITRATE => (bitrate_mbps * 1000.0).round() as u32,
        RATE_TARGET_MB => {
            let total_bits = target_mb * 8.0 * 1024.0 * 1024.0 * 0.97;
            let aud_bits = if audio_file.is_some() {
                if aud_codec == AUD_PCM {
                    aud_sr as f64 * aud_ch as f64 * 16.0 * duration_secs
                } else {
                    aud_kbps as f64 * 1000.0 * duration_secs
                }
            } else {
                0.0
            };
            (((total_bits - aud_bits).max(200_000.0) / duration_secs) / 1000.0).round() as u32
        }
        _ => 0,
    };

    let want_gpu = enc_mode == ENC_AUTO_GPU;
    let gpu_vendor = if want_gpu {
        match codec {
            CODEC_H264 => hw.h264_gpu,
            CODEC_H265 => hw.h265_gpu,
            CODEC_AV1 => hw.av1_gpu,
            _ => None,
        }
    } else {
        None
    };

    if gpu_vendor.is_some() {
        a.extend([
            "-filter_threads".into(),
            "2".into(),
            "-threads".into(),
            "2".into(),
        ]);
    } else {
        let enc_threads = ars::media::vram_cache::recommended_encode_threads().to_string();
        a.extend([
            "-filter_threads".into(),
            "2".into(),
            "-threads".into(),
            enc_threads,
        ]);
    }

    let out_pix = match (codec, color_depth) {
        (CODEC_PRORES_4444, _) => "yuva444p10le",
        (CODEC_PRORES_422, _) => "yuv422p10le",
        (_, PIX_10BIT_420) => "yuv420p10le",
        (_, PIX_8BIT_444) => "yuv444p",
        _ => "yuv420p",
    };

    match codec {
        CODEC_PRORES_422 => {
            a.extend([
                "-c:v".into(),
                "prores_ks".into(),
                "-profile:v".into(),
                "3".into(),
                "-pix_fmt".into(),
                out_pix.into(),
            ]);
        }
        CODEC_PRORES_4444 => {
            a.extend([
                "-c:v".into(),
                "prores_ks".into(),
                "-profile:v".into(),
                "4".into(),
                "-pix_fmt".into(),
                out_pix.into(),
            ]);
        }
        CODEC_VP9 => {
            a.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-pix_fmt".into(),
                out_pix.into(),
                "-row-mt".into(),
                "1".into(),
            ]);
            if eff_kbps > 0 {
                a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
            } else {
                a.extend(["-crf".into(), cq.to_string(), "-b:v".into(), "0".into()]);
            }
        }
        CODEC_AV1 => match gpu_vendor {
            Some(GpuVendor::Nvenc) => {
                a.extend([
                    "-c:v".into(),
                    "av1_nvenc".into(),
                    "-preset".into(),
                    "p5".into(),
                    "-pix_fmt".into(),
                    if color_depth == PIX_10BIT_420 {
                        "p010le"
                    } else {
                        "yuv420p"
                    }
                    .into(),
                ]);
                if eff_kbps > 0 {
                    a.extend([
                        "-rc".into(),
                        "vbr".into(),
                        "-b:v".into(),
                        format!("{eff_kbps}k"),
                    ]);
                } else {
                    a.extend([
                        "-rc".into(),
                        "vbr".into(),
                        "-cq".into(),
                        cq.to_string(),
                        "-b:v".into(),
                        "0".into(),
                    ]);
                }
            }
            Some(GpuVendor::Qsv) => {
                a.extend([
                    "-c:v".into(),
                    "av1_qsv".into(),
                    "-pix_fmt".into(),
                    "nv12".into(),
                ]);
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend(["-global_quality".into(), cq.to_string()]);
                }
            }
            Some(GpuVendor::Amf) => {
                a.extend([
                    "-c:v".into(),
                    "av1_amf".into(),
                    "-pix_fmt".into(),
                    "nv12".into(),
                ]);
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend([
                        "-rc".into(),
                        "cqp".into(),
                        "-qp_i".into(),
                        cq.to_string(),
                        "-qp_p".into(),
                        cq.to_string(),
                    ]);
                }
            }
            None => {
                if hw.av1_has_svt {
                    a.extend([
                        "-c:v".into(),
                        "libsvtav1".into(),
                        "-preset".into(),
                        "6".into(),
                        "-pix_fmt".into(),
                        out_pix.into(),
                    ]);
                } else {
                    a.extend([
                        "-c:v".into(),
                        "libaom-av1".into(),
                        "-cpu-used".into(),
                        "6".into(),
                        "-pix_fmt".into(),
                        out_pix.into(),
                    ]);
                }
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend(["-crf".into(), cq.to_string()]);
                }
            }
        },
        CODEC_H265 => {
            let add_hvc1_tag = cont == CONT_MP4 || cont == CONT_MOV;
            match gpu_vendor {
                Some(GpuVendor::Nvenc) => {
                    a.extend([
                        "-c:v".into(),
                        "hevc_nvenc".into(),
                        "-preset".into(),
                        "p5".into(),
                        "-pix_fmt".into(),
                        if color_depth == PIX_10BIT_420 {
                            "p010le"
                        } else {
                            "yuv420p"
                        }
                        .into(),
                    ]);
                    if add_hvc1_tag {
                        a.extend(["-tag:v".into(), "hvc1".into()]);
                    }
                    if eff_kbps > 0 {
                        a.extend([
                            "-rc".into(),
                            "vbr".into(),
                            "-b:v".into(),
                            format!("{eff_kbps}k"),
                        ]);
                    } else {
                        a.extend([
                            "-rc".into(),
                            "vbr".into(),
                            "-cq".into(),
                            cq.to_string(),
                            "-b:v".into(),
                            "0".into(),
                        ]);
                    }
                }
                Some(GpuVendor::Qsv) => {
                    a.extend([
                        "-c:v".into(),
                        "hevc_qsv".into(),
                        "-pix_fmt".into(),
                        "nv12".into(),
                    ]);
                    if add_hvc1_tag {
                        a.extend(["-tag:v".into(), "hvc1".into()]);
                    }
                    if eff_kbps > 0 {
                        a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                    } else {
                        a.extend(["-global_quality".into(), cq.to_string()]);
                    }
                }
                Some(GpuVendor::Amf) => {
                    a.extend([
                        "-c:v".into(),
                        "hevc_amf".into(),
                        "-pix_fmt".into(),
                        "nv12".into(),
                    ]);
                    if add_hvc1_tag {
                        a.extend(["-tag:v".into(), "hvc1".into()]);
                    }
                    if eff_kbps > 0 {
                        a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                    } else {
                        a.extend([
                            "-rc".into(),
                            "cqp".into(),
                            "-qp_i".into(),
                            cq.to_string(),
                            "-qp_p".into(),
                            cq.to_string(),
                        ]);
                    }
                }
                None => {
                    a.extend([
                        "-c:v".into(),
                        "libx265".into(),
                        "-preset".into(),
                        "medium".into(),
                        "-pix_fmt".into(),
                        out_pix.into(),
                    ]);
                    if add_hvc1_tag {
                        a.extend(["-tag:v".into(), "hvc1".into()]);
                    }
                    if eff_kbps > 0 {
                        a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                    } else {
                        a.extend(["-crf".into(), cq.to_string()]);
                    }
                }
            }
        }
        _ => match gpu_vendor {
            Some(GpuVendor::Nvenc) => {
                a.extend([
                    "-c:v".into(),
                    "h264_nvenc".into(),
                    "-preset".into(),
                    "p5".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
                if eff_kbps > 0 {
                    a.extend([
                        "-rc".into(),
                        "vbr".into(),
                        "-b:v".into(),
                        format!("{eff_kbps}k"),
                    ]);
                } else {
                    a.extend([
                        "-rc".into(),
                        "vbr".into(),
                        "-cq".into(),
                        cq.to_string(),
                        "-b:v".into(),
                        "0".into(),
                    ]);
                }
            }
            Some(GpuVendor::Qsv) => {
                a.extend([
                    "-c:v".into(),
                    "h264_qsv".into(),
                    "-pix_fmt".into(),
                    "nv12".into(),
                ]);
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend(["-global_quality".into(), cq.to_string()]);
                }
            }
            Some(GpuVendor::Amf) => {
                a.extend([
                    "-c:v".into(),
                    "h264_amf".into(),
                    "-pix_fmt".into(),
                    "nv12".into(),
                ]);
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend([
                        "-rc".into(),
                        "cqp".into(),
                        "-qp_i".into(),
                        cq.to_string(),
                        "-qp_p".into(),
                        cq.to_string(),
                    ]);
                }
            }
            None => {
                a.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    "medium".into(),
                    "-pix_fmt".into(),
                    out_pix.into(),
                ]);
                if eff_kbps > 0 {
                    a.extend(["-b:v".into(), format!("{eff_kbps}k")]);
                } else {
                    a.extend(["-crf".into(), cq.to_string()]);
                }
            }
        },
    }

    if audio_file.is_some() {
        match aud_codec {
            AUD_OPUS => a.extend([
                "-c:a".into(),
                "libopus".into(),
                "-b:a".into(),
                format!("{aud_kbps}k"),
            ]),
            AUD_PCM => a.extend(["-c:a".into(), "pcm_s16le".into()]),
            _ => a.extend([
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                format!("{aud_kbps}k"),
            ]),
        }
    }

    if faststart && (cont == CONT_MP4 || cont == CONT_MOV) {
        a.extend(["-movflags".into(), "+faststart".into()]);
    }

    a.push(
        ars::media::ffmpeg::ffmpeg_file_arg(out_path)
            .to_string_lossy()
            .into_owned(),
    );
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_pair(args: &[String], k: &str, v: &str) -> bool {
        args.windows(2).any(|w| w[0] == k && w[1] == v)
    }

    #[test]
    fn ffmpeg_args_mp4_nvenc_cq_and_faststart() {
        let hw = HwEncoders {
            h264_gpu: Some(GpuVendor::Nvenc),
            h265_gpu: Some(GpuVendor::Nvenc),
            av1_gpu: Some(GpuVendor::Nvenc),
            av1_has_svt: true,
        };
        let args = build_ffmpeg_args(
            1920,
            1080,
            29.97,
            60.0,
            CONT_MP4,
            CODEC_H264,
            ENC_AUTO_GPU,
            RATE_CQ,
            18,
            20.0,
            25.0,
            PIX_8BIT_420,
            true,
            AUD_AAC,
            256,
            48000,
            2,
            Some(Path::new("tmp.f32")),
            Path::new("out.mp4"),
            hw,
        );
        assert!(has_pair(&args, "-c:v", "h264_nvenc"));
        assert!(has_pair(&args, "-cq", "18"));
        assert!(has_pair(&args, "-filter_threads", "2"));
        assert!(has_pair(&args, "-threads", "2"));
        assert!(has_pair(&args, "-c:a", "aac"));
        assert!(has_pair(&args, "-b:a", "256k"));
        assert!(has_pair(&args, "-movflags", "+faststart"));
        assert!(has_pair(&args, "-colorspace", "bt709"));
        assert!(args.last().unwrap().ends_with("out.mp4"));
    }

    #[test]
    fn ffmpeg_args_mp4_h265_vs_mkv_h265_tag_and_rate_modes() {
        let hw = HwEncoders {
            h265_gpu: Some(GpuVendor::Qsv),
            ..Default::default()
        };
        // MP4 H.265 QSV Bitrate mode -> includes hvc1 tag & -b:v 15000k
        let mp4 = build_ffmpeg_args(
            1920,
            1080,
            60.0,
            30.0,
            CONT_MP4,
            CODEC_H265,
            ENC_AUTO_GPU,
            RATE_BITRATE,
            20,
            15.0,
            50.0,
            PIX_8BIT_420,
            false,
            AUD_AAC,
            192,
            48000,
            2,
            Some(Path::new("a.f32")),
            Path::new("out.mp4"),
            hw,
        );
        assert!(has_pair(&mp4, "-c:v", "hevc_qsv"));
        assert!(has_pair(&mp4, "-tag:v", "hvc1"));
        assert!(has_pair(&mp4, "-b:v", "15000k"));
        assert!(!mp4.iter().any(|x| x == "-movflags"));

        // MKV H.265 CPU Target MB -> no hvc1 tag, no GPU thread cap, libx265, computed bitrate
        let mkv = build_ffmpeg_args(
            1920,
            1080,
            24.0,
            100.0,
            CONT_MKV,
            CODEC_H265,
            ENC_CPU,
            RATE_TARGET_MB,
            20,
            10.0,
            50.0,
            PIX_10BIT_420,
            true,
            AUD_OPUS,
            128,
            48000,
            2,
            Some(Path::new("a.f32")),
            Path::new("out.mkv"),
            hw,
        );
        assert!(has_pair(&mkv, "-c:v", "libx265"));
        assert!(has_pair(&mkv, "-pix_fmt", "yuv420p10le"));
        assert!(!mkv.iter().any(|x| x == "-tag:v"));
        assert!(has_pair(&mkv, "-filter_threads", "2"));
        assert!(mkv.iter().any(|x| x == "-threads"));
        assert!(!mkv.iter().any(|x| x == "-movflags"));
        assert!(has_pair(&mkv, "-c:a", "libopus"));
        // 50 MB * 0.97 over 100s ~= 4070 kbps - 128 kbps ~= 3942k
        let bv_pos = mkv.iter().position(|x| x == "-b:v").expect("expected -b:v");
        let kbps: u32 = mkv[bv_pos + 1].trim_end_matches('k').parse().unwrap();
        assert!((3800..=4000).contains(&kbps));
    }

    #[test]
    fn ffmpeg_args_webm_vp9_and_av1_amf_vs_cpu() {
        let hw_amf = HwEncoders {
            av1_gpu: Some(GpuVendor::Amf),
            av1_has_svt: true,
            ..Default::default()
        };
        let webm_vp9 = build_ffmpeg_args(
            1280,
            720,
            30.0,
            10.0,
            CONT_WEBM,
            CODEC_VP9,
            ENC_AUTO_GPU,
            RATE_CQ,
            28,
            5.0,
            10.0,
            PIX_8BIT_420,
            false,
            AUD_OPUS,
            192,
            48000,
            2,
            Some(Path::new("a.f32")),
            Path::new("out.webm"),
            hw_amf,
        );
        assert!(has_pair(&webm_vp9, "-c:v", "libvpx-vp9"));
        assert!(has_pair(&webm_vp9, "-crf", "28"));
        assert!(has_pair(&webm_vp9, "-row-mt", "1"));
        assert!(has_pair(&webm_vp9, "-c:a", "libopus"));

        let webm_av1_gpu = build_ffmpeg_args(
            1920,
            1080,
            30.0,
            10.0,
            CONT_WEBM,
            CODEC_AV1,
            ENC_AUTO_GPU,
            RATE_CQ,
            24,
            5.0,
            10.0,
            PIX_8BIT_420,
            false,
            AUD_OPUS,
            192,
            48000,
            2,
            None,
            Path::new("out.webm"),
            hw_amf,
        );
        assert!(has_pair(&webm_av1_gpu, "-c:v", "av1_amf"));
        assert!(has_pair(&webm_av1_gpu, "-qp_i", "24"));
        assert!(webm_av1_gpu.iter().any(|x| x == "-an"));

        let webm_av1_cpu = build_ffmpeg_args(
            1920,
            1080,
            30.0,
            10.0,
            CONT_WEBM,
            CODEC_AV1,
            ENC_CPU,
            RATE_CQ,
            30,
            5.0,
            10.0,
            PIX_8BIT_420,
            false,
            AUD_OPUS,
            192,
            48000,
            2,
            None,
            Path::new("out.webm"),
            HwEncoders {
                av1_has_svt: true,
                ..Default::default()
            },
        );
        assert!(has_pair(&webm_av1_cpu, "-c:v", "libsvtav1"));
        assert!(has_pair(&webm_av1_cpu, "-crf", "30"));
    }

    #[test]
    fn ffmpeg_args_mov_prores_and_gif() {
        let mov = build_ffmpeg_args(
            3840,
            2160,
            23.976,
            15.0,
            CONT_MOV,
            CODEC_PRORES_4444,
            ENC_AUTO_GPU,
            RATE_CQ,
            18,
            20.0,
            25.0,
            PIX_8BIT_420,
            true,
            AUD_PCM,
            256,
            48000,
            2,
            Some(Path::new("a.f32")),
            Path::new("out.mov"),
            HwEncoders::default(),
        );
        assert!(has_pair(&mov, "-c:v", "prores_ks"));
        assert!(has_pair(&mov, "-profile:v", "4"));
        assert!(has_pair(&mov, "-pix_fmt", "yuva444p10le"));
        assert!(has_pair(&mov, "-c:a", "pcm_s16le"));
        assert!(has_pair(&mov, "-movflags", "+faststart"));

        let gif = build_ffmpeg_args(
            640,
            360,
            15.0,
            5.0,
            CONT_GIF,
            CODEC_H264,
            ENC_AUTO_GPU,
            RATE_CQ,
            18,
            5.0,
            5.0,
            PIX_8BIT_420,
            false,
            AUD_AAC,
            128,
            48000,
            2,
            None,
            Path::new("out.gif"),
            HwEncoders::default(),
        );
        assert!(gif.iter().any(|x| x.contains("palettegen")));
        assert!(has_pair(&gif, "-loop", "0"));
        assert!(gif.iter().any(|x| x == "-an"));
        assert!(gif.last().unwrap().ends_with("out.gif"));
    }

    #[test]
    fn resolved_encoder_badge_respects_mode_and_hw() {
        let hw = HwEncoders {
            h264_gpu: Some(GpuVendor::Nvenc),
            h265_gpu: Some(GpuVendor::Qsv),
            av1_gpu: None,
            av1_has_svt: true,
        };
        assert_eq!(
            resolved_encoder_badge(CODEC_H264, ENC_AUTO_GPU, hw),
            "NVENC"
        );
        assert_eq!(resolved_encoder_badge(CODEC_H264, ENC_CPU, hw), "CPU");
        assert_eq!(resolved_encoder_badge(CODEC_H265, ENC_AUTO_GPU, hw), "QSV");
        assert_eq!(resolved_encoder_badge(CODEC_AV1, ENC_AUTO_GPU, hw), "CPU");
        assert_eq!(resolved_encoder_badge(CODEC_VP9, ENC_AUTO_GPU, hw), "CPU");
    }
}
