//! Native Premiere Pro Container Importer (`xImportEntry`).
//!
//! Imports MKV, WebM, FLV, OGV, TS, M2TS, MTS, VOB, RMVB, RM, and MKA natively into
//! Premiere Pro with GPU-accelerated FFmpeg decode and full multi-track timeline audio
//! (every audio stream in an MKV is exposed via `imIterateStreams` so editors can mix,
//! mute, solo, or switch languages directly on Premiere's native timeline).
use crate::media_engine::{SharedPrMedia, open_shared_media, shutdown_all_media};
use crate::pr_abi::*;
use premiere_sys::{
    PPixHand, PrAudioSampleType_kPrAudioSampleType_32BitFloat,
    PrPPixBufferAccess_PrPPixBufferAccess_ReadWrite,
    PrPPixBufferAccess_PrPPixBufferAccess_WriteOnly, PrPixelFormat_PrPixelFormat_BGRA_4444_8u,
    PrSDKPPixCreatorSuite, PrSDKPPixSuite, PrSDKTimeSuite, SPBasicSuite, prRect,
};
use std::collections::HashSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

const ARS_IMP_FOURCC: u32 = fourcc(b"ArsM");

/// Tracks live `ImportInstance` allocations so `imCloseFile` can never double-free
/// even if a host ever hands back a shared or already-closed `privatedata` pointer.
static LIVE_INSTANCES: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();

fn live_instances() -> &'static Mutex<HashSet<usize>> {
    LIVE_INSTANCES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn alloc_instance(inst: ImportInstance) -> *mut ImportInstance {
    let raw = Box::into_raw(Box::new(inst));
    live_instances()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(raw as usize);
    raw
}

fn any_live_instance_uses_media(media: &Arc<SharedPrMedia>) -> bool {
    let Ok(g) = live_instances().lock() else {
        return false;
    };
    g.iter().any(|addr| {
        let inst = unsafe { &*(*addr as *const ImportInstance) };
        Arc::ptr_eq(&inst.media, media)
    })
}

unsafe fn free_instance_checked(priv_data: *mut c_void) {
    if priv_data.is_null() {
        return;
    }
    let was_live = live_instances()
        .lock()
        .is_ok_and(|mut g| g.remove(&(priv_data as usize)));
    if was_live {
        let mut boxed = unsafe { Box::from_raw(priv_data as *mut ImportInstance) };
        let media = Arc::clone(&boxed.media);
        let stream_idx = boxed.stream_idx;
        unsafe { boxed.release_suites() };
        drop(boxed);
        if !any_live_instance_uses_media(&media) {
            media.quiet_decoders();
        } else {
            media.quiet_importer_stream(stream_idx);
        }
    }
}

/// Extensions handled natively by Ars (containers Premiere Pro lacks or drops multi-track audio on).
const SUPPORTED_EXTS: &[&str] = &[
    "mkv", "webm", "flv", "ogv", "ts", "m2ts", "mts", "vob", "rmvb", "rm", "mka",
];

struct ImportInstance {
    media: Arc<SharedPrMedia>,
    stream_idx: usize,
    basic: *mut SPBasicSuite,
    ppix_suite: *const PrSDKPPixSuite,
    ppix_creator: *const PrSDKPPixCreatorSuite,
    time_suite: *const PrSDKTimeSuite,
}

impl ImportInstance {
    unsafe fn acquire_suites(
        basic: *mut SPBasicSuite,
    ) -> (
        *const PrSDKPPixSuite,
        *const PrSDKPPixCreatorSuite,
        *const PrSDKTimeSuite,
    ) {
        let mut ppix: *const c_void = ptr::null();
        let mut creator: *const c_void = ptr::null();
        let mut time: *const c_void = ptr::null();
        if !basic.is_null()
            && let Some(acq) = unsafe { (*basic).AcquireSuite }
        {
            let _ = unsafe {
                acq(
                    kPrSDKPPixSuite.as_ptr().cast(),
                    kPrSDKPPixSuiteVersion,
                    &mut ppix,
                )
            };
            let _ = unsafe {
                acq(
                    kPrSDKPPixCreatorSuite.as_ptr().cast(),
                    kPrSDKPPixCreatorSuiteVersion,
                    &mut creator,
                )
            };
            let _ = unsafe {
                acq(
                    kPrSDKTimeSuite.as_ptr().cast(),
                    kPrSDKTimeSuiteVersion,
                    &mut time,
                )
            };
        }
        (ppix.cast(), creator.cast(), time.cast())
    }

