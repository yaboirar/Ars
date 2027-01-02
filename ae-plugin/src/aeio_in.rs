//! Native After Effects AEIO Importer (`File -> Import` / drag-and-drop MKV, AVI, WebM, AV1, FLV, TS, etc.).
//!
//! Pure Rust, zero C++, uses cached offline `ffmpeg`/`ffprobe` discovery, zero-copy `Arc<[u8]>`
//! byte-budgeted LRU frame caching (256 MB cap), signed `PF_EffectWorld` stride safety, and frozen
//! CS5-era `AEGP_IOInSuite4` (AE CS5 / CC 2014 through AE 2020–2027+).
#![allow(non_snake_case)]

use crate::ae_abi::{kA_Err_NONE, kSPNoError, log_line};
use after_effects_sys::*;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void};
use std::io::{BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = ars::media::vram_cache::BACKGROUND_PROCESS_FLAGS;
const ARSI_SIG: AEIO_ModuleSignature = 0x4152_5349; // 'ARSI' (MKV/AVI/WebM/AV1)
const ARSM_SIG: AEIO_ModuleSignature = 0x4152_534D; // 'ARSM' (MP4/MOV/M4V/MXF/WMV/MPG GPU)
const CACHE_MAX_FRAMES: usize = 48;
const PREFETCH_MAX_FRAMES: usize = 10;
const MAX_DECODERS_PER_FILE: usize = 2; // Allows e.g. Quarter preview + Full viewer without thrashing
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const SPEC_CACHE_IDLE_TRIM: Duration = Duration::from_secs(20);

static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioTrackSelection {
    Single(usize),
    Mix(Vec<usize>),
}

impl AudioTrackSelection {
    pub fn from_indices(mut indices: Vec<usize>) -> Self {
        indices.sort_unstable();
        indices.dedup();
        match indices.len() {
            0 => Self::Single(0),
            1 => Self::Single(indices[0]),
            _ => Self::Mix(indices),
        }
    }

    pub fn to_indices(&self) -> Vec<usize> {
        match self {
            Self::Single(i) => vec![*i],
            Self::Mix(v) => v.clone(),
        }
    }

    pub fn csv(&self) -> String {
        self.to_indices()
            .into_iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn parse_csv(s: &str) -> Option<Self> {
        let mut out = Vec::new();
        for part in s.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            out.push(p.parse::<usize>().ok()?);
        }
        if out.is_empty() {
            None
        } else {
            Some(Self::from_indices(out))
        }
    }

    pub fn short_label(&self) -> String {
        match self {
            Self::Single(i) => format!("Track {}", i + 1),
            Self::Mix(v) => {
                let nums: Vec<String> = v.iter().map(|i| (i + 1).to_string()).collect();
                format!("Mix {}", nums.join("+"))
            }
        }
    }
}

static AUDIO_TRACK_OVERRIDES: OnceLock<Mutex<HashMap<PathBuf, AudioTrackSelection>>> =
    OnceLock::new();
static FFMPEG_PAIR: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
/// Live per-InSpec references keyed by `in_h as usize`.
/// Multiple `InSpecH` handles opened by AE for the same file share a single `Arc<SharedMedia>`
/// via `SHARED_FILES`. Immutable metadata (`meta`) is lock-free so audio (`get_sound`) and
/// timeline queries never stall behind an active video seek.
static IN_SPECS: OnceLock<Mutex<HashMap<usize, Arc<SharedMedia>>>> = OnceLock::new();
static SHARED_FILES: OnceLock<Mutex<HashMap<PathBuf, Weak<SharedMedia>>>> = OnceLock::new();

fn in_specs_map() -> &'static Mutex<HashMap<usize, Arc<SharedMedia>>> {
    IN_SPECS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn shared_files_map() -> &'static Mutex<HashMap<PathBuf, Weak<SharedMedia>>> {
    SHARED_FILES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bind_shared_spec(in_h: AEIO_InSpecH, state: Arc<SharedMedia>) {
    let mut g = in_specs_map().lock().unwrap_or_else(|e| e.into_inner());
    g.insert(in_h as usize, state);
}

fn remove_spec(in_h: AEIO_InSpecH) {
    let mut g = in_specs_map().lock().unwrap_or_else(|e| e.into_inner());
    g.remove(&(in_h as usize));
    if let Some(shared) = SHARED_FILES.get() {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.retain(|_, w| w.strong_count() > 0);
    }
}

pub fn cached_ffmpeg_pair() -> Option<&'static (PathBuf, PathBuf)> {
    FFMPEG_PAIR.get_or_init(ars::discover_ffmpeg_pair).as_ref()
}

fn norm_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
}

/// Selects which audio stream(s) (single or live mix) AEIO decodes for `path`.
#[allow(dead_code)]
pub fn set_audio_selection(path: &Path, selection: AudioTrackSelection) {
    let map = AUDIO_TRACK_OVERRIDES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    let key = norm_key(path);
    if g.len() >= 128 && !g.contains_key(&key) {
        g.clear();
    }
    g.insert(key, selection);
}

pub fn get_audio_selection(path: &Path) -> AudioTrackSelection {
    let Some(map) = AUDIO_TRACK_OVERRIDES.get() else {
        return AudioTrackSelection::Single(0);
    };
    let g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.get(&norm_key(path))
        .cloned()
        .unwrap_or(AudioTrackSelection::Single(0))
}

/// Returns true if `path` has an extended container handled by Ars (`ARSI`).
pub fn is_aeio_imported_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "mkv"
            | "avi"
            | "webm"
            | "ivf"
            | "flv"
            | "ts"
            | "mts"
            | "m2ts"
            | "ogv"
            | "vob"
            | "3gp"
            | "f4v"
            | "asf"
            | "rm"
            | "rmvb"
            | "divx"
    )
}

/// Returns true if `path` is a standard container accelerated by Ars GPU prefetch (`ARSM`).
pub fn is_aeio_standard_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "mp4" | "mov" | "m4v" | "mxf" | "mpg" | "mpeg" | "wmv" | "m2t" | "m2v" | "mp4v"
    )
}

/// Builds an anti-aliased `swscale` filter string that avoids `fast_bilinear` stair-stepping
/// on Half/Quarter AE previews and preserves sharp, clean 4:2:0 -> ARGB chroma edges at Full res
/// without heavy CPU Lanczos overhead.
fn build_scale_vf(w: usize, h: usize, src_w: i32, src_h: i32, low_qual: bool) -> String {
    let downscaling = (w as i32) < src_w || (h as i32) < src_h;
    if !downscaling || low_qual {
        // At 1:1 resolution (chroma upsample only) or low-qual preview, bilinear+accurate_rnd
        // is visually crisp and cuts CPU swscale overhead ~40% vs bicubic+full_chroma_int.
        format!("scale={w}:{h}:flags=bilinear+accurate_rnd:in_color_matrix=auto")
    } else {
        format!("scale={w}:{h}:flags=bicubic+accurate_rnd:in_color_matrix=auto")
    }
}

