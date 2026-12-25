//! In-process audio resampling (`swresample-7`) feeding Ars's existing WASAPI `AudioOut`.
//! Zero OS pipes, zero `ffmpeg.exe` child processes.
use super::ffi::{self, AVChannelLayout, AvFrame, FfmpegApi, SwrCtx};
use crate::media::audio_out::{AudioOut, FRAME_BYTES, Loudness, Position, RATE};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Most decoded PCM buffered between the decoder thread and `AudioOut`'s reader thread (0.5 s).
const MAX_PCM_BYTES: usize = (RATE as usize / 2) * FRAME_BYTES;

#[derive(Default)]
struct QueueState {
    bytes: VecDeque<u8>,
    ended: bool,
    closed: bool,
}

/// Bounded in-memory ring acting as `Read` for `AudioOut::open`.
#[derive(Clone)]
pub struct PcmQueue {
    inner: Arc<(Mutex<QueueState>, Condvar)>,
}

impl PcmQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(QueueState::default()), Condvar::new())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.inner.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn len(&self) -> usize {
        self.lock().bytes.len()
    }

    /// Appends decoded `s16le` stereo 48 kHz PCM bytes. Drops excess only if closed.
    pub fn push(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut st = self.lock();
        if st.closed {
            return;
        }
        st.bytes.extend(data);
        self.inner.1.notify_all();
    }

    pub fn finish(&self) {
        let mut st = self.lock();
        st.ended = true;
        self.inner.1.notify_all();
    }

    pub fn close(&self) {
        let mut st = self.lock();
        st.closed = true;
        st.ended = true;
        st.bytes.clear();
        self.inner.1.notify_all();
    }
}

impl Read for PcmQueue {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut st = self.lock();
        while st.bytes.is_empty() && !st.ended && !st.closed {
            st = self
                .inner
                .1
                .wait(st)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if st.closed || (st.bytes.is_empty() && st.ended) {
            return Ok(0);
        }
        let count = buf.len().min(st.bytes.len());
        let (a, b) = st.bytes.as_slices();
        let from_a = count.min(a.len());
        buf[..from_a].copy_from_slice(&a[..from_a]);
        if from_a < count {
            buf[from_a..count].copy_from_slice(&b[..count - from_a]);
        }
        st.bytes.drain(..count);
        Ok(count)
    }
}

/// Its sample rate and channels. A frame that does not say so is like the decoder says.
fn shape(frame: &AvFrame, codec_ctx: *mut std::ffi::c_void) -> (i32, AVChannelLayout) {
    let rate = match frame.sample_rate() {
        rate if rate > 0 => rate,
        _ => unsafe { ffi::cc_sample_rate(codec_ctx) },
    };
    let layout = match frame.ch_layout() {
        layout if layout.nb_channels > 0 => layout,
        _ => unsafe { ffi::cc_ch_layout(codec_ctx) },
    };
    (rate, layout)
}

/// Converts decoded FFmpeg audio frames into 48 kHz stereo `s16le`.
pub struct Resampler {
    swr: SwrCtx,
    in_rate: i32,
    in_fmt: i32,
    in_channels: i32,
    scratch: Vec<u8>,
}

impl Resampler {
    pub fn new(api: &FfmpegApi, frame: &AvFrame, codec_ctx: *mut std::ffi::c_void) -> Option<Self> {
        let in_fmt = frame.format();
        let (in_rate, in_layout) = shape(frame, codec_ctx);
        if in_rate <= 0 || in_layout.nb_channels <= 0 {
            return None;
        }
        let out_layout = AVChannelLayout::stereo();
        let mut swr_raw: *mut std::ffi::c_void = null_mut();
        let ret = unsafe {
            (api.swr_alloc_set_opts2)(
                &mut swr_raw,
                &out_layout,
                ffi::AV_SAMPLE_FMT_S16,
                RATE as i32,
                &in_layout,
                in_fmt,
                in_rate,
                0,
                null_mut(),
            )
        };
        if ret < 0 || swr_raw.is_null() {
            return None;
        }
        let swr = SwrCtx(swr_raw);
        if unsafe { (api.swr_init)(swr.0) } < 0 {
            return None;
        }
        Some(Self {
            swr,
            in_rate,
            in_fmt,
            in_channels: in_layout.nb_channels,
            scratch: Vec::new(),
        })
    }

    pub fn matches(&self, frame: &AvFrame, codec_ctx: *mut std::ffi::c_void) -> bool {
        let (rate, layout) = shape(frame, codec_ctx);
        self.in_rate == rate
            && self.in_fmt == frame.format()
            && self.in_channels == layout.nb_channels
    }