    unsafe fn release_suites(&mut self) {
        if self.basic.is_null() {
            return;
        }
        if let Some(rel) = unsafe { (*self.basic).ReleaseSuite } {
            if !self.ppix_suite.is_null() {
                let _ = unsafe { rel(kPrSDKPPixSuite.as_ptr().cast(), kPrSDKPPixSuiteVersion) };
            }
            if !self.ppix_creator.is_null() {
                let _ = unsafe {
                    rel(
                        kPrSDKPPixCreatorSuite.as_ptr().cast(),
                        kPrSDKPPixCreatorSuiteVersion,
                    )
                };
            }
            if !self.time_suite.is_null() {
                let _ = unsafe { rel(kPrSDKTimeSuite.as_ptr().cast(), kPrSDKTimeSuiteVersion) };
            }
        }
        self.ppix_suite = ptr::null();
        self.ppix_creator = ptr::null();
        self.time_suite = ptr::null();
    }
}

unsafe fn basic_from_std(std_parms: *mut imStdParms) -> *mut SPBasicSuite {
    if std_parms.is_null() {
        return ptr::null_mut();
    }
    let pi = unsafe { (*std_parms).piSuites };
    if pi.is_null() {
        return ptr::null_mut();
    }
    let util = unsafe { (*pi).utilFuncs };
    if util.is_null() {
        return ptr::null_mut();
    }
    match unsafe { (*util).getSPBasicSuite } {
        Some(f) => unsafe { f() },
        None => ptr::null_mut(),
    }
}

/// Dispatches an `xImportEntry` selector from Premiere Pro.
///
/// # Safety
/// `std_parms`, `param1`, and `param2` must match the Premiere Pro Importer SDK contract for `selector`.
pub unsafe fn dispatch(
    selector: i32,
    std_parms: *mut imStdParms,
    param1: *mut c_void,
    param2: *mut c_void,
) -> i32 {
    match selector {
        imInit => unsafe { on_init(std_parms, param1.cast()) },
        imShutdown => {
            shutdown_all_media();
            let live = live_instances().lock().unwrap_or_else(|e| e.into_inner());
            let ptrs: Vec<usize> = live.iter().copied().collect();
            drop(live);
            for ptr in ptrs {
                unsafe { free_instance_checked(ptr as *mut c_void) };
            }
            imNoErr
        }
        imGetSupports7 => malSupports7,
        imGetSupports8 => malSupports8,
        imGetIndFormat => unsafe { on_get_ind_format(param1 as usize, param2.cast()) },
        imOpenFile8 => unsafe { on_open_file8(std_parms, param1.cast(), param2.cast()) },
        imQuietFile => unsafe { on_quiet_file(param1.cast(), param2) },
        imCloseFile => unsafe { on_close_file(param1.cast(), param2) },
        imGetInfo8 => unsafe { on_get_info8(std_parms, param1.cast(), param2.cast()) },
        imGetIndPixelFormat => unsafe { on_get_ind_pixel_format(param1 as usize, param2.cast()) },
        imGetPreferredFrameSize => unsafe { on_get_preferred_frame_size(param1.cast()) },
        imGetSourceVideo => unsafe { on_get_source_video(param2.cast()) },
        imImportAudio7 => unsafe { on_import_audio7(param2.cast()) },
        imResetSequentialAudio => unsafe { on_reset_sequential_audio(param2.cast()) },
        imGetSequentialAudio => unsafe { on_import_audio7(param2.cast()) },
        _ => imUnsupported,
    }
}

unsafe fn on_init(std_parms: *mut imStdParms, info: *mut imImportInfoRec) -> i32 {
    let basic = unsafe { basic_from_std(std_parms) };
    if unsafe { is_after_effects(basic) } {
        return imOtherErr;
    }
    if info.is_null() {
        return imOtherErr;
    }
    unsafe {
        (*info).importerType = ARS_IMP_FOURCC;
        (*info).canOpen = 1;
        (*info).canSave = 0;
        (*info).canDelete = 0;
        (*info).canResize = 0;
        (*info).canDoSubsize = 0;
        (*info).canDoContinuousTime = 0;
        (*info).noFile = 0;
        (*info).addToMenu = 0;
        (*info).hasSetup = 0;
        (*info).dontCache = 0;
        (*info).setupOnDblClk = 0;
        (*info).keepLoaded = 0;
        (*info).priority = 50;
        (*info).canTrim = 0;
        (*info).canCalcSizes = 0;
        (*info).avoidAudioConform = 0;
    }
    ars::media::vram_cache::set_logger(log_line);
    sweep_stale_pr_temps();
    log_line("ArsPremiere Importer initialized");
    imNoErr
}