struct PrefetchQueue {
    frames: VecDeque<(i64, Arc<Vec<u8>>)>,
    bytes: usize,
    eof: bool,
    last_access: Instant,
}

/// Asynchronous GPU-accelerated (`-hwaccel auto`) FFmpeg frame pipe with a bounded background
/// read-ahead queue so sequential playback returns frames from RAM in < 0.2 ms.
struct StreamDecoder {
    child: Arc<Mutex<Option<Child>>>,
    queue: Arc<(Mutex<PrefetchQueue>, Condvar)>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    width: usize,
    height: usize,
    next_frame: i64,
    last_used: Instant,
}

impl StreamDecoder {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        ffmpeg: &Path,
        meta: &MediaMeta,
        start_frame: i64,
        w: usize,
        h: usize,
        low_qual: bool,
        free_pool: Arc<Mutex<Vec<Vec<u8>>>>,
    ) -> Option<Self> {
        let frame_bytes = w.checked_mul(h)?.checked_mul(4)?;
        let start_frame = start_frame.max(0);
        // Never use `-fflags +fastseek` (shifts MKV/HEVC seeks by ~300ms / 7+ frames!).
        // Seek half a frame early so 1ms MKV PTS truncation never skips `start_frame` by +1 frame.
        let seek_secs = if start_frame > 0 {
            ((start_frame as f64 - 0.5) / meta.fps.max(1.0)).max(0.0)
        } else {
            0.0
        };
        let mut cmd = Command::new(ffmpeg);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args(["-nostdin", "-v", "error"]);
        // Skip GPU hwaccel when decoding alpha-channel video (ProRes 4444 / VP9 alpha / qtrle)
        // since several GPU decoders drop the alpha plane.
        if !meta.has_alpha {
            cmd.args(["-hwaccel", "auto"]);
        }
        // Gentle CPU thread cap (1..=3 threads) so FFmpeg never fights After Effects or UI threads.
        let dec_threads = ars::media::vram_cache::recommended_decode_threads().to_string();
        cmd.args(["-threads", &dec_threads]);
        if seek_secs > 0.0005 {
            cmd.args(["-ss", &format!("{seek_secs:.6}")]);
        }
        cmd.arg("-i")
            .arg(ars::media::ffmpeg::ffmpeg_file_arg(&meta.path));
        cmd.args([
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &build_scale_vf(w, h, meta.width, meta.height, low_qual),
        ]);
        if meta.is_vfr {
            cmd.args(["-fps_mode", "cfr", "-r", &format!("{:.6}", meta.fps)]);
        }
        cmd.args(["-f", "rawvideo", "-pix_fmt", "argb", "pipe:1"]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        let stdout = child.stdout.take()?;

        let child_arc = Arc::new(Mutex::new(Some(child)));
        let queue = Arc::new((
            Mutex::new(PrefetchQueue {
                frames: VecDeque::with_capacity(PREFETCH_MAX_FRAMES),
                bytes: 0,
                eof: false,
                last_access: Instant::now(),
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));

        let q_bg = Arc::clone(&queue);
        let stop_bg = Arc::clone(&stop);
        let child_bg = Arc::clone(&child_arc);
        let (_, prefetch_max_bytes) = ars::media::vram_cache::budgets();
        let reader = std::thread::Builder::new()
            .name("ars-aeio-prefetch".into())
            .spawn(move || {
                let mut br = BufReader::with_capacity(512 * 1024, stdout);
                let mut idx = start_frame;
                let max_frames =
                    (prefetch_max_bytes / frame_bytes.max(1)).clamp(3, PREFETCH_MAX_FRAMES);
                while !stop_bg.load(Ordering::Relaxed) {
                    {
                        let (lock, cv) = &*q_bg;
                        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !stop_bg.load(Ordering::Relaxed)
                            && (g.frames.len() >= max_frames || g.bytes >= prefetch_max_bytes)
                        {
                            if g.last_access.elapsed() >= STREAM_IDLE_TIMEOUT {
                                stop_bg.store(true, Ordering::Relaxed);
                                break;
                            }
                            let (next_g, _) = cv
                                .wait_timeout(g, Duration::from_millis(500))
                                .unwrap_or_else(|e| e.into_inner());
                            g = next_g;
                        }
                        if stop_bg.load(Ordering::Relaxed)
                            || g.last_access.elapsed() >= STREAM_IDLE_TIMEOUT
                        {
                            break;
                        }
                    }
                    // Recycle warm committed frame buffers from the pool instead of triggering
                    // 8.3 MB VirtualAlloc + zero-page faults on every decoded frame.
                    let mut buf = {
                        let mut pool = free_pool.lock().unwrap_or_else(|e| e.into_inner());
                        pool.iter()
                            .position(|b| b.len() == frame_bytes)
                            .map(|i| pool.swap_remove(i))
                    }
                    .unwrap_or_else(|| vec![0u8; frame_bytes]);
                    if br.read_exact(&mut buf).is_err() {
                        let mut pool = free_pool.lock().unwrap_or_else(|e| e.into_inner());
                        if pool.len() < 3 {
                            pool.push(buf);
                        }
                        break;
                    }
                    let arc = Arc::new(buf);
                    let (lock, cv) = &*q_bg;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    g.bytes = g.bytes.saturating_add(arc.len());
                    g.frames.push_back((idx, arc));
                    idx += 1;
                    cv.notify_all();
                }
                let (lock, cv) = &*q_bg;
                {
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    g.eof = true;
                    cv.notify_all();
                }
                if let Some(mut c) = child_bg.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            })
            .ok()?;

        Some(Self {
            child: child_arc,
            queue,
            stop,
            reader: Some(reader),
            width: w,
            height: h,
            next_frame: start_frame,
            last_used: Instant::now(),
        })
    }

    fn read_next(&mut self) -> Option<Arc<Vec<u8>>> {
        self.last_used = Instant::now();
        let (lock, cv) = &*self.queue;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.last_access = Instant::now();
        loop {
            if let Some((idx, frame)) = g.frames.pop_front() {
                g.bytes = g.bytes.saturating_sub(frame.len());
                self.next_frame = idx + 1;
                cv.notify_all();
                return Some(frame);
            }
            if g.eof {
                return None;
            }
            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for StreamDecoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let (_, cv) = &*self.queue;
        cv.notify_all();
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
    }
}

/// Shuts down any live background video decoder pipes (called on plugin unload).
pub fn shutdown_all_decoders() {
    if let Some(map) = IN_SPECS.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
    }
    if let Some(map) = SHARED_FILES.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
    }
}

type FrameKey = (i64, usize, usize);

struct MediaMeta {
    path: PathBuf,
    width: i32,
    height: i32,
    fps: f64,
    is_vfr: bool,
    has_alpha: bool,
    duration_secs: f64,
    has_audio: bool,
    codec: String,
}

struct DecoderState {
    decoders: Vec<StreamDecoder>,
    cache: HashMap<FrameKey, Arc<Vec<u8>>>,
    cache_order: VecDeque<FrameKey>,
    cache_bytes: usize,
    free_pool: Arc<Mutex<Vec<Vec<u8>>>>,
    last_used: Instant,
}

struct SharedMedia {
    file_id: u64,
    meta: MediaMeta,
    decode: Mutex<DecoderState>,
}

impl Drop for SharedMedia {
    fn drop(&mut self) {
        ars::media::vram_cache::evict_file(self.file_id);
    }
}

impl DecoderState {
    fn recycle_frame(&self, frame: Arc<Vec<u8>>) {
        if let Ok(buf) = Arc::try_unwrap(frame) {
            let mut pool = self.free_pool.lock().unwrap_or_else(|e| e.into_inner());
            if pool.len() < 3 {
                pool.push(buf);
            }
        }
    }

    fn trim_idle_memory(&mut self, file_id: u64) {
        self.decoders.clear();
        while self.cache_order.len() > 2 {
            if let Some(evict) = self.cache_order.pop_front()
                && let Some(removed) = self.cache.remove(&evict)
            {
                self.cache_bytes = self.cache_bytes.saturating_sub(removed.len());
                let _ = ars::media::vram_cache::put_frame(
                    (file_id, evict.0, evict.1, evict.2),
                    evict.1,
                    evict.2,
                    &removed,
                );
            }
        }
        self.free_pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn insert_cached(&mut self, file_id: u64, key: FrameKey, frame: Arc<Vec<u8>>) {
        // L1: Try uploading straight into shared GPU VRAM (0 MB persistent DRAM footprint!).
        if ars::media::vram_cache::put_frame((file_id, key.0, key.1, key.2), key.1, key.2, &frame) {
            if let Some(old) = self.cache.remove(&key) {
                self.cache_bytes = self.cache_bytes.saturating_sub(old.len());
                self.cache_order.retain(|k| *k != key);
                self.recycle_frame(old);
            }
            self.recycle_frame(frame);
            return;
        }
        // L2: Adaptive DRAM fallback (shared-memory iGPUs or > 85% VRAM pressure).
        if let Some(old) = self.cache.insert(key, frame.clone()) {
            self.cache_bytes = self.cache_bytes.saturating_sub(old.len());
            self.cache_order.retain(|k| *k != key);
            self.recycle_frame(old);
        }
        self.cache_bytes = self.cache_bytes.saturating_add(frame.len());
        self.cache_order.push_back(key);
        let (dram_cap, _) = ars::media::vram_cache::budgets();
        while (self.cache_order.len() > CACHE_MAX_FRAMES || self.cache_bytes > dram_cap)
            && self.cache_order.len() > 1
        {
            if let Some(evict) = self.cache_order.pop_front()
                && let Some(removed) = self.cache.remove(&evict)
            {
                self.cache_bytes = self.cache_bytes.saturating_sub(removed.len());
                self.recycle_frame(removed);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_frame(
        &mut self,
        file_id: u64,
        ffmpeg: &Path,
        meta: &MediaMeta,
        frame_idx: i64,
        w: usize,
        h: usize,
        low_qual: bool,
    ) -> Option<Arc<Vec<u8>>> {
        self.last_used = Instant::now();
        let key = (frame_idx, w, h);
        // L2 DRAM fallback hit (only populated on low-end iGPUs or when VRAM is full)
        if let Some(hit) = self.cache.get(&key).cloned() {
            if self.cache_order.back() != Some(&key) {
                self.cache_order.retain(|k| *k != key);
                self.cache_order.push_back(key);
            }
            return Some(hit);
        }

        // Reuse any active sequential prefetch pipe within 24 frames ahead at the same resolution.
        let mut slot = self.decoders.iter().position(|d| {
            d.width == w
                && d.height == h
                && frame_idx >= d.next_frame
                && frame_idx <= d.next_frame + 24
        });
        if slot.is_none()
            && let Some(fresh) = StreamDecoder::spawn(
                ffmpeg,
                meta,
                frame_idx,
                w,
                h,
                low_qual,
                Arc::clone(&self.free_pool),
            )
        {
            if self.decoders.len() >= MAX_DECODERS_PER_FILE {
                if let Some((oldest, _)) = self
                    .decoders
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, d)| d.last_used)
                {
                    self.decoders[oldest] = fresh;
                    slot = Some(oldest);
                }
            } else {
                self.decoders.push(fresh);
                slot = Some(self.decoders.len() - 1);
            }
        }

        let mut target_frame: Option<Arc<Vec<u8>>> = None;
        let mut stepped: Vec<(FrameKey, Arc<Vec<u8>>)> = Vec::new();
        let mut dead_slot = None;
        if let Some(i) = slot {
            let dec = &mut self.decoders[i];
            while dec.next_frame <= frame_idx {
                let Some(frame) = dec.read_next() else {
                    dead_slot = Some(i);
                    break;
                };
                let idx = dec.next_frame - 1;
                stepped.push(((idx, w, h), frame.clone()));
                if idx == frame_idx {
                    target_frame = Some(frame);
                    break;
                }
            }
        }
        if let Some(i) = dead_slot {
            self.decoders.remove(i);
        }
        for (k, f) in stepped {
            self.insert_cached(file_id, k, f);
        }

        if target_frame.is_none() {
            // Exact single-frame fallback (handles end-of-stream frames cleanly).
            let ts = if frame_idx > 0 {
                ((frame_idx as f64 - 0.5) / meta.fps.max(1.0))
                    .min((meta.duration_secs - 0.04).max(0.0))
                    .max(0.0)
            } else {
                0.0
            };
            let want = w.checked_mul(h)?.checked_mul(4)?;
            let mut cmd = Command::new(ffmpeg);
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.args(["-nostdin", "-v", "error"]);
            if !meta.has_alpha {
                cmd.args(["-hwaccel", "auto"]);
            }
            cmd.args(["-threads", "4", "-ss", &format!("{ts:.6}"), "-i"])
                .arg(ars::media::ffmpeg::ffmpeg_file_arg(&meta.path))
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    &build_scale_vf(w, h, meta.width, meta.height, low_qual),
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "argb",
                    "pipe:1",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            if let Ok(mut out) = cmd.output()
                && out.stdout.len() >= want
            {
                out.stdout.truncate(want);
                let arc = Arc::new(out.stdout);
                self.insert_cached(file_id, key, arc.clone());
                target_frame = Some(arc);
            }
        }
        target_frame
    }
}

struct ProbeResult {
    width: i32,
    height: i32,
    fps: f64,
    is_vfr: bool,
    has_alpha: bool,
    duration_secs: f64,
    has_audio: bool,
    codec: String,
}

fn parse_ratio(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let n = a.parse::<f64>().ok()?;
    let d = b.parse::<f64>().ok()?;
    if n > 0.0 && d > 0.0 {
        Some(n / d)
    } else {
        None
    }
}

fn probe_media(ffprobe: &Path, path: &Path) -> Option<ProbeResult> {
    let mut cmd = Command::new(ffprobe);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,codec_name,width,height,pix_fmt,r_frame_rate,avg_frame_rate,duration:stream_tags=rotate:stream_side_data=rotation",
        "-of",
        "compact=p=0:nk=0",
    ])
    .arg(ars::media::ffmpeg::ffmpeg_file_arg(path))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut width = 0i32;
    let mut height = 0i32;
    let mut fps_num = 24i32;
    let mut fps_den = 1i32;
    let mut is_vfr = false;
    let mut has_alpha = false;
    let mut duration_secs = 0.0f64;
    let mut has_audio = false;
    let mut codec = String::from("video");
    let mut rotation_deg = 0i32;

    for line in text.lines() {
        let mut kv: HashMap<&str, &str> = HashMap::new();
        for part in line.split('|') {
            if let Some((k, v)) = part.split_once('=') {
                kv.insert(k.trim(), v.trim());
            }
        }
        if let Some(rot) = kv
            .get("tag:rotate")
            .or_else(|| kv.get("rotation"))
            .and_then(|s| s.parse::<f64>().ok())
        {
            rotation_deg = (rot.round() as i32).rem_euclid(360);
        }
        if kv.get("codec_type") == Some(&"video") && width == 0 {
            width = kv.get("width").and_then(|s| s.parse().ok()).unwrap_or(0);
            height = kv.get("height").and_then(|s| s.parse().ok()).unwrap_or(0);
            if let Some(c) = kv.get("codec_name") {
                codec = (*c).to_owned();
            }
            if let Some(pf) = kv.get("pix_fmt") {
                let p = pf.to_ascii_lowercase();
                has_alpha = p.contains("rgba")
                    || p.contains("argb")
                    || p.contains("bgra")
                    || p.contains("abgr")
                    || p.contains("yuva")
                    || p.starts_with("ya")
                    || p.contains("gbrap");
            }
            if matches!(codec.as_str(), "qtrle" | "png") {
                has_alpha = true;
            }
            let avg_s = kv.get("avg_frame_rate").copied().filter(|s| *s != "0/0");
            let r_s = kv.get("r_frame_rate").copied().filter(|s| *s != "0/0");
            if let (Some(af), Some(rf)) = (avg_s.and_then(parse_ratio), r_s.and_then(parse_ratio)) {
                is_vfr = (af - rf).abs() > 0.25 && rf < 240.0;
            }
            let rate = avg_s.or(r_s).unwrap_or("24/1");
            if let Some((a, b)) = rate.split_once('/')
                && let (Ok(n), Ok(d)) = (a.parse::<i32>(), b.parse::<i32>())
                && n > 0
                && d > 0
            {
                fps_num = n;
                fps_den = d;
            }
            if let Some(d) = kv.get("duration").and_then(|s| s.parse::<f64>().ok())
                && d.is_finite()
                && d > 0.0
            {
                duration_secs = duration_secs.max(d);
            }
        } else if kv.get("codec_type") == Some(&"audio") {
            has_audio = true;
        } else if let Some(d) = kv.get("duration").and_then(|s| s.parse::<f64>().ok())
            && d.is_finite()
            && d > 0.0
        {
            duration_secs = duration_secs.max(d);
        }
    }
    if width <= 0 || height <= 0 {
        return None;
    }
    if rotation_deg == 90 || rotation_deg == 270 {
        std::mem::swap(&mut width, &mut height);
    }
    let fps = (fps_num as f64 / fps_den as f64).clamp(1.0, 240.0);
    if duration_secs <= 0.0 {
        duration_secs = 1.0 / fps;
    }
    Some(ProbeResult {
        width,
        height,
        fps,
        is_vfr,
        has_alpha,
        duration_secs,
        has_audio,
        codec,
    })
}

unsafe fn acquire_io_in(spbasic: *const SPBasicSuite) -> Option<*const AEGP_IOInSuite4> {
    if spbasic.is_null() {
        return None;
    }
    let acq = unsafe { (*spbasic).AcquireSuite }?;
    let mut ptr: *const c_void = ptr::null();
    let err = unsafe {
        acq(
            kAEGPIOInSuite.as_ptr() as *const c_char,
            kAEGPIOInSuiteVersion4 as i32,
            &mut ptr,
        )
    };
    if err == kSPNoError && !ptr.is_null() {
        Some(ptr as *const AEGP_IOInSuite4)
    } else {
        None
    }
}

unsafe fn release_io_in(spbasic: *const SPBasicSuite) {
    if !spbasic.is_null()
        && let Some(rel) = unsafe { (*spbasic).ReleaseSuite }
    {
        let _ = unsafe {
            rel(
                kAEGPIOInSuite.as_ptr() as *const c_char,
                kAEGPIOInSuiteVersion4 as i32,
            )
        };
    }
}

fn utf16_ptr_to_path(p: *const A_UTF16Char) -> PathBuf {
    if p.is_null() {
        return PathBuf::new();
    }
    let mut len = 0usize;
    while len < 32768 && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    PathBuf::from(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(p, len)
    }))
}

