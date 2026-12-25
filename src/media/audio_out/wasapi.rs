//! Sound on Windows: a shared WASAPI stream on the default device.
//!
//! `windows-sys` has no COM interfaces, so the few that are needed are declared here.
use super::RATE;
use super::feed::Sample;
use super::sink::{Device, Trouble};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{NonNull, null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, HANDLE};
use windows_sys::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, MMDeviceEnumerator,
    WAVEFORMATEX, eConsole, eRender,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows_sys::core::{GUID, HRESULT, w};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// How much sound the device holds, in units of 100 ns: 40 ms. More would make changes of the
/// volume late, less would stutter when the computer is busy.
const BUFFER: i64 = 400_000;
/// How long to wait for a device that does not ask for sound.
const WAIT_MS: u32 = 50;
/// How often to look whether another device became the default.
const DEVICE_CHECK: Duration = Duration::from_millis(500);
/// An older answer from the clock of the device is not believed.
const CLOCK_AGE_LIMIT: Duration = Duration::from_millis(200);

type This = *mut c_void;

#[repr(C)]
struct Unknown {
    query_interface: unsafe extern "system" fn(This, *const GUID, *mut This) -> HRESULT,
    add_ref: unsafe extern "system" fn(This) -> u32,
    release: unsafe extern "system" fn(This) -> u32,
}

/// The function table of a COM interface. All of them begin with `Unknown`.
///
/// # Safety
/// The layout must be the one of the interface `ID`.
unsafe trait Interface {
    const ID: GUID;
}

#[repr(C)]
struct DeviceEnumerator {
    unknown: Unknown,
    enum_audio_endpoints: usize,
    get_default_audio_endpoint: unsafe extern "system" fn(This, i32, i32, *mut This) -> HRESULT,
    get_device: usize,
    register_callback: usize,
    unregister_callback: usize,
}

unsafe impl Interface for DeviceEnumerator {
    const ID: GUID = GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
}

#[repr(C)]
struct Endpoint {
    unknown: Unknown,
    activate:
        unsafe extern "system" fn(This, *const GUID, u32, *const c_void, *mut This) -> HRESULT,
    open_property_store: usize,
    get_id: unsafe extern "system" fn(This, *mut *mut u16) -> HRESULT,
    get_state: usize,
}

unsafe impl Interface for Endpoint {
    const ID: GUID = GUID::from_u128(0xd666063f_1587_4e43_81f1_b948e807363f);
}

#[repr(C)]
struct AudioClient {
    unknown: Unknown,
    initialize: unsafe extern "system" fn(
        This,
        i32,
        u32,
        i64,
        i64,
        *const WAVEFORMATEX,
        *const GUID,
    ) -> HRESULT,
    get_buffer_size: unsafe extern "system" fn(This, *mut u32) -> HRESULT,
    get_stream_latency: usize,
    get_current_padding: unsafe extern "system" fn(This, *mut u32) -> HRESULT,
    is_format_supported: usize,
    get_mix_format: usize,
    get_device_period: usize,
    start: unsafe extern "system" fn(This) -> HRESULT,
    stop: unsafe extern "system" fn(This) -> HRESULT,
    reset: unsafe extern "system" fn(This) -> HRESULT,
    set_event_handle: unsafe extern "system" fn(This, HANDLE) -> HRESULT,
    get_service: unsafe extern "system" fn(This, *const GUID, *mut This) -> HRESULT,
}

unsafe impl Interface for AudioClient {
    const ID: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
}

#[repr(C)]
struct RenderClient {
    unknown: Unknown,
    get_buffer: unsafe extern "system" fn(This, u32, *mut *mut u8) -> HRESULT,
    release_buffer: unsafe extern "system" fn(This, u32, u32) -> HRESULT,
}

unsafe impl Interface for RenderClient {
    const ID: GUID = GUID::from_u128(0xf294acfc_3146_4483_a7bf_addca7c260e2);
}

#[repr(C)]
struct AudioClock {
    unknown: Unknown,
    get_frequency: unsafe extern "system" fn(This, *mut u64) -> HRESULT,
    get_position: unsafe extern "system" fn(This, *mut u64, *mut u64) -> HRESULT,
    get_characteristics: usize,
}

unsafe impl Interface for AudioClock {
    const ID: GUID = GUID::from_u128(0xcd63314f_3fba_4a1b_812c_ef96358728e7);
}

fn check(result: HRESULT) -> Result<(), Trouble> {
    const NOT_FOUND: HRESULT = (0x8007_0000 | ERROR_NOT_FOUND) as HRESULT;
    match result {
        0.. => Ok(()),
        NOT_FOUND => Err(Trouble::NoDevice),
        _ => Err(Trouble::Failed),
    }
}

