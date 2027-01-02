//! Shared, audited FFmpeg decode/encode engine for Premiere Pro (`ArsPremiere.prm`).
//!
//! Performance & memory guarantees:
//! - Unified `Arc<SharedPrMedia>` per file path: opening multi-stream MKVs shares one probe
//!   and one video decoder instead of spawning duplicate processes.
//! - Lock-free immutable `PrMediaMeta`: audio decoding never stalls on video seeks.
//! - Universal L1 D3D11 GPU VRAM Frame Pool (`ars::media::vram_cache`) with direct single-copy
//!   PPix readback on discrete GPUs (`0 MB` persistent DRAM frame cache) and automatic L2
//!   Adaptive DRAM LRU fallback (`32–128 MB`) on low-end/integrated GPUs or under GPU pressure.
//! - Buffered `512 KB` video pipe reads, half-frame MKV seek guard, alpha-aware `-hwaccel`
//!   gating, `aresample=async=1:first_pts=0` audio sync, and `ffmpeg_file_arg` path safety.
//! - Explicit `CREATE_NO_WINDOW` + `Drop` cleanup so no orphan `ffmpeg.exe` ever lingers.
use crate::pr_abi::copy_bgra_top_down_to_ppix;
use ars::media::ffmpeg::ffmpeg_file_arg;
use ars::media::vram_cache;
use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = vram_cache::BACKGROUND_PROCESS_FLAGS;