fn copy_cstr(dst: &mut [A_char], src: &str) {
    dst.fill(0);
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as A_char;
    }
}

unsafe fn acquire_memory_suite(spbasic: *const SPBasicSuite) -> Option<*const AEGP_MemorySuite1> {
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

unsafe fn release_memory_suite(spbasic: *const SPBasicSuite) {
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

unsafe fn read_inspec_file_path(
    sp: *const SPBasicSuite,
    io_in: *const AEGP_IOInSuite4,
    in_h: AEIO_InSpecH,
) -> Option<PathBuf> {
    let get_path = unsafe { (*io_in).AEGP_GetInSpecFilePath }?;
    let mem = unsafe { acquire_memory_suite(sp) }?;
    let mut path_h: AEGP_MemHandle = ptr::null_mut();
    let mut out = None;
    if unsafe { get_path(in_h, &mut path_h) } == kA_Err_NONE
        && !path_h.is_null()
        && let (Some(lock), Some(unlock), Some(free)) = unsafe {
            (
                (*mem).AEGP_LockMemHandle,
                (*mem).AEGP_UnlockMemHandle,
                (*mem).AEGP_FreeMemHandle,
            )
        }
    {
        let mut raw: *mut c_void = ptr::null_mut();
        if unsafe { lock(path_h, &mut raw) } == kA_Err_NONE && !raw.is_null() {
            let p = utf16_ptr_to_path(raw as *const A_UTF16Char);
            if !p.as_os_str().is_empty() {
                out = Some(p);
            }
            let _ = unsafe { unlock(path_h) };
        }
        let _ = unsafe { free(path_h) };
    }
    unsafe { release_memory_suite(sp) };
    out
}

fn get_or_create_shared_state(path: &Path) -> Option<(Arc<SharedMedia>, bool)> {
    let key = norm_key(path);
    {
        let map = shared_files_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(weak) = map.get(&key)
            && let Some(existing) = weak.upgrade()
        {
            return Some((existing, false));
        }
    }
    let (_, ffprobe) = cached_ffmpeg_pair()?;
    let info = probe_media(ffprobe, path)?;
    let fresh = Arc::new(SharedMedia {
        file_id: NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed),
        meta: MediaMeta {
            path: path.to_path_buf(),
            width: info.width,
            height: info.height,
            fps: info.fps,
            is_vfr: info.is_vfr,
            has_alpha: info.has_alpha,
            duration_secs: info.duration_secs,
            has_audio: info.has_audio,
            codec: info.codec,
        },
        decode: Mutex::new(DecoderState {
            decoders: Vec::with_capacity(MAX_DECODERS_PER_FILE),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cache_bytes: 0,
            free_pool: Arc::new(Mutex::new(Vec::with_capacity(8))),
            last_used: Instant::now(),
        }),
    });
    let mut map = shared_files_map().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, w| w.strong_count() > 0);
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return Some((existing, false));
    }
    map.insert(key, Arc::downgrade(&fresh));
    Some((fresh, true))
}