/// Owns one reference to a COM object.
struct Com<I: Interface>(NonNull<*const I>);

impl<I: Interface> Com<I> {
    /// Takes over the object that `make` creates. It gets the ID of the interface and the place
    /// to put the object.
    fn take(make: impl FnOnce(*const GUID, *mut This) -> HRESULT) -> Result<Self, Trouble> {
        let mut object: This = null_mut();
        check(make(&I::ID, &mut object))?;
        NonNull::new(object.cast()).map(Self).ok_or(Trouble::Failed)
    }

    fn this(&self) -> This {
        self.0.as_ptr().cast()
    }

    fn calls(&self) -> &I {
        // SAFETY: a COM object begins with a pointer to its function table, which `take` got for
        // this very interface. The object lives as long as the reference it owns.
        unsafe { &**self.0.as_ptr() }
    }
}

impl<I: Interface> Drop for Com<I> {
    fn drop(&mut self) {
        // SAFETY: every function table begins with `Unknown`, and the reference is given back
        // only here.
        unsafe {
            let unknown = *self.0.as_ptr().cast::<*const Unknown>();
            ((*unknown).release)(self.this());
        }
    }
}

/// COM is usable on this thread while this exists.
struct Apartment(PhantomData<*const ()>);

impl Apartment {
    fn enter() -> Result<Self, Trouble> {
        // SAFETY: undone by `drop` on the same thread, as this cannot be sent to another one.
        check(unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) })?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: see `enter`.
        unsafe { CoUninitialize() }
    }
}

/// Puts this thread before others, so that busy decoders cannot make the sound stutter.
struct Priority(HANDLE);

impl Priority {
    fn raise() -> Self {
        let mut task = 0;
        // SAFETY: plain arguments. A failure gives null, and then nothing changes.
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) })
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from `raise` on this thread.
            unsafe { AvRevertMmThreadCharacteristics(self.0) };
        }
    }
}

/// The fields are dropped from top to bottom: COM goes last.
pub struct Stream {
    render: Com<RenderClient>,
    clock: Com<AudioClock>,
    client: Com<AudioClient>,
    enumerator: Com<DeviceEnumerator>,
    /// Set by the device when it wants more sound.
    wants_more: OwnedHandle,
    /// The name of the default device this stream was opened on.
    device: Vec<u16>,
    checked: Instant,
    capacity: u32,
    /// Units of the device clock per second.
    clock_rate: u64,
    ticks_per_sec: i64,
    running: bool,
    _priority: Priority,
    _com: Apartment,
}

fn default_endpoint(enumerator: &Com<DeviceEnumerator>) -> Result<Com<Endpoint>, Trouble> {
    // SAFETY: the arguments match the function, and the object is handed over to `Com`.
    Com::take(|_, object| unsafe {
        (enumerator.calls().get_default_audio_endpoint)(
            enumerator.this(),
            eRender,
            eConsole,
            object,
        )
    })
}

fn endpoint_id(endpoint: &Com<Endpoint>) -> Result<Vec<u16>, Trouble> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: on success `text` is a string that ends with 0 and is ours to free.
    unsafe {
        check((endpoint.calls().get_id)(endpoint.this(), &mut text))?;
        if text.is_null() {
            return Err(Trouble::Failed);
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let id = std::slice::from_raw_parts(text, len).to_vec();
        CoTaskMemFree(text.cast());
        Ok(id)
    }
}

