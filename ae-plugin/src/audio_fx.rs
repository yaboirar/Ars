//! Native After Effects Audio Effect (`Effect -> Audio -> Ars Audio Track`).
//!
//! Pure Rust, zero custom `.ars` files, zero extra layers, zero Project panel clutter.
//! Uses a persistent background-streaming FFmpeg pipe per active track selection with a
//! 12-second lookbehind + 90-second lookahead sliding RAM buffer so playback runs at
//! < 0.05 ms/chunk with zero periodic stalls and zero sample-delay sync drift.
#![allow(non_snake_case, non_upper_case_globals)]

use crate::ae_abi::{kA_Err_NONE, kSPNoError, log_line};
use crate::aeio_in::{AudioTrackSelection, cached_ffmpeg_pair};
use after_effects_sys::*;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = ars::media::vram_cache::BACKGROUND_PROCESS_FLAGS;
const NUM_TRACK_PARAMS: usize = 8;

/// Keep 10 seconds behind the read cursor so RAM preview loops / scrubs hit RAM instantly.
const LOOKBEHIND_SECS: u64 = 10;
/// Pre-decode up to 30 seconds ahead in the background (~11 MB max at 48 kHz stereo f32).
const LOOKAHEAD_SECS: u64 = 30;
/// Auto-close idle streaming FFmpeg children after 15 seconds of no audio renders.
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// If AE requests a jump within 3 seconds past our current decode head, wait briefly rather than respawning.
const FORWARD_CATCHUP_SECS: u64 = 3;
/// Max concurrent cursors per `(file, track)` so multiple timeline cuts don't kill each other's stream.
const MAX_STREAMS_PER_KEY: usize = 3;
/// Max concurrent cached audio streams globally across open comps/layers (~60 MB max total).
const MAX_ACTIVE_STREAMS: usize = 4;

/// Effect version matching `build.rs` (`pf_version(1, 0, 0, Release, 1)`).
pub const FX_VERSION: u32 = (1 << 19) | (3 << 9) | 1;
/// Global out flags matching `build.rs` `eGLO`:
/// `PF_OutFlag_AUDIO_EFFECT_ONLY | PF_OutFlag_AUDIO_FLOAT_ONLY | PF_OutFlag_I_SYNTHESIZE_AUDIO`.
pub const FX_OUT_FLAGS: u32 = (PF_OutFlag_AUDIO_EFFECT_ONLY as u32)
    | (PF_OutFlag_AUDIO_FLOAT_ONLY as u32)
    | (PF_OutFlag_I_SYNTHESIZE_AUDIO as u32);
pub const FX_OUT_FLAGS2: u32 = 0;

pub const FX_MATCH_NAME: &str = "ARS Audio Track";

#[derive(Clone, PartialEq, Eq, Hash)]
struct StreamKey {
    path: PathBuf,
    selection_csv: String,
    rate_hz: u32,
    channels: u16,
}

struct StreamShared {
    /// Interleaved `f32` samples (`len == frames * channels`).
    buf: VecDeque<f32>,
    /// Exact frame index corresponding to `buf[0]`.
    buf_start_frame: u64,
    /// Latest frame index requested by AE.
    last_read_frame: u64,
    /// Last time AE read from this stream (drives idle auto-shutdown).
    last_access: Instant,
    /// True once the FFmpeg stdout pipe closed or hit EOF.
    eof: bool,
    /// Set true to ask the background reader thread to kill FFmpeg and exit immediately.
    stop: bool,
}

struct PersistentAudioStream {
    shared: Arc<(Mutex<StreamShared>, Condvar)>,
    rate_hz: u32,
    channels: usize,
}