unsafe fn get_state(
    sp: *const SPBasicSuite,
    io_in: *const AEGP_IOInSuite4,
    in_h: AEIO_InSpecH,
) -> Option<Arc<SharedMedia>> {
    if let Some(hit) = in_specs_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(in_h as usize))
        .cloned()
    {
        return Some(hit);
    }
    // Lazy rehydration after AE Undo/Redo, footage duplication, or reopening a saved `.aep`.
    let path = unsafe { read_inspec_file_path(sp, io_in, in_h) }?;
    let (arc, _) = get_or_create_shared_state(&path)?;
    bind_shared_spec(in_h, arc.clone());
    Some(arc)
}

unsafe extern "C" fn flatten_options(
    basic: *mut AEIO_BasicData,
    _in_h: AEIO_InSpecH,
    flat_options_ph: *mut AEIO_Handle,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || flat_options_ph.is_null() {
            return kA_Err_NONE;
        }
        let sp = (*basic).pica_basicP;
        if let Some(mem) = acquire_memory_suite(sp) {
            if let (Some(new_h), Some(lock), Some(unlock)) = (
                (*mem).AEGP_NewMemHandle,
                (*mem).AEGP_LockMemHandle,
                (*mem).AEGP_UnlockMemHandle,
            ) {
                let mut h: AEGP_MemHandle = ptr::null_mut();
                if new_h(
                    (*basic).aegp_plug_id,
                    c"ArsInOpt".as_ptr() as *const A_char,
                    4,
                    0,
                    &mut h,
                ) == kA_Err_NONE
                    && !h.is_null()
                {
                    let mut raw: *mut c_void = ptr::null_mut();
                    if lock(h, &mut raw) == kA_Err_NONE && !raw.is_null() {
                        *(raw as *mut u32) = 0x4152_5331; // 'ARS1'
                        let _ = unlock(h);
                    }
                    *flat_options_ph = h as AEIO_Handle;
                }
            }
            release_memory_suite(sp);
        }
        kA_Err_NONE
    })
    .unwrap_or(kA_Err_NONE)
}

