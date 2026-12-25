//! Sound on Linux: PulseAudio (or PipeWire, which speaks the same language), else ALSA.
//!
//! The libraries are looked up while running, so Ars also starts where neither is installed.
use super::RATE;
use super::feed::Sample;
use super::sink::{Device, Trouble};
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How much sound the device holds. More would make changes of the volume late, less would
/// stutter when the computer is busy.
const BUFFER: Duration = Duration::from_millis(60);
/// Given to PulseAudio at once: 10 ms.
const PIECE: usize = RATE as usize / 100;
const FRAME: usize = size_of::<Sample>();

pub enum Stream {
    Pulse(PulseStream),
    Alsa(AlsaStream),
}

impl Stream {
    pub fn open() -> Result<Self, Trouble> {
        static PULSE: OnceLock<Option<Pulse>> = OnceLock::new();
        static ALSA: OnceLock<Option<Alsa>> = OnceLock::new();
        if let Some(pulse) = PULSE.get_or_init(Pulse::load)
            && let Some(stream) = PulseStream::open(pulse)
        {
            return Ok(Self::Pulse(stream));
        }
        let alsa = ALSA.get_or_init(Alsa::load).as_ref();
        AlsaStream::open(alsa.ok_or(Trouble::NoDevice)?).map(Self::Alsa)
    }
}

impl Device for Stream {
    fn room(&mut self) -> Result<usize, Trouble> {
        match self {
            // Writing waits until there is room.
            Self::Pulse(_) => Ok(PIECE),
            Self::Alsa(stream) => stream.room(),
        }
    }

    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble> {
        match self {
            Self::Pulse(stream) => stream.write(sound),
            Self::Alsa(stream) => stream.write(sound),
        }
    }

    fn start(&mut self) -> Result<(), Trouble> {
        match self {
            // Starts by itself after a bit of sound.
            Self::Pulse(_) => Ok(()),
            Self::Alsa(stream) => stream.start(),
        }
    }

    fn heard(&mut self) -> Result<(u64, Instant), Trouble> {
        let frames = match self {
            Self::Pulse(stream) => stream.heard()?,
            Self::Alsa(stream) => stream.heard()?,
        };
        Ok((frames, Instant::now()))
    }

    fn flush(&mut self) -> Result<(), Trouble> {
        match self {
            Self::Pulse(stream) => stream.flush(),
            Self::Alsa(stream) => stream.flush(),
        }
    }

    /// The sound server moves the stream by itself.
    fn is_outdated(&mut self) -> bool {
        false
    }
}

/// A library that stays loaded until Ars ends.
struct Library(NonNull<c_void>);

impl Library {
    fn load(name: &CStr) -> Option<Self> {
        // SAFETY: a valid string. The system searches its own folders for it.
        NonNull::new(unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
            .map(Self)
    }

    /// # Safety
    /// `F` must be the type of the C function `name`.
    unsafe fn function<F: Copy>(&self, name: &CStr) -> Option<F> {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        // SAFETY: the library is loaded. An address and a function pointer have the same size,
        // and null is sorted out before it becomes one.
        unsafe {
            let address = libc::dlsym(self.0.as_ptr(), name.as_ptr());
            (!address.is_null()).then(|| std::mem::transmute_copy(&address))
        }
    }
}

const PA_STREAM_PLAYBACK: c_int = 1;
const PA_SAMPLE_FLOAT32LE: c_int = 5;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

/// In bytes. `u32::MAX` leaves the choice to the server.
#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

struct Pulse {
    new: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const PaSampleSpec,
        *const c_void,
        *const PaBufferAttr,
        *mut c_int,
    ) -> *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int,
    /// In microseconds.
    get_latency: unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64,
    flush: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
}

impl Pulse {
    fn load() -> Option<Self> {
        let library = Library::load(c"libpulse-simple.so.0")?;
        // SAFETY: the types are the ones of `pulse/simple.h`.
        unsafe {
            Some(Self {
                new: library.function(c"pa_simple_new")?,
                write: library.function(c"pa_simple_write")?,
                get_latency: library.function(c"pa_simple_get_latency")?,
                flush: library.function(c"pa_simple_flush")?,
                free: library.function(c"pa_simple_free")?,
            })
        }
    }
}