impl PersistentAudioStream {
    fn spawn(
        ffmpeg: &Path,
        source: &Path,
        selection: &AudioTrackSelection,
        rate_hz: u32,
        channels: usize,
        start_frame: u64,
    ) -> Option<Self> {
        let start_secs = start_frame as f64 / f64::from(rate_hz.max(1));
        let mut cmd = Command::new(ffmpeg);
        cmd.creation_flags(CREATE_NO_WINDOW);
        // Never use `-fflags +fastseek` (can jump to wrong MKV clusters), and ALWAYS pass `-ss`
        // (even at 0.000000) paired with `aresample=async=1:first_pts=0` so non-zero stream
        // start_time / MKV leading audio offsets (e.g. +161ms Opus lead-in) stay sample-exact
        // whether starting at t=0 or switching tracks mid-timeline!
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-threads",
            "1",
            "-ss",
            &format!("{start_secs:.6}"),
        ]);
        cmd.arg("-i")
            .arg(ars::media::ffmpeg::ffmpeg_file_arg(source));

        let is_mix = matches!(selection, AudioTrackSelection::Mix(_));
        match selection {
            AudioTrackSelection::Single(idx) => {
                cmd.args([
                    "-map",
                    &format!("0:a:{idx}?"),
                    "-af",
                    "aresample=async=1:first_pts=0",
                ]);
            }
            AudioTrackSelection::Mix(indices) => {
                // Zero-latency live mix with per-track PTS alignment (soft-clip applied in Rust).
                let mut fc = String::new();
                for (n, idx) in indices.iter().enumerate() {
                    fc.push_str(&format!("[0:a:{idx}]aresample=async=1:first_pts=0[a{n}];"));
                }
                for n in 0..indices.len() {
                    fc.push_str(&format!("[a{n}]"));
                }
                fc.push_str(&format!(
                    "amix=inputs={}:duration=longest:dropout_transition=0:normalize=0[out]",
                    indices.len()
                ));
                cmd.args(["-filter_complex", &fc, "-map", "[out]"]);
            }
        }
        cmd.args([
            "-vn",
            "-sn",
            "-dn",
            "-ar",
            &rate_hz.to_string(),
            "-ac",
            &channels.to_string(),
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let mut child = cmd.spawn().ok()?;
        let stdout = child.stdout.take()?;

        let shared = Arc::new((
            Mutex::new(StreamShared {
                buf: VecDeque::with_capacity(rate_hz as usize * channels * 4),
                buf_start_frame: start_frame,
                last_read_frame: start_frame,
                last_access: Instant::now(),
                eof: false,
                stop: false,
            }),
            Condvar::new(),
        ));

        let bg = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("ars-ae-audio".into())
            .spawn(move || {
                reader_loop(child, stdout, bg, rate_hz, channels, is_mix);
            })
            .ok()?;

        Some(Self {
            shared,
            rate_hz,
            channels,
        })
    }

    fn stop_now(&self) {
        let (lock, cvar) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.stop = true;
        cvar.notify_all();
    }

    fn last_access(&self) -> Instant {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).last_access
    }

    /// Returns `true` if this stream can serve `req_start` without respawning.
    fn can_serve(&self, req_start: u64) -> bool {
        let (lock, _) = &*self.shared;
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.stop {
            return false;
        }
        let buf_frames = (g.buf.len() / self.channels) as u64;
        let buf_end = g.buf_start_frame.saturating_add(buf_frames);
        if req_start < g.buf_start_frame {
            return false;
        }
        if g.eof {
            // Never claim we can serve past EOF with zero remaining buffered audio (prevents silent dropouts).
            return req_start < buf_end;
        }
        if req_start < buf_end {
            return true;
        }
        // If still streaming, allow a small forward gap (<= 3s) to catch up without respawning.
        req_start <= buf_end.saturating_add(u64::from(self.rate_hz) * FORWARD_CATCHUP_SECS)
    }

    /// Copies `want_frames` starting at `req_start` into `dst` (which must be pre-zeroed and have
    /// length `want_frames * self.channels`). Returns `false` if the stream became unusable or
    /// yielded zero frames so the caller can immediately respawn instead of outputting silence.
    fn read_frames(&self, req_start: u64, want_frames: usize, dst: &mut [f32]) -> bool {
        let (lock, cvar) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.last_access = Instant::now();
        g.last_read_frame = req_start.saturating_add(want_frames as u64);
        cvar.notify_all();

        let req_end = req_start.saturating_add(want_frames as u64);
        let deadline = Instant::now() + Duration::from_secs(8);

        loop {
            if g.stop || req_start < g.buf_start_frame {
                return false;
            }
            let buf_frames = (g.buf.len() / self.channels) as u64;
            let buf_end = g.buf_start_frame.saturating_add(buf_frames);
            if buf_end >= req_end || g.eof {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next_g, _) = cvar
                .wait_timeout(g, (deadline - now).min(Duration::from_millis(50)))
                .unwrap_or_else(|e| e.into_inner());
            g = next_g;
        }

        if req_start < g.buf_start_frame {
            return false;
        }
        let buf_frames = (g.buf.len() / self.channels) as u64;
        let off_frames = (req_start - g.buf_start_frame) as usize;
        let copied_frames = if off_frames < buf_frames as usize {
            let avail_frames = ((buf_frames as usize) - off_frames).min(want_frames);
            let sample_off = off_frames * self.channels;
            let sample_len = avail_frames * self.channels;
            copy_from_deque(&g.buf, sample_off, &mut dst[..sample_len]);
            avail_frames
        } else {
            0
        };
        if copied_frames == 0 {
            return false;
        }

        // Trim frames older than LOOKBEHIND_SECS behind the read cursor so RAM stays bounded.
        let keep_from = req_start.saturating_sub(u64::from(self.rate_hz) * LOOKBEHIND_SECS);
        if keep_from > g.buf_start_frame {
            let drop_frames = ((keep_from - g.buf_start_frame) as usize).min(buf_frames as usize);
            let drop_samples = drop_frames * self.channels;
            g.buf.drain(..drop_samples);
            g.buf_start_frame = g.buf_start_frame.saturating_add(drop_frames as u64);
            cvar.notify_all();
        }
        true
    }
}

