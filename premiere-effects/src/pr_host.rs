//! Adobe Premiere Pro / AME / After Effects host ABI helpers.
//!
//! Handles:
//! - Host detection (`'PrMr'` Premiere Pro / AME vs `'FXTC'` After Effects)
//! - Premiere pixel format registration & query (`PF Pixel Format Suite` v1)
//! - Clip source file path lookup (`PF Utility Suite` v10..v5 + `MediaCore StringSuite` v1)
//! - Clip start / duration / frame rate timing sync (`PF Utility Suite` + `Premiere Time Suite`)
//! - `PF_Handle` helpers for flattened `sequence_data` persistence
//! - Shared FFmpeg binary discovery & bounded diagnostic log (`%LOCALAPPDATA%\Ars\pr-fx.log`).

#![allow(non_upper_case_globals)]

use crate::pixel::PixelLayout;
use premiere_sys::{
    A_long, PF_EffectWorld, PF_Handle, PF_InData, PF_PixelFormatSuite1, PF_UtilitySuite,
    PF_UtilitySuite4, PrPixelFormat, PrPixelFormat_PrPixelFormat_ARGB_4444_8u,
    PrPixelFormat_PrPixelFormat_BGRA_4444_8u, PrSDKString, PrSDKStringSuite, PrSDKTimeSuite,
    PrTime, SPBasicSuite, kPFPixelFormatSuite, kPFPixelFormatSuiteVersion1, kPFUtilitySuite,
    kPFUtilitySuiteVersion4, kPFUtilitySuiteVersion5, kPFUtilitySuiteVersion6,
    kPFUtilitySuiteVersion7, kPFUtilitySuiteVersion8, kPFUtilitySuiteVersion9,
    kPFUtilitySuiteVersion10, kPrSDKStringSuite, kPrSDKStringSuiteVersion, kPrSDKTimeSuite,
    kPrSDKTimeSuiteVersion, kSPNoError, suiteError_NoError, suiteError_StringBufferTooSmall,
};
use std::ffi::{c_char, c_void};
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};

/// `'PrMr'` (`0x50724d72`) - Adobe Premiere Pro and Adobe Media Encoder.
pub const APPL_ID_PREMIERE: i32 = 0x5072_4d72;
/// `'FXTC'` (`0x46585443`) - Adobe After Effects.
pub const APPL_ID_AFTER_EFFECTS: i32 = 0x4658_5443;

/// Identified Adobe host application from `PF_InData::appl_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostApp {
    Premiere,
    AfterEffects,
    Other,
}

impl HostApp {
    #[inline]
    pub fn from_appl_id(appl_id: i32) -> Self {
        match appl_id {
            APPL_ID_PREMIERE => Self::Premiere,
            APPL_ID_AFTER_EFFECTS => Self::AfterEffects,
            _ => Self::Other,
        }
    }
}

const MAX_LOG_BYTES: u64 = 512 * 1024;
static LOG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static FFMPEG_PAIR: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();

#[inline]
pub fn detect_host(in_data: *const PF_InData) -> HostApp {
    if in_data.is_null() {
        return HostApp::Other;
    }
    HostApp::from_appl_id(unsafe { (*in_data).appl_id })
}

#[inline]
pub fn is_premiere_host(in_data: *const PF_InData) -> bool {
    detect_host(in_data) == HostApp::Premiere
}

pub fn ars_local_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Ars")
}

pub fn log_line(msg: &str) {
    let _guard = LOG_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = ars_local_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("pr-fx.log");
    if std::fs::metadata(&log_path)
        .map(|m| m.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let old_path = dir.join("pr-fx.old.log");
        let _ = std::fs::remove_file(&old_path);
        let _ = std::fs::rename(&log_path, &old_path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(f, "[ars-pr-fx] {msg}");
    }
}

/// Discovers and caches the `(ffmpeg.exe, ffprobe.exe)` pair used by Ars.
pub fn cached_ffmpeg_pair() -> Option<&'static (PathBuf, PathBuf)> {
    FFMPEG_PAIR
        .get_or_init(|| {
            if let Some(pair) = ars::discover_ffmpeg_pair() {
                return Some(pair);
            }
            let mut dirs = Vec::new();
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                dirs.push(
                    PathBuf::from(&local)
                        .join("Programs")
                        .join("Ars")
                        .join("ffmpeg"),
                );
                dirs.push(PathBuf::from(&local).join("Ars").join("ffmpeg"));
            }
            if let Ok(pf) = std::env::var("ProgramFiles") {
                dirs.push(PathBuf::from(pf).join("Ars").join("ffmpeg"));
            }
            for dir in dirs {
                let ff = dir.join("ffmpeg.exe");
                let fp = dir.join("ffprobe.exe");
                if ff.is_file() && fp.is_file() {
                    return Some((ff, fp));
                }
            }
            None
        })
        .as_ref()
}