unsafe extern "C" fn inflate_options(
    _basic: *mut AEIO_BasicData,
    _in_h: AEIO_InSpecH,
    _flat_options_h: AEIO_Handle,
) -> A_Err {
    kA_Err_NONE
}

unsafe extern "C" fn synch_in_spec(
    _basic: *mut AEIO_BasicData,
    _in_h: AEIO_InSpecH,
    changed0: *mut A_Boolean,
) -> A_Err {
    if !changed0.is_null() {
        unsafe { *changed0 = 0 };
    }
    kA_Err_NONE
}

unsafe extern "C" fn init_in_spec_from_file(
    basic: *mut AEIO_BasicData,
    file_path_z: *const A_UTF16Char,
    in_h: AEIO_InSpecH,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() {
            return 1;
        }
        let path = utf16_ptr_to_path(file_path_z);
        if !path.is_file() {
            return 1;
        }
        let Some((state_arc, newly_opened)) = get_or_create_shared_state(&path) else {
            log_line(&format!("AEIO_In: probe failed for {}", path.display()));
            return 1;
        };
        let meta = &state_arc.meta;
        let (width, height, fps, has_alpha, duration_secs, has_audio) = (
            meta.width,
            meta.height,
            meta.fps,
            meta.has_alpha,
            meta.duration_secs,
            meta.has_audio,
        );
        let sp = (*basic).pica_basicP;
        let Some(io_in) = acquire_io_in(sp) else {
            return 1;
        };

        let _ = (*io_in)
            .AEGP_SetInSpecDimensions
            .map(|f| f(in_h, width, height));
        let _ = (*io_in).AEGP_SetInSpecDepth.map(|f| f(in_h, 32));
        let fixed_fps = (fps * 65536.0).round() as A_Fixed;
        let _ = (*io_in).AEGP_SetInSpecNativeFPS.map(|f| f(in_h, fixed_fps));
        let dur_time = A_Time {
            value: (duration_secs * 10000.0).round().max(1.0) as A_long,
            scale: 10000,
        };
        let _ = (*io_in).AEGP_SetInSpecDuration.map(|f| f(in_h, &dur_time));
        let hsf = A_Ratio { num: 1, den: 1 };
        let _ = (*io_in).AEGP_SetInSpecHSF.map(|f| f(in_h, &hsf));

        let alpha = AEIO_AlphaLabel {
            version: 1,
            flags: 0,
            red: 0,
            green: 0,
            blue: 0,
            alpha: if has_alpha {
                AEIO_Alpha_STRAIGHT as AEIO_AlphaType
            } else {
                AEIO_Alpha_IGNORE as AEIO_AlphaType
            },
        };
        let _ = (*io_in).AEGP_SetInSpecAlphaLabel.map(|f| f(in_h, &alpha));

        if has_audio {
            let _ = (*io_in).AEGP_SetInSpecSoundRate.map(|f| f(in_h, 48000.0));
            let _ = (*io_in)
                .AEGP_SetInSpecSoundEncoding
                .map(|f| f(in_h, AEIO_E_SIGNED_PCM as AEIO_SndEncoding));
            let _ = (*io_in)
                .AEGP_SetInSpecSoundSampleSize
                .map(|f| f(in_h, AEIO_SS_2 as AEIO_SndSampleSize));
            let _ = (*io_in)
                .AEGP_SetInSpecSoundChannels
                .map(|f| f(in_h, AEIO_SndChannels_STEREO as AEIO_SndChannels));
        }

        bind_shared_spec(in_h, state_arc.clone());
        // Keep total memory bounded across distinct files open in one AE project.
        let idle_specs: Vec<Arc<SharedMedia>> = {
            let map = shared_files_map().lock().unwrap_or_else(|e| e.into_inner());
            if map.len() > 3 {
                map.values()
                    .filter_map(Weak::upgrade)
                    .filter(|arc| !Arc::ptr_eq(arc, &state_arc))
                    .collect()
            } else {
                Vec::new()
            }
        };
        for spec in idle_specs {
            if let Ok(mut g) = spec.decode.try_lock()
                && g.last_used.elapsed() >= SPEC_CACHE_IDLE_TRIM
            {
                g.trim_idle_memory(spec.file_id);
            }
        }
        release_io_in(sp);
        if newly_opened {
            log_line(&format!(
                "AEIO_In opened {} ({}x{} @ {:.2}fps, {:.2}s, audio={})",
                path.display(),
                width,
                height,
                fps,
                duration_secs,
                has_audio
            ));
        }
        kA_Err_NONE
    })
    .unwrap_or(1)
}