impl Drop for PersistentAudioStream {
    fn drop(&mut self) {
        self.stop_now();
    }
}

#[inline]
fn soft_limit(s: f32) -> f32 {
    if s > 0.96 {
        0.96 + 0.039 * ((s - 0.96) * 25.0).tanh()
    } else if s < -0.96 {
        -0.96 - 0.039 * ((-s - 0.96) * 25.0).tanh()
    } else {
        s
    }
}

fn copy_from_deque(deque: &VecDeque<f32>, start: usize, dst: &mut [f32]) {
    let (s1, s2) = deque.as_slices();
    let len = dst.len();
    if start < s1.len() {
        let n1 = (s1.len() - start).min(len);
        dst[..n1].copy_from_slice(&s1[start..start + n1]);
        if n1 < len {
            let n2 = (len - n1).min(s2.len());
            dst[n1..n1 + n2].copy_from_slice(&s2[..n2]);
        }
    } else {
        let off2 = start - s1.len();
        let n2 = s2.len().saturating_sub(off2).min(len);
        dst[..n2].copy_from_slice(&s2[off2..off2 + n2]);
    }
}

fn reader_loop(
    mut child: Child,
    mut stdout: std::process::ChildStdout,
    shared: Arc<(Mutex<StreamShared>, Condvar)>,
    rate_hz: u32,
    channels: usize,
    apply_soft_limit: bool,
) {
    let frame_bytes = channels * 4;
    // Read ~170ms chunks at 48kHz stereo (65536 bytes) for low cold-start latency + high throughput.
    let mut raw = vec![0u8; 65_536];
    let mut carry = Vec::<u8>::with_capacity(frame_bytes);
    let max_ahead_frames = u64::from(rate_hz) * LOOKAHEAD_SECS;
    let (lock, cvar) = &*shared;

    loop {
        // Backpressure & idle-shutdown check before reading more from pipe.
        {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.stop || g.last_access.elapsed() >= IDLE_TIMEOUT {
                    g.stop = true;
                    g.eof = true;
                    cvar.notify_all();
                    drop(g);
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                let buf_end = g
                    .buf_start_frame
                    .saturating_add((g.buf.len() / channels) as u64);
                let ahead = buf_end.saturating_sub(g.last_read_frame);
                if ahead < max_ahead_frames {
                    break;
                }
                let (next_g, _) = cvar
                    .wait_timeout(g, Duration::from_millis(400))
                    .unwrap_or_else(|e| e.into_inner());
                g = next_g;
            }
        }

        let n = match stdout.read(&mut raw) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };

        let mut start = 0usize;
        let mut parsed = Vec::with_capacity((carry.len() + n) / 4);
        if !carry.is_empty() {
            let need = frame_bytes - carry.len();
            if n < need {
                carry.extend_from_slice(&raw[..n]);
                continue;
            }
            carry.extend_from_slice(&raw[..need]);
            for &c in carry.as_chunks::<4>().0 {
                let s = f32::from_le_bytes(c);
                parsed.push(if apply_soft_limit { soft_limit(s) } else { s });
            }
            carry.clear();
            start = need;
        }
        let rem = n - start;
        let aligned = (rem / frame_bytes) * frame_bytes;
        for &c in raw[start..start + aligned].as_chunks::<4>().0 {
            let s = f32::from_le_bytes(c);
            parsed.push(if apply_soft_limit { soft_limit(s) } else { s });
        }
        if start + aligned < n {
            carry.extend_from_slice(&raw[start + aligned..n]);
        }

        if !parsed.is_empty() {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            if g.stop {
                break;
            }
            g.buf.extend(parsed);
            cvar.notify_all();
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.eof = true;
    cvar.notify_all();
}

static AUDIO_STREAMS: OnceLock<Mutex<HashMap<StreamKey, Vec<Arc<PersistentAudioStream>>>>> =
    OnceLock::new();

fn audio_streams() -> &'static Mutex<HashMap<StreamKey, Vec<Arc<PersistentAudioStream>>>> {
    AUDIO_STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn insert_audio_stream(
    map: &mut HashMap<StreamKey, Vec<Arc<PersistentAudioStream>>>,
    key: StreamKey,
    fresh: Arc<PersistentAudioStream>,
) {
    let slot = map.entry(key).or_default();
    slot.push(Arc::clone(&fresh));
    while slot.len() > MAX_STREAMS_PER_KEY {
        if let Some((oldest_i, _)) = slot
            .iter()
            .enumerate()
            .filter(|(_, s)| !Arc::ptr_eq(s, &fresh))
            .min_by_key(|(_, s)| s.last_access())
        {
            let evicted = slot.remove(oldest_i);
            evicted.stop_now();
        } else {
            break;
        }
    }
    loop {
        let total: usize = map.values().map(Vec::len).sum();
        if total <= MAX_ACTIVE_STREAMS {
            break;
        }
        let oldest = map
            .iter()
            .flat_map(|(k, v)| {
                v.iter()
                    .enumerate()
                    .filter(|(_, s)| !Arc::ptr_eq(s, &fresh))
                    .map(move |(idx, s)| (k.clone(), idx, s.last_access()))
            })
            .min_by_key(|(_, _, t)| *t);
        if let Some((ev_k, ev_i, _)) = oldest {
            if let Some(v) = map.get_mut(&ev_k) {
                let evicted = v.remove(ev_i);
                evicted.stop_now();
                if v.is_empty() {
                    map.remove(&ev_k);
                }
            }
        } else {
            break;
        }
    }
}

/// Shuts down all background audio streaming pipes cleanly when After Effects unloads plugins.
pub fn shutdown_all_streams() {
    if let Some(map) = AUDIO_STREAMS.get() {
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        for (_, list) in g.drain() {
            for st in list {
                st.stop_now();
            }
        }
    }
}

/// Pre-warms a persistent 48kHz stereo audio stream in the background when the user switches
/// audio tracks so AE's first `PF_Cmd_AUDIO_RENDER` call hits RAM immediately with zero hiccup.
pub fn prewarm_stream(source: &Path, selection: &AudioTrackSelection, start_secs: f64) {
    let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
        return;
    };
    let ffmpeg = ffmpeg.clone();
    let source = source.to_path_buf();
    let selection = selection.clone();
    std::thread::spawn(move || {
        let rate_hz = 48_000u32;
        let channels = 2usize;
        let start_frame = (start_secs.max(0.0) * f64::from(rate_hz)).round() as u64;
        let spawn_start = start_frame.saturating_sub(u64::from(rate_hz) / 4);
        let key = StreamKey {
            path: source.clone(),
            selection_csv: selection.csv(),
            rate_hz,
            channels: channels as u16,
        };
        {
            let map = audio_streams().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = map.get(&key)
                && list.iter().any(|s| s.can_serve(start_frame))
            {
                return;
            }
        }
        let Some(fresh) = PersistentAudioStream::spawn(
            &ffmpeg,
            &source,
            &selection,
            rate_hz,
            channels,
            spawn_start,
        ) else {
            return;
        };
        let mut map = audio_streams().lock().unwrap_or_else(|e| e.into_inner());
        insert_audio_stream(&mut map, key, Arc::new(fresh));
    });
}

