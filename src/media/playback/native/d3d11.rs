//! Pure-Rust D3D11: the graphics card, shared by FFmpeg's decoders and the player window.
//!
//! Each video frame stays on the card: the hardware video processor scales and color-converts
//! FFmpeg's `ID3D11Texture2D` slice straight to where it is shown.
mod lens;
mod pace;
mod presenter;

pub use pace::Pace;
pub use presenter::Presenter;

use super::VideoColorSpace;
use super::ffi::{self, AvFrame};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    CRITICAL_SECTION, DeleteCriticalSection, EnterCriticalSection, InitializeCriticalSection,
    LeaveCriticalSection,
};
use windows_sys::core::{GUID, HRESULT, w};

const D3D11_SDK_VERSION: u32 = 7;
const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D_FEATURE_LEVEL_11_1: u32 = 0xb100;
const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
/// The driver starts several threads for games that draw a lot, and memory for each of them.
const D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS: u32 = 0x8;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_CREATE_DEVICE_VIDEO_SUPPORT: u32 = 0x800;

const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;

const D3D11_USAGE_DEFAULT: u32 = 0;
const D3D11_USAGE_STAGING: u32 = 3;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
const D3D11_BIND_DECODER: u32 = 0x200;
const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
const D3D11_MAP_READ: u32 = 1;
const D3D11_VPIV_DIMENSION_TEXTURE2D: u32 = 1;
const D3D11_VPOV_DIMENSION_TEXTURE2D: u32 = 1;
const D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE: u32 = 0;
const D3D11_VIDEO_USAGE_PLAYBACK_NORMAL: u32 = 0;

const DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709: u32 = 0;
const DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601: u32 = 6;
const DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601: u32 = 7;
const DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709: u32 = 8;
const DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709: u32 = 9;
const DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020: u32 = 10;

// Verified GUIDs from Windows SDK headers.
const IID_ID3D11_VIDEO_DEVICE: GUID = GUID::from_u128(0x10ec4d5b_975a_4689_b9e4_d0aac30fe333);
const IID_ID3D11_VIDEO_CONTEXT: GUID = GUID::from_u128(0x61f21c45_3c0e_4a74_9cea_67100d9ad5e4);
const IID_ID3D11_VIDEO_CONTEXT1: GUID = GUID::from_u128(0xa7f026da_a5f8_4487_a564_15e34357651e);
const IID_ID3D11_MULTITHREAD: GUID = GUID::from_u128(0x9b7e4e00_342c_4106_a19f_4f2704f689f0);

/// Calls a method of a COM object by its place in the table of the interface.
macro_rules! call {
    ($this:expr, $slot:literal, fn($($kind:ty),* $(,)?) $(-> $out:ty)?, $($arg:expr),* $(,)?) => {{
        let this: *mut c_void = $this.as_ptr();
        let table = *this.cast::<*const *const c_void>();
        let method: unsafe extern "system" fn(*mut c_void, $($kind),*) $(-> $out)? =
            std::mem::transmute(*table.add($slot));
        method(this, $($arg),*)
    }};
}

use call;