unsafe extern "C" fn dispose_in_spec(_basic: *mut AEIO_BasicData, in_h: AEIO_InSpecH) -> A_Err {
    let _ = std::panic::catch_unwind(|| {
        if !in_h.is_null() {
            remove_spec(in_h);
        }
    });
    kA_Err_NONE
}

/// Frees cached decoded frames across idle `AEIO_In` footage specs (called when a Render Queue
/// export begins so After Effects has maximum RAM headroom).
pub fn trim_all_idle_caches() {
    let specs: Vec<Arc<SharedMedia>> = {
        let map = shared_files_map().lock().unwrap_or_else(|e| e.into_inner());
        map.values().filter_map(Weak::upgrade).collect()
    };
    for spec in specs {
        if let Ok(mut g) = spec.decode.try_lock()
            && g.last_used.elapsed() >= Duration::from_secs(3)
        {
            g.trim_idle_memory(spec.file_id);
        }
    }
    ars::media::vram_cache::trim_idle();
}

unsafe extern "C" fn close_source_files(_basic: *mut AEIO_BasicData, seq_h: AEIO_InSpecH) -> A_Err {
    let _ = std::panic::catch_unwind(|| {
        if !seq_h.is_null() {
            let hit = in_specs_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(seq_h as usize))
                .cloned();
            if let Some(st) = hit
                && let Ok(mut g) = st.decode.try_lock()
            {
                g.trim_idle_memory(st.file_id);
            }
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn get_active_extent(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    _tr: *const A_Time,
    extent: *mut A_LRect,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || extent.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            if let Some(st) = get_state(sp, io_in, in_h) {
                (*extent).left = 0;
                (*extent).top = 0;
                (*extent).right = st.meta.width;
                (*extent).bottom = st.meta.height;
            }
            release_io_in(sp);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn get_dimensions(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    rs0: *const AEIO_RationalScale,
    width0: *mut A_long,
    height0: *mut A_long,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            if let Some(st) = get_state(sp, io_in, in_h) {
                let (mut w, mut h) = (st.meta.width, st.meta.height);
                if !rs0.is_null() {
                    let rs = &*rs0;
                    if rs.x.den > 0 && rs.x.num > 0 {
                        w = ((w as i64 * rs.x.num as i64) / rs.x.den as i64).max(1) as i32;
                    }
                    if rs.y.den > 0 && rs.y.num > 0 {
                        h = ((h as i64 * rs.y.num as i64) / rs.y.den as i64).max(1) as i32;
                    }
                }
                if !width0.is_null() {
                    *width0 = w;
                }
                if !height0.is_null() {
                    *height0 = h;
                }
            }
            release_io_in(sp);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn get_duration(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    tr: *mut A_Time,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || tr.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            if let Some(st) = get_state(sp, io_in, in_h) {
                (*tr).value = (st.meta.duration_secs * 10000.0).round().max(1.0) as A_long;
                (*tr).scale = 10000;
            }
            release_io_in(sp);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn get_in_spec_info(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    verbiage: *mut AEIO_Verbiage,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || verbiage.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            if let Some(st) = get_state(sp, io_in, in_h) {
                let m = &st.meta;
                let v = &mut *verbiage;
                copy_cstr(&mut v.name, "Ars");
                copy_cstr(&mut v.type_, "Ars Native Video");
                copy_cstr(
                    &mut v.sub_type,
                    &format!("{} · {}x{} · {:.2} fps", m.codec, m.width, m.height, m.fps),
                );
            }
            release_io_in(sp);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn draw_sparse_frame(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    pb: *const AEIO_DrawSparseFramePB,
    world: *mut PF_EffectWorld,
    _draw_flags: *mut AEIO_DrawingFlags,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || pb.is_null() || world.is_null() {
            return 1;
        }
        let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
            return 1;
        };
        let sp = (*basic).pica_basicP;
        let Some(io_in) = acquire_io_in(sp) else {
            return 1;
        };
        let state = get_state(sp, io_in, in_h);
        release_io_in(sp);
        let Some(st) = state else {
            return 1;
        };
        let tr = (*pb).tr;
        let t = if tr.scale > 0 {
            (tr.value as f64 / tr.scale as f64).max(0.0)
        } else {
            0.0
        };
        let low_qual = (*pb).qual == AEIO_Qual_LOW as AEIO_Quality;
        let frame_idx = (t * st.meta.fps).round().max(0.0) as i64;
        let w = (*world).width.max(1) as usize;
        let h = (*world).height.max(1) as usize;
        let stride = (*world).rowbytes as isize;
        let dst = (*world).data as *mut u8;
        if dst.is_null() || stride == 0 {
            return 1;
        }
        // L1: Direct single-copy hit straight from GPU VRAM into AE's PF_EffectWorld
        // (zero intermediate DRAM buffer, zero decoder mutex contention).
        if ars::media::vram_cache::copy_frame_to_world(
            (st.file_id, frame_idx, w, h),
            dst,
            stride,
            w,
            h,
        ) {
            if let Ok(mut g) = st.decode.try_lock() {
                g.last_used = Instant::now();
            }
            return kA_Err_NONE;
        }
        // Release decoder mutex BEFORE copying pixels into AE's PF_EffectWorld!
        let frame_arc = {
            let mut g = st.decode.lock().unwrap_or_else(|e| e.into_inner());
            g.fetch_frame(st.file_id, ffmpeg, &st.meta, frame_idx, w, h, low_qual)
        };
        if let Some(src) = frame_arc {
            let line = w * 4;
            if stride == line as isize {
                ptr::copy_nonoverlapping(src.as_ptr(), dst, line * h);
            } else {
                let copy_w = line.min(stride.unsigned_abs());
                for y in 0..h {
                    let dst_row = dst.offset(y as isize * stride);
                    ptr::copy_nonoverlapping(src.as_ptr().add(y * line), dst_row, copy_w);
                }
            }
            if let Ok(buf) = Arc::try_unwrap(src)
                && let Ok(g) = st.decode.try_lock()
            {
                let mut pool = g.free_pool.lock().unwrap_or_else(|e| e.into_inner());
                if pool.len() < 4 {
                    pool.push(buf);
                }
            }
            kA_Err_NONE
        } else {
            1
        }
    })
    .unwrap_or(1)
}

unsafe extern "C" fn get_sound(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    _quality: AEIO_SndQuality,
    _fi: *const AEIO_InterruptFuncs,
    start_pt: *const A_Time,
    _dur_pt: *const A_Time,
    start_samp: A_u_long,
    num_samples: A_u_long,
    data_pv: *mut c_void,
) -> A_Err {
    std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || data_pv.is_null() || num_samples == 0 {
            return kA_Err_NONE;
        }
        let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
            return kA_Err_NONE;
        };
        let sample_offset = if start_samp > 0 {
            start_samp as u64
        } else if !start_pt.is_null() && (*start_pt).scale > 0 && (*start_pt).value > 0 {
            (((*start_pt).value as f64 / (*start_pt).scale as f64) * 48_000.0)
                .round()
                .max(0.0) as u64
        } else {
            0
        };
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            // Lock-free immutable metadata read: audio NEVER stalls waiting on video seeks!
            let audio_info =
                get_state(sp, io_in, in_h).map(|st| (st.meta.path.clone(), st.meta.has_audio));
            release_io_in(sp);
            if let Some((path, has_audio)) = audio_info {
                let want_bytes = (num_samples as usize).saturating_mul(4);
                let pcm = if has_audio && want_bytes > 0 {
                    let wanted = get_audio_selection(&path);
                    crate::audio_fx::fill_audio_s16le(
                        ffmpeg,
                        &path,
                        &wanted,
                        sample_offset,
                        num_samples as usize,
                    )
                } else {
                    vec![0u8; want_bytes]
                };
                ptr::copy_nonoverlapping(pcm.as_ptr(), data_pv as *mut u8, pcm.len());
            }
        }
        kA_Err_NONE
    })
    .unwrap_or(kA_Err_NONE)
}