// ---------------------------------------------------------------------------
// RAII PICA Suite guard (zero leaked suite refcounts)
// ---------------------------------------------------------------------------

struct ScopedSuite<T> {
    basic: *mut SPBasicSuite,
    name: &'static [u8],
    version: i32,
    ptr: *const T,
}

impl<T> ScopedSuite<T> {
    unsafe fn acquire(basic: *mut SPBasicSuite, name: &'static [u8], version: i32) -> Option<Self> {
        if basic.is_null() {
            return None;
        }
        let acq = unsafe { (*basic).AcquireSuite }?;
        let mut raw: *const c_void = ptr::null();
        let err = unsafe { acq(name.as_ptr() as *const c_char, version, &mut raw) };
        if err == kSPNoError as i32 && !raw.is_null() {
            Some(Self {
                basic,
                name,
                version,
                ptr: raw as *const T,
            })
        } else {
            None
        }
    }

    #[inline]
    fn as_ptr(&self) -> *const T {
        self.ptr
    }
}

impl<T> Drop for ScopedSuite<T> {
    fn drop(&mut self) {
        if !self.basic.is_null()
            && let Some(release) = unsafe { (*self.basic).ReleaseSuite }
        {
            let _ = unsafe { release(self.name.as_ptr() as *const c_char, self.version) };
        }
    }
}

// ---------------------------------------------------------------------------
// Premiere Pro Pixel Format Registration & Query
// ---------------------------------------------------------------------------

/// Registers `PrPixelFormat_BGRA_4444_8u` and `PrPixelFormat_ARGB_4444_8u` with Premiere Pro / AME
/// during `PF_Cmd_GLOBAL_SETUP`. Does nothing when running in After Effects (`appl_id != 'PrMr'`).
pub unsafe fn register_premiere_pixel_formats(in_data: *const PF_InData) {
    if !is_premiere_host(in_data) {
        return;
    }
    let basic = unsafe { (*in_data).pica_basicP };
    let effect_ref = unsafe { (*in_data).effect_ref };
    let Some(suite) = (unsafe {
        ScopedSuite::<PF_PixelFormatSuite1>::acquire(
            basic,
            kPFPixelFormatSuite,
            kPFPixelFormatSuiteVersion1 as i32,
        )
    }) else {
        log_line("PF Pixel Format Suite v1 unavailable during GLOBAL_SETUP");
        return;
    };
    let s = unsafe { &*suite.as_ptr() };
    if let Some(clear) = s.ClearSupportedPixelFormats {
        let _ = unsafe { clear(effect_ref) };
    }
    if let Some(add) = s.AddSupportedPixelFormat {
        let _ = unsafe { add(effect_ref, PrPixelFormat_PrPixelFormat_BGRA_4444_8u) };
        let _ = unsafe { add(effect_ref, PrPixelFormat_PrPixelFormat_ARGB_4444_8u) };
    }
}

