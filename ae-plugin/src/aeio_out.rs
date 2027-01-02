//! Native After Effects AEIO Render Queue Output Module (`Ars Video` — MP4/WebM/MKV/MOV/GIF).
//!
//! Safety & performance architecture:
//! - GPU-first hardware encoding (`NVENC` / `QSV` / `AMF` / `MF`) across H.264, H.265, and AV1,
//!   with selectable CPU fallback (`libx264`, `libx265`, `libsvtav1`, `libvpx-vp9`, `prores_ks`).
//! - Accurate BT.709 RGB->YUV matrix conversion and color metadata tagging (zero gamma washout),
//!   plus 8-bit 4:2:0 / 10-bit 4:2:0 / 4:4:4 and true ProRes 4444 Alpha support.
//! - Stores flat `ArsOutputOptions` (`#[repr(C)]`) inside a genuine `AEGP_MemHandle` via
//!   `AEGP_MemorySuite1`, so `.aep` project serialization and `Ctrl+D` Output Module duplication
//!   in Render Queue never double-free or pass mismatched pointer types.
//! - Streams AE frames through a `2 MB` `BufWriter<ChildStdin>` with a single-write contiguous
//!   frame fast path and signed `PF_EffectWorld::rowbytes` safety.
//! - Uses `.ars-tmp-<pid>-<seq>` scratch paths + `sweep_stale_temps_in_dir`, Windows atomic
//!   `MoveFileExW`, and an RAII `Drop` on `ActiveEncode` so aborted renders leave zero temp files.
#![allow(non_snake_case)]

use crate::ae_abi::{kA_Err_NONE, kSPNoError, log_line};
use crate::aeio_in::cached_ffmpeg_pair;
use after_effects_sys::*;
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};

const CREATE_NO_WINDOW: u32 = ars::media::vram_cache::BACKGROUND_PROCESS_FLAGS;
const ARSO_SIG: AEIO_ModuleSignature = 0x4152_534F; // 'ARSO'
const OPT_MAGIC: u32 = 0x4152_5332; // 'ARS2'
const VIDEO_PIPE_BUF: usize = 2 * 1024 * 1024;
const AUDIO_PIPE_BUF: usize = 256 * 1024;

// Container indices
pub const CONT_MP4: u8 = 0;
pub const CONT_WEBM: u8 = 1;
pub const CONT_MKV: u8 = 2;
pub const CONT_MOV: u8 = 3;
pub const CONT_GIF: u8 = 4;

// Video codec indices
pub const CODEC_H264: u8 = 0;
pub const CODEC_H265: u8 = 1;
pub const CODEC_AV1: u8 = 2;
pub const CODEC_VP9: u8 = 3;
pub const CODEC_PRORES_422: u8 = 4;
pub const CODEC_PRORES_4444: u8 = 5;

// Encoder preference
pub const ENC_AUTO_GPU: u8 = 0;
pub const ENC_CPU: u8 = 1;

// Rate control mode
pub const RATE_CRF: u8 = 0;
pub const RATE_BITRATE: u8 = 1;
pub const RATE_TARGET_MB: u8 = 2;

// Pixel format mode
pub const PIX_8BIT_420: u8 = 0;
pub const PIX_10BIT_420: u8 = 1;
pub const PIX_8BIT_444: u8 = 2;

// Audio codec
pub const AUD_AAC: u8 = 0;
pub const AUD_OPUS: u8 = 1;
pub const AUD_PCM: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuVendor {
    Nvenc,
    Qsv,
    Amf,
    Mf,
}

impl GpuVendor {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::Qsv => "QSV",
            Self::Amf => "AMF",
            Self::Mf => "GPU",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HwEncoders {
    pub h264_gpu: Option<GpuVendor>,
    pub h265_gpu: Option<GpuVendor>,
    pub av1_gpu: Option<GpuVendor>,
    pub av1_has_svt: bool,
}

static HW_ENCODERS: OnceLock<HwEncoders> = OnceLock::new();
static ACTIVE_ENCODES: OnceLock<Mutex<HashMap<usize, ActiveEncode>>> = OnceLock::new();
static OUTPUT_PATHS: OnceLock<Mutex<HashMap<usize, PathBuf>>> = OnceLock::new();
static ACTIVE_ENCODE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Returns true while at least one Render Queue export is actively running through `Ars Render`.
pub fn has_active_encode() -> bool {
    ACTIVE_ENCODE_COUNT.load(Ordering::Acquire) > 0
}

fn active_encodes() -> &'static Mutex<HashMap<usize, ActiveEncode>> {
    ACTIVE_ENCODES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn output_paths() -> &'static Mutex<HashMap<usize, PathBuf>> {
    OUTPUT_PATHS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Aborts and cleans up any active Render Queue encodes if AE unloads plugins unexpectedly.
pub fn shutdown_all_encodes() {
    if let Some(map) = ACTIVE_ENCODES.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
    }
}