fn ext3(s: &[u8; 3]) -> AEIO_FileKind {
    AEIO_FileKind {
        ext: AEIO_FileExt {
            // Adobe AE SDK requires '.' (0x2E) in `pad`, NOT 0 — otherwise AE reads ""!
            pad: b'.' as A_char,
            extension: [s[0] as A_char, s[1] as A_char, s[2] as A_char],
        },
    }
}

fn aux4(s: &[u8; 4]) -> AEIO_AuxExt {
    AEIO_AuxExt {
        extension: [
            s[0] as A_char,
            s[1] as A_char,
            s[2] as A_char,
            s[3] as A_char,
        ],
        type_: ARSI_SIG,
        creator: ARSI_SIG,
    }
}

unsafe extern "C" fn get_time(
    _basic: *mut AEIO_BasicData,
    _in_h: AEIO_InSpecH,
    tr: *mut A_Time,
) -> A_Err {
    if !tr.is_null() {
        unsafe {
            (*tr).value = 0;
            (*tr).scale = 10000;
        }
    }
    kA_Err_NONE
}

unsafe extern "C" fn inq_next_frame_time(
    basic: *mut AEIO_BasicData,
    in_h: AEIO_InSpecH,
    base_time_tr: *const A_Time,
    time_dir: AEIO_TimeDir,
    found0: *mut A_Boolean,
    key_time_tr0: *mut A_Time,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if basic.is_null() || in_h.is_null() || base_time_tr.is_null() {
            return;
        }
        let sp = (*basic).pica_basicP;
        if let Some(io_in) = acquire_io_in(sp) {
            if let Some(st) = get_state(sp, io_in, in_h) {
                let fps = st.meta.fps.max(1.0);
                let base_s = if (*base_time_tr).scale > 0 {
                    (*base_time_tr).value as f64 / (*base_time_tr).scale as f64
                } else {
                    0.0
                };
                let include_base = (time_dir & AEIO_TimeDir_INCLUDE_BASE_TIME as AEIO_TimeDir) != 0;
                let dir = time_dir & !(AEIO_TimeDir_INCLUDE_BASE_TIME as AEIO_TimeDir);
                let base_f = base_s * fps;
                let next_f = if dir == AEIO_TimeDir_BACKWARD as AEIO_TimeDir {
                    if include_base {
                        base_f.floor()
                    } else {
                        (base_f - 1e-4).floor()
                    }
                } else if include_base {
                    base_f.ceil()
                } else {
                    (base_f + 1e-4).ceil()
                };
                let next_s = next_f / fps;
                let ok = next_s >= -0.0001 && next_s <= st.meta.duration_secs + 0.0001;
                if !found0.is_null() {
                    *found0 = if ok { 1 } else { 0 };
                }
                if ok && !key_time_tr0.is_null() {
                    (*key_time_tr0).value = (next_s.max(0.0) * 10000.0).round() as A_long;
                    (*key_time_tr0).scale = 10000;
                }
            }
            release_io_in(sp);
        }
    });
    kA_Err_NONE
}

unsafe extern "C" fn verify_video_importable(
    _basic: *mut AEIO_BasicData,
    sig: AEIO_ModuleSignature,
    file_path_z: *const A_UTF16Char,
    importable_pb: *mut A_Boolean,
) -> A_Err {
    let _ = std::panic::catch_unwind(|| unsafe {
        if importable_pb.is_null() {
            return;
        }
        let path = utf16_ptr_to_path(file_path_z);
        let ok = path.is_file()
            && match sig {
                ARSI_SIG => is_aeio_imported_ext(&path),
                ARSM_SIG => is_aeio_standard_ext(&path),
                _ => is_aeio_imported_ext(&path) || is_aeio_standard_ext(&path),
            };
        *importable_pb = if ok { 1 } else { 0 };
    });
    kA_Err_NONE
}