pub struct PulseStream {
    pulse: &'static Pulse,
    stream: NonNull<c_void>,
    written: u64,
}

impl PulseStream {
    /// `None` when no sound server answers.
    fn open(pulse: &'static Pulse) -> Option<Self> {
        let spec = PaSampleSpec {
            format: PA_SAMPLE_FLOAT32LE,
            rate: RATE,
            channels: 2,
        };
        let buffer = BUFFER.as_millis() as u32 * RATE / 1000 * FRAME as u32;
        let attributes = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: buffer,
            prebuf: buffer / 3,
            minreq: (PIECE * FRAME) as u32,
            fragsize: u32::MAX,
        };
        let mut error = 0;
        // SAFETY: all pointers are valid during the call, and null where the default is wanted.
        let stream = NonNull::new(unsafe {
            (pulse.new)(
                null(),
                c"Ars".as_ptr(),
                PA_STREAM_PLAYBACK,
                null(),
                c"Video".as_ptr(),
                &spec,
                null(),
                &attributes,
                &mut error,
            )
        })?;
        Some(Self {
            pulse,
            stream,
            written: 0,
        })
    }

    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble> {
        let mut error = 0;
        // SAFETY: the stream is open and the length is the one of `sound`.
        let result = unsafe {
            (self.pulse.write)(
                self.stream.as_ptr(),
                sound.as_ptr().cast(),
                size_of_val(sound),
                &mut error,
            )
        };
        self.written += sound.len() as u64;
        if result < 0 {
            Err(Trouble::Failed)
        } else {
            Ok(())
        }
    }

    fn heard(&mut self) -> Result<u64, Trouble> {
        let mut error = 0;
        // SAFETY: the stream is open.
        let latency = unsafe { (self.pulse.get_latency)(self.stream.as_ptr(), &mut error) };
        if latency == u64::MAX {
            return Err(Trouble::Failed);
        }
        let waiting = latency.saturating_mul(u64::from(RATE)) / 1_000_000;
        Ok(self.written.saturating_sub(waiting))
    }

    fn flush(&mut self) -> Result<(), Trouble> {
        let mut error = 0;
        self.written = 0;
        // SAFETY: the stream is open.
        let result = unsafe { (self.pulse.flush)(self.stream.as_ptr(), &mut error) };
        if result < 0 {
            Err(Trouble::Failed)
        } else {
            Ok(())
        }
    }
}

impl Drop for PulseStream {
    fn drop(&mut self) {
        // SAFETY: the stream is open and not used after this.
        unsafe { (self.pulse.free)(self.stream.as_ptr()) }
    }
}

const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_NONBLOCK: c_int = 1;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
const SND_PCM_STATE_PREPARED: c_int = 2;
/// How long to wait for a device that does not ask for sound.
const WAIT_MS: c_int = 50;

struct Alsa {
    open: unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int,
    set_params:
        unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    wait: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    avail_update: unsafe extern "C" fn(*mut c_void) -> c_long,
    writei: unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> c_long,
    delay: unsafe extern "C" fn(*mut c_void, *mut c_long) -> c_int,
    recover: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    state: unsafe extern "C" fn(*mut c_void) -> c_int,
    start: unsafe extern "C" fn(*mut c_void) -> c_int,
    drop: unsafe extern "C" fn(*mut c_void) -> c_int,
    prepare: unsafe extern "C" fn(*mut c_void) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
}

impl Alsa {
    fn load() -> Option<Self> {
        let library = Library::load(c"libasound.so.2")?;
        // SAFETY: the types are the ones of `alsa/pcm.h`.
        unsafe {
            Some(Self {
                open: library.function(c"snd_pcm_open")?,
                set_params: library.function(c"snd_pcm_set_params")?,
                wait: library.function(c"snd_pcm_wait")?,
                avail_update: library.function(c"snd_pcm_avail_update")?,
                writei: library.function(c"snd_pcm_writei")?,
                delay: library.function(c"snd_pcm_delay")?,
                recover: library.function(c"snd_pcm_recover")?,
                state: library.function(c"snd_pcm_state")?,
                start: library.function(c"snd_pcm_start")?,
                drop: library.function(c"snd_pcm_drop")?,
                prepare: library.function(c"snd_pcm_prepare")?,
                close: library.function(c"snd_pcm_close")?,
            })
        }
    }
}