fn probe_single_encoder(ffmpeg: &Path, name: &str) -> bool {
    let mut cmd = Command::new(ffmpeg);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x256:d=0.04:r=25",
        "-frames:v",
        "1",
        "-c:v",
        name,
        "-pix_fmt",
        "yuv420p",
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

fn probe_gpu_for(ffmpeg: &Path, family: &str) -> Option<GpuVendor> {
    let candidates = [
        (GpuVendor::Nvenc, format!("{family}_nvenc")),
        (GpuVendor::Qsv, format!("{family}_qsv")),
        (GpuVendor::Amf, format!("{family}_amf")),
        (GpuVendor::Mf, format!("{family}_mf")),
    ];
    for (vendor, name) in candidates {
        if probe_single_encoder(ffmpeg, &name) {
            return Some(vendor);
        }
    }
    None
}

/// Probes available GPU hardware encoders (H.264, H.265, AV1) in parallel once and caches them.
pub fn detect_hw_encoders(ffmpeg: &Path) -> HwEncoders {
    *HW_ENCODERS.get_or_init(|| {
        let (h264_gpu, h265_gpu, av1_gpu, av1_has_svt) = std::thread::scope(|s| {
            let t1 = s.spawn(|| probe_gpu_for(ffmpeg, "h264"));
            let t2 = s.spawn(|| probe_gpu_for(ffmpeg, "hevc"));
            let t3 = s.spawn(|| probe_gpu_for(ffmpeg, "av1"));
            let t4 = s.spawn(|| probe_single_encoder(ffmpeg, "libsvtav1"));
            (
                t1.join().unwrap_or(None),
                t2.join().unwrap_or(None),
                t3.join().unwrap_or(None),
                t4.join().unwrap_or(false),
            )
        });
        let hw = HwEncoders {
            h264_gpu,
            h265_gpu,
            av1_gpu,
            av1_has_svt,
        };
        log_line(&format!(
            "AEIO_Out encoders: H.264={:?} H.265={:?} AV1={:?} SVT={}",
            hw.h264_gpu, hw.h265_gpu, hw.av1_gpu, hw.av1_has_svt
        ));
        hw
    })
}

pub fn cached_hw_encoders() -> Option<HwEncoders> {
    cached_ffmpeg_pair().map(|(ffmpeg, _)| detect_hw_encoders(ffmpeg))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArsOutputOptions {
    pub magic: u32,
    pub container: u8,
    pub codec: u8,
    pub encoder_mode: u8,
    pub rate_mode: u8,
    /// Quality value (CRF/CQ `0..=51`; for GIF: `0`=High 256c, `1`=Balanced 192c, `2`=Compact 128c)
    pub crf: u8,
    pub pix_fmt: u8,
    pub audio_codec: u8,
    pub faststart: u8,
    pub audio_kbps: u16,
    pub _pad: u16,
    pub bitrate_mbps: f32,
    pub target_mb: f32,
}

impl Default for ArsOutputOptions {
    fn default() -> Self {
        Self {
            magic: OPT_MAGIC,
            container: CONT_MP4,
            codec: CODEC_H264,
            encoder_mode: ENC_AUTO_GPU,
            rate_mode: RATE_CRF,
            crf: 18,
            pix_fmt: PIX_8BIT_420,
            audio_codec: AUD_AAC,
            faststart: 1,
            audio_kbps: 256,
            _pad: 0,
            bitrate_mbps: 20.0,
            target_mb: 25.0,
        }
    }
}

impl ArsOutputOptions {
    pub fn valid_codecs_for(container: u8) -> &'static [u8] {
        match container {
            CONT_MP4 => &[CODEC_H264, CODEC_H265, CODEC_AV1],
            CONT_WEBM => &[CODEC_VP9, CODEC_AV1],
            CONT_MKV => &[CODEC_H264, CODEC_H265, CODEC_AV1, CODEC_VP9],
            CONT_MOV => &[CODEC_PRORES_422, CODEC_PRORES_4444, CODEC_H264, CODEC_H265],
            CONT_GIF => &[],
            _ => &[CODEC_H264],
        }
    }

    pub fn valid_audio_for(container: u8) -> &'static [u8] {
        match container {
            CONT_MP4 => &[AUD_AAC],
            CONT_WEBM => &[AUD_OPUS],
            CONT_MKV => &[AUD_AAC, AUD_OPUS, AUD_PCM],
            CONT_MOV => &[AUD_PCM, AUD_AAC],
            CONT_GIF => &[],
            _ => &[AUD_AAC],
        }
    }

    pub fn sanitized(mut self) -> Self {
        if self.magic != OPT_MAGIC {
            return Self::default();
        }
        if self.container > CONT_GIF {
            self.container = CONT_MP4;
        }
        let vc = Self::valid_codecs_for(self.container);
        if !vc.is_empty() && !vc.contains(&self.codec) {
            self.codec = vc[0];
        }
        if self.encoder_mode > ENC_CPU {
            self.encoder_mode = ENC_AUTO_GPU;
        }
        if self.rate_mode > RATE_TARGET_MB {
            self.rate_mode = RATE_CRF;
        }
        if self.container == CONT_GIF {
            self.crf = self.crf.min(2);
            self.rate_mode = RATE_CRF;
        } else {
            self.crf = self.crf.min(51);
        }
        if self.pix_fmt > PIX_8BIT_444 {
            self.pix_fmt = PIX_8BIT_420;
        }
        let va = Self::valid_audio_for(self.container);
        if !va.is_empty() && !va.contains(&self.audio_codec) {
            self.audio_codec = va[0];
        }
        self.faststart = if self.faststart != 0 { 1 } else { 0 };
        if !matches!(self.audio_kbps, 128 | 192 | 256 | 320) {
            self.audio_kbps = 256;
        }
        if !self.bitrate_mbps.is_finite() || self.bitrate_mbps < 1.0 {
            self.bitrate_mbps = 20.0;
        }
        self.bitrate_mbps = self.bitrate_mbps.clamp(1.0, 400.0);
        if !self.target_mb.is_finite() || self.target_mb < 1.0 {
            self.target_mb = 25.0;
        }
        self.target_mb = self.target_mb.clamp(1.0, 16_384.0);
        self._pad = 0;
        self
    }

    pub fn is_prores(&self) -> bool {
        matches!(self.codec, CODEC_PRORES_422 | CODEC_PRORES_4444)
    }

    pub fn supports_gpu(&self) -> bool {
        self.container != CONT_GIF && matches!(self.codec, CODEC_H264 | CODEC_H265 | CODEC_AV1)
    }

    pub fn ext(&self) -> &'static str {
        match self.container {
            CONT_WEBM => ".webm",
            CONT_MKV => ".mkv",
            CONT_MOV => ".mov",
            CONT_GIF => ".gif",
            _ => ".mp4",
        }
    }

    pub fn clean_ext(&self) -> &'static str {
        self.ext().trim_start_matches('.')
    }

    pub fn container_label(&self) -> &'static str {
        match self.container {
            CONT_WEBM => "WebM",
            CONT_MKV => "MKV",
            CONT_MOV => "MOV",
            CONT_GIF => "GIF",
            _ => "MP4",
        }
    }

    pub fn codec_label(codec: u8) -> &'static str {
        match codec {
            CODEC_H265 => "H.265",
            CODEC_AV1 => "AV1",
            CODEC_VP9 => "VP9",
            CODEC_PRORES_422 => "ProRes 422 HQ",
            CODEC_PRORES_4444 => "ProRes 4444",
            _ => "H.264",
        }
    }

    pub fn audio_codec_label(ac: u8) -> &'static str {
        match ac {
            AUD_OPUS => "Opus",
            AUD_PCM => "PCM",
            _ => "AAC",
        }
    }

    pub fn pix_fmt_label(pf: u8) -> &'static str {
        match pf {
            PIX_10BIT_420 => "10-bit",
            PIX_8BIT_444 => "4:4:4",
            _ => "8-bit 4:2:0",
        }
    }

    pub fn resolved_encoder_badge(&self, hw: Option<HwEncoders>) -> &'static str {
        if self.container == CONT_GIF {
            return "Palettegen";
        }
        if self.is_prores() {
            return "ProRes";
        }
        if self.codec == CODEC_VP9 {
            return "CPU VP9";
        }
        if self.encoder_mode == ENC_AUTO_GPU
            && let Some(h) = hw
        {
            let v = match self.codec {
                CODEC_H264 => {
                    // 10-bit H.264 falls back cleanly to x264
                    if self.pix_fmt == PIX_10BIT_420 {
                        None
                    } else {
                        h.h264_gpu
                    }
                }
                CODEC_H265 => h.h265_gpu,
                CODEC_AV1 => h.av1_gpu,
                _ => None,
            };
            if let Some(vendor) = v {
                return vendor.short_label();
            }
        }
        match self.codec {
            CODEC_H264 => "x264 CPU",
            CODEC_H265 => "x265 CPU",
            CODEC_AV1 => {
                if hw.is_some_and(|h| h.av1_has_svt) {
                    "SVT-AV1"
                } else {
                    "libaom"
                }
            }
            _ => "CPU",
        }
    }

    pub fn format_label(&self) -> String {
        if self.container == CONT_GIF {
            "GIF (Animated)".into()
        } else {
            format!(
                "{} ({})",
                self.container_label(),
                Self::codec_label(self.codec)
            )
        }
    }

    /// Strictly ASCII summary string for AE's `AEIO_Verbiage` (avoids UTF-8 mojibake in AE UI).
    pub fn summary_ascii(&self, hw: Option<HwEncoders>) -> String {
        if self.container == CONT_GIF {
            let q = match self.crf {
                0 => "High (256 colors)",
                1 => "Balanced (192 colors)",
                _ => "Compact (15 fps)",
            };
            return format!("GIF | {q}");
        }
        let enc = self.resolved_encoder_badge(hw);
        let rate = if self.is_prores() {
            if self.codec == CODEC_PRORES_4444 {
                "12-bit RGBA Alpha".to_owned()
            } else {
                "10-bit 4:2:2".to_owned()
            }
        } else {
            match self.rate_mode {
                RATE_BITRATE => format!("{:.0} Mbps", self.bitrate_mbps),
                RATE_TARGET_MB => format!("Target {:.0} MB", self.target_mb),
                _ => format!("CQ {}", self.crf),
            }
        };
        let aud = if self.audio_codec == AUD_PCM {
            "PCM".to_owned()
        } else {
            format!(
                "{} {}k",
                Self::audio_codec_label(self.audio_codec),
                self.audio_kbps
            )
        };
        if self.is_prores() {
            format!(
                "{} {} | {} | {}",
                self.container_label(),
                Self::codec_label(self.codec),
                rate,
                aud
            )
        } else {
            format!(
                "{} {} ({}) | {} | {} | {}",
                self.container_label(),
                Self::codec_label(self.codec),
                enc,
                rate,
                Self::pix_fmt_label(self.pix_fmt),
                aud
            )
        }
    }
}

