//! Pictures that the processor decodes, where no graphics card puts them on the screen by itself.
//!
//! They are made as large as they are shown right away. A deep one is six times as big before
//! that, and the decoder can use its memory again.
use super::super::decode::fit;
use super::super::pixels::{Colors, Converter, Layout, Light, Matrix};
use super::ffi::{self, AvFrame, Library};
use super::{StreamMeta, VideoColorSpace};
use std::ffi::{c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};

const SWS_BILINEAR: c_int = 2;
const SWS_BICUBIC: c_int = 4;
/// Any will do: colors only change when they become red, green and blue.
const SWS_CS_DEFAULT: c_int = 5;
/// 1 as FFmpeg counts here.
const WHOLE: c_int = 1 << 16;

/// The processor is always there.
pub struct SharedDevice;

impl SharedDevice {
    pub fn create() -> Option<Arc<Self>> {
        Some(Arc::new(Self))
    }
}

/// Blue, green, red, 255 for every pixel.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
}

type GetContext = unsafe extern "C" fn(
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    *mut c_void,
    *mut c_void,
    *const f64,
) -> *mut c_void;
type SetColors = unsafe extern "C" fn(
    *mut c_void,
    *const c_int,
    c_int,
    *const c_int,
    c_int,
    c_int,
    c_int,
    c_int,
) -> c_int;
type Scale = unsafe extern "C" fn(
    *mut c_void,
    *const *const u8,
    *const c_int,
    c_int,
    c_int,
    *const *mut u8,
    *const c_int,
) -> c_int;

/// `libswscale`, which only this part needs.
struct Api {
    get_context: GetContext,
    set_colors: SetColors,
    coefficients: unsafe extern "C" fn(c_int) -> *const c_int,
    scale: Scale,
    free: unsafe extern "C" fn(*mut c_void),
    /// Loaded as long as the functions can be called.
    _library: Library,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // It needs the one that comes first there.
        ffi::api()?;
        let mut dirs = ffi::candidate_dirs().into_iter();
        let library = dirs.find_map(|dir| Library::load(&dir, "swscale", 10))?;
        // SAFETY: these are the types of the functions with these names in this version.
        unsafe {
            Some(Api {
                get_context: library.function("sws_getContext\0")?,
                set_colors: library.function("sws_setColorspaceDetails\0")?,
                coefficients: library.function("sws_getCoefficients\0")?,
                scale: library.function("sws_scale\0")?,
                free: library.function("sws_freeContext\0")?,
                _library: library,
            })
        }
    })
    .as_ref()
}

/// Whether it can paint what the decoder gives.
pub fn is_known(format: c_int) -> bool {
    is_deep(format)
        || matches!(format, ffi::AV_PIX_FMT_YUV420P | ffi::AV_PIX_FMT_YUVJ420P)
        || format == ffi::AV_PIX_FMT_NV12
}

fn is_deep(format: c_int) -> bool {
    matches!(format, ffi::AV_PIX_FMT_YUV420P10LE | ffi::AV_PIX_FMT_P010LE)
}

/// How a picture comes and how it goes.
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    stored: [u32; 2],
    format: c_int,
    size: [u32; 2],
}

/// Makes a picture smaller or larger, and red, green and blue.
pub struct Painter {
    api: &'static Api,
    /// The size of the video with square pixels.
    shown: [u32; 2],
    color: VideoColorSpace,
    made_for: Option<(Shape, Scaler, Converter)>,
    /// The picture in its new size, before it gets its new colors.
    raw: Vec<u8>,
    /// Pictures that were handed out. Their memory is used again when nobody has them any more.
    pictures: Vec<Arc<Vec<u8>>>,
}