/// Detects the active 8-bit pixel layout (`Bgra8` vs `Argb8`) for `output` in `PF_Cmd_RENDER`.
pub unsafe fn query_pixel_layout(
    in_data: *const PF_InData,
    output: *mut PF_EffectWorld,
) -> PixelLayout {
    if !is_premiere_host(in_data) {
        return PixelLayout::Argb8;
    }
    let basic = unsafe { (*in_data).pica_basicP };
    if let Some(suite) = unsafe {
        ScopedSuite::<PF_PixelFormatSuite1>::acquire(
            basic,
            kPFPixelFormatSuite,
            kPFPixelFormatSuiteVersion1 as i32,
        )
    } && let Some(get_fmt) = unsafe { (*suite.as_ptr()).GetPixelFormat }
    {
        let mut fmt: PrPixelFormat = 0;
        if unsafe { get_fmt(output, &mut fmt) } == 0 {
            if fmt == PrPixelFormat_PrPixelFormat_ARGB_4444_8u {
                return PixelLayout::Argb8;
            }
            if fmt == PrPixelFormat_PrPixelFormat_BGRA_4444_8u {
                return PixelLayout::Bgra8;
            }
        }
    }
    // Premiere Pro defaults to BGRA_4444_8u for 8-bit RGB renders.
    PixelLayout::Bgra8
}

// ---------------------------------------------------------------------------
// Premiere Utility Suite (source file path + clip timing + instance ID)
// ---------------------------------------------------------------------------

enum UtilitySuiteHandle {
    /// Version 5..=10 (contains `GetFileName` at slot 15 / `+0x78`).
    V5Plus(ScopedSuite<PF_UtilitySuite>),
    /// Version 4 fallback (has `GetClipStart`/`GetMediaFrameRate`/`GetFilterInstanceID`, no `GetFileName`).
    V4(ScopedSuite<PF_UtilitySuite4>),
}

unsafe fn acquire_utility_suite(basic: *mut SPBasicSuite) -> Option<UtilitySuiteHandle> {
    for ver in [
        kPFUtilitySuiteVersion10,
        kPFUtilitySuiteVersion9,
        kPFUtilitySuiteVersion8,
        kPFUtilitySuiteVersion7,
        kPFUtilitySuiteVersion6,
        kPFUtilitySuiteVersion5,
    ] {
        if let Some(s) =
            unsafe { ScopedSuite::<PF_UtilitySuite>::acquire(basic, kPFUtilitySuite, ver as i32) }
        {
            return Some(UtilitySuiteHandle::V5Plus(s));
        }
    }
    unsafe {
        ScopedSuite::<PF_UtilitySuite4>::acquire(
            basic,
            kPFUtilitySuite,
            kPFUtilitySuiteVersion4 as i32,
        )
    }
    .map(UtilitySuiteHandle::V4)
}

/// Converts a host `PrSDKString` to a `PathBuf` via `MediaCore StringSuite` v1 and disposes it.
unsafe fn decode_and_dispose_pr_string(
    basic: *mut SPBasicSuite,
    sdk_str: &PrSDKString,
) -> Option<PathBuf> {
    let str_suite = unsafe {
        ScopedSuite::<PrSDKStringSuite>::acquire(
            basic,
            kPrSDKStringSuite,
            kPrSDKStringSuiteVersion as i32,
        )
    }?;
    let s = unsafe { &*str_suite.as_ptr() };

    struct StringDisposeGuard<'a> {
        dispose: Option<unsafe extern "C" fn(*const PrSDKString) -> i32>,
        sdk_str: &'a PrSDKString,
    }
    impl Drop for StringDisposeGuard<'_> {
        fn drop(&mut self) {
            if let Some(f) = self.dispose {
                let _ = unsafe { f(self.sdk_str) };
            }
        }
    }
    let _guard = StringDisposeGuard {
        dispose: s.DisposeString,
        sdk_str,
    };

    let copy_utf16 = s.CopyToUTF16String?;
    let mut cap: u32 = 1024;
    let mut buf = vec![0u16; cap as usize];
    let mut err = unsafe { copy_utf16(sdk_str, buf.as_mut_ptr(), &mut cap) };
    if err == suiteError_StringBufferTooSmall && cap > buf.len() as u32 && cap <= 32_768 {
        buf.resize(cap as usize, 0);
        err = unsafe { copy_utf16(sdk_str, buf.as_mut_ptr(), &mut cap) };
    }
    if err != suiteError_NoError {
        return None;
    }
    let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..nul_pos]);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Queries the clip's source media file path in Premiere Pro via `PF_UtilitySuite::GetFileName`