struct ActiveEncode {
    video_temp: PathBuf,
    audio_temp: PathBuf,
    audio_file: Option<BufWriter<File>>,
    final_path: PathBuf,
    width: usize,
    height: usize,
    sound_rate: u32,
    sound_channels: u16,
    sound_sample_bytes: u16,
    sound_is_float: bool,
    child: Child,
    /// Bounded 2-frame async pipe queue + reusable buffer pool (caps plugin memory to ~16 MB
    /// and prevents FFmpeg/NVENC GOP flushes from stalling AE's render thread).
    frame_tx: Option<SyncSender<Vec<u8>>>,
    pool_rx: Receiver<Vec<u8>>,
    writer_failed: Arc<AtomicBool>,
    writer_thread: Option<std::thread::JoinHandle<()>>,
    stderr_thread: Option<std::thread::JoinHandle<String>>,
    opts: ArsOutputOptions,
    frames_written: u64,
    committed: bool,
}

impl Drop for ActiveEncode {
    fn drop(&mut self) {
        ACTIVE_ENCODE_COUNT.fetch_sub(1, Ordering::AcqRel);
        drop(self.frame_tx.take());
        if let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
        drop(self.audio_file.take());
        if !self.committed {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.video_temp);
        let _ = std::fs::remove_file(&self.audio_temp);
    }
}

fn copy_cstr(dst: &mut [A_char], src: &str) {
    dst.fill(0);
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as A_char;
    }
}

unsafe fn acquire_io_out(spbasic: *const SPBasicSuite) -> Option<*const AEGP_IOOutSuite4> {
    if spbasic.is_null() {
        return None;
    }
    let acq = unsafe { (*spbasic).AcquireSuite }?;
    let mut ptr: *const c_void = ptr::null();
    let err = unsafe {
        acq(
            kAEGPIOOutSuite.as_ptr() as *const c_char,
            kAEGPIOOutSuiteVersion4 as i32,
            &mut ptr,
        )
    };
    if err == kSPNoError && !ptr.is_null() {
        Some(ptr as *const AEGP_IOOutSuite4)
    } else {
        None
    }
}

unsafe fn release_io_out(spbasic: *const SPBasicSuite) {
    if !spbasic.is_null()
        && let Some(rel) = unsafe { (*spbasic).ReleaseSuite }
    {
        let _ = unsafe {
            rel(
                kAEGPIOOutSuite.as_ptr() as *const c_char,
                kAEGPIOOutSuiteVersion4 as i32,
            )
        };
    }
}

unsafe fn acquire_mem(spbasic: *const SPBasicSuite) -> Option<*const AEGP_MemorySuite1> {
    if spbasic.is_null() {
        return None;
    }
    let acq = unsafe { (*spbasic).AcquireSuite }?;
    let mut ptr: *const c_void = ptr::null();
    let err = unsafe {
        acq(
            kAEGPMemorySuite.as_ptr() as *const c_char,
            kAEGPMemorySuiteVersion1 as i32,
            &mut ptr,
        )
    };
    if err == kSPNoError && !ptr.is_null() {
        Some(ptr as *const AEGP_MemorySuite1)
    } else {
        None
    }
}

unsafe fn release_mem(spbasic: *const SPBasicSuite) {
    if !spbasic.is_null()
        && let Some(rel) = unsafe { (*spbasic).ReleaseSuite }
    {
        let _ = unsafe {
            rel(
                kAEGPMemorySuite.as_ptr() as *const c_char,
                kAEGPMemorySuiteVersion1 as i32,
            )
        };
    }
}

unsafe fn alloc_opts_mem(
    sp: *const SPBasicSuite,
    plug_id: AEGP_PluginID,
    opts: ArsOutputOptions,
) -> AEGP_MemHandle {
    let Some(ms) = (unsafe { acquire_mem(sp) }) else {
        return ptr::null_mut();
    };
    let sz = std::mem::size_of::<ArsOutputOptions>() as AEGP_MemSize;
    let mut mem: AEGP_MemHandle = ptr::null_mut();
    if let Some(new_fn) = unsafe { (*ms).AEGP_NewMemHandle }
        && unsafe {
            new_fn(
                plug_id,
                c"ArsOutOpts".as_ptr() as *const A_char,
                sz,
                AEGP_MemFlag_CLEAR as AEGP_MemFlag,
                &mut mem,
            )
        } == kA_Err_NONE
        && !mem.is_null()
    {
        let mut dst: *mut c_void = ptr::null_mut();
        if let Some(lock_fn) = unsafe { (*ms).AEGP_LockMemHandle }
            && unsafe { lock_fn(mem, &mut dst) } == kA_Err_NONE
            && !dst.is_null()
        {
            unsafe {
                ptr::copy_nonoverlapping(
                    &opts as *const ArsOutputOptions as *const u8,
                    dst as *mut u8,
                    std::mem::size_of::<ArsOutputOptions>(),
                );
                if let Some(unlock_fn) = (*ms).AEGP_UnlockMemHandle {
                    let _ = unlock_fn(mem);
                }
            }
        }
    }
    unsafe { release_mem(sp) };
    mem
}

unsafe fn read_opts_from_spec(
    sp: *const SPBasicSuite,
    io_out: *const AEGP_IOOutSuite4,
    out_h: AEIO_OutSpecH,
) -> ArsOutputOptions {
    let Some(get_fn) = (unsafe { (*io_out).AEGP_GetOutSpecOptionsHandle }) else {
        return ArsOutputOptions::default();
    };
    let mut raw: *mut c_void = ptr::null_mut();
    if unsafe { get_fn(out_h, &mut raw) } != kA_Err_NONE || raw.is_null() {
        return ArsOutputOptions::default();
    }
    let mem = raw as AEGP_MemHandle;
    let Some(ms) = (unsafe { acquire_mem(sp) }) else {
        return ArsOutputOptions::default();
    };
    let mut sz: AEGP_MemSize = 0;
    let has_size = unsafe {
        (*ms)
            .AEGP_GetMemHandleSize
            .is_some_and(|f| f(mem, &mut sz) == kA_Err_NONE)
    };
    let mut opts = ArsOutputOptions::default();
    if has_size && (sz as usize) >= std::mem::size_of::<ArsOutputOptions>() {
        let mut src: *mut c_void = ptr::null_mut();
        if let Some(lock_fn) = unsafe { (*ms).AEGP_LockMemHandle }
            && unsafe { lock_fn(mem, &mut src) } == kA_Err_NONE
            && !src.is_null()
        {
            unsafe {
                ptr::copy_nonoverlapping(
                    src as *const u8,
                    &mut opts as *mut ArsOutputOptions as *mut u8,
                    std::mem::size_of::<ArsOutputOptions>(),
                );
                if let Some(unlock_fn) = (*ms).AEGP_UnlockMemHandle {
                    let _ = unlock_fn(mem);
                }
            }
        }
    }
    unsafe { release_mem(sp) };
    opts.sanitized()
}