/// Only used while the stream is open, which is why the calls below are sound.
pub struct AlsaStream {
    alsa: &'static Alsa,
    pcm: *mut c_void,
    written: u64,
    running: bool,
    /// It ran dry and has to be started again after the next write.
    restart: bool,
}

impl AlsaStream {
    fn open(alsa: &'static Alsa) -> Result<Self, Trouble> {
        let mut pcm = null_mut();
        // SAFETY: valid pointers.
        let result = unsafe {
            (alsa.open)(
                &mut pcm,
                c"default".as_ptr(),
                SND_PCM_STREAM_PLAYBACK,
                SND_PCM_NONBLOCK,
            )
        };
        if result == -libc::EBUSY {
            return Err(Trouble::Failed);
        }
        if result < 0 || pcm.is_null() {
            return Err(Trouble::NoDevice);
        }
        let stream = Self {
            alsa,
            pcm,
            written: 0,
            running: false,
            restart: false,
        };
        const CONVERT_RATE: c_int = 1;
        // SAFETY: the stream is open.
        check(unsafe {
            (alsa.set_params)(
                pcm,
                SND_PCM_FORMAT_FLOAT_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                2,
                RATE,
                CONVERT_RATE,
                BUFFER.as_micros() as c_uint,
            )
        })?;
        Ok(stream)
    }

    /// Gets it going again after it ran dry or the computer slept.
    fn recover(&mut self, error: c_int) -> Result<(), Trouble> {
        const SILENT: c_int = 1;
        self.restart = self.running;
        check(unsafe { (self.alsa.recover)(self.pcm, error, SILENT) })
    }

    fn room(&mut self) -> Result<usize, Trouble> {
        if self.running && !self.restart {
            unsafe { (self.alsa.wait)(self.pcm, WAIT_MS) };
        }
        let mut room = unsafe { (self.alsa.avail_update)(self.pcm) };
        if room < 0 {
            self.recover(room as c_int)?;
            room = unsafe { (self.alsa.avail_update)(self.pcm) };
        }
        usize::try_from(room).map_err(|_| Trouble::Failed)
    }

    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble> {
        let mut rest = sound;
        let mut problems = 0;
        while !rest.is_empty() {
            let count = unsafe { (self.alsa.writei)(self.pcm, rest.as_ptr().cast(), rest.len()) };
            if count > 0 {
                rest = rest.get(count as usize..).unwrap_or_default();
                continue;
            }
            problems += 1;
            if problems > 3 {
                return Err(Trouble::Failed);
            }
            self.recover(count as c_int)?;
        }
        self.written += sound.len() as u64;
        if self.restart {
            self.start()?;
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), Trouble> {
        self.running = true;
        self.restart = false;
        // A full buffer has started it already.
        if unsafe { (self.alsa.state)(self.pcm) } != SND_PCM_STATE_PREPARED {
            return Ok(());
        }
        check(unsafe { (self.alsa.start)(self.pcm) })
    }

    fn heard(&mut self) -> Result<u64, Trouble> {
        let mut waiting = 0;
        let result = unsafe { (self.alsa.delay)(self.pcm, &mut waiting) };
        if result < 0 {
            // Ran dry: everything was heard.
            self.recover(result)?;
            waiting = 0;
        }
        Ok(self.written.saturating_sub(waiting.max(0) as u64))
    }

    fn flush(&mut self) -> Result<(), Trouble> {
        self.running = false;
        self.restart = false;
        self.written = 0;
        check(unsafe { (self.alsa.drop)(self.pcm) })?;
        check(unsafe { (self.alsa.prepare)(self.pcm) })
    }
}

impl Drop for AlsaStream {
    fn drop(&mut self) {
        // SAFETY: not used after this. Without the first call, closing may wait for the sound.
        unsafe {
            (self.alsa.drop)(self.pcm);
            (self.alsa.close)(self.pcm);
        }
    }
}

fn check(result: c_int) -> Result<(), Trouble> {
    if result < 0 {
        Err(Trouble::Failed)
    } else {
        Ok(())
    }
}