/// and `PrSDKStringSuite::CopyToUTF16String`.
pub unsafe fn get_clip_source_path(in_data: *const PF_InData) -> Option<PathBuf> {
    if !is_premiere_host(in_data) {
        return None;
    }
    let basic = unsafe { (*in_data).pica_basicP };
    let effect_ref = unsafe { (*in_data).effect_ref };
    let UtilitySuiteHandle::V5Plus(util) = (unsafe { acquire_utility_suite(basic)? }) else {
        return None;
    };
    let get_file_name = unsafe { (*util.as_ptr()).GetFileName }?;
    let mut sdk_str: PrSDKString = unsafe { std::mem::zeroed() };
    let err = unsafe { get_file_name(effect_ref, &mut sdk_str) };
    if err != 0 {
        return None;
    }
    unsafe { decode_and_dispose_pr_string(basic, &sdk_str) }
}

/// Queries Premiere's unique filter instance ID (if available).
pub unsafe fn get_filter_instance_id(in_data: *const PF_InData) -> Option<i32> {
    if !is_premiere_host(in_data) {
        return None;
    }
    let basic = unsafe { (*in_data).pica_basicP };
    let effect_ref = unsafe { (*in_data).effect_ref };
    let handle = unsafe { acquire_utility_suite(basic)? };
    let get_id = match &handle {
        UtilitySuiteHandle::V5Plus(s) => unsafe { (*s.as_ptr()).GetFilterInstanceID },
        UtilitySuiteHandle::V4(s) => unsafe { (*s.as_ptr()).GetFilterInstanceID },
    }?;
    let mut id: A_long = 0;
    if unsafe { get_id(effect_ref, &mut id) } == 0 {
        Some(id)
    } else {
        None
    }
}

/// Timing metadata queried from Premiere Pro for clip-cut-accurate subtitle synchronization.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClipTiming {
    pub clip_start: i32,
    pub clip_duration: i32,
    pub media_ticks_per_frame: i64,
    pub ticks_per_sec: i64,
}

/// Queries `GetClipStart`, `GetClipDuration`, `GetMediaFrameRate`, and `GetTicksPerSecond`.
pub unsafe fn query_clip_timing(in_data: *const PF_InData) -> ClipTiming {
    if !is_premiere_host(in_data) {
        return ClipTiming::default();
    }
    let basic = unsafe { (*in_data).pica_basicP };
    let effect_ref = unsafe { (*in_data).effect_ref };
    let mut timing = ClipTiming::default();

    if let Some(handle) = unsafe { acquire_utility_suite(basic) } {
        let (get_start, get_dur, get_fps) = match &handle {
            UtilitySuiteHandle::V5Plus(s) => unsafe {
                let r = &*s.as_ptr();
                (r.GetClipStart, r.GetClipDuration, r.GetMediaFrameRate)
            },
            UtilitySuiteHandle::V4(s) => unsafe {
                let r = &*s.as_ptr();
                (r.GetClipStart, r.GetClipDuration, r.GetMediaFrameRate)
            },
        };
        if let Some(f) = get_start {
            let mut v: A_long = 0;
            if unsafe { f(effect_ref, &mut v) } == 0 && v > 0 {
                timing.clip_start = v;
            }
        }
        if let Some(f) = get_dur {
            let mut v: A_long = 0;
            if unsafe { f(effect_ref, &mut v) } == 0 && v > 0 {
                timing.clip_duration = v;
            }
        }
        if let Some(f) = get_fps {
            let mut tpf: PrTime = 0;
            if unsafe { f(effect_ref, &mut tpf) } == 0 && tpf > 0 {
                timing.media_ticks_per_frame = tpf;
            }
        }
    }

    if let Some(time_suite) = unsafe {
        ScopedSuite::<PrSDKTimeSuite>::acquire(
            basic,
            kPrSDKTimeSuite,
            kPrSDKTimeSuiteVersion as i32,
        )
    } && let Some(get_tps) = unsafe { (*time_suite.as_ptr()).GetTicksPerSecond }
    {
        let mut tps: PrTime = 0;
        if unsafe { get_tps(&mut tps) } == suiteError_NoError && tps > 0 {
            timing.ticks_per_sec = tps;
        }
    }

    timing
}