unsafe fn write_opts_to_spec(
    sp: *const SPBasicSuite,
    plug_id: AEGP_PluginID,
    io_out: *const AEGP_IOOutSuite4,
    out_h: AEIO_OutSpecH,
    opts: ArsOutputOptions,
) {
    let mut existing: *mut c_void = ptr::null_mut();
    let _ = unsafe {
        (*io_out)
            .AEGP_GetOutSpecOptionsHandle
            .map(|f| f(out_h, &mut existing))
    };
    if !existing.is_null()
        && let Some(ms) = unsafe { acquire_mem(sp) }
    {
        let mem = existing as AEGP_MemHandle;
        let mut sz: AEGP_MemSize = 0;
        let ok_sz = unsafe {
            (*ms)
                .AEGP_GetMemHandleSize
                .is_some_and(|f| f(mem, &mut sz) == kA_Err_NONE)
        } && (sz as usize) >= std::mem::size_of::<ArsOutputOptions>();
        if ok_sz {
            let mut dst: *mut c_void = ptr::null_mut();
            if let Some(lock_fn) = unsafe { (*ms).AEGP_LockMemHandle }
                && unsafe { lock_fn(mem, &mut dst) } == kA_Err_NONE
                && !dst.is_null()
            {
                unsafe {
                    ptr::copy_nonoverlapping(
                        &opts as *const ArsOutputOptions as *const u8,
                        dst as *mut u8,
                        std::mem::size_of::<ArsOutputOptions>(),
                    );
                    if let Some(unlock_fn) = (*ms).AEGP_UnlockMemHandle {
                        let _ = unlock_fn(mem);
                    }
                }
                unsafe { release_mem(sp) };
                return;
            }
        }
        unsafe { release_mem(sp) };
    }

    let new_mem = unsafe { alloc_opts_mem(sp, plug_id, opts) };
    if !new_mem.is_null() {
        let mut old: *mut c_void = ptr::null_mut();
        let _ = unsafe {
            (*io_out)
                .AEGP_SetOutSpecOptionsHandle
                .map(|f| f(out_h, new_mem.cast(), &mut old))
        };
        if !old.is_null()
            && let Some(ms) = unsafe { acquire_mem(sp) }
        {
            if let Some(free_fn) = unsafe { (*ms).AEGP_FreeMemHandle } {
                let _ = unsafe { free_fn(old as AEGP_MemHandle) };
            }
            unsafe { release_mem(sp) };
        }
    }
}

unsafe fn take_utf16_mem(sp: *const SPBasicSuite, mem: AEGP_MemHandle) -> Option<PathBuf> {
    if mem.is_null() {
        return None;
    }
    let ms = unsafe { acquire_mem(sp) }?;
    let mut raw: *mut c_void = ptr::null_mut();
    let out =
        if unsafe { ((*ms).AEGP_LockMemHandle?)(mem, &mut raw) } == kA_Err_NONE && !raw.is_null() {
            let p = raw as *const u16;
            let mut len = 0usize;
            while len < 32768 && unsafe { *p.add(len) } != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) });
            let _ = unsafe { ((*ms).AEGP_UnlockMemHandle?)(mem) };
            Some(PathBuf::from(s))
        } else {
            None
        };
    let _ = unsafe { ((*ms).AEGP_FreeMemHandle?)(mem) };
    unsafe { release_mem(sp) };
    out
}

unsafe extern "C" fn init_output_spec(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    user_interacted: *mut A_Boolean,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || out_h.is_null() {
            return 1;
        }
        if !user_interacted.is_null() {
            *user_interacted = 0;
        }
        let sp = (*basic).pica_basicP;
        let Some(io_out) = acquire_io_out(sp) else {
            return 1;
        };
        let cur = read_opts_from_spec(sp, io_out, out_h);
        write_opts_to_spec(sp, (*basic).aegp_plug_id, io_out, out_h, cur);
        release_io_out(sp);
        kA_Err_NONE
    })
    .unwrap_or(1)
}

unsafe extern "C" fn get_flat_output_options(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    options_h: *mut AEIO_Handle,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || out_h.is_null() || options_h.is_null() {
            return 1;
        }
        let sp = (*basic).pica_basicP;
        let opts = if let Some(io_out) = acquire_io_out(sp) {
            let o = read_opts_from_spec(sp, io_out, out_h);
            release_io_out(sp);
            o
        } else {
            ArsOutputOptions::default()
        };
        let mem = alloc_opts_mem(sp, (*basic).aegp_plug_id, opts);
        if !mem.is_null() {
            *options_h = mem as AEIO_Handle;
        }
        kA_Err_NONE
    })
    .unwrap_or(1)
}

unsafe extern "C" fn dispose_output_options(
    basic: *mut AEIO_BasicData,
    options_pv: *mut c_void,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if !basic.is_null()
            && !options_pv.is_null()
            && let Some(ms) = acquire_mem((*basic).pica_basicP)
        {
            if let Some(free_fn) = (*ms).AEGP_FreeMemHandle {
                let _ = free_fn(options_pv as AEGP_MemHandle);
            }
            release_mem((*basic).pica_basicP);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn user_options_dialog(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    _sample0: *const PF_EffectWorld,
    user_interacted: *mut A_Boolean,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if !user_interacted.is_null() {
            *user_interacted = 0;
        }
        if basic.is_null() || out_h.is_null() {
            return kA_Err_NONE;
        }
        let sp = (*basic).pica_basicP;
        let Some(io_out) = acquire_io_out(sp) else {
            return kA_Err_NONE;
        };
        let cur = read_opts_from_spec(sp, io_out, out_h);

        #[cfg(windows)]
        if let Some(updated) = crate::options_dlg::show_output_options_dialog(cur) {
            write_opts_to_spec(
                sp,
                (*basic).aegp_plug_id,
                io_out,
                out_h,
                updated.sanitized(),
            );
            if !user_interacted.is_null() {
                *user_interacted = 1;
            }
        }
        release_io_out(sp);
        kA_Err_NONE
    })
    .unwrap_or(kA_Err_NONE)
}

unsafe extern "C" fn get_output_info(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    verbiage: *mut AEIO_Verbiage,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || out_h.is_null() || verbiage.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        let opts = if let Some(io_out) = acquire_io_out(sp) {
            let o = read_opts_from_spec(sp, io_out, out_h);
            release_io_out(sp);
            o
        } else {
            ArsOutputOptions::default()
        };
        let hw = HW_ENCODERS.get().copied();
        let v = &mut *verbiage;
        copy_cstr(&mut v.name, "Ars Render");
        copy_cstr(&mut v.type_, &opts.format_label());
        copy_cstr(&mut v.sub_type, &opts.summary_ascii(hw));
    });
    kA_Err_NONE
}

unsafe extern "C" fn output_info_changed(
    _basic: *mut AEIO_BasicData,
    _out_h: AEIO_OutSpecH,
) -> A_Err {
    kA_Err_NONE
}

unsafe extern "C" fn set_output_file(
    _basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    file_path_z: *const A_UTF16Char,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if !out_h.is_null() && !file_path_z.is_null() {
            let mut len = 0usize;
            while len < 32768 && *file_path_z.add(len) != 0 {
                len += 1;
            }
            if len > 0 {
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(file_path_z, len));
                let mut map = output_paths().lock().unwrap_or_else(|e| e.into_inner());
                if map.len() > 64 {
                    map.clear();
                }
                map.insert(out_h as usize, PathBuf::from(s));
            }
        }
    });
    AEIO_Err_USE_DFLT_CALLBACK as A_Err
}

unsafe extern "C" fn get_sizes(
    _basic: *mut AEIO_BasicData,
    _out_h: AEIO_OutSpecH,
    _free_space: *mut A_u_longlong,
    _file_size: *mut A_u_longlong,
) -> A_Err {
    AEIO_Err_USE_DFLT_CALLBACK as A_Err
}

unsafe extern "C" fn write_labels(
    _basic: *mut AEIO_BasicData,
    _out_h: AEIO_OutSpecH,
    _written: *mut AEIO_LabelFlags,
) -> A_Err {
    AEIO_Err_USE_DFLT_CALLBACK as A_Err
}

unsafe extern "C" fn flush_out_spec(_basic: *mut AEIO_BasicData, out_h: AEIO_OutSpecH) -> A_Err {
    if !out_h.is_null() {
        output_paths()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(out_h as usize));
    }
    kA_Err_NONE
}

unsafe extern "C" fn idle_out(
    _basic: *mut AEIO_BasicData,
    _sig: AEIO_ModuleSignature,
    _idle_flags: *mut AEIO_IdleFlags,
) -> A_Err {
    kA_Err_NONE
}

unsafe extern "C" fn get_output_suffix(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    suffix: *mut A_char,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || out_h.is_null() || suffix.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        let ext = if let Some(io_out) = acquire_io_out(sp) {
            let e = read_opts_from_spec(sp, io_out, out_h).ext();
            release_io_out(sp);
            e
        } else {
            ".mp4"
        };
        let dst = std::slice::from_raw_parts_mut(suffix, 16);
        copy_cstr(dst, ext);
    });
    kA_Err_NONE
}