unsafe fn on_get_ind_format(index: usize, rec: *mut imIndFormatRec) -> i32 {
    if index != 0 {
        return imBadFormatIndex;
    }
    if rec.is_null() {
        return imOtherErr;
    }
    unsafe {
        (*rec).filetype = ARS_IMP_FOURCC as i32;
        (*rec).flags = 0;
        (*rec).canWriteTimecode = 0;
        (*rec).canWriteMetaData = 0;
        let mut fname = [0u8; 256];
        write_cstr_fixed(&mut fname, "Ars Media (MKV/WebM/FLV/TS)");
        (*rec).FormatName = fname;
        let mut sname = [0u8; 32];
        write_cstr_fixed(&mut sname, "Ars Media");
        (*rec).FormatShortName = sname;

        let mut exts = [0u8; 256];
        let mut pos = 0usize;
        for ext in SUPPORTED_EXTS {
            let b = ext.as_bytes();
            if pos + b.len() + 2 >= exts.len() {
                break;
            }
            exts[pos..pos + b.len()].copy_from_slice(b);
            pos += b.len();
            exts[pos] = 0;
            pos += 1;
        }
        (*rec).PlatformExtension = exts;
    }
    imNoErr
}

fn has_supported_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SUPPORTED_EXTS.iter().any(|s| s.eq_ignore_ascii_case(e)))
}

unsafe fn on_open_file8(
    std_parms: *mut imStdParms,
    out_ref: *mut imFileRef,
    open_rec: *mut imFileOpenRec8,
) -> i32 {
    if open_rec.is_null() {
        return imBadFile;
    }
    let filepath_ptr = unsafe { (*open_rec).fileinfo.filepath };
    let path_str = unsafe { read_utf16_ptr(filepath_ptr) };
    let path = PathBuf::from(&path_str);
    if !path.is_file() || !has_supported_extension(&path) {
        return imBadFile;
    }
    let Some(media) = open_shared_media(&path) else {
        return imBadFile;
    };

    let basic = unsafe { basic_from_std(std_parms) };
    let stream_idx = unsafe { (*open_rec).inStreamIdx }.max(0) as usize;
    let existing = unsafe { (*open_rec).privatedata };
    let need_alloc = if existing.is_null() {
        true
    } else {
        // If Premiere passes another stream's privatedata (e.g. stream 0's) when opening
        // stream_idx > 0, allocate a distinct ImportInstance for this stream so stream 0 is
        // never clobbered. When unquieting the same stream, reuse existing in place.
        let inst = unsafe { &*(existing as *const ImportInstance) };
        inst.stream_idx != stream_idx
    };
    if need_alloc {
        let (ppix_suite, ppix_creator, time_suite) =
            unsafe { ImportInstance::acquire_suites(basic) };
        let raw = alloc_instance(ImportInstance {
            media,
            stream_idx,
            basic,
            ppix_suite,
            ppix_creator,
            time_suite,
        });
        unsafe {
            (*open_rec).privatedata = raw.cast();
        }
    } else if !existing.is_null() {
        let inst = unsafe { &mut *(existing as *mut ImportInstance) };
        if inst.media.meta.path != path {
            inst.media = media;
        }
    }
    // Provide a non-null, non-INVALID_HANDLE_VALUE sentinel fileref since FFmpeg owns file I/O.
    let sentinel = 1usize as imFileRef;
    unsafe {
        if !out_ref.is_null() {
            *out_ref = sentinel;
        }
        (*open_rec).fileinfo.fileref = sentinel;
        (*open_rec).fileinfo.filetype = ARS_IMP_FOURCC as i32;
    }
    imNoErr
}

/// Verified against `OpenEXR.prm` and `ImporterWave.prm`:
/// `param2` is `privatedata` by value (`*mut ImportInstance`), NOT a double pointer.
unsafe fn on_quiet_file(file_ref: *mut imFileRef, priv_data: *mut c_void) -> i32 {
    if !priv_data.is_null() {
        let inst = unsafe { &*(priv_data as *const ImportInstance) };
        inst.media.quiet_importer_stream(inst.stream_idx);
    }
    if !file_ref.is_null() {
        unsafe { *file_ref = (-1isize) as imFileRef };
    }
    imNoErr
}