/// Computes the exact source media timestamp in seconds for a clip frame, staying synchronized
/// across timeline cuts, trims, and arbitrary timebases (23.976, 24, 25, 29.97, 30, 60 fps).
///
/// Handles both Premiere `PF_UtilitySuite::GetClipStart` representations:
/// - frame counts (multiplied by frame duration from `GetMediaFrameRate` or `time_step / time_scale`)
/// - `time_scale` ticks (divided by `time_scale`)
///
/// The representation is disambiguated automatically by comparing `clip_duration` against `in_data.total_time`.
#[allow(clippy::too_many_arguments)]
pub fn compute_source_time_secs(
    current_time: i32,
    time_step: i32,
    time_scale: u32,
    total_time: i32,
    timing: ClipTiming,
    offset_secs: f64,
) -> f64 {
    let local_secs = if time_scale > 0 {
        f64::from(current_time) / f64::from(time_scale)
    } else {
        0.0
    };

    let clip_start_secs = if timing.clip_start <= 0 {
        0.0
    } else {
        let frame_secs = if timing.media_ticks_per_frame > 0 && timing.ticks_per_sec > 0 {
            (timing.media_ticks_per_frame as f64) / (timing.ticks_per_sec as f64)
        } else if time_step > 0 && time_scale > 0 {
            f64::from(time_step) / f64::from(time_scale)
        } else {
            1.0 / 30.0
        };

        let treat_as_ticks =
            if timing.clip_duration > 0 && total_time > 0 && time_step > 1 && time_scale > 0 {
                let err_as_ticks = (f64::from(timing.clip_duration) - f64::from(total_time)).abs();
                let err_as_frames = (f64::from(timing.clip_duration) * f64::from(time_step)
                    - f64::from(total_time))
                .abs();
                err_as_ticks < err_as_frames
            } else {
                false
            };

        if treat_as_ticks {
            f64::from(timing.clip_start) / f64::from(time_scale)
        } else {
            f64::from(timing.clip_start) * frame_secs
        }
    };

    clip_start_secs + local_secs + offset_secs
}

// ---------------------------------------------------------------------------
// PF_Handle helpers for flat sequence_data persistence
// ---------------------------------------------------------------------------