unsafe extern "C" fn get_depths(
    _basic: *mut AEIO_BasicData,
    _out_h: AEIO_OutSpecH,
    which: *mut AEIO_SupportedDepthFlags,
) -> A_Err {
    if !which.is_null() {
        unsafe {
            *which = (AEIO_SupportedDepthFlags_DEPTH_24 | AEIO_SupportedDepthFlags_DEPTH_32)
                as AEIO_SupportedDepthFlags;
        }
    }
    kA_Err_NONE
}

/// Builds FFmpeg video encoding arguments (GPU-first H.264/H.265/AV1, ProRes 422/4444, VP9, GIF,
/// exact BT.709 matrix/tags, CRF/Bitrate/Target Size).
fn append_video_args(
    cmd: &mut Command,
    opts: ArsOutputOptions,
    hw: HwEncoders,
    w: i32,
    h: i32,
    dur_secs: f64,
) {
    if opts.container == CONT_GIF {
        let gif_filter = match opts.crf {
            0 => {
                "split[s0][s1];[s0]palettegen=max_colors=256:stats_mode=diff[p];[s1][p]paletteuse=dither=sierra2_4a"
            }
            1 => {
                "split[s0][s1];[s0]palettegen=max_colors=192:stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3"
            }
            _ => {
                "fps=15,split[s0][s1];[s0]palettegen=max_colors=128:stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=4"
            }
        };
        cmd.args(["-vf", gif_filter, "-loop", "0"]);
        return;
    }

    // Exact BT.709 RGB->YUV matrix conversion (prevents color/gamma washout) + even dimensions.
    let mut vf_parts: Vec<&str> = Vec::new();
    if (w % 2) != 0 || (h % 2) != 0 {
        vf_parts.push("pad=ceil(iw/2)*2:ceil(ih/2)*2");
    }
    if opts.codec == CODEC_PRORES_4444 {
        vf_parts.push(
            "scale=out_color_matrix=bt709:out_range=tv:flags=bilinear+accurate_rnd,format=yuva444p10le",
        );
    } else {
        vf_parts.push("scale=out_color_matrix=bt709:out_range=tv:flags=bilinear+accurate_rnd");
    }
    if !vf_parts.is_empty() {
        cmd.args(["-vf", &vf_parts.join(",")]);
    }
    cmd.args([
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
    ]);

    // ProRes 422 HQ / ProRes 4444 (with true Alpha)
    if opts.codec == CODEC_PRORES_422 {
        cmd.args([
            "-c:v",
            "prores_ks",
            "-profile:v",
            "3",
            "-vendor",
            "apl0",
            "-pix_fmt",
            "yuv422p10le",
        ]);
        return;
    }
    if opts.codec == CODEC_PRORES_4444 {
        cmd.args([
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4",
            "-vendor",
            "apl0",
            "-pix_fmt",
            "yuva444p10le",
        ]);
        return;
    }

    // Compute target bitrate in kbps when using Bitrate or Target Size mode.
    let target_vid_kbps: Option<u64> = match opts.rate_mode {
        RATE_BITRATE => Some((opts.bitrate_mbps.clamp(1.0, 400.0) * 1000.0).round() as u64),
        RATE_TARGET_MB => {
            let total_bits = opts.target_mb.max(1.0) as f64 * 8.0 * 1024.0 * 1024.0 * 0.96;
            let aud_bps = if opts.audio_codec == AUD_PCM {
                1_536_000.0
            } else {
                (opts.audio_kbps as f64) * 1000.0
            };
            let kbps = (((total_bits / dur_secs.max(0.1)) - aud_bps).max(150_000.0) / 1000.0)
                .round() as u64;
            Some(kbps)
        }
        _ => None,
    };

    let use_gpu = opts.encoder_mode == ENC_AUTO_GPU;
    let crf_str = opts.crf.clamp(0, 51).to_string();

    // Resolve chosen encoder + compatible pixel format
    enum Chosen {
        Nvenc(&'static str),
        Qsv(&'static str),
        Amf(&'static str),
        Mf(&'static str),
        X264,
        X265,
        SvtAv1,
        LibAom,
        Vp9,
    }

    let chosen = match opts.codec {
        CODEC_H264 => {
            if use_gpu && opts.pix_fmt != PIX_10BIT_420 {
                match hw.h264_gpu {
                    Some(GpuVendor::Nvenc) => Chosen::Nvenc("h264_nvenc"),
                    Some(GpuVendor::Qsv) => Chosen::Qsv("h264_qsv"),
                    Some(GpuVendor::Amf) => Chosen::Amf("h264_amf"),
                    Some(GpuVendor::Mf) => Chosen::Mf("h264_mf"),
                    None => Chosen::X264,
                }
            } else {
                Chosen::X264
            }
        }
        CODEC_H265 => {
            if use_gpu {
                match hw.h265_gpu {
                    Some(GpuVendor::Nvenc) => Chosen::Nvenc("hevc_nvenc"),
                    Some(GpuVendor::Qsv) => Chosen::Qsv("hevc_qsv"),
                    Some(GpuVendor::Amf) => Chosen::Amf("hevc_amf"),
                    Some(GpuVendor::Mf) => Chosen::Mf("hevc_mf"),
                    None => Chosen::X265,
                }
            } else {
                Chosen::X265
            }
        }
        CODEC_AV1 => {
            if use_gpu {
                match hw.av1_gpu {
                    Some(GpuVendor::Nvenc) => Chosen::Nvenc("av1_nvenc"),
                    Some(GpuVendor::Qsv) => Chosen::Qsv("av1_qsv"),
                    Some(GpuVendor::Amf) => Chosen::Amf("av1_amf"),
                    Some(GpuVendor::Mf) => Chosen::Mf("av1_mf"),
                    None => {
                        if hw.av1_has_svt {
                            Chosen::SvtAv1
                        } else {
                            Chosen::LibAom
                        }
                    }
                }
            } else if hw.av1_has_svt {
                Chosen::SvtAv1
            } else {
                Chosen::LibAom
            }
        }
        _ => Chosen::Vp9,
    };

    match chosen {
        Chosen::Nvenc(enc) => {
            cmd.args(["-c:v", enc, "-preset", "p5", "-tune", "hq"]);
            if enc == "hevc_nvenc" {
                cmd.args(["-tag:v", "hvc1"]);
            }
            let pf = match (enc, opts.pix_fmt) {
                ("hevc_nvenc" | "av1_nvenc", PIX_10BIT_420) => "p010le",
                ("h264_nvenc" | "hevc_nvenc", PIX_8BIT_444) => "yuv444p",
                _ => "yuv420p",
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                let max_k = (kbps as f64 * 1.4).round() as u64;
                cmd.args([
                    "-rc",
                    "vbr",
                    "-b:v",
                    &format!("{kbps}k"),
                    "-maxrate",
                    &format!("{max_k}k"),
                    "-bufsize",
                    &format!("{}k", max_k * 2),
                ]);
            } else {
                cmd.args(["-rc", "vbr", "-cq", &crf_str, "-b:v", "0"]);
            }
        }
        Chosen::Qsv(enc) => {
            cmd.args(["-c:v", enc, "-preset", "medium"]);
            if enc == "hevc_qsv" {
                cmd.args(["-tag:v", "hvc1"]);
            }
            let pf = if opts.pix_fmt == PIX_10BIT_420 && enc != "h264_qsv" {
                "p010le"
            } else {
                "nv12"
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-global_quality", &crf_str]);
            }
        }
        Chosen::Amf(enc) => {
            cmd.args(["-c:v", enc, "-quality", "quality"]);
            if enc == "hevc_amf" {
                cmd.args(["-tag:v", "hvc1"]);
            }
            let pf = if opts.pix_fmt == PIX_10BIT_420 && enc != "h264_amf" {
                "p010le"
            } else {
                "nv12"
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-rc", "vbr_peak", "-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-rc", "cqp", "-qp_i", &crf_str, "-qp_p", &crf_str]);
            }
        }
        Chosen::Mf(enc) => {
            cmd.args(["-c:v", enc, "-pix_fmt", "yuv420p"]);
            let kbps = target_vid_kbps.unwrap_or_else(|| {
                // Map CRF 14..34 -> ~30M..4M
                let f = ((40_i32 - i32::from(opts.crf)).clamp(4, 32) as u64) * 750;
                f.max(2000)
            });
            cmd.args(["-b:v", &format!("{kbps}k")]);
        }
        Chosen::X264 => {
            cmd.args(["-c:v", "libx264", "-preset", "medium"]);
            let pf = match opts.pix_fmt {
                PIX_10BIT_420 => "yuv420p10le",
                PIX_8BIT_444 => "yuv444p",
                _ => "yuv420p",
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                let max_k = (kbps as f64 * 1.4).round() as u64;
                cmd.args([
                    "-b:v",
                    &format!("{kbps}k"),
                    "-maxrate",
                    &format!("{max_k}k"),
                    "-bufsize",
                    &format!("{}k", max_k * 2),
                ]);
            } else {
                cmd.args(["-crf", &crf_str]);
            }
        }
        Chosen::X265 => {
            cmd.args(["-c:v", "libx265", "-preset", "medium", "-tag:v", "hvc1"]);
            let pf = match opts.pix_fmt {
                PIX_10BIT_420 => "yuv420p10le",
                PIX_8BIT_444 => "yuv444p",
                _ => "yuv420p",
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-crf", &crf_str]);
            }
        }
        Chosen::SvtAv1 => {
            cmd.args(["-c:v", "libsvtav1", "-preset", "6"]);
            let pf = if opts.pix_fmt == PIX_10BIT_420 {
                "yuv420p10le"
            } else {
                "yuv420p"
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-crf", &crf_str]);
            }
        }
        Chosen::LibAom => {
            cmd.args(["-c:v", "libaom-av1", "-cpu-used", "6", "-row-mt", "1"]);
            let pf = match opts.pix_fmt {
                PIX_10BIT_420 => "yuv420p10le",
                PIX_8BIT_444 => "yuv444p",
                _ => "yuv420p",
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-crf", &crf_str, "-b:v", "0"]);
            }
        }
        Chosen::Vp9 => {
            cmd.args([
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "good",
                "-cpu-used",
                "2",
                "-row-mt",
                "1",
            ]);
            let pf = match opts.pix_fmt {
                PIX_10BIT_420 => "yuv420p10le",
                PIX_8BIT_444 => "yuv444p",
                _ => "yuv420p",
            };
            cmd.args(["-pix_fmt", pf]);
            if let Some(kbps) = target_vid_kbps {
                cmd.args(["-b:v", &format!("{kbps}k")]);
            } else {
                cmd.args(["-crf", &crf_str, "-b:v", "0"]);
            }
        }
    }
}

unsafe extern "C" fn start_adding(
    basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    _flags: A_long,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || out_h.is_null() {
            log_line("AEIO_Out start_adding: null basic/out_h");
            return 1;
        }
        let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
            log_line("AEIO_Out: ffmpeg not found");
            return 1;
        };
        let sp = (*basic).pica_basicP;
        let Some(io_out) = acquire_io_out(sp) else {
            log_line("AEIO_Out start_adding: failed to acquire AEGP_IOOutSuite4");
            return 1;
        };

        let mut path_mem: AEGP_MemHandle = ptr::null_mut();
        let mut reserved: A_Boolean = 0;
        let _ = (*io_out)
            .AEGP_GetOutSpecFilePath
            .map(|f| f(out_h, &mut path_mem, &mut reserved));
        let cached_path = output_paths()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(out_h as usize))
            .cloned();
        let Some(mut final_path) = take_utf16_mem(sp, path_mem).or(cached_path) else {
            log_line("AEIO_Out start_adding: output file path unavailable");
            release_io_out(sp);
            return 1;
        };

        let (mut w, mut h) = (1920i32, 1080i32);
        let _ = (*io_out)
            .AEGP_GetOutSpecDimensions
            .map(|f| f(out_h, &mut w, &mut h));
        let mut fps_fixed: A_Fixed = 24 * 65536;
        let _ = (*io_out)
            .AEGP_GetOutSpecFPS
            .map(|f| f(out_h, &mut fps_fixed));
        let fps = ((fps_fixed as f64) / 65536.0).clamp(1.0, 240.0);

        let mut dur = A_Time { value: 0, scale: 1 };
        let _ = (*io_out)
            .AEGP_GetOutSpecDuration
            .map(|f| f(out_h, &mut dur));
        let dur_secs = if dur.scale > 0 && dur.value > 0 {
            (dur.value as f64 / dur.scale as f64).max(0.1)
        } else {
            5.0
        };

        let mut s_rate: A_FpLong = 48000.0;
        let mut s_ch: AEIO_SndChannels = 2;
        let mut s_bytes: AEIO_SndSampleSize = 2;
        let mut s_enc: AEIO_SndEncoding = AEIO_E_SIGNED_PCM as AEIO_SndEncoding;
        let _ = (*io_out)
            .AEGP_GetOutSpecSoundRate
            .map(|f| f(out_h, &mut s_rate));
        let _ = (*io_out)
            .AEGP_GetOutSpecSoundChannels
            .map(|f| f(out_h, &mut s_ch));
        let _ = (*io_out)
            .AEGP_GetOutSpecSoundSampleSize
            .map(|f| f(out_h, &mut s_bytes));
        let _ = (*io_out)
            .AEGP_GetOutSpecSoundEncoding
            .map(|f| f(out_h, &mut s_enc));

        let opts = read_opts_from_spec(sp, io_out, out_h);
        release_io_out(sp);

        // Ensure output extension matches selected container (.mp4 / .webm / .mkv / .mov / .gif).
        let wanted_ext = opts.clean_ext();
        if !final_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(wanted_ext))
        {
            final_path.set_extension(wanted_ext);
        }

        let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
        let _ = std::fs::create_dir_all(parent);
        ars::media::fs_safe::sweep_stale_temps_in_dir(parent);

        let Ok(video_temp) = ars::media::fs_safe::create_sibling_temp_path(parent, wanted_ext)
        else {
            log_line("AEIO_Out: failed to allocate temp video path");
            return 1;
        };
        let Ok(audio_temp) = ars::media::fs_safe::create_sibling_temp_path(parent, "pcm") else {
            log_line("AEIO_Out: failed to allocate temp audio path");
            let _ = std::fs::remove_file(&video_temp);
            return 1;
        };
        // Remove the empty reservation so silent/GIF renders never leave a 0-byte .pcm on disk.
        let _ = std::fs::remove_file(&audio_temp);

        crate::aeio_in::trim_all_idle_caches();
        let hw = detect_hw_encoders(ffmpeg);
        let mut cmd = Command::new(ffmpeg);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args(["-y", "-nostdin", "-v", "error"]);
        // Cap FFmpeg threads cleanly on both GPU and CPU encodes so it never pegs 100% CPU
        // or spawns 16-32 worker threads (~500 MB private RAM) fighting After Effects.
        if opts.encoder_mode == ENC_AUTO_GPU
            && !opts.is_prores()
            && opts.container != CONT_GIF
            && opts.codec != CODEC_VP9
        {
            cmd.args(["-filter_threads", "2", "-threads", "2"]);
        } else {
            let enc_threads = ars::media::vram_cache::recommended_encode_threads().to_string();
            cmd.args(["-filter_threads", "2", "-threads", &enc_threads]);
        }
        cmd.args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "argb",
            "-s",
            &format!("{w}x{h}"),
            "-r",
            &format!("{fps:.6}"),
            "-i",
            "pipe:0",
        ]);
        append_video_args(&mut cmd, opts, hw, w, h, dur_secs);
        cmd.arg(ars::media::ffmpeg::ffmpeg_file_arg(&video_temp))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        match cmd.spawn() {
            Ok(mut child) => {
                let Some(child_stdin) = child.stdin.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&video_temp);
                    log_line("AEIO_Out: failed to take ffmpeg stdin");
                    return 1;
                };
                let width = w.max(1) as usize;
                let height = h.max(1) as usize;
                let frame_bytes = width.saturating_mul(height).saturating_mul(4);
                let (frame_tx, frame_rx) = mpsc::sync_channel::<Vec<u8>>(2);
                let (pool_tx, pool_rx) = mpsc::sync_channel::<Vec<u8>>(2);
                let _ = pool_tx.send(vec![0u8; frame_bytes]);
                let _ = pool_tx.send(vec![0u8; frame_bytes]);
                let writer_failed = Arc::new(AtomicBool::new(false));
                let wf_clone = Arc::clone(&writer_failed);
                let writer_thread = std::thread::spawn(move || {
                    let mut stdin = BufWriter::with_capacity(VIDEO_PIPE_BUF, child_stdin);
                    while let Ok(buf) = frame_rx.recv() {
                        if !wf_clone.load(Ordering::Relaxed) && stdin.write_all(&buf).is_err() {
                            wf_clone.store(true, Ordering::Release);
                        }
                        let _ = pool_tx.send(buf);
                    }
                    let _ = stdin.flush();
                });
                let stderr_thread = child.stderr.take().map(|mut err_pipe| {
                    std::thread::spawn(move || {
                        let mut buf = Vec::with_capacity(4096);
                        let mut chunk = [0u8; 1024];
                        loop {
                            match err_pipe.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    let keep = 4096usize.saturating_sub(buf.len());
                                    if keep > 0 {
                                        buf.extend_from_slice(&chunk[..n.min(keep)]);
                                    }
                                }
                            }
                        }
                        String::from_utf8_lossy(&buf).trim().to_owned()
                    })
                });
                ACTIVE_ENCODE_COUNT.fetch_add(1, Ordering::AcqRel);
                let enc = ActiveEncode {
                    video_temp,
                    audio_temp,
                    audio_file: None,
                    final_path: final_path.clone(),
                    width,
                    height,
                    sound_rate: (s_rate.round().max(8000.0)) as u32,
                    sound_channels: s_ch.clamp(1, 2) as u16,
                    sound_sample_bytes: s_bytes.clamp(1, 4) as u16,
                    sound_is_float: s_enc == AEIO_E_SIGNED_FLOAT as AEIO_SndEncoding,
                    child,
                    frame_tx: Some(frame_tx),
                    pool_rx,
                    writer_failed,
                    writer_thread: Some(writer_thread),
                    stderr_thread,
                    opts,
                    frames_written: 0,
                    committed: false,
                };
                active_encodes()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(out_h as usize, enc);
                log_line(&format!(
                    "AEIO_Out start {} ({w}x{h} @ {fps:.2}fps, {})",
                    final_path.display(),
                    opts.summary_ascii(Some(hw))
                ));
                kA_Err_NONE
            }
            Err(e) => {
                let _ = std::fs::remove_file(&video_temp);
                let _ = std::fs::remove_file(&audio_temp);
                log_line(&format!("AEIO_Out ffmpeg spawn failed: {e}"));
                1
            }
        }
    })
    .unwrap_or(1)
}