struct Scaler(*mut c_void, &'static Api);

// Nothing in it belongs to a thread.
unsafe impl Send for Scaler {}

impl Drop for Scaler {
    fn drop(&mut self) {
        unsafe { (self.1.free)(self.0) };
    }
}

impl Painter {
    pub fn new(shown: [u32; 2], meta: &StreamMeta) -> Option<Self> {
        Some(Self {
            api: api()?,
            shown,
            color: meta.color,
            made_for: None,
            raw: Vec::new(),
            pictures: Vec::new(),
        })
    }

    /// The size of the pictures when there are `room` pixels on the screen.
    pub fn size_in(&self, room: [u32; 2]) -> [u32; 2] {
        fit(self.shown, room)
    }

    pub fn paint(&mut self, frame: &AvFrame, meta: &StreamMeta, room: [u32; 2]) -> Option<Picture> {
        let shape = Shape {
            stored: [
                frame.width().min(meta.width).max(1),
                frame.height().min(meta.height).max(1),
            ],
            format: frame.format(),
            size: self.size_in(room),
        };
        if self
            .made_for
            .as_ref()
            .is_none_or(|(known, ..)| *known != shape)
        {
            self.made_for = Some(self.make(shape)?);
        }
        let (_, scaler, converter) = self.made_for.as_ref()?;
        self.raw.resize(converter.raw_len(), 0);
        self.raw.shrink_to_fit();
        let [w, h] = shape.size.map(|side| side as usize);
        // NV12 or P010: the light first, and then both colors side by side.
        let row = w * if is_deep(shape.format) { 2 } else { 1 };
        let (light, colors) = self.raw.split_at_mut(row * h);
        let to = [
            light.as_mut_ptr(),
            colors.as_mut_ptr(),
            null_mut(),
            null_mut(),
        ];
        let to_rows = [row as c_int, row as c_int, 0, 0];
        let from = [0, 1, 2, 3].map(|i| frame.data(i).cast_const());
        let from_rows = [0, 1, 2, 3].map(|i| frame.row_bytes(i));
        // SAFETY: the decoder says where its picture is, and `raw` has room for the new one.
        let rows = unsafe {
            (self.api.scale)(
                scaler.0,
                from.as_ptr(),
                from_rows.as_ptr(),
                0,
                shape.stored[1] as c_int,
                to.as_ptr(),
                to_rows.as_ptr(),
            )
        };
        if rows <= 0 {
            return None;
        }
        let length = converter.out_len();
        let is_free = |memory: &Arc<Vec<u8>>| Arc::strong_count(memory) == 1;
        self.pictures.retain(|m| m.len() == length || !is_free(m));
        let free = self.pictures.iter().position(is_free);
        let mut pixels = match free {
            Some(index) => self.pictures.swap_remove(index),
            None => Arc::new(vec![0; length]),
        };
        converter.convert(&self.raw, Arc::get_mut(&mut pixels)?);
        self.pictures.push(Arc::clone(&pixels));
        Some(Picture {
            width: shape.size[0],
            height: shape.size[1],
            pixels,
        })
    }

    fn make(&self, shape: Shape) -> Option<(Shape, Scaler, Converter)> {
        let [stored_w, stored_h] = shape.stored.map(|side| side as c_int);
        let [w, h] = shape.size.map(|side| side as c_int);
        let is_deep = is_deep(shape.format);
        let (format, layout) = if is_deep {
            (ffi::AV_PIX_FMT_P010LE, Layout::P010)
        } else {
            (ffi::AV_PIX_FMT_NV12, Layout::Nv12)
        };
        let how = if w <= stored_w && h <= stored_h {
            SWS_BILINEAR
        } else {
            SWS_BICUBIC
        };
        let (matrix, is_full) = match self.color {
            VideoColorSpace::Bt601Studio => (Matrix::Bt601, false),
            VideoColorSpace::Bt601Full => (Matrix::Bt601, true),
            VideoColorSpace::Bt709Studio => (Matrix::Bt709, false),
            VideoColorSpace::Bt709Full => (Matrix::Bt709, true),
            VideoColorSpace::Bt2020Studio => (Matrix::Bt2020, false),
        };
        let none = null_mut();
        // SAFETY: plain numbers, and the scaler is freed when it is dropped.
        let scaler = unsafe {
            let made = (self.api.get_context)(
                stored_w,
                stored_h,
                shape.format,
                w,
                h,
                format,
                how,
                none,
                none,
                null(),
            );
            if made.is_null() {
                return None;
            }
            let table = (self.api.coefficients)(SWS_CS_DEFAULT);
            let range = c_int::from(is_full);
            (self.api.set_colors)(made, table, range, table, range, 0, WHOLE, WHOLE);
            Scaler(made, self.api)
        };
        let colors = Colors {
            matrix,
            is_full,
            light: Light::Normal,
            peak: 0.0,
        };
        let converter = Converter::new(layout, shape.size[0], shape.size[1], colors);
        Some((shape, scaler, converter))
    }
}