/// Allocates a host `PF_Handle` initialized with `bytes`.
pub unsafe fn alloc_handle_with_bytes(in_data: *const PF_InData, bytes: &[u8]) -> PF_Handle {
    if in_data.is_null() {
        return ptr::null_mut();
    }
    let utils = unsafe { (*in_data).utils };
    if utils.is_null() {
        return ptr::null_mut();
    }
    let (Some(new_h), Some(lock_h), Some(unlock_h)) = (unsafe {
        (
            (*utils).host_new_handle,
            (*utils).host_lock_handle,
            (*utils).host_unlock_handle,
        )
    }) else {
        return ptr::null_mut();
    };
    let h = unsafe { new_h(bytes.len() as u64) };
    if h.is_null() {
        return ptr::null_mut();
    }
    let p = unsafe { lock_h(h) } as *mut u8;
    if !p.is_null() {
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    unsafe { unlock_h(h) };
    h
}

struct LockedHandleGuard {
    handle: PF_Handle,
    unlock: Option<unsafe extern "C" fn(PF_Handle)>,
}

impl Drop for LockedHandleGuard {
    fn drop(&mut self) {
        if let Some(unlock_h) = self.unlock {
            unsafe { unlock_h(self.handle) };
        }
    }
}

/// Locks a host `PF_Handle` via `host_lock_handle` (falling back to `*h` only if
/// `host_lock_handle` is `None`) and returns `(data_ptr, guard)` so `host_unlock_handle`
/// is always invoked when the guard drops.
unsafe fn lock_handle_scoped(
    utils: *mut premiere_sys::_PF_UtilCallbacks,
    h: PF_Handle,
) -> Option<(*mut u8, LockedHandleGuard)> {
    let lock_opt = unsafe { (*utils).host_lock_handle };
    let unlock_opt = unsafe { (*utils).host_unlock_handle };
    let (data_ptr, guard) = if let Some(lock_h) = lock_opt {
        let ptr = unsafe { lock_h(h) } as *mut u8;
        (
            ptr,
            LockedHandleGuard {
                handle: h,
                unlock: unlock_opt,
            },
        )
    } else {
        (
            unsafe { *h } as *mut u8,
            LockedHandleGuard {
                handle: h,
                unlock: None,
            },
        )
    };
    if data_ptr.is_null() {
        None
    } else {
        Some((data_ptr, guard))
    }
}

/// Reads the byte slice of a host `PF_Handle` (e.g. `in_data.sequence_data`), locking via
/// `host_lock_handle` and unlocking via `host_unlock_handle`.
pub unsafe fn read_locked_handle_bytes(in_data: *const PF_InData, h: PF_Handle) -> Option<Vec<u8>> {
    if in_data.is_null() || h.is_null() {
        return None;
    }
    let utils = unsafe { (*in_data).utils };
    if utils.is_null() {
        return None;
    }
    let get_size = unsafe { (*utils).host_get_handle_size }?;
    let size = unsafe { get_size(h) } as usize;
    if size == 0 || size > 64 * 1024 {
        return None;
    }
    let (data_ptr, _guard) = unsafe { lock_handle_scoped(utils, h) }?;
    Some(unsafe { std::slice::from_raw_parts(data_ptr as *const u8, size) }.to_vec())
}

/// Overwrites a host `PF_Handle` in place when its size is at least `bytes.len()`, locking via
/// `host_lock_handle` and unlocking via `host_unlock_handle`.
pub unsafe fn write_locked_handle_in_place(
    in_data: *const PF_InData,
    h: PF_Handle,
    bytes: &[u8],
) -> bool {
    if in_data.is_null() || h.is_null() {
        return false;
    }
    let utils = unsafe { (*in_data).utils };
    if utils.is_null() {
        return false;
    }
    let Some(get_size) = (unsafe { (*utils).host_get_handle_size }) else {
        return false;
    };
    let size = unsafe { get_size(h) } as usize;
    if size < bytes.len() {
        return false;
    }
    let Some((data_ptr, _guard)) = (unsafe { lock_handle_scoped(utils, h) }) else {
        return false;
    };
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr, bytes.len()) };
    true
}

/// Disposes a host `PF_Handle` safely.
pub unsafe fn dispose_handle(in_data: *const PF_InData, h: PF_Handle) {
    if in_data.is_null() || h.is_null() {
        return;
    }
    let utils = unsafe { (*in_data).utils };
    if !utils.is_null()
        && let Some(dispose) = unsafe { (*utils).host_dispose_handle }
    {
        unsafe { dispose(h) };
    }
}