    pub fn convert(&mut self, api: &FfmpegApi, frame: &AvFrame) -> Option<&[u8]> {
        let in_samples = frame.nb_samples();
        if in_samples <= 0 {
            return None;
        }
        let delay =
            unsafe { (api.swr_get_delay)(self.swr.0, i64::from(self.in_rate)) }.max(0) as u64;
        let out_cap = ((delay + in_samples as u64) * u64::from(RATE))
            .div_ceil(self.in_rate as u64)
            .max(1) as usize
            + 64;
        self.scratch.resize(out_cap * FRAME_BYTES, 0);
        let mut out_ptr = self.scratch.as_mut_ptr();
        let produced = unsafe {
            (api.swr_convert)(
                self.swr.0,
                &mut out_ptr,
                out_cap as i32,
                frame.planes(),
                in_samples,
            )
        };
        if produced <= 0 {
            return None;
        }
        Some(&self.scratch[..(produced as usize) * FRAME_BYTES])
    }
}

/// The sound device, and the sound that waits for it.
pub struct NativeAudio {
    pub out: AudioOut,
    queue: PcmQueue,
    /// Where in the file the sound begins.
    pub base: f64,
    started: AtomicBool,
}

impl NativeAudio {
    pub fn open(base: f64, loudness: Arc<Loudness>) -> Self {
        let queue = PcmQueue::new();
        Self {
            out: AudioOut::open(Box::new(queue.clone()), loudness),
            queue,
            base,
            started: AtomicBool::new(false),
        }
    }

    pub fn start_once(&self) {
        if !self.started.swap(true, Ordering::AcqRel) {
            self.out.start();
        }
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn is_silent(&self) -> bool {
        matches!(self.out.position(), Position::Stopped { .. })
    }
}

impl Drop for NativeAudio {
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// A gap or an overlap below this is only a rough time stamp, not something to correct.
const ROUGH: f64 = 0.1;
/// How much silence goes out at once, in seconds.
const SILENCE: f64 = 0.25;

/// Hands sound to the device at the time it belongs to: a gap in the file stays a gap.
pub struct Feed {
    /// Keeps the device open.
    _audio: Arc<NativeAudio>,
    queue: PcmQueue,
    base: f64,
    /// Samples handed over so far.
    count: u64,
    /// Sound that comes after a long gap.
    waiting: Option<(f64, Vec<u8>)>,
}

impl Feed {
    pub fn new(audio: Arc<NativeAudio>) -> Self {
        Self {
            queue: audio.queue.clone(),
            base: audio.base,
            _audio: audio,
            count: 0,
            waiting: None,
        }
    }

    pub fn is_full(&self) -> bool {
        self.queue.len() >= MAX_PCM_BYTES
    }

    /// Where in the file the sound that was handed over ends.
    pub fn end(&self) -> f64 {
        self.base + self.count as f64 / f64::from(RATE)
    }

    fn push(&mut self, pcm: &[u8]) {
        self.count += (pcm.len() / FRAME_BYTES) as u64;
        self.queue.push(pcm);
    }

    /// Adds sound that belongs to `at` seconds into the file, or right behind the last one.
    pub fn add(&mut self, at: Option<f64>, pcm: &[u8]) {
        let gap = at.map_or(0.0, |at| at - self.end());
        let bytes = (gap.abs() * f64::from(RATE)).round() as usize * FRAME_BYTES;
        if self.count > 0 && gap.abs() < ROUGH {
            self.push(pcm);
        } else if gap > SILENCE {
            self.waiting = at.map(|at| (at, pcm.to_vec()));
        } else if gap > 0.0 {
            self.push(&vec![0; bytes]);
            self.push(pcm);
        } else {
            self.push(pcm.get(bytes..).unwrap_or_default());
        }
    }

    pub fn add_silence(&mut self) {
        self.push(&vec![0; (SILENCE * f64::from(RATE)) as usize * FRAME_BYTES]);
    }

    /// Adds a piece of a long gap, or what comes after it. Returns false when there is none.
    pub fn close_gap(&mut self) -> bool {
        let Some((at, pcm)) = self.waiting.take() else {
            return false;
        };
        if at - self.end() > SILENCE {
            self.add_silence();
            self.waiting = Some((at, pcm));
        } else {
            self.add(Some(at), &pcm);
        }
        true
    }

    pub fn finish(&self) {
        self.queue.finish();
    }
}