unsafe extern "C" fn add_frame(
    _basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    _frame_index: A_long,
    frames: A_long,
    w_p: *const PF_EffectWorld,
    _origin0: *const A_LPoint,
    _was_compressed: A_Boolean,
    _inter: *mut AEIO_InterruptFuncs,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if out_h.is_null() || w_p.is_null() {
            return 1;
        }
        let mut map = active_encodes().lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = map.get_mut(&(out_h as usize)) else {
            return 1;
        };
        let Some(frame_tx) = &enc.frame_tx else {
            return 1;
        };
        if enc.writer_failed.load(Ordering::Acquire) {
            return 1;
        }
        let src = (*w_p).data as *const u8;
        let stride = (*w_p).rowbytes as isize;
        if src.is_null() || stride == 0 {
            return 1;
        }
        let is_deep = ((*w_p).world_flags & PF_WorldFlag_DEEP as PF_WorldFlags) != 0;
        let line_bytes = enc.width * 4;
        let frame_bytes = line_bytes * enc.height;
        let reps = frames.max(1) as usize;
        for _ in 0..reps {
            let Ok(mut buf) = enc.pool_rx.recv() else {
                return 1;
            };
            if buf.len() != frame_bytes {
                buf.resize(frame_bytes, 0);
            }
            if is_deep {
                // 16-bit AE pixels (A,R,G,B as u16 in 0..=32768) -> 8-bit ARGB.
                let avail_u16 = stride.unsigned_abs() / 2;
                let samples = (enc.width * 4).min(avail_u16);
                for y in 0..enc.height {
                    let row_ptr = src.offset(y as isize * stride) as *const u16;
                    let row16 = std::slice::from_raw_parts(row_ptr, samples);
                    let dst_row = &mut buf[y * line_bytes..(y + 1) * line_bytes];
                    for (dst, &v) in dst_row.iter_mut().zip(row16.iter()) {
                        *dst = (((v as u32).min(32768) * 255 + 16384) >> 15) as u8;
                    }
                    if samples < line_bytes {
                        dst_row[samples..].fill(0);
                    }
                }
            } else if stride == line_bytes as isize {
                let full = std::slice::from_raw_parts(src, frame_bytes);
                buf.copy_from_slice(full);
            } else {
                let avail = stride.unsigned_abs();
                let copy_len = line_bytes.min(avail);
                for y in 0..enc.height {
                    let row_ptr = src.offset(y as isize * stride);
                    let row = std::slice::from_raw_parts(row_ptr, copy_len);
                    let dst_row = &mut buf[y * line_bytes..(y + 1) * line_bytes];
                    dst_row[..copy_len].copy_from_slice(row);
                    if copy_len < line_bytes {
                        dst_row[copy_len..].fill(0);
                    }
                }
            }
            if frame_tx.send(buf).is_err() {
                return 1;
            }
            enc.frames_written += 1;
        }
        kA_Err_NONE
    })
    .unwrap_or(1)
}