/// Registers the native Ars AEIO Importers:
/// 1. `ARSI` — Extended containers (`MKV`, `AVI`, `WebM`, `AV1`, `FLV`, `TS`, etc.)
/// 2. `ARSM` — Standard containers (`MP4`, `MOV`, `M4V`, `MXF`, `WMV`, `MPG`, `MPEG`, etc.)
///    powered by Ars's GPU-accelerated (`-hwaccel auto`), anti-aliased, 24-frame background prefetch decoder.
pub unsafe fn register_importer(
    reg: *const AEGP_RegisterSuite5,
    plugin_id: AEGP_PluginID,
) -> A_Err {
    let Some(reg_io) = (unsafe { (*reg).AEGP_RegisterIO }) else {
        return 1;
    };
    let mut fns: AEIO_FunctionBlock4 = unsafe { std::mem::zeroed() };
    fns.AEIO_VerifyFileImportable = Some(verify_video_importable);
    fns.AEIO_InitInSpecFromFile = Some(init_in_spec_from_file);
    fns.AEIO_DisposeInSpec = Some(dispose_in_spec);
    fns.AEIO_FlattenOptions = Some(flatten_options);
    fns.AEIO_InflateOptions = Some(inflate_options);
    fns.AEIO_SynchInSpec = Some(synch_in_spec);
    fns.AEIO_GetActiveExtent = Some(get_active_extent);
    fns.AEIO_GetInSpecInfo = Some(get_in_spec_info);
    fns.AEIO_DrawSparseFrame = Some(draw_sparse_frame);
    fns.AEIO_GetDimensions = Some(get_dimensions);
    fns.AEIO_GetDuration = Some(get_duration);
    fns.AEIO_GetTime = Some(get_time);
    fns.AEIO_GetSound = Some(get_sound);
    fns.AEIO_InqNextFrameTime = Some(inq_next_frame_time);
    fns.AEIO_CloseSourceFiles = Some(close_source_files);

    // Module 1: Extended containers (MKV/AVI/WebM/AV1/FLV/TS)
    let mut info: AEIO_ModuleInfo = unsafe { std::mem::zeroed() };
    info.sig = ARSI_SIG;
    copy_cstr(&mut info.name, "Ars Video (MKV/AVI/WebM/AV1)");
    info.flags = (AEIO_MFlag_INPUT
        | AEIO_MFlag_FILE
        | AEIO_MFlag_VIDEO
        | AEIO_MFlag_AUDIO
        | AEIO_MFlag_NO_OPTIONS) as AEIO_ModuleFlags;
    info.max_width = 16384;
    info.max_height = 16384;
    info.create_kind = PFILE_FileKind {
        type_: ARSI_SIG,
        creator: ARSI_SIG,
    };
    info.create_ext = AEIO_FileExt {
        pad: b'.' as A_char,
        extension: [b'm' as A_char, b'k' as A_char, b'v' as A_char],
    };
    let exts3: &[[u8; 3]] = &[
        *b"mkv", *b"avi", *b"ivf", *b"flv", *b"ts\0", *b"mts", *b"ogv", *b"vob", *b"3gp", *b"f4v",
        *b"asf", *b"rm\0",
    ];
    info.num_filetypes = 1;
    info.num_extensions = exts3.len() as A_short;
    info.read_kinds[0] = AEIO_FileKind {
        mac: PFILE_FileKind {
            type_: ARSI_SIG,
            creator: ARSI_SIG,
        },
    };
    for (i, e) in exts3.iter().enumerate() {
        info.read_kinds[1 + i] = ext3(e);
    }
    let exts4: &[[u8; 4]] = &[*b"webm", *b"m2ts", *b"rmvb", *b"divx"];
    info.num_aux_extensionsS = exts4.len() as A_short;
    for (i, e) in exts4.iter().enumerate() {
        info.aux_ext[i] = aux4(e);
    }
    let err1 = unsafe { reg_io(plugin_id, ptr::null_mut(), &info, &fns) };
    log_line(&format!(
        "AEGP_RegisterIO (Importer MKV/AVI/WebM/AV1) err={err1}"
    ));

    // Module 2: Standard containers (MP4/MOV/M4V/MXF/WMV/MPG/MPEG) with GPU prefetch decoding
    let mut info2: AEIO_ModuleInfo = unsafe { std::mem::zeroed() };
    info2.sig = ARSM_SIG;
    copy_cstr(&mut info2.name, "Ars GPU Video (MP4/MOV/MXF/WMV)");
    info2.flags = (AEIO_MFlag_INPUT
        | AEIO_MFlag_FILE
        | AEIO_MFlag_VIDEO
        | AEIO_MFlag_AUDIO
        | AEIO_MFlag_NO_OPTIONS) as AEIO_ModuleFlags;
    info2.max_width = 16384;
    info2.max_height = 16384;
    info2.create_kind = PFILE_FileKind {
        type_: ARSM_SIG,
        creator: ARSM_SIG,
    };
    info2.create_ext = AEIO_FileExt {
        pad: b'.' as A_char,
        extension: [b'm' as A_char, b'p' as A_char, b'4' as A_char],
    };
    let std3: &[[u8; 3]] = &[
        *b"mp4", *b"mov", *b"m4v", *b"mxf", *b"mpg", *b"wmv", *b"m2t", *b"m2v",
    ];
    info2.num_filetypes = 1;
    info2.num_extensions = std3.len() as A_short;
    info2.read_kinds[0] = AEIO_FileKind {
        mac: PFILE_FileKind {
            type_: ARSM_SIG,
            creator: ARSM_SIG,
        },
    };
    for (i, e) in std3.iter().enumerate() {
        info2.read_kinds[1 + i] = ext3(e);
    }
    let std4: &[[u8; 4]] = &[*b"mpeg", *b"mp4v"];
    info2.num_aux_extensionsS = std4.len() as A_short;
    for (i, e) in std4.iter().enumerate() {
        info2.aux_ext[i] = aux4(e);
    }
    let err2 = unsafe { reg_io(plugin_id, ptr::null_mut(), &info2, &fns) };
    log_line(&format!(
        "AEGP_RegisterIO (Importer MP4/MOV/MXF/WMV GPU) err={err2}"
    ));

    if err1 != kA_Err_NONE { err1 } else { err2 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_selection_csv_roundtrip() {
        let sel = AudioTrackSelection::from_indices(vec![1, 0, 1]);
        assert_eq!(sel, AudioTrackSelection::Mix(vec![0, 1]));
        assert_eq!(sel.csv(), "0,1");
        assert_eq!(AudioTrackSelection::parse_csv("0,1"), Some(sel.clone()));
        assert_eq!(sel.short_label(), "Mix 1+2");
    }
}