/// Verified against `OpenEXR.prm` and `ImporterWave.prm`:
/// `param2` is `privatedata` by value (`*mut ImportInstance`), NOT a double pointer.
unsafe fn on_close_file(file_ref: *mut imFileRef, priv_data: *mut c_void) -> i32 {
    unsafe { free_instance_checked(priv_data) };
    if !file_ref.is_null() {
        unsafe { *file_ref = (-1isize) as imFileRef };
    }
    imNoErr
}

unsafe fn on_get_info8(
    std_parms: *mut imStdParms,
    access: *mut imFileAccessRec8,
    info: *mut imFileInfoRec8,
) -> i32 {
    if access.is_null() || info.is_null() {
        return imBadFile;
    }
    let path_str = unsafe { read_utf16_ptr((*access).filepath) };
    let path = PathBuf::from(&path_str);
    if !path.is_file() || !has_supported_extension(&path) {
        return imBadFile;
    }

    let stream_idx = unsafe { (*info).streamIdx }.max(0) as usize;
    let basic = unsafe { basic_from_std(std_parms) };

    let priv_raw = unsafe { (*info).privatedata };
    let inst_ref: &ImportInstance = if priv_raw.is_null() {
        let Some(media) = open_shared_media(&path) else {
            return imBadFile;
        };
        let (ppix_suite, ppix_creator, time_suite) =
            unsafe { ImportInstance::acquire_suites(basic) };
        let raw = alloc_instance(ImportInstance {
            media,
            stream_idx,
            basic,
            ppix_suite,
            ppix_creator,
            time_suite,
        });
        unsafe {
            (*info).privatedata = raw.cast();
            &*raw
        }
    } else {
        // IMPORTANT: Do NOT overwrite `inst.stream_idx` here!
        // When Premiere reuses stream 0's privatedata across `imIterateStreams` iterations
        // (streamIdx = 0, 1, 2...), mutating `inst.stream_idx` would clobber stream 0's
        // assigned audio track. Each stream opened for playback gets its own `ImportInstance`
        // via `imOpenFile8(inStreamIdx)` or a null `privatedata` in `imGetInfo8`.
        unsafe { &*(priv_raw as *const ImportInstance) }
    };

    let meta = &inst_ref.media.meta;
    let num_streams = meta
        .audio_tracks
        .len()
        .max(if meta.has_video { 1 } else { 0 });
    if stream_idx >= num_streams {
        return imBadStreamIndex;
    }

    unsafe {
        if stream_idx == 0 && meta.has_video {
            (*info).hasVideo = 1;
            (*info).vidInfo.imageWidth = meta.width as i32;
            (*info).vidInfo.imageHeight = meta.height as i32;
            (*info).vidInfo.depth = 32;
            (*info).vidInfo.subType = PrPixelFormat_PrPixelFormat_BGRA_4444_8u;
            (*info).vidInfo.fieldType = 0; // progressive
            (*info).vidInfo.alphaType = if meta.has_alpha {
                alphaStraight
            } else {
                alphaOpaque
            };
            (*info).vidInfo.isStill = 0;
            (*info).vidInfo.noDuration = 0;
            (*info).vidInfo.pixelAspectNum = 1;
            (*info).vidInfo.pixelAspectDen = 1;
            (*info).vidInfo.supportsAsyncIO = 0;
            (*info).vidInfo.supportsGetSourceVideo = 1;
            (*info).vidScale = meta.fps_num as i32;
            (*info).vidSampleSize = meta.fps_den as i32;
            (*info).vidDuration = meta.vid_duration_ticks();
        } else {
            (*info).hasVideo = 0;
        }

        if let Some(track) = meta.audio_tracks.get(stream_idx) {
            (*info).hasAudio = 1;
            (*info).audInfo.numChannels = track.channels as i32;
            (*info).audInfo.sampleRate = track.sample_rate as f32;
            (*info).audInfo.sampleType = PrAudioSampleType_kPrAudioSampleType_32BitFloat;
            (*info).audDuration = (meta.duration_secs * track.sample_rate as f64).round() as i64;
            let mut sname = [0u16; 256];
            write_utf16_fixed(&mut sname, &track.label);
            (*info).streamName = sname;
        } else {
            (*info).hasAudio = 0;
            (*info).audDuration = 0;
        }
        (*info).accessModes = kRandomAccessImport;
        (*info).hasDataRate = 0;
    }

    if stream_idx + 1 < num_streams {
        imIterateStreams
    } else {
        imNoErr
    }
}