/// What a call has written to where it was told to, unless it failed.
fn made(make: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Option<ComPtr> {
    let mut out = null_mut();
    let result = make(&mut out);
    if result >= 0 { ComPtr::new(out) } else { None }
}

/// Minimal owning COM pointer. Safe to clone via `AddRef` and release via `Release`.
pub struct ComPtr(*mut c_void);

unsafe impl Send for ComPtr {}
unsafe impl Sync for ComPtr {}

impl ComPtr {
    fn new(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    pub fn clone_ref(&self) -> Self {
        unsafe { call!(self, 1, fn() -> u32,) };
        Self(self.0)
    }

    pub fn into_raw(self) -> *mut c_void {
        let p = self.0;
        std::mem::forget(self);
        p
    }

    fn query(&self, iid: &GUID) -> Option<Self> {
        made(|out| unsafe {
            call!(
                self,
                0,
                fn(*const GUID, *mut *mut c_void) -> HRESULT,
                iid,
                out
            )
        })
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        unsafe { call!(self, 2, fn() -> u32,) };
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiSampleDesc {
    count: u32,
    quality: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiRational {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: DxgiSampleDesc,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}
const _: () = assert!(size_of::<Texture2dDesc>() == 44);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MappedSubresource {
    data: *mut u8,
    row_pitch: u32,
    depth_pitch: u32,
}
const _: () = assert!(size_of::<MappedSubresource>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Box3d {
    left: u32,
    top: u32,
    front: u32,
    right: u32,
    bottom: u32,
    back: u32,
}
const _: () = assert!(size_of::<Box3d>() == 24);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VideoProcessorContentDesc {
    input_frame_format: u32,
    input_frame_rate: DxgiRational,
    input_width: u32,
    input_height: u32,
    output_frame_rate: DxgiRational,
    output_width: u32,
    output_height: u32,
    usage: u32,
}
const _: () = assert!(size_of::<VideoProcessorContentDesc>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VideoProcessorInputViewDesc {
    fourcc: u32,
    view_dimension: u32,
    mip_slice: u32,
    array_slice: u32,
}
const _: () = assert!(size_of::<VideoProcessorInputViewDesc>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VideoProcessorOutputViewDesc {
    view_dimension: u32,
    mip_slice: u32,
    first_array_slice: u32,
    array_size: u32,
}
const _: () = assert!(size_of::<VideoProcessorOutputViewDesc>() == 16);

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoProcessorStream {
    enable: i32,
    output_index: u32,
    input_frame_or_field: u32,
    past_frames: u32,
    future_frames: u32,
    pp_past_surfaces: *mut *mut c_void,
    p_input_surface: *mut c_void,
    pp_future_surfaces: *mut *mut c_void,
    pp_past_surfaces_right: *mut *mut c_void,
    p_input_surface_right: *mut c_void,
    pp_future_surfaces_right: *mut *mut c_void,
}
const _: () = assert!(size_of::<VideoProcessorStream>() == 72);

/// Recursive lock matching FFmpeg's `AVD3D11VADeviceContext::lock`/`unlock` contract.
struct CriticalLock(std::cell::UnsafeCell<CRITICAL_SECTION>);

unsafe impl Send for CriticalLock {}
unsafe impl Sync for CriticalLock {}

impl CriticalLock {
    fn new() -> Self {
        let mut cs = unsafe { std::mem::zeroed::<CRITICAL_SECTION>() };
        unsafe { InitializeCriticalSection(&mut cs) };
        Self(std::cell::UnsafeCell::new(cs))
    }

    fn lock(&self) {
        unsafe { EnterCriticalSection(self.0.get()) };
    }

    fn unlock(&self) {
        unsafe { LeaveCriticalSection(self.0.get()) };
    }
}

impl Drop for CriticalLock {
    fn drop(&mut self) {
        unsafe { DeleteCriticalSection(self.0.get()) };
    }
}

unsafe extern "C" fn ffmpeg_lock(ctx: *mut c_void) {
    if !ctx.is_null() {
        unsafe { (*(ctx as *const CriticalLock)).lock() };
    }
}

unsafe extern "C" fn ffmpeg_unlock(ctx: *mut c_void) {
    if !ctx.is_null() {
        unsafe { (*(ctx as *const CriticalLock)).unlock() };
    }
}

impl VideoColorSpace {
    fn dxgi(self) -> u32 {
        match self {
            Self::Bt601Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            Self::Bt601Full => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
            Self::Bt709Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            Self::Bt709Full => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            Self::Bt2020Studio => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
        }
    }

    fn legacy_bitfield(self) -> u32 {
        let (matrix_709, full) = match self {
            Self::Bt601Studio => (0, 0),
            Self::Bt601Full => (0, 1),
            Self::Bt709Studio | Self::Bt2020Studio => (1, 0),
            Self::Bt709Full => (1, 1),
        };
        let nominal = if full != 0 { 2 } else { 1 };
        (matrix_709 << 2) | (nominal << 4)
    }
}

/// A decoded frame living purely on the GPU inside FFmpeg's D3D11VA texture array.
/// Keeping the `AvFrame` alive keeps FFmpeg's texture array refcounted safely.
pub struct GpuFrame {
    pub frame: AvFrame,
    pub id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub color: VideoColorSpace,
    pub device: Arc<SharedDevice>,
}

impl GpuFrame {
    pub fn texture(&self) -> *mut c_void {
        self.frame.data(0).cast()
    }

    pub fn array_slice(&self) -> u32 {
        self.frame.data(1) as usize as u32
    }

    /// Reads the GPU video frame back into tightly-packed BGRA bytes (opaque alpha) on demand,
    /// used only when the user clicks Save Picture.
    pub fn snapshot_bgra(&self) -> Option<Vec<u8>> {
        let tex = self.texture();
        if tex.is_null() || self.width == 0 || self.height == 0 {
            return None;
        }
        let _guard = self.device.lock();
        let (w, h) = (self.width, self.height);
        let desc = texture_desc(tex)?;
        let content = scaling([desc.width, desc.height], [w, h]);
        let (vp_enum, vp) = self.device.create_video_processor(&content)?;
        let rt_desc = picture_desc([w, h], D3D11_BIND_RENDER_TARGET);
        let rt_tex = self.device.create_texture2d(&rt_desc)?;
        let iv = (self.device).create_vp_input_view(tex, &vp_enum, self.array_slice())?;
        let ov = (self.device).create_vp_output_view(&rt_tex, &vp_enum)?;
        let src = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        self.device.configure_vp(&vp, self.color, src, src, src);
        self.device.vp_blt(&vp, &ov, &iv)?;
        self.device.read_back(&rt_tex, &rt_desc)
    }
}

struct LockGuard<'a>(&'a CriticalLock);

impl Drop for LockGuard<'_> {
    fn drop(&mut self) {
        self.0.unlock();
    }
}

type CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *mut c_void,
    u32,
    *const u32,
    u32,
    u32,
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> HRESULT;

/// Only the player needs it, so the other tools do not load it. It stays loaded.
fn create_device() -> Option<CreateDevice> {
    unsafe {
        let library = LoadLibraryExW(w!("d3d11.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
            return None;
        }
        let create = GetProcAddress(library, c"D3D11CreateDevice".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CreateDevice,
        >(create))
    }
}

/// A picture of its own size and shape, one byte for each of blue, green, red and opacity.
fn picture_desc([width, height]: [u32; 2], bind_flags: u32) -> Texture2dDesc {
    Texture2dDesc {
        width,
        height,
        mip_levels: 1,
        array_size: 1,
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        sample_desc: DxgiSampleDesc {
            count: 1,
            quality: 0,
        },
        usage: D3D11_USAGE_DEFAULT,
        bind_flags,
        ..Default::default()
    }
}

/// From the size in the file to the one on the screen. The rates are only a hint.
fn scaling(input: [u32; 2], output: [u32; 2]) -> VideoProcessorContentDesc {
    let rate = DxgiRational {
        numerator: 60,
        denominator: 1,
    };
    VideoProcessorContentDesc {
        input_frame_format: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        input_frame_rate: rate,
        input_width: input[0],
        input_height: input[1],
        output_frame_rate: rate,
        output_width: output[0],
        output_height: output[1],
        usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    }
}

/// D3D11 device shared between the player window's swap chain and FFmpeg's D3D11VA decoders.
pub struct SharedDevice {
    pub device: ComPtr,
    pub context: ComPtr,
    pub video_device: ComPtr,
    pub video_context: ComPtr,
    pub video_context1: Option<ComPtr>,
    lock: Box<CriticalLock>,
}

type Starting = std::thread::JoinHandle<Option<Arc<SharedDevice>>>;
/// The device that `get_ready` asked for.
static EARLY: std::sync::Mutex<Option<Starting>> = std::sync::Mutex::new(None);

/// The driver and the libraries take longer to load than everything else at the start, so that
/// happens while the window is made.
#[cfg_attr(test, allow(dead_code))]
pub fn get_ready() {
    let device = std::thread::spawn(SharedDevice::create);
    *EARLY.lock().unwrap_or_else(|e| e.into_inner()) = Some(device);
    std::thread::spawn(ffi::api);
}

impl SharedDevice {
    /// The one that is on its way already, or a new one.
    pub fn take() -> Option<Arc<Self>> {
        let early = EARLY.lock().unwrap_or_else(|e| e.into_inner()).take();
        match early {
            Some(early) => early.join().ok()?,
            None => Self::create(),
        }
    }

    pub fn create() -> Option<Arc<Self>> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device_raw: *mut c_void = null_mut();
        let mut context_raw: *mut c_void = null_mut();
        let mut level = 0u32;
        let hr = unsafe {
            create_device()?(
                null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                null_mut(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                    | D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                levels.as_ptr(),
                levels.len() as u32,
                D3D11_SDK_VERSION,
                &mut device_raw,
                &mut level,
                &mut context_raw,
            )
        };
        if hr < 0 {
            return None;
        }
        let device = ComPtr::new(device_raw)?;
        let context = ComPtr::new(context_raw)?;
        if let Some(mt) = context.query(&IID_ID3D11_MULTITHREAD) {
            unsafe { call!(mt, 5, fn(i32) -> i32, 1) };
        }
        let video_device = device.query(&IID_ID3D11_VIDEO_DEVICE)?;
        let video_context = context.query(&IID_ID3D11_VIDEO_CONTEXT)?;
        let video_context1 = context.query(&IID_ID3D11_VIDEO_CONTEXT1);
        Some(Arc::new(Self {
            device,
            context,
            video_device,
            video_context,
            video_context1,
            lock: Box::new(CriticalLock::new()),
        }))
    }

    fn lock(&self) -> LockGuard<'_> {
        self.lock.lock();
        LockGuard(&self.lock)
    }

    /// Creates an FFmpeg `AVHWDeviceContext` wrapping this existing `ID3D11Device` and lock.
    pub fn make_ffmpeg_hw_device(
        self: &Arc<Self>,
        api: &ffi::FfmpegApi,
    ) -> Option<*mut ffi::AVBufferRef> {
        let hw_ref = unsafe { (api.av_hwdevice_ctx_alloc)(ffi::AV_HWDEVICE_TYPE_D3D11VA) };
        if hw_ref.is_null() {
            return None;
        }
        unsafe {
            let hwctx = ffi::hw_device_hwctx(hw_ref);
            // FFmpeg releases every interface it finds on `AVD3D11VADeviceContext` during unref.
            (*hwctx).device = self.device.clone_ref().into_raw();
            (*hwctx).device_context = self.context.clone_ref().into_raw();
            (*hwctx).video_device = self.video_device.clone_ref().into_raw();
            (*hwctx).video_context = self.video_context.clone_ref().into_raw();
            (*hwctx).lock = Some(ffmpeg_lock);
            (*hwctx).unlock = Some(ffmpeg_unlock);
            (*hwctx).lock_ctx = (&*self.lock as *const CriticalLock).cast_mut().cast();
            (*hwctx).bind_flags = lens::decoder_flags(self);
            if (api.av_hwdevice_ctx_init)(hw_ref) < 0 {
                let mut r = hw_ref;
                (api.av_buffer_unref)(&mut r);
                return None;
            }
        }
        Some(hw_ref)
    }

    fn create_texture2d(&self, desc: &Texture2dDesc) -> Option<ComPtr> {
        made(|out| unsafe {
            call!(
                self.device,
                5,
                fn(*const Texture2dDesc, *const c_void, *mut *mut c_void) -> HRESULT,
                desc,
                null(),
                out,
            )
        })
    }

    fn create_srv(&self, texture: &ComPtr) -> Option<ComPtr> {
        made(|out| unsafe {
            call!(
                self.device,
                7,
                fn(*mut c_void, *const c_void, *mut *mut c_void) -> HRESULT,
                texture.as_ptr(),
                null(),
                out,
            )
        })
    }

    fn create_rtv(&self, texture: &ComPtr) -> Option<ComPtr> {
        made(|out| unsafe {
            call!(
                self.device,
                9,
                fn(*mut c_void, *const c_void, *mut *mut c_void) -> HRESULT,
                texture.as_ptr(),
                null(),
                out,
            )
        })
    }

    fn create_video_processor(
        &self,
        content: &VideoProcessorContentDesc,
    ) -> Option<(ComPtr, ComPtr)> {
        let vp_enum = made(|out| unsafe {
            call!(
                self.video_device,
                10,
                fn(*const VideoProcessorContentDesc, *mut *mut c_void) -> HRESULT,
                content,
                out,
            )
        })?;
        let vp = made(|out| unsafe {
            call!(
                self.video_device,
                4,
                fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
                vp_enum.as_ptr(),
                0,
                out,
            )
        })?;
        Some((vp_enum, vp))
    }

    fn create_vp_input_view(
        &self,
        texture: *mut c_void,
        vp_enum: &ComPtr,
        array_slice: u32,
    ) -> Option<ComPtr> {
        let desc = VideoProcessorInputViewDesc {
            view_dimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            array_slice,
            ..Default::default()
        };
        made(|out| unsafe {
            call!(
                self.video_device,
                8,
                fn(
                    *mut c_void,
                    *mut c_void,
                    *const VideoProcessorInputViewDesc,
                    *mut *mut c_void,
                ) -> HRESULT,
                texture,
                vp_enum.as_ptr(),
                &desc,
                out,
            )
        })
    }

    fn create_vp_output_view(&self, texture: &ComPtr, vp_enum: &ComPtr) -> Option<ComPtr> {
        let desc = VideoProcessorOutputViewDesc {
            view_dimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        made(|out| unsafe {
            call!(
                self.video_device,
                9,
                fn(
                    *mut c_void,
                    *mut c_void,
                    *const VideoProcessorOutputViewDesc,
                    *mut *mut c_void,
                ) -> HRESULT,
                texture.as_ptr(),
                vp_enum.as_ptr(),
                &desc,
                out,
            )
        })
    }

    fn configure_vp(
        &self,
        vp: &ComPtr,
        color: VideoColorSpace,
        src: RECT,
        dst: RECT,
        target: RECT,
    ) {
        let context = &self.video_context;
        let vp = vp.as_ptr();
        unsafe {
            let progressive = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            call!(context, 27, fn(*mut c_void, u32, u32), vp, 0, progressive);
            // Otherwise the driver may sharpen and clean every picture, which costs a lot of power.
            call!(context, 37, fn(*mut c_void, u32, i32), vp, 0, 0);
            if let Some(newer) = &self.video_context1 {
                let screen = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
                call!(newer, 74, fn(*mut c_void, u32, u32), vp, 0, color.dxgi());
                call!(newer, 70, fn(*mut c_void, u32), vp, screen);
            } else {
                let (of_video, of_screen) = (color.legacy_bitfield(), 0);
                call!(
                    context,
                    28,
                    fn(*mut c_void, u32, *const u32),
                    vp,
                    0,
                    &of_video
                );
                call!(context, 15, fn(*mut c_void, *const u32), vp, &of_screen);
            }
            let black = [0.0, 0.0, 0.0, 1.0];
            call!(
                context,
                30,
                fn(*mut c_void, u32, i32, *const RECT),
                vp,
                0,
                1,
                &src
            );
            call!(
                context,
                31,
                fn(*mut c_void, u32, i32, *const RECT),
                vp,
                0,
                1,
                &dst
            );
            call!(
                context,
                13,
                fn(*mut c_void, i32, *const RECT),
                vp,
                1,
                &target
            );
            call!(
                context,
                14,
                fn(*mut c_void, i32, *const [f32; 4]),
                vp,
                0,
                &black
            );
        }
    }

    fn vp_blt(&self, vp: &ComPtr, output: &ComPtr, input: &ComPtr) -> Option<()> {
        let stream = VideoProcessorStream {
            enable: 1,
            output_index: 0,
            input_frame_or_field: 0,
            past_frames: 0,
            future_frames: 0,
            pp_past_surfaces: null_mut(),
            p_input_surface: input.as_ptr(),
            pp_future_surfaces: null_mut(),
            pp_past_surfaces_right: null_mut(),
            p_input_surface_right: null_mut(),
            pp_future_surfaces_right: null_mut(),
        };
        let result = unsafe {
            call!(
                self.video_context,
                53,
                fn(*mut c_void, *mut c_void, u32, u32, *const VideoProcessorStream) -> HRESULT,
                vp.as_ptr(),
                output.as_ptr(),
                0,
                1,
                &stream,
            )
        };
        (result >= 0).then_some(())
    }

    /// Copies a picture from the graphics card, row by row without gaps and without opacity.
    fn read_back(&self, texture: &ComPtr, desc: &Texture2dDesc) -> Option<Vec<u8>> {
        let staging = self.create_texture2d(&Texture2dDesc {
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: D3D11_CPU_ACCESS_READ,
            ..*desc
        })?;
        let context = &self.context;
        let row_bytes = desc.width as usize * 4;
        let mut out = vec![255; row_bytes * desc.height as usize];
        unsafe {
            call!(
                context,
                47,
                fn(*mut c_void, *mut c_void),
                staging.as_ptr(),
                texture.as_ptr(),
            );
            let mut mapped = MappedSubresource::default();
            let result = call!(
                context,
                14,
                fn(*mut c_void, u32, u32, u32, *mut MappedSubresource) -> HRESULT,
                staging.as_ptr(),
                0,
                D3D11_MAP_READ,
                0,
                &mut mapped,
            );
            if result < 0 || mapped.data.is_null() {
                return None;
            }
            for (y, row) in out.chunks_exact_mut(row_bytes).enumerate() {
                let from = mapped.data.add(y * mapped.row_pitch as usize);
                let from = std::slice::from_raw_parts(from, row_bytes);
                for (out, from) in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(from.as_chunks::<4>().0)
                {
                    out[..3].copy_from_slice(&from[..3]);
                }
            }
            call!(context, 15, fn(*mut c_void, u32), staging.as_ptr(), 0);
        }
        Some(out)
    }
}

fn texture_desc(tex: *mut c_void) -> Option<Texture2dDesc> {
    // Borrowed: the frame that it belongs to keeps it alive.
    let tex = std::mem::ManuallyDrop::new(ComPtr::new(tex)?);
    let mut desc = Texture2dDesc::default();
    unsafe { call!(tex, 10, fn(*mut Texture2dDesc), &mut desc) };
    (desc.width > 0 && desc.height > 0).then_some(desc)
}

/// A window for tests that is never shown.
#[cfg(test)]
pub struct HiddenWindow(pub HWND);

#[cfg(test)]
pub fn hidden_window() -> HiddenWindow {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
    let none = null_mut();
    HiddenWindow(unsafe {
        let (class, style) = (w!("Static"), WS_POPUP);
        CreateWindowExW(
            0,
            class,
            null(),
            style,
            0,
            0,
            64,
            64,
            none,
            none,
            none,
            null(),
        )
    })
}

#[cfg(test)]
impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}