/// Computes downsample factors `(ds_x, ds_y)` cleanly, falling back to `1.0` if unset.
pub unsafe fn downsample_factors(in_data: *const PF_InData) -> (f32, f32) {
    if in_data.is_null() {
        return (1.0, 1.0);
    }
    let rx = unsafe { (*in_data).downsample_x };
    let ry = unsafe { (*in_data).downsample_y };
    let dx = if rx.den > 0 && rx.num > 0 {
        (rx.num as f32 / rx.den as f32).clamp(0.0625, 4.0)
    } else {
        1.0
    };
    let dy = if ry.den > 0 && ry.num > 0 {
        (ry.num as f32 / ry.den as f32).clamp(0.0625, 4.0)
    } else {
        1.0
    };
    (dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_detection_distinguishes_premiere_and_after_effects() {
        assert_eq!(HostApp::from_appl_id(0x5072_4d72), HostApp::Premiere);
        assert_eq!(HostApp::from_appl_id(0x4658_5443), HostApp::AfterEffects);
        assert_eq!(HostApp::from_appl_id(0), HostApp::Other);
    }

    #[test]
    fn clip_cut_timestamp_sync_frames_and_ticks() {
        // Case 1: 23.976 fps (time_scale=24000, time_step=1001), 10-second cut starting at frame 1440 (~60.06s)
        let ticks_per_sec = 254_016_000_000i64;
        let ticks_per_frame = 10_594_584_000i64; // 254016000000 * 1001 / 24000
        let timing_frames = ClipTiming {
            clip_start: 1440,
            clip_duration: 240,
            media_ticks_per_frame: ticks_per_frame,
            ticks_per_sec,
        };
        let t0 = compute_source_time_secs(0, 1001, 24000, 240 * 1001, timing_frames, 0.0);
        let expected_start = 1440.0 * (1001.0 / 24000.0);
        assert!((t0 - expected_start).abs() < 1e-4, "got {t0}");

        // 24 frames into the cut (+1.001s) with -0.5s user offset
        let t1 = compute_source_time_secs(24 * 1001, 1001, 24000, 240 * 1001, timing_frames, -0.5);
        assert!((t1 - (expected_start + 1.001 - 0.5)).abs() < 1e-4);

        // Case 2: Host returns GetClipStart / GetClipDuration in time_scale ticks directly
        let timing_ticks = ClipTiming {
            clip_start: 60 * 30_000,
            clip_duration: 10 * 30_000,
            media_ticks_per_frame: 0,
            ticks_per_sec: 0,
        };
        let t_ticks =
            compute_source_time_secs(15_000, 1000, 30_000, 10 * 30_000, timing_ticks, 0.25);
        assert!((t_ticks - 60.75).abs() < 1e-6, "got {t_ticks}");

        // Case 3: Uncut clip (clip_start = 0) at 25 fps
        let t_uncut = compute_source_time_secs(50, 1, 25, 250, ClipTiming::default(), 0.0);
        assert!((t_uncut - 2.0).abs() < 1e-6);
    }

    #[test]
    fn handle_helpers_balance_lock_and_unlock_callbacks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MockHandle {
            data_ptr: *mut c_void,
            buf: Vec<u8>,
        }

        static LOCKS: AtomicUsize = AtomicUsize::new(0);
        static UNLOCKS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn mock_new(size: u64) -> PF_Handle {
            let mut buf = vec![0u8; size as usize];
            let data_ptr = buf.as_mut_ptr() as *mut c_void;
            let boxed = Box::new(MockHandle { data_ptr, buf });
            Box::into_raw(boxed) as PF_Handle
        }

        unsafe extern "C" fn mock_lock(h: PF_Handle) -> *mut c_void {
            LOCKS.fetch_add(1, Ordering::SeqCst);
            let mh = unsafe { &mut *(h as *mut MockHandle) };
            mh.data_ptr = mh.buf.as_mut_ptr() as *mut c_void;
            mh.data_ptr
        }

        unsafe extern "C" fn mock_unlock(_h: PF_Handle) {
            UNLOCKS.fetch_add(1, Ordering::SeqCst);
        }

        unsafe extern "C" fn mock_size(h: PF_Handle) -> u64 {
            let mh = unsafe { &*(h as *const MockHandle) };
            mh.buf.len() as u64
        }

        unsafe extern "C" fn mock_dispose(h: PF_Handle) {
            drop(unsafe { Box::from_raw(h as *mut MockHandle) });
        }

        let mut utils: premiere_sys::_PF_UtilCallbacks = unsafe { std::mem::zeroed() };
        utils.host_new_handle = Some(mock_new);
        utils.host_lock_handle = Some(mock_lock);
        utils.host_unlock_handle = Some(mock_unlock);
        utils.host_get_handle_size = Some(mock_size);
        utils.host_dispose_handle = Some(mock_dispose);

        let mut in_data: PF_InData = unsafe { std::mem::zeroed() };
        in_data.utils = &mut utils;

        LOCKS.store(0, Ordering::SeqCst);
        UNLOCKS.store(0, Ordering::SeqCst);

        let h = unsafe { alloc_handle_with_bytes(&in_data, b"hello123") };
        assert!(!h.is_null());
        assert_eq!(
            unsafe { read_locked_handle_bytes(&in_data, h) }.as_deref(),
            Some(b"hello123".as_slice())
        );
        assert!(unsafe { write_locked_handle_in_place(&in_data, h, b"world999") });
        assert_eq!(
            unsafe { read_locked_handle_bytes(&in_data, h) }.as_deref(),
            Some(b"world999".as_slice())
        );
        unsafe { dispose_handle(&in_data, h) };

        assert_eq!(LOCKS.load(Ordering::SeqCst), 4);
        assert_eq!(UNLOCKS.load(Ordering::SeqCst), 4);
    }
}