static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct AudioTrackMeta {
    pub stream_ordinal: usize,
    pub channels: u32,
    pub sample_rate: u32,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PrMediaMeta {
    pub path: PathBuf,
    pub has_video: bool,
    pub has_alpha: bool,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration_secs: f64,
    pub audio_tracks: Vec<AudioTrackMeta>,
}

impl PrMediaMeta {
    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            24.0
        } else {
            (self.fps_num as f64 / self.fps_den as f64).clamp(1.0, 240.0)
        }
    }

    pub fn total_video_frames(&self) -> u32 {
        ((self.duration_secs * self.fps()).round() as u32).max(1)
    }

    /// Video duration in Premiere's `vidScale` units (`total_frames * vidSampleSize`).
    /// Premiere computes clip duration as `vidDuration / vidScale`.
    pub fn vid_duration_ticks(&self) -> i32 {
        let den = self.fps_den.max(1) as u64;
        (self.total_video_frames() as u64)
            .saturating_mul(den)
            .min(i32::MAX as u64) as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuVendor {
    Nvenc,
    Qsv,
    Amf,
}

impl GpuVendor {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::Qsv => "QSV",
            Self::Amf => "AMF",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HwEncoders {
    pub h264_gpu: Option<GpuVendor>,
    pub h265_gpu: Option<GpuVendor>,
    pub av1_gpu: Option<GpuVendor>,
    pub av1_has_svt: bool,
}

static FFMPEG_PAIR: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
static HW_ENCODERS: OnceLock<HwEncoders> = OnceLock::new();
static HW_DECODE: OnceLock<Option<&'static str>> = OnceLock::new();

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

pub fn cached_hw_encoders() -> HwEncoders {
    *HW_ENCODERS.get_or_init(|| {
        let Some((ffmpeg, _)) = cached_ffmpeg_pair() else {
            return HwEncoders::default();
        };
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let Ok(out) = cmd.output() else {
            return HwEncoders::default();
        };
        let list = String::from_utf8_lossy(&out.stdout);
        let has = |name: &str| list.contains(name);
        let probe_live = |enc: &str| -> bool {
            let mut c = Command::new(ffmpeg);
            c.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=256x256:d=0.04:r=25",
                "-frames:v",
                "1",
                "-c:v",
                enc,
                "-f",
                "null",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            #[cfg(windows)]
            c.creation_flags(CREATE_NO_WINDOW);
            c.status().is_ok_and(|s| s.success())
        };
        let pick = |nv: &str, qsv: &str, amf: &str| -> Option<GpuVendor> {
            if has(nv) && probe_live(nv) {
                Some(GpuVendor::Nvenc)
            } else if has(qsv) && probe_live(qsv) {
                Some(GpuVendor::Qsv)
            } else if has(amf) && probe_live(amf) {
                Some(GpuVendor::Amf)
            } else {
                None
            }
        };
        HwEncoders {
            h264_gpu: pick("h264_nvenc", "h264_qsv", "h264_amf"),
            h265_gpu: pick("hevc_nvenc", "hevc_qsv", "hevc_amf"),
            av1_gpu: pick("av1_nvenc", "av1_qsv", "av1_amf"),
            av1_has_svt: has("libsvtav1"),
        }
    })
}

pub fn cached_hw_decode() -> Option<&'static str> {
    *HW_DECODE.get_or_init(|| {
        let (ffmpeg, _) = cached_ffmpeg_pair()?;
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-hwaccels"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let out = cmd.output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        ["d3d11va", "dxva2"]
            .into_iter()
            .find(|&accel| text.lines().any(|l| l.trim() == accel))
    })
}

pub fn probe_media(path: &Path) -> Option<PrMediaMeta> {
    let (_, ffprobe) = cached_ffmpeg_pair()?;
    let mut cmd = Command::new(ffprobe);
    cmd.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(ffmpeg_file_arg(path))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let fmt_dur = val
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    let streams = val.get("streams")?.as_array()?;
    let mut has_video = false;
    let mut has_alpha = false;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut fps_num = 24000u32;
    let mut fps_den = 1001u32;
    let mut best_dur = fmt_dur;
    let mut audio_tracks = Vec::new();
    let mut audio_ord = 0usize;

    for st in streams {
        let kind = st.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(d) = st
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
        {
            best_dur = best_dur.max(d);
        }
        if kind == "video" && !has_video {
            let disp = st.get("disposition");
            let attached = disp
                .and_then(|d| d.get("attached_pic"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if attached != 0 {
                continue;
            }
            let mut w = st.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let mut h = st.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if w > 0 && h > 0 {
                // Detect 90/270-degree rotation so decoded FFmpeg frames match reported dimensions.
                let mut rot = st
                    .get("tags")
                    .and_then(|t| t.get("rotate"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .unwrap_or(0);
                if rot == 0
                    && let Some(sd_list) = st.get("side_data_list").and_then(|v| v.as_array())
                {
                    for sd in sd_list {
                        if let Some(r) = sd.get("rotation").and_then(|v| v.as_i64()) {
                            rot = r as i32;
                            break;
                        }
                    }
                }
                if rot.rem_euclid(180) == 90 {
                    std::mem::swap(&mut w, &mut h);
                }
                let pix_fmt = st
                    .get("pix_fmt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                has_alpha = pix_fmt.contains("yuva")
                    || pix_fmt.contains("rgba")
                    || pix_fmt.contains("bgra")
                    || pix_fmt.contains("argb")
                    || pix_fmt.contains("abgr")
                    || pix_fmt.contains("gbrap");
                has_video = true;
                width = w;
                height = h;
                let rate_str = st
                    .get("avg_frame_rate")
                    .and_then(|v| v.as_str())
                    .filter(|s| *s != "0/0")
                    .or_else(|| st.get("r_frame_rate").and_then(|v| v.as_str()))
                    .unwrap_or("24000/1001");
                if let Some((n, d)) = parse_frac(rate_str) {
                    fps_num = n;
                    fps_den = d;
                }
            }
        } else if kind == "audio" {
            let ch = st
                .get("channels")
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .clamp(1, 6) as u32;
            let sr = st
                .get("sample_rate")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(48000)
                .clamp(8000, 192000);
            let tags = st.get("tags");
            let lang = tags
                .and_then(|t| t.get("language"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title = tags
                .and_then(|t| t.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let label = match (lang.is_empty(), title.is_empty()) {
                (false, false) => format!("{} - {}", lang.to_ascii_uppercase(), title),
                (false, true) => lang.to_ascii_uppercase(),
                (true, false) => title.to_owned(),
                (true, true) => format!("Audio {}", audio_ord + 1),
            };
            // Premiere supports 1 (mono), 2 (stereo), or 6 (5.1) cleanly.
            let norm_ch = if ch == 1 {
                1
            } else if ch >= 6 {
                6
            } else {
                2
            };
            audio_tracks.push(AudioTrackMeta {
                stream_ordinal: audio_ord,
                channels: norm_ch,
                sample_rate: sr,
                label,
            });
            audio_ord += 1;
        }
    }

    if !has_video && audio_tracks.is_empty() {
        return None;
    }
    Some(PrMediaMeta {
        path: path.to_path_buf(),
        has_video,
        has_alpha,
        width,
        height,
        fps_num,
        fps_den,
        duration_secs: best_dur.max(0.1),
        audio_tracks,
    })
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

pub(crate) fn parse_frac(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once('/')?;
    let n: u32 = a.trim().parse().ok()?;
    let d: u32 = b.trim().parse().ok()?;
    if n == 0 || d == 0 {
        return None;
    }
    let g = gcd_u32(n, d);
    let (rn, rd) = (n / g, d / g);
    // Clamp absurd timebases like 90000/1
    if (rn as f64 / rd as f64) > 240.0 {
        return Some((30000, 1001));
    }
    Some((rn, rd))
}

// ── Persistent Video Decoder (L1 D3D11 VRAM -> L2 Adaptive DRAM LRU) ────────

const MAX_DRAM_FRAMES: usize = 24;

struct VideoPipe {
    child: Child,
    stdout: BufReader<ChildStdout>,
    next_frame: u32,
}

impl Drop for VideoPipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct VideoDecoderState {
    pipe: Option<VideoPipe>,
    hw_failed: bool,
    dram_cache: VecDeque<(u32, Arc<Vec<u8>>)>,
    dram_bytes: usize,
    free_pool: Vec<Vec<u8>>,
}

impl VideoDecoderState {
    fn new() -> Self {
        Self {
            pipe: None,
            hw_failed: false,
            dram_cache: VecDeque::with_capacity(MAX_DRAM_FRAMES + 1),
            dram_bytes: 0,
            free_pool: Vec::with_capacity(2),
        }
    }

    fn alloc_buf_from(free_pool: &mut Vec<Vec<u8>>, bytes: usize) -> Vec<u8> {
        if let Some(mut v) = free_pool.pop() {
            v.resize(bytes, 0);
            v
        } else {
            vec![0u8; bytes]
        }
    }

    fn clear_dram_cache(&mut self) {
        self.dram_cache.clear();
        self.dram_bytes = 0;
        self.free_pool.clear();
    }

    fn cache_frame_after_decode(
        &mut self,
        file_id: u64,
        w: usize,
        h: usize,
        frame: u32,
        buf: Arc<Vec<u8>>,
    ) {
        // L1 GPU VRAM (discrete GPUs): keep decoded frames on GPU VRAM with 0 MB persistent DRAM.
        if vram_cache::put_frame((file_id, i64::from(frame), w, h), w, h, &buf) {
            if !self.dram_cache.is_empty() {
                self.dram_cache.clear();
                self.dram_bytes = 0;
            }
            return;
        }
        // L2 Adaptive DRAM fallback (integrated GPUs or high VRAM pressure): byte-budgeted LRU.
        let (dram_cap, _) = vram_cache::budgets();
        let fbytes = buf.len();
        if let Some(pos) = self.dram_cache.iter().position(|(f, _)| *f == frame)
            && let Some((_, old)) = self.dram_cache.remove(pos)
        {
            self.dram_bytes = self.dram_bytes.saturating_sub(old.len());
        }
        while self.dram_cache.len() >= MAX_DRAM_FRAMES
            || (self.dram_bytes.saturating_add(fbytes) > dram_cap && !self.dram_cache.is_empty())
        {
            if let Some((_, old)) = self.dram_cache.pop_front() {
                self.dram_bytes = self.dram_bytes.saturating_sub(old.len());
                if let Ok(v) = Arc::try_unwrap(old)
                    && self.free_pool.len() < 2
                {
                    self.free_pool.push(v);
                }
            }
        }
        self.dram_bytes = self.dram_bytes.saturating_add(fbytes);
        self.dram_cache.push_back((frame, buf));
    }

    fn spawn_pipe(
        &mut self,
        meta: &PrMediaMeta,
        start_frame: u32,
        use_hw: bool,
    ) -> Option<VideoPipe> {
        let (ffmpeg, _) = cached_ffmpeg_pair()?;
        // Seek half a frame early so 1ms MKV PTS truncation never skips `start_frame` by +1 frame.
        let seek_secs = if start_frame > 0 {
            ((f64::from(start_frame) - 0.5) / meta.fps()).max(0.0)
        } else {
            0.0
        };
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        // Never use GPU hwaccel on alpha-channel video (several GPU decoders drop the alpha plane).
        if use_hw
            && !meta.has_alpha
            && let Some(accel) = cached_hw_decode()
        {
            cmd.args(["-hwaccel", accel]);
        }
        if seek_secs > 0.0005 {
            cmd.args(["-ss", &format!("{seek_secs:.6}")]);
        }
        let dec_threads = vram_cache::recommended_decode_threads().to_string();
        cmd.arg("-i")
            .arg(ffmpeg_file_arg(&meta.path))
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
                "-threads",
                &dec_threads,
                "-pix_fmt",
                "bgra",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().ok()?;
        let stdout = BufReader::with_capacity(512 * 1024, child.stdout.take()?);
        Some(VideoPipe {
            child,
            stdout,
            next_frame: start_frame,
        })
    }

    fn decode_frame(
        &mut self,
        file_id: u64,
        meta: &PrMediaMeta,
        target_frame: u32,
    ) -> Option<Arc<Vec<u8>>> {
        let clamped = target_frame.min(meta.total_video_frames().saturating_sub(1));
        if let Some(pos) = self.dram_cache.iter().position(|(f, _)| *f == clamped)
            && let Some(entry) = self.dram_cache.remove(pos)
        {
            let hit = Arc::clone(&entry.1);
            self.dram_cache.push_back(entry);
            return Some(hit);
        }

        let w = meta.width as usize;
        let h = meta.height as usize;
        let frame_bytes = w.checked_mul(h)?.checked_mul(4)?;

        let need_respawn = match &self.pipe {
            Some(p) => clamped < p.next_frame || clamped.saturating_sub(p.next_frame) > 12,
            None => true,
        };
        if need_respawn {
            self.pipe = None;
            let try_hw = !self.hw_failed && !meta.has_alpha;
            self.pipe = self.spawn_pipe(meta, clamped, try_hw);
        }

        for attempt in 0..2 {
            let mut ok = true;
            let mut found: Option<Arc<Vec<u8>>> = None;
            loop {
                let next_f = match self.pipe.as_ref() {
                    Some(p) if p.next_frame <= clamped => p.next_frame,
                    _ => break,
                };
                let mut buf = Self::alloc_buf_from(&mut self.free_pool, frame_bytes);
                let read_ok = self
                    .pipe
                    .as_mut()
                    .is_some_and(|p| p.stdout.read_exact(&mut buf).is_ok());
                if !read_ok {
                    if self.free_pool.len() < 2 {
                        self.free_pool.push(buf);
                    }
                    ok = false;
                    break;
                }
                if let Some(p) = self.pipe.as_mut() {
                    p.next_frame = next_f + 1;
                }
                let arc = Arc::new(buf);
                self.cache_frame_after_decode(file_id, w, h, next_f, Arc::clone(&arc));
                if next_f == clamped {
                    found = Some(arc);
                    break;
                }
            }
            if let Some(arc) = found {
                return Some(arc);
            }
            if !ok {
                self.pipe = None;
                if attempt == 0 && !self.hw_failed && !meta.has_alpha {
                    self.hw_failed = true;
                    self.pipe = self.spawn_pipe(meta, clamped, false);
                    continue;
                }
                break;
            }
        }
        None
    }
}

// ── Persistent Per-Track Audio Decoder (32-bit float interleaved -> planar) ─

struct AudioPipe {
    child: Child,
    stdout: BufReader<ChildStdout>,
    cursor_sample: i64,
    ring: VecDeque<f32>,
    byte_rem: [u8; 4],
    byte_rem_len: usize,
}

impl Drop for AudioPipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Decodes arbitrary-length chunks of little-endian `f32` bytes into `ring`,
/// preserving 1..3 byte remainders across pipe reads so floats never misalign.
pub(crate) fn push_f32_le_bytes(
    bytes: &[u8],
    byte_rem: &mut [u8; 4],
    byte_rem_len: &mut usize,
    ring: &mut VecDeque<f32>,
) {
    let mut slice = bytes;
    if *byte_rem_len > 0 {
        let need = 4 - *byte_rem_len;
        let take = need.min(slice.len());
        byte_rem[*byte_rem_len..*byte_rem_len + take].copy_from_slice(&slice[..take]);
        *byte_rem_len += take;
        slice = &slice[take..];
        if *byte_rem_len == 4 {
            ring.push_back(f32::from_le_bytes(*byte_rem));
            *byte_rem_len = 0;
        }
    }
    let (chunks, rem) = slice.as_chunks::<4>();
    for &c in chunks {
        ring.push_back(f32::from_le_bytes(c));
    }
    if !rem.is_empty() {
        byte_rem[..rem.len()].copy_from_slice(rem);
        *byte_rem_len = rem.len();
    }
}

/// Deinterleaves `num_samples` sample-frames of `ch_count` channels from `ring` into
/// `out_channels`, skipping `skip_samples` first and zero-padding any shortfall on EOF.
/// Returns the total sample-frames consumed (skipped + written).
pub(crate) fn drain_planar_samples(
    ring: &mut VecDeque<f32>,
    ch_count: usize,
    skip_samples: usize,
    num_samples: usize,
    out_channels: &mut [&mut [f32]],
) -> usize {
    if ch_count == 0 {
        for ch in out_channels.iter_mut() {
            let n = num_samples.min(ch.len());
            ch[..n].fill(0.0);
        }
        return 0;
    }
    let skip_floats = (skip_samples.saturating_mul(ch_count)).min(ring.len());
    let actual_skip_samples = skip_floats / ch_count;
    ring.drain(..actual_skip_samples * ch_count);

    let avail_samples = (ring.len() / ch_count).min(num_samples);
    for s in 0..avail_samples {
        for c in 0..ch_count {
            let sample = ring.pop_front().unwrap_or(0.0);
            if let Some(dst) = out_channels.get_mut(c)
                && s < dst.len()
            {
                dst[s] = sample;
            }
        }
    }
    if avail_samples < num_samples {
        for ch in out_channels.iter_mut() {
            let end = num_samples.min(ch.len());
            if avail_samples < end {
                ch[avail_samples..end].fill(0.0);
            }
        }
    }
    actual_skip_samples + avail_samples
}

struct AudioDecoderState {
    pipes: HashMap<usize, AudioPipe>,
    last_pos: HashMap<usize, i64>,
}

impl AudioDecoderState {
    fn new() -> Self {
        Self {
            pipes: HashMap::new(),
            last_pos: HashMap::new(),
        }
    }

    fn spawn_audio_pipe(
        meta: &PrMediaMeta,
        track: &AudioTrackMeta,
        start_sample: i64,
    ) -> Option<AudioPipe> {
        let (ffmpeg, _) = cached_ffmpeg_pair()?;
        let seek_secs = (start_sample.max(0) as f64 / track.sample_rate as f64).max(0.0);
        let mut cmd = Command::new(ffmpeg);
        // Always pass `-ss` paired with `aresample=async=1:first_pts=0` so non-zero MKV/Opus
        // leading audio offsets stay sample-exact from t=0 and after timeline seeks.
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "1",
            "-ss",
            &format!("{seek_secs:.6}"),
        ]);
        cmd.arg("-i")
            .arg(ffmpeg_file_arg(&meta.path))
            .args([
                "-map",
                &format!("0:a:{}", track.stream_ordinal),
                "-vn",
                "-sn",
                "-dn",
                "-af",
                "aresample=async=1:first_pts=0",
                "-ac",
                &track.channels.to_string(),
                "-ar",
                &track.sample_rate.to_string(),
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().ok()?;
        let stdout = BufReader::with_capacity(64 * 1024, child.stdout.take()?);
        Some(AudioPipe {
            child,
            stdout,
            cursor_sample: start_sample.max(0),
            ring: VecDeque::with_capacity(track.channels as usize * 8192),
            byte_rem: [0u8; 4],
            byte_rem_len: 0,
        })
    }

    fn read_planar(
        &mut self,
        meta: &PrMediaMeta,
        track_idx: usize,
        req_pos: i64,
        num_samples: usize,
        out_channels: &mut [&mut [f32]],
    ) {
        let Some(track) = meta.audio_tracks.get(track_idx) else {
            for ch in out_channels.iter_mut() {
                ch.fill(0.0);
            }
            return;
        };
        let ch_count = track.channels as usize;
        let start_sample = if req_pos < 0 {
            *self.last_pos.get(&track_idx).unwrap_or(&0)
        } else {
            req_pos
        };
        self.last_pos
            .insert(track_idx, start_sample + num_samples as i64);

        let need_respawn = match self.pipes.get(&track_idx) {
            Some(p) => {
                start_sample < p.cursor_sample
                    || (start_sample - p.cursor_sample) > (track.sample_rate as i64 * 2)
            }
            None => true,
        };
        if need_respawn {
            self.pipes.remove(&track_idx);
            if let Some(p) = Self::spawn_audio_pipe(meta, track, start_sample) {
                self.pipes.insert(track_idx, p);
            }
        }

        let Some(pipe) = self.pipes.get_mut(&track_idx) else {
            for ch in out_channels.iter_mut() {
                ch.fill(0.0);
            }
            return;
        };

        let skip_samples = (start_sample - pipe.cursor_sample).max(0) as usize;
        let total_needed = (skip_samples + num_samples) * ch_count;
        let mut raw = [0u8; 32768];
        while pipe.ring.len() < total_needed {
            match pipe.stdout.read(&mut raw) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    push_f32_le_bytes(
                        &raw[..n],
                        &mut pipe.byte_rem,
                        &mut pipe.byte_rem_len,
                        &mut pipe.ring,
                    );
                }
            }
        }

        let consumed = drain_planar_samples(
            &mut pipe.ring,
            ch_count,
            skip_samples,
            num_samples,
            out_channels,
        );
        pipe.cursor_sample += consumed as i64;
    }

    fn reset_position(&mut self, track_idx: usize, pos: i64) {
        self.last_pos.insert(track_idx, pos.max(0));
    }
}

// ── Unified Shared Media Handle ─────────────────────────────────────────────

pub struct SharedPrMedia {
    pub file_id: u64,
    pub meta: PrMediaMeta,
    video: Mutex<VideoDecoderState>,
    audio: Mutex<AudioDecoderState>,
}

impl Drop for SharedPrMedia {
    fn drop(&mut self) {
        vram_cache::evict_file(self.file_id);
    }
}

impl SharedPrMedia {
    #[cfg(test)]
    pub(crate) fn from_meta_for_test(meta: PrMediaMeta) -> Arc<Self> {
        Arc::new(Self {
            file_id: NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed),
            meta,
            video: Mutex::new(VideoDecoderState::new()),
            audio: Mutex::new(AudioDecoderState::new()),
        })
    }

    /// Decodes `frame_idx` directly into a Premiere Pro `BGRA_4444_8u` PPix buffer.
    /// On discrete GPUs, cache hits copy straight from L1 D3D11 VRAM into the PPix
    /// (single copy, zero intermediate DRAM allocation).
    ///
    /// # Safety
    /// `dst_base` must be valid for writes across `0..meta.height` rows stepped by `rowbytes`.
    pub unsafe fn decode_video_frame_to_ppix(
        &self,
        frame_idx: u32,
        dst_base: *mut u8,
        rowbytes: i32,
    ) -> bool {
        let clamped = frame_idx.min(self.meta.total_video_frames().saturating_sub(1));
        let w = self.meta.width as usize;
        let h = self.meta.height as usize;
        // Fast path: L1 GPU VRAM hit -> direct single-copy into Premiere's PPix!
        if unsafe {
            vram_cache::copy_frame_to_ppix(
                (self.file_id, i64::from(clamped), w, h),
                dst_base,
                rowbytes,
                w,
                h,
            )
        } {
            return true;
        }
        let mut g = self.video.lock().unwrap_or_else(|e| e.into_inner());
        let Some(bgra) = g.decode_frame(self.file_id, &self.meta, clamped) else {
            return false;
        };
        unsafe { copy_bgra_top_down_to_ppix(&bgra, dst_base, w, h, rowbytes) }
    }

    pub fn read_audio_planar(
        &self,
        track_idx: usize,
        position: i64,
        num_samples: usize,
        out_channels: &mut [&mut [f32]],
    ) {
        let mut g = self.audio.lock().unwrap_or_else(|e| e.into_inner());
        g.read_planar(&self.meta, track_idx, position, num_samples, out_channels);
    }

    pub fn reset_audio_position(&self, track_idx: usize, position: i64) {
        let mut g = self.audio.lock().unwrap_or_else(|e| e.into_inner());
        g.reset_position(track_idx, position);
    }

    pub fn quiet_decoders(&self) {
        if let Ok(mut v) = self.video.lock() {
            v.pipe = None;
            v.clear_dram_cache();
        }
        if let Ok(mut a) = self.audio.lock() {
            a.pipes.clear();
        }
        vram_cache::evict_file(self.file_id);
    }

    /// Stops decode pipes for one Premiere `inStreamIdx` without tearing down other streams on the same file.
    pub fn quiet_importer_stream(&self, stream_idx: usize) {
        if stream_idx == 0
            && self.meta.has_video
            && let Ok(mut v) = self.video.lock()
        {
            v.pipe = None;
        }
        if self.meta.audio_tracks.get(stream_idx).is_some()
            && let Ok(mut a) = self.audio.lock()
        {
            a.pipes.remove(&stream_idx);
            a.last_pos.remove(&stream_idx);
        }
    }
}

static MEDIA_REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<SharedPrMedia>>>> = OnceLock::new();

pub fn open_shared_media(path: &Path) -> Option<Arc<SharedPrMedia>> {
    let key = PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
    let reg = MEDIA_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut g = reg.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, w| w.strong_count() > 0);
        if let Some(existing) = g.get(&key).and_then(Weak::upgrade) {
            return Some(existing);
        }
    }
    let meta = probe_media(path)?;
    let shared = Arc::new(SharedPrMedia {
        file_id: NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed),
        meta,
        video: Mutex::new(VideoDecoderState::new()),
        audio: Mutex::new(AudioDecoderState::new()),
    });
    let mut g = reg.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, w| w.strong_count() > 0);
    if let Some(existing) = g.get(&key).and_then(Weak::upgrade) {
        return Some(existing);
    }
    g.insert(key, Arc::downgrade(&shared));
    Some(shared)
}

/// Trims importer DRAM & L1 VRAM caches (called before starting an export so NVENC/Mercury
/// gets maximum headroom).
pub fn trim_all_idle_caches() {
    if let Some(reg) = MEDIA_REGISTRY.get() {
        let mut g = reg.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, w| w.strong_count() > 0);
        for w in g.values() {
            if let Some(m) = w.upgrade()
                && let Ok(mut v) = m.video.lock()
            {
                v.clear_dram_cache();
            }
        }
    }
    vram_cache::trim_idle();
}

pub fn shutdown_all_media() {
    if let Some(reg) = MEDIA_REGISTRY.get() {
        let mut g = reg.lock().unwrap_or_else(|e| e.into_inner());
        for w in g.values() {
            if let Some(m) = w.upgrade() {
                m.quiet_decoders();
            }
        }
        g.clear();
    }
    vram_cache::shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_frac_handles_ntsc_pal_reduced_and_invalid() {
        assert_eq!(parse_frac("24000/1001"), Some((24000, 1001)));
        assert_eq!(parse_frac("30000/1001"), Some((30000, 1001)));
        assert_eq!(parse_frac("60000/1001"), Some((60000, 1001)));
        assert_eq!(parse_frac("24000/1000"), Some((24, 1)));
        assert_eq!(parse_frac("60/1"), Some((60, 1)));
        assert_eq!(parse_frac(" 25 / 1 "), Some((25, 1)));
        // Absurd timebase > 240 fps clamps to 29.97
        assert_eq!(parse_frac("90000/1"), Some((30000, 1001)));
        assert_eq!(parse_frac("0/0"), None);
        assert_eq!(parse_frac("30/0"), None);
        assert_eq!(parse_frac("0/1001"), None);
        assert_eq!(parse_frac("not-a-frac"), None);
    }

    #[test]
    fn vid_duration_ticks_matches_premiere_vidscale_contract() {
        let meta = PrMediaMeta {
            path: PathBuf::from("test.mkv"),
            has_video: true,
            has_alpha: false,
            width: 1920,
            height: 1080,
            fps_num: 24000,
            fps_den: 1001,
            duration_secs: 10.0,
            audio_tracks: vec![],
        };
        let frames = meta.total_video_frames();
        assert_eq!(frames, 240);
        // Premiere duration = vidDuration / vidScale = (240 * 1001) / 24000 ~= 10.01s
        assert_eq!(meta.vid_duration_ticks(), 240 * 1001);
        let computed_secs = meta.vid_duration_ticks() as f64 / meta.fps_num as f64;
        assert!((computed_secs - 10.01).abs() < 0.001);
    }

    #[test]
    fn push_f32_le_bytes_handles_unaligned_pipe_chunks() {
        let expected: Vec<f32> = vec![0.25, -0.5, 0.75, -1.0, 0.125, 0.5];
        let mut raw = Vec::new();
        for &v in &expected {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let mut ring = VecDeque::new();
        let mut rem = [0u8; 4];
        let mut rem_len = 0usize;
        // Feed ugly chunk sizes: 1, 2, 3, 5, 1, rest
        let splits = [1usize, 2, 3, 5, 1, raw.len() - 12];
        let mut off = 0;
        for len in splits {
            push_f32_le_bytes(&raw[off..off + len], &mut rem, &mut rem_len, &mut ring);
            off += len;
        }
        assert_eq!(rem_len, 0);
        let got: Vec<f32> = ring.into_iter().collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn planar_audio_deinterleaving_stereo_and_51_with_skip_and_eof_padding() {
        // Stereo: 4 sample frames interleaved [L0, R0, L1, R1, L2, R2, L3, R3]
        let mut ring: VecDeque<f32> = VecDeque::from(vec![
            0.1, -0.1, // sample 0 (will skip)
            0.2, -0.2, // sample 1
            0.3, -0.3, // sample 2
            0.4, -0.4, // sample 3
        ]);
        let mut left = [9.0f32; 5];
        let mut right = [9.0f32; 5];
        let mut slices: [&mut [f32]; 2] = [&mut left, &mut right];
        let consumed = drain_planar_samples(&mut ring, 2, 1, 5, &mut slices);
        assert_eq!(consumed, 4); // 1 skipped + 3 available
        assert_eq!(left, [0.2, 0.3, 0.4, 0.0, 0.0]);
        assert_eq!(right, [-0.2, -0.3, -0.4, 0.0, 0.0]);

        // 5.1 surround: 2 sample frames across 6 channels
        let mut ring51: VecDeque<f32> = VecDeque::from(vec![
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, // frame 0
            -1.0, -2.0, -3.0, -4.0, -5.0, -6.0, // frame 1
        ]);
        let mut chs = [[0.0f32; 2]; 6];
        let mut refs: Vec<&mut [f32]> = chs.iter_mut().map(|c| &mut c[..]).collect();
        let consumed51 = drain_planar_samples(&mut ring51, 6, 0, 2, &mut refs);
        assert_eq!(consumed51, 2);
        assert_eq!(chs[0], [1.0, -1.0]);
        assert_eq!(chs[1], [2.0, -2.0]);
        assert_eq!(chs[2], [3.0, -3.0]);
        assert_eq!(chs[3], [4.0, -4.0]);
        assert_eq!(chs[4], [5.0, -5.0]);
        assert_eq!(chs[5], [6.0, -6.0]);
    }

    #[test]
    fn quiet_importer_stream_zero_clears_video_and_audio_zero_without_touching_track_one() {
        let meta = PrMediaMeta {
            path: PathBuf::from("multi.mkv"),
            has_video: true,
            has_alpha: false,
            width: 1920,
            height: 1080,
            fps_num: 24000,
            fps_den: 1001,
            duration_secs: 10.0,
            audio_tracks: vec![
                AudioTrackMeta {
                    stream_ordinal: 0,
                    channels: 2,
                    sample_rate: 48_000,
                    label: "Track 1".into(),
                },
                AudioTrackMeta {
                    stream_ordinal: 1,
                    channels: 2,
                    sample_rate: 48_000,
                    label: "Track 2".into(),
                },
            ],
        };
        let media = SharedPrMedia {
            file_id: NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed),
            meta,
            video: Mutex::new(VideoDecoderState::new()),
            audio: Mutex::new(AudioDecoderState::new()),
        };
        {
            let mut a = media.audio.lock().unwrap();
            a.last_pos.insert(0, 1024);
            a.last_pos.insert(1, 2048);
        }
        media.quiet_importer_stream(0);
        assert!(media.video.lock().unwrap().pipe.is_none());
        let a = media.audio.lock().unwrap();
        assert!(!a.last_pos.contains_key(&0));
        assert_eq!(a.last_pos.get(&1), Some(&2048));
    }
}