unsafe extern "C" fn add_sound_chunk(
    _basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    _start: *const A_Time,
    num_samples: A_u_long,
    data_pv: *const c_void,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if out_h.is_null() || data_pv.is_null() || num_samples == 0 {
            return;
        }
        let mut map = active_encodes().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = map.get_mut(&(out_h as usize))
            && enc.opts.container != CONT_GIF
        {
            if enc.audio_file.is_none()
                && let Ok(f) = File::create(&enc.audio_temp)
            {
                enc.audio_file = Some(BufWriter::with_capacity(AUDIO_PIPE_BUF, f));
            }
            if let Some(f) = &mut enc.audio_file {
                let bytes = (num_samples as usize)
                    .saturating_mul(enc.sound_channels as usize)
                    .saturating_mul(enc.sound_sample_bytes as usize);
                let slice = std::slice::from_raw_parts(data_pv as *const u8, bytes);
                let _ = f.write_all(slice);
            }
        }
    });
    kA_Err_NONE
}

fn replace_file_atomic(src: &Path, dst: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return true;
        }
    }
    if std::fs::rename(src, dst).is_ok() {
        return true;
    }
    if std::fs::copy(src, dst).is_ok() {
        let _ = std::fs::remove_file(src);
        return true;
    }
    false
}