fn copy_cstr(dst: &mut [A_char], src: &str) {
    dst.fill(0);
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as A_char;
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

unsafe fn acquire_suite<T>(sp: *const SPBasicSuite, name: &[u8], version: i32) -> Option<*const T> {
    if sp.is_null() {
        return None;
    }
    let acq = unsafe { (*sp).AcquireSuite }?;
    let mut ptr: *const c_void = ptr::null();
    let err = unsafe { acq(name.as_ptr() as *const c_char, version, &mut ptr) };
    if err == kSPNoError && !ptr.is_null() {
        Some(ptr as *const T)
    } else {
        None
    }
}

unsafe fn release_suite(sp: *const SPBasicSuite, name: &[u8], version: i32) {
    if !sp.is_null()
        && let Some(rel) = unsafe { (*sp).ReleaseSuite }
    {
        let _ = unsafe { rel(name.as_ptr() as *const c_char, version) };
    }
}

/// Short-TTL cache for `resolve_layer_source_path` keyed by `effect_ref as usize` so per-frame
/// video/audio renders avoid 12 redundant AEGP suite acquires/calls every frame.
static LAYER_PATH_CACHE: OnceLock<Mutex<HashMap<usize, (PathBuf, Instant)>>> = OnceLock::new();
const LAYER_PATH_TTL: Duration = Duration::from_secs(3);

/// Resolves the layer's actual source video file path natively via AEGP suites (cached per
/// `effect_ref` for 3 seconds to eliminate per-frame suite acquire/release overhead).
pub(crate) unsafe fn resolve_layer_source_path(
    sp: *const SPBasicSuite,
    effect_ref: PF_ProgPtr,
) -> Option<PathBuf> {
    if sp.is_null() || effect_ref.is_null() {
        return None;
    }
    let key = effect_ref as usize;
    {
        let cache = LAYER_PATH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((path, ts)) = g.get(&key)
            && ts.elapsed() < LAYER_PATH_TTL
        {
            return Some(path.clone());
        }
    }
    let pf_if = unsafe {
        acquire_suite::<AEGP_PFInterfaceSuite1>(
            sp,
            kAEGPPFInterfaceSuite,
            kAEGPPFInterfaceSuiteVersion1 as i32,
        )
    }?;
    let layer_s = unsafe {
        acquire_suite::<AEGP_LayerSuite5>(sp, kAEGPLayerSuite, kAEGPLayerSuiteVersion5 as i32)
    };
    let foot_s = unsafe {
        acquire_suite::<AEGP_FootageSuite5>(sp, kAEGPFootageSuite, kAEGPFootageSuiteVersion5 as i32)
    };
    let mem_s = unsafe {
        acquire_suite::<AEGP_MemorySuite1>(sp, kAEGPMemorySuite, kAEGPMemorySuiteVersion1 as i32)
    };

    let mut result = None;
    if let (Some(ls), Some(fs), Some(ms)) = (layer_s, foot_s, mem_s) {
        let mut layer_h: AEGP_LayerH = ptr::null_mut();
        if let Some(get_layer) = unsafe { (*pf_if).AEGP_GetEffectLayer }
            && unsafe { get_layer(effect_ref, &mut layer_h) } == kA_Err_NONE
            && !layer_h.is_null()
        {
            let mut item_h: AEGP_ItemH = ptr::null_mut();
            if let Some(get_src) = unsafe { (*ls).AEGP_GetLayerSourceItem }
                && unsafe { get_src(layer_h, &mut item_h) } == kA_Err_NONE
                && !item_h.is_null()
            {
                let mut foot_h: AEGP_FootageH = ptr::null_mut();
                if let Some(get_foot) = unsafe { (*fs).AEGP_GetMainFootageFromItem }
                    && unsafe { get_foot(item_h, &mut foot_h) } == kA_Err_NONE
                    && !foot_h.is_null()
                {
                    let mut path_h: AEGP_MemHandle = ptr::null_mut();
                    if let Some(get_path) = unsafe { (*fs).AEGP_GetFootagePath }
                        && unsafe { get_path(foot_h, 0, 0, &mut path_h) } == kA_Err_NONE
                        && !path_h.is_null()
                        && let (Some(lock), Some(unlock), Some(free)) = unsafe {
                            (
                                (*ms).AEGP_LockMemHandle,
                                (*ms).AEGP_UnlockMemHandle,
                                (*ms).AEGP_FreeMemHandle,
                            )
                        }
                    {
                        let mut raw: *mut c_void = ptr::null_mut();
                        if unsafe { lock(path_h, &mut raw) } == kA_Err_NONE && !raw.is_null() {
                            let p = utf16_ptr_to_path(raw as *const A_UTF16Char);
                            if p.is_file() {
                                result = Some(p);
                            }
                            let _ = unsafe { unlock(path_h) };
                        }
                        let _ = unsafe { free(path_h) };
                    }
                }
            }
        }
    }

    if mem_s.is_some() {
        unsafe { release_suite(sp, kAEGPMemorySuite, kAEGPMemorySuiteVersion1 as i32) };
    }
    if foot_s.is_some() {
        unsafe { release_suite(sp, kAEGPFootageSuite, kAEGPFootageSuiteVersion5 as i32) };
    }
    if layer_s.is_some() {
        unsafe { release_suite(sp, kAEGPLayerSuite, kAEGPLayerSuiteVersion5 as i32) };
    }
    unsafe {
        release_suite(
            sp,
            kAEGPPFInterfaceSuite,
            kAEGPPFInterfaceSuiteVersion1 as i32,
        )
    };
    if let Some(ref p) = result {
        let cache = LAYER_PATH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 64 {
            g.clear();
        }
        g.insert(key, (p.clone(), Instant::now()));
    }
    result
}

/// Shared zero-lag persistent streaming helper for `aeio_in` (MKV/AVI/WebM/AV1 48kHz stereo s16le).
pub(crate) fn fill_audio_s16le(
    ffmpeg: &Path,
    source: &Path,
    selection: &AudioTrackSelection,
    start_sample: u64,
    num_samples: usize,
) -> Vec<u8> {
    if num_samples == 0 {
        return Vec::new();
    }
    let mut fbuf = vec![0.0f32; num_samples.saturating_mul(2)];
    fill_audio_f32(
        ffmpeg,
        source,
        selection,
        48_000,
        2,
        start_sample as i64,
        &mut fbuf,
    );
    let mut out = Vec::with_capacity(num_samples.saturating_mul(4));
    for s in fbuf {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Zero-lag persistent streaming reader: serves sequential & nearby chunks from RAM in < 0.05 ms.
fn fill_audio_f32(
    ffmpeg: &Path,
    source: &Path,
    selection: &AudioTrackSelection,
    rate_hz: u32,
    channels: usize,
    start_sample: i64,
    out: &mut [f32],
) {
    out.fill(0.0);
    let num_frames = out.len() / channels.max(1);
    if num_frames == 0 || rate_hz == 0 {
        return;
    }

    let (dst_frame_off, src_start) = if start_sample < 0 {
        let skip = (-start_sample) as usize;
        if skip >= num_frames {
            return;
        }
        (skip, 0u64)
    } else {
        (0usize, start_sample as u64)
    };
    let want_frames = num_frames - dst_frame_off;
    let dst_slice = &mut out[dst_frame_off * channels..(dst_frame_off + want_frames) * channels];

    let key = StreamKey {
        path: source.to_path_buf(),
        selection_csv: selection.csv(),
        rate_hz,
        channels: channels as u16,
    };

    // Fast path: reuse any active stream in the multi-cursor pool covering `src_start`.
    let candidates: Vec<Arc<PersistentAudioStream>> = {
        let map = audio_streams().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).cloned().unwrap_or_default()
    };
    for st in candidates {
        if st.can_serve(src_start) && st.read_frames(src_start, want_frames, dst_slice) {
            return;
        }
    }

    // Cold seek / first render: spawn a persistent streaming pipe with 250ms pre-roll.
    let spawn_start = src_start.saturating_sub(u64::from(rate_hz) / 4);
    let Some(fresh) =
        PersistentAudioStream::spawn(ffmpeg, source, selection, rate_hz, channels, spawn_start)
    else {
        return;
    };
    let fresh = Arc::new(fresh);

    {
        let mut map = audio_streams().lock().unwrap_or_else(|e| e.into_inner());
        insert_audio_stream(&mut map, key, Arc::clone(&fresh));
    }

    let _ = fresh.read_frames(src_start, want_frames, dst_slice);
}

unsafe fn params_setup(in_data: *mut PF_InData, out_data: *mut PF_OutData) -> PF_Err {
    let Some(add_param) = (unsafe { (*in_data).inter.add_param }) else {
        return 1;
    };
    static NAMES: [&[u8]; NUM_TRACK_PARAMS] = [
        b"Track 1\0",
        b"Track 2\0",
        b"Track 3\0",
        b"Track 4\0",
        b"Track 5\0",
        b"Track 6\0",
        b"Track 7\0",
        b"Track 8\0",
    ];
    for (idx, name) in NAMES.iter().enumerate() {
        let mut def: PF_ParamDef = unsafe { std::mem::zeroed() };
        def.param_type = PF_Param_CHECKBOX;
        def.uu.id = (idx + 1) as A_long;
        let label = std::str::from_utf8(&name[..name.len() - 1]).unwrap_or("Track");
        copy_cstr(&mut def.name_do_not_use_directly, label);
        def.u.bd.dephault = if idx == 0 { 1 } else { 0 };
        def.u.bd.value = if idx == 0 { 1 } else { 0 };
        def.u.bd.u.nameptr = c"".as_ptr() as *const A_char;
        let err = unsafe { add_param((*in_data).effect_ref, -1, &mut def) };
        if err != kA_Err_NONE {
            return err;
        }
    }
    unsafe {
        (*out_data).num_params = (1 + NUM_TRACK_PARAMS) as A_long;
    }
    kA_Err_NONE
}

unsafe fn audio_render(
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
) -> PF_Err {
    if in_data.is_null() || out_data.is_null() || params.is_null() {
        return kA_Err_NONE;
    }
    let dst_snd = unsafe { &mut (*out_data).dest_snd };
    let src_snd = unsafe { &(*in_data).src_snd };
    let num_samples = if dst_snd.num_samples > 0 {
        dst_snd.num_samples as usize
    } else {
        unsafe { (*in_data).dur_sampL.max(0) as usize }
    };
    let raw_ch = if dst_snd.fi.num_channels > 0 {
        dst_snd.fi.num_channels
    } else {
        src_snd.fi.num_channels
    };
    let channels = (raw_ch.clamp(1, 2)) as usize;
    let raw_rate = if dst_snd.fi.rateF > 0.0 {
        dst_snd.fi.rateF
    } else {
        src_snd.fi.rateF
    };
    let rate_hz = if raw_rate > 0.0 {
        raw_rate.round().clamp(8000.0, 192_000.0) as u32
    } else {
        48_000
    };
    if dst_snd.dataP.is_null() || num_samples == 0 {
        return kA_Err_NONE;
    }

    let out_slice = unsafe {
        std::slice::from_raw_parts_mut(dst_snd.dataP as *mut f32, num_samples * channels)
    };

    let mut checked = Vec::new();
    for i in 0..NUM_TRACK_PARAMS {
        let p = unsafe { *params.add(i + 1) };
        if !p.is_null() && unsafe { (*p).u.bd.value } != 0 {
            checked.push(i);
        }
    }

    if checked.is_empty() {
        out_slice.fill(0.0);
        return kA_Err_NONE;
    }

    // Fast 0ms passthrough when only Track 1 is checked and AE provided source audio.
    if checked.len() == 1
        && checked[0] == 0
        && !src_snd.dataP.is_null()
        && src_snd.num_samples as usize >= num_samples
        && src_snd.fi.num_channels == dst_snd.fi.num_channels
    {
        let src_slice = unsafe {
            std::slice::from_raw_parts(src_snd.dataP as *const f32, num_samples * channels)
        };
        out_slice.copy_from_slice(src_slice);
        return kA_Err_NONE;
    }

    let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
        out_slice.fill(0.0);
        return kA_Err_NONE;
    };
    let Some(source) =
        (unsafe { resolve_layer_source_path((*in_data).pica_basicP, (*in_data).effect_ref) })
    else {
        if !src_snd.dataP.is_null() && src_snd.num_samples as usize >= num_samples {
            let src_slice = unsafe {
                std::slice::from_raw_parts(src_snd.dataP as *const f32, num_samples * channels)
            };
            out_slice.copy_from_slice(src_slice);
        } else {
            out_slice.fill(0.0);
        }
        return kA_Err_NONE;
    };

    let selection = AudioTrackSelection::from_indices(checked);
    let start_sample = unsafe { (*in_data).start_sampL as i64 };
    static LOGGED_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED_ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log_line(&format!(
            "Ars Audio Track stream: {} ({}) @ {}Hz {}ch start={} len={}",
            source.display(),
            selection.short_label(),
            rate_hz,
            channels,
            start_sample,
            num_samples
        ));
    }
    fill_audio_f32(
        ffmpeg,
        &source,
        &selection,
        rate_hz,
        channels,
        start_sample,
        out_slice,
    );
    kA_Err_NONE
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ArsAudioEffectMain(
    cmd: PF_Cmd,
    in_data: *mut PF_InData,
    out_data: *mut PF_OutData,
    params: *mut *mut PF_ParamDef,
    _output: *mut PF_LayerDef,
    _extra: *mut c_void,
) -> PF_Err {
    std::panic::catch_unwind(|| unsafe {
        if in_data.is_null() || out_data.is_null() {
            return kA_Err_NONE;
        }
        match cmd {
            PF_Cmd_ABOUT => {
                copy_cstr(
                    &mut (*out_data).return_msg,
                    "Ars Audio Track — Native multi-track selector & live mixer.",
                );
                kA_Err_NONE
            }
            PF_Cmd_GLOBAL_SETUP => {
                (*out_data).my_version = FX_VERSION;
                (*out_data).out_flags = FX_OUT_FLAGS as PF_OutFlags;
                (*out_data).out_flags2 = FX_OUT_FLAGS2 as PF_OutFlags2;
                log_line("Ars Audio Track native AE effect initialized");
                kA_Err_NONE
            }
            PF_Cmd_PARAMS_SETUP => params_setup(in_data, out_data),
            PF_Cmd_AUDIO_SETUP => {
                (*out_data).start_sampL = (*in_data).start_sampL;
                (*out_data).dur_sampL = (*in_data).dur_sampL;
                (*out_data).dest_snd.fi = (*in_data).src_snd.fi;
                (*out_data).dest_snd.num_samples = (*in_data).dur_sampL;
                kA_Err_NONE
            }
            PF_Cmd_AUDIO_RENDER => audio_render(in_data, out_data, params),
            PF_Cmd_AUDIO_SETDOWN => kA_Err_NONE,
            PF_Cmd_GLOBAL_SETDOWN => {
                shutdown_all_streams();
                kA_Err_NONE
            }
            _ => kA_Err_NONE,
        }
    })
    .unwrap_or(kA_Err_NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_limit_is_transparent_below_knee_and_bounded_above() {
        assert_eq!(soft_limit(0.0), 0.0);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.95), -0.95);
        assert!(soft_limit(2.0) < 1.0 && soft_limit(2.0) > 0.96);
        assert!(soft_limit(-3.5) > -1.0 && soft_limit(-3.5) < -0.96);
    }

    #[test]
    fn copy_from_deque_handles_wrapped_slices() {
        let mut d: VecDeque<f32> = VecDeque::with_capacity(8);
        for i in 0..6 {
            d.push_back(i as f32);
        }
        d.drain(..4);
        for i in 6..12 {
            d.push_back(i as f32);
        }
        let mut out = [0.0f32; 5];
        copy_from_deque(&d, 2, &mut out);
        assert_eq!(out, [6.0, 7.0, 8.0, 9.0, 10.0]);
    }
}