unsafe fn on_get_ind_pixel_format(index: usize, rec: *mut imIndPixelFormatRec) -> i32 {
    if index != 0 {
        return imBadFormatIndex;
    }
    if rec.is_null() {
        return imOtherErr;
    }
    unsafe {
        (*rec).outPixelFormat = PrPixelFormat_PrPixelFormat_BGRA_4444_8u;
    }
    imNoErr
}

unsafe fn on_get_preferred_frame_size(rec: *mut imPreferredFrameSizeRec) -> i32 {
    if rec.is_null() {
        return imOtherErr;
    }
    if unsafe { (*rec).inIndex } != 0 {
        return imOtherErr;
    }
    let priv_ptr = unsafe { (*rec).inPrivateData };
    if priv_ptr.is_null() {
        return imOtherErr;
    }
    let inst = unsafe { &*(priv_ptr as *const ImportInstance) };
    unsafe {
        (*rec).outWidth = inst.media.meta.width as i32;
        (*rec).outHeight = inst.media.meta.height as i32;
    }
    imNoErr
}

unsafe fn on_get_source_video(rec: *mut imSourceVideoRec) -> i32 {
    if rec.is_null() {
        return imOtherErr;
    }
    let priv_ptr = unsafe { (*rec).inPrivateData };
    let out_frame_ptr = unsafe { (*rec).outFrame };
    if priv_ptr.is_null() || out_frame_ptr.is_null() {
        return imOtherErr;
    }
    let inst = unsafe { &*(priv_ptr as *const ImportInstance) };
    if inst.ppix_creator.is_null() || inst.ppix_suite.is_null() {
        return imOtherErr;
    }

    let meta = &inst.media.meta;
    let w = meta.width as i32;
    let h = meta.height as i32;
    if w <= 0 || h <= 0 {
        return imOtherErr;
    }

    let mut ticks_per_sec: i64 = 254_016_000_000;
    if !inst.time_suite.is_null()
        && let Some(get_tps) = unsafe { (*inst.time_suite).GetTicksPerSecond }
    {
        let _ = unsafe { get_tps(&mut ticks_per_sec) };
    }
    let in_time = unsafe { (*rec).inFrameTime };
    let secs = (in_time as f64 / ticks_per_sec.max(1) as f64).max(0.0);
    let frame_idx = (secs * meta.fps()).round().max(0.0) as u32;

    let Some(create_ppix) = (unsafe { (*inst.ppix_creator).CreatePPix }) else {
        return imOtherErr;
    };
    let Some(get_pixels) = (unsafe { (*inst.ppix_suite).GetPixels }) else {
        return imOtherErr;
    };
    let Some(get_rowbytes) = (unsafe { (*inst.ppix_suite).GetRowBytes }) else {
        return imOtherErr;
    };

    let bounds = prRect {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let mut ppix: PPixHand = ptr::null_mut();
    let err = unsafe {
        create_ppix(
            &mut ppix,
            PrPPixBufferAccess_PrPPixBufferAccess_ReadWrite,
            PrPixelFormat_PrPixelFormat_BGRA_4444_8u,
            &bounds,
        )
    };
    if err != 0 || ppix.is_null() {
        return imMemErr;
    }

    let mut dst_pixels: *mut i8 = ptr::null_mut();
    let mut rowbytes: i32 = 0;
    let pix_err = unsafe {
        get_pixels(
            ppix,
            PrPPixBufferAccess_PrPPixBufferAccess_WriteOnly,
            &mut dst_pixels,
        )
    };
    let rb_err = unsafe { get_rowbytes(ppix, &mut rowbytes) };
    if pix_err != 0
        || rb_err != 0
        || !unsafe {
            inst.media
                .decode_video_frame_to_ppix(frame_idx, dst_pixels.cast::<u8>(), rowbytes)
        }
    {
        if let Some(dispose) = unsafe { (*inst.ppix_suite).Dispose } {
            let _ = unsafe { dispose(ppix) };
        }
        return imOtherErr;
    }

    unsafe {
        *out_frame_ptr = ppix;
    }
    imNoErr
}

unsafe fn on_reset_sequential_audio(rec: *mut imImportAudioRec7) -> i32 {
    if !rec.is_null() {
        let priv_ptr = unsafe { (*rec).privatedata };
        if !priv_ptr.is_null() {
            let inst = unsafe { &*(priv_ptr as *const ImportInstance) };
            let pos = unsafe { (*rec).position }.max(0);
            inst.media.reset_audio_position(inst.stream_idx, pos);
        }
    }
    imNoErr
}

unsafe fn on_import_audio7(rec: *mut imImportAudioRec7) -> i32 {
    if rec.is_null() {
        return imOtherErr;
    }
    let priv_ptr = unsafe { (*rec).privatedata };
    let buf_ptrs = unsafe { (*rec).buffer };
    let count = unsafe { (*rec).size } as usize;
    let pos = unsafe { (*rec).position };
    if priv_ptr.is_null() || buf_ptrs.is_null() || count == 0 {
        return imNoErr;
    }
    let inst = unsafe { &*(priv_ptr as *const ImportInstance) };
    let Some(track) = inst.media.meta.audio_tracks.get(inst.stream_idx) else {
        return imNoErr;
    };
    let ch_count = track.channels as usize;
    let mut slices: Vec<&mut [f32]> = Vec::with_capacity(ch_count);
    for c in 0..ch_count {
        let ch_ptr = unsafe { *buf_ptrs.add(c) };
        if ch_ptr.is_null() {
            return imOtherErr;
        }
        slices.push(unsafe { std::slice::from_raw_parts_mut(ch_ptr, count) });
    }
    inst.media
        .read_audio_planar(inst.stream_idx, pos, count, &mut slices);
    imNoErr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_engine::{AudioTrackMeta, PrMediaMeta};

    fn dummy_media() -> Arc<SharedPrMedia> {
        let meta = PrMediaMeta {
            path: PathBuf::from("multi.mkv"),
            has_video: true,
            has_alpha: false,
            width: 1920,
            height: 1080,
            fps_num: 24000,
            fps_den: 1001,
            duration_secs: 60.0,
            audio_tracks: vec![
                AudioTrackMeta {
                    stream_ordinal: 0,
                    channels: 2,
                    sample_rate: 48000,
                    label: "JPN - Stereo".into(),
                },
                AudioTrackMeta {
                    stream_ordinal: 1,
                    channels: 2,
                    sample_rate: 48000,
                    label: "ENG - Dub".into(),
                },
            ],
        };
        SharedPrMedia::from_meta_for_test(meta)
    }

    #[test]
    fn multi_stream_instances_never_clobber_or_double_free() {
        let media = dummy_media();
        let p0 = alloc_instance(ImportInstance {
            media: Arc::clone(&media),
            stream_idx: 0,
            basic: ptr::null_mut(),
            ppix_suite: ptr::null(),
            ppix_creator: ptr::null(),
            time_suite: ptr::null(),
        });
        let p1 = alloc_instance(ImportInstance {
            media: Arc::clone(&media),
            stream_idx: 1,
            basic: ptr::null_mut(),
            ppix_suite: ptr::null(),
            ppix_creator: ptr::null(),
            time_suite: ptr::null(),
        });
        assert_eq!(unsafe { (*p0).stream_idx }, 0);
        assert_eq!(unsafe { (*p1).stream_idx }, 1);
        assert_eq!(Arc::strong_count(&media), 3);

        // Close p0 twice -> second call must be a safe no-op (no double-free)
        let mut fref: imFileRef = 1usize as imFileRef;
        assert_eq!(unsafe { on_close_file(&mut fref, p0.cast()) }, imNoErr);
        assert_eq!(fref, (-1isize) as imFileRef);
        assert_eq!(Arc::strong_count(&media), 2);
        assert_eq!(unsafe { on_close_file(&mut fref, p0.cast()) }, imNoErr);
        assert_eq!(Arc::strong_count(&media), 2);

        // Close p1 cleanly
        assert_eq!(unsafe { on_close_file(&mut fref, p1.cast()) }, imNoErr);
        assert_eq!(Arc::strong_count(&media), 1);
    }

    #[test]
    fn supported_extensions_match_expected() {
        assert!(has_supported_extension(std::path::Path::new("clip.mkv")));
        assert!(has_supported_extension(std::path::Path::new("CLIP.WEBM")));
        assert!(has_supported_extension(std::path::Path::new("stream.m2ts")));
        assert!(!has_supported_extension(std::path::Path::new("clip.mp4")));
        assert!(!has_supported_extension(std::path::Path::new("clip.mov")));
    }
}