impl Stream {
    pub fn open() -> Result<Self, Trouble> {
        let com = Apartment::enter()?;
        // SAFETY (all blocks): the arguments match the functions, every pointer is valid during
        // the call, and new objects are handed over to `Com`.
        let enumerator = Com::<DeviceEnumerator>::take(|id, object| unsafe {
            CoCreateInstance(&MMDeviceEnumerator, null_mut(), CLSCTX_ALL, id, object)
        })?;
        let endpoint = default_endpoint(&enumerator)?;
        let device = endpoint_id(&endpoint)?;
        let client = Com::<AudioClient>::take(|id, object| unsafe {
            (endpoint.calls().activate)(endpoint.this(), id, CLSCTX_ALL, null(), object)
        })?;

        let frame_bytes = size_of::<Sample>() as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * u32::from(frame_bytes),
            nBlockAlign: frame_bytes,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let mut capacity = 0;
        let mut clock_rate = 0;
        let mut ticks_per_sec = 0;
        let calls = client.calls();
        check(unsafe {
            (calls.initialize)(
                client.this(),
                AUDCLNT_SHAREMODE_SHARED,
                // Windows converts to whatever the device wants.
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER,
                0,
                &format,
                null(),
            )
        })?;
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        if event.is_null() {
            return Err(Trouble::Failed);
        }
        // SAFETY: a new handle that nobody else owns.
        let wants_more = unsafe { OwnedHandle::from_raw_handle(event) };
        check(unsafe { (calls.set_event_handle)(client.this(), event) })?;
        check(unsafe { (calls.get_buffer_size)(client.this(), &mut capacity) })?;
        let render = Com::<RenderClient>::take(|id, object| unsafe {
            (calls.get_service)(client.this(), id, object)
        })?;
        let clock = Com::<AudioClock>::take(|id, object| unsafe {
            (calls.get_service)(client.this(), id, object)
        })?;
        check(unsafe { (clock.calls().get_frequency)(clock.this(), &mut clock_rate) })?;
        unsafe { QueryPerformanceFrequency(&mut ticks_per_sec) };
        if capacity == 0 || clock_rate == 0 || ticks_per_sec <= 0 {
            return Err(Trouble::Failed);
        }
        Ok(Self {
            render,
            clock,
            client,
            enumerator,
            wants_more,
            device,
            checked: Instant::now(),
            capacity,
            clock_rate,
            ticks_per_sec,
            running: false,
            _priority: Priority::raise(),
            _com: com,
        })
    }
}

impl Device for Stream {
    fn room(&mut self) -> Result<usize, Trouble> {
        let mut filled = 0;
        // SAFETY: the handle and the object belong to this stream.
        unsafe {
            if self.running {
                WaitForSingleObject(self.wants_more.as_raw_handle(), WAIT_MS);
            }
            check((self.client.calls().get_current_padding)(
                self.client.this(),
                &mut filled,
            ))?;
        }
        Ok(self.capacity.saturating_sub(filled) as usize)
    }

    fn write(&mut self, sound: &[Sample]) -> Result<(), Trouble> {
        let count = u32::try_from(sound.len()).map_err(|_| Trouble::Failed)?;
        if count == 0 {
            return Ok(());
        }
        let calls = self.render.calls();
        let mut place: *mut u8 = null_mut();
        // SAFETY: on success `place` has room for `count` frames of the format given to
        // `initialize`, two `f32` each, until `release_buffer`.
        unsafe {
            check((calls.get_buffer)(self.render.this(), count, &mut place))?;
            if place.is_null() {
                return Err(Trouble::Failed);
            }
            std::ptr::copy_nonoverlapping(sound.as_ptr().cast::<u8>(), place, size_of_val(sound));
            check((calls.release_buffer)(self.render.this(), count, 0))
        }
    }

    fn start(&mut self) -> Result<(), Trouble> {
        // SAFETY: the object belongs to this stream.
        check(unsafe { (self.client.calls().start)(self.client.this()) })?;
        self.running = true;
        Ok(())
    }

    fn heard(&mut self) -> Result<(u64, Instant), Trouble> {
        let (mut position, mut measured, mut ticks) = (0, 0, 0);
        // SAFETY: the object belongs to this stream and the pointers are valid.
        check(unsafe {
            (self.clock.calls().get_position)(self.clock.this(), &mut position, &mut measured)
        })?;
        let now = Instant::now();
        unsafe { QueryPerformanceCounter(&mut ticks) };
        // `measured` is the performance counter in units of 100 ns.
        let ticks = i128::from(ticks) * 10_000_000 / i128::from(self.ticks_per_sec);
        let age = u64::try_from(ticks - i128::from(measured)).unwrap_or(0);
        let age = Duration::from_micros(age / 10);
        let at = if age <= CLOCK_AGE_LIMIT {
            now.checked_sub(age).unwrap_or(now)
        } else {
            now
        };
        let frames = u128::from(position) * u128::from(RATE) / u128::from(self.clock_rate);
        Ok((u64::try_from(frames).unwrap_or(u64::MAX), at))
    }

    fn flush(&mut self) -> Result<(), Trouble> {
        self.running = false;
        let calls = self.client.calls();
        // SAFETY: the object belongs to this stream.
        unsafe {
            check((calls.stop)(self.client.this()))?;
            check((calls.reset)(self.client.this()))
        }
    }

    fn is_outdated(&mut self) -> bool {
        if self.checked.elapsed() < DEVICE_CHECK {
            return false;
        }
        self.checked = Instant::now();
        default_endpoint(&self.enumerator)
            .and_then(|endpoint| endpoint_id(&endpoint))
            .is_ok_and(|id| id != self.device)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the object belongs to this stream.
        unsafe { (self.client.calls().stop)(self.client.this()) };
    }
}