unsafe extern "C" fn end_adding(
    _basic: *mut AEIO_BasicData,
    out_h: AEIO_OutSpecH,
    _flags: A_long,
) -> A_Err {
    std::panic::catch_unwind(|| {
        if out_h.is_null() {
            return kA_Err_NONE;
        }
        let active = active_encodes()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(out_h as usize));
        let Some(mut enc) = active else {
            return kA_Err_NONE;
        };

        drop(enc.frame_tx.take());
        if let Some(h) = enc.writer_thread.take() {
            let _ = h.join();
        }
        if let Some(mut af) = enc.audio_file.take() {
            let _ = af.flush();
        }

        let wait_status = enc.child.wait();
        let ffmpeg_err = enc
            .stderr_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let video_ok = enc.frames_written > 0
            && wait_status.is_ok_and(|s| s.success())
            && std::fs::metadata(&enc.video_temp)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
        enc.committed = true;

        if !video_ok {
            if ffmpeg_err.is_empty() {
                log_line(&format!(
                    "AEIO_Out aborted or video encode failed (frames={}); scratch files cleaned.",
                    enc.frames_written
                ));
            } else {
                log_line(&format!(
                    "AEIO_Out video encode failed (frames={}): {ffmpeg_err}",
                    enc.frames_written
                ));
            }
            return if enc.frames_written == 0 {
                kA_Err_NONE
            } else {
                1
            };
        }

        let has_audio = enc.opts.container != CONT_GIF
            && std::fs::metadata(&enc.audio_temp)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
        let want_faststart =
            enc.opts.faststart != 0 && matches!(enc.opts.container, CONT_MP4 | CONT_MOV);

        if has_audio && let Some((ffmpeg, _)) = cached_ffmpeg_pair() {
            let parent = enc.final_path.parent().unwrap_or_else(|| Path::new("."));
            if let Ok(mux_temp) =
                ars::media::fs_safe::create_sibling_temp_path(parent, enc.opts.clean_ext())
            {
                let pcm_fmt = match (enc.sound_is_float, enc.sound_sample_bytes) {
                    (true, 4) => "f32le",
                    (_, 4) => "s32le",
                    (_, 1) => "u8",
                    _ => "s16le",
                };
                let mut cmd = Command::new(ffmpeg);
                cmd.creation_flags(CREATE_NO_WINDOW);
                cmd.args(["-y", "-nostdin", "-v", "error", "-i"])
                    .arg(ars::media::ffmpeg::ffmpeg_file_arg(&enc.video_temp))
                    .args([
                        "-f",
                        pcm_fmt,
                        "-ar",
                        &enc.sound_rate.to_string(),
                        "-ac",
                        &enc.sound_channels.to_string(),
                        "-i",
                    ])
                    .arg(ars::media::ffmpeg::ffmpeg_file_arg(&enc.audio_temp))
                    .args(["-c:v", "copy"]);
                match enc.opts.audio_codec {
                    AUD_OPUS => {
                        cmd.args([
                            "-c:a",
                            "libopus",
                            "-b:a",
                            &format!("{}k", enc.opts.audio_kbps),
                        ]);
                    }
                    AUD_PCM => {
                        cmd.args(["-c:a", "pcm_s24le"]);
                    }
                    _ => {
                        cmd.args(["-c:a", "aac", "-b:a", &format!("{}k", enc.opts.audio_kbps)]);
                    }
                }
                if want_faststart {
                    cmd.args(["-movflags", "+faststart"]);
                }
                cmd.arg(ars::media::ffmpeg::ffmpeg_file_arg(&mux_temp))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());

                let mux_ok = cmd.status().is_ok_and(|s| s.success())
                    && std::fs::metadata(&mux_temp)
                        .map(|m| m.len() > 0)
                        .unwrap_or(false);
                if mux_ok {
                    if !replace_file_atomic(&mux_temp, &enc.final_path) {
                        let _ = std::fs::remove_file(&mux_temp);
                    }
                } else {
                    let _ = std::fs::remove_file(&mux_temp);
                    let _ = replace_file_atomic(&enc.video_temp, &enc.final_path);
                }
            } else {
                let _ = replace_file_atomic(&enc.video_temp, &enc.final_path);
            }
        } else if want_faststart && let Some((ffmpeg, _)) = cached_ffmpeg_pair() {
            let parent = enc.final_path.parent().unwrap_or_else(|| Path::new("."));
            if let Ok(fs_temp) =
                ars::media::fs_safe::create_sibling_temp_path(parent, enc.opts.clean_ext())
            {
                let mut cmd = Command::new(ffmpeg);
                cmd.creation_flags(CREATE_NO_WINDOW);
                cmd.args(["-y", "-nostdin", "-v", "error", "-i"])
                    .arg(ars::media::ffmpeg::ffmpeg_file_arg(&enc.video_temp))
                    .args(["-c", "copy", "-movflags", "+faststart"])
                    .arg(ars::media::ffmpeg::ffmpeg_file_arg(&fs_temp))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let ok = cmd.status().is_ok_and(|s| s.success())
                    && std::fs::metadata(&fs_temp)
                        .map(|m| m.len() > 0)
                        .unwrap_or(false);
                if ok {
                    if !replace_file_atomic(&fs_temp, &enc.final_path) {
                        let _ = std::fs::remove_file(&fs_temp);
                    }
                } else {
                    let _ = std::fs::remove_file(&fs_temp);
                    let _ = replace_file_atomic(&enc.video_temp, &enc.final_path);
                }
            } else {
                let _ = replace_file_atomic(&enc.video_temp, &enc.final_path);
            }
        } else {
            let _ = replace_file_atomic(&enc.video_temp, &enc.final_path);
        }

        log_line(&format!(
            "AEIO_Out finished ({} frames) -> {}",
            enc.frames_written,
            enc.final_path.display()
        ));
        kA_Err_NONE
    })
    .unwrap_or(1)
}

/// Registers the native Ars AEIO Output Module in After Effects' Render Queue.
pub unsafe fn register_output_module(
    reg: *const AEGP_RegisterSuite5,
    plugin_id: AEGP_PluginID,
) -> A_Err {
    let Some(reg_io) = (unsafe { (*reg).AEGP_RegisterIO }) else {
        return 1;
    };
    let mut info: AEIO_ModuleInfo = unsafe { std::mem::zeroed() };
    info.sig = ARSO_SIG;
    copy_cstr(&mut info.name, "Ars Render");
    info.flags = (AEIO_MFlag_OUTPUT | AEIO_MFlag_FILE | AEIO_MFlag_VIDEO | AEIO_MFlag_AUDIO)
        as AEIO_ModuleFlags;
    info.max_width = 16384;
    info.max_height = 16384;
    info.create_kind = PFILE_FileKind {
        type_: ARSO_SIG,
        creator: ARSO_SIG,
    };
    info.create_ext = AEIO_FileExt {
        pad: b'.' as A_char,
        extension: [b'm' as A_char, b'p' as A_char, b'4' as A_char],
    };

    let mut fns: AEIO_FunctionBlock4 = unsafe { std::mem::zeroed() };
    fns.AEIO_InitOutputSpec = Some(init_output_spec);
    fns.AEIO_GetFlatOutputOptions = Some(get_flat_output_options);
    fns.AEIO_DisposeOutputOptions = Some(dispose_output_options);
    fns.AEIO_UserOptionsDialog = Some(user_options_dialog);
    fns.AEIO_GetOutputInfo = Some(get_output_info);
    fns.AEIO_OutputInfoChanged = Some(output_info_changed);
    fns.AEIO_SetOutputFile = Some(set_output_file);
    fns.AEIO_GetOutputSuffix = Some(get_output_suffix);
    fns.AEIO_GetDepths = Some(get_depths);
    fns.AEIO_StartAdding = Some(start_adding);
    fns.AEIO_AddFrame = Some(add_frame);
    fns.AEIO_AddSoundChunk = Some(add_sound_chunk);
    fns.AEIO_WriteLabels = Some(write_labels);
    fns.AEIO_GetSizes = Some(get_sizes);
    fns.AEIO_Flush = Some(flush_out_spec);
    fns.AEIO_Idle = Some(idle_out);
    fns.AEIO_EndAdding = Some(end_adding);

    let err = unsafe { reg_io(plugin_id, ptr::null_mut(), &info, &fns) };
    log_line(&format!(
        "AEGP_RegisterIO (Output Module Ars Render) err={err}"
    ));
    err
}
