//! Pixel format abstraction and row-strided frame utilities supporting both Premiere Pro
//! `PrPixelFormat_BGRA_4444_8u` (`[B, G, R, A]`) and `PrPixelFormat_ARGB_4444_8u` (`[A, R, G, B]`),
//! including positive/negative `rowbytes` and arbitrary scanline padding.

use premiere_sys::{A_char, PF_LayerDef};
use std::ptr;

/// 8-bit 4-channel pixel byte order negotiated with the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelLayout {
    /// Premiere Pro native 8-bit RGB (`PrPixelFormat_BGRA_4444_8u`): `[B, G, R, A]`.
    Bgra8,
    /// After Effects / Premiere ARGB (`PrPixelFormat_ARGB_4444_8u`): `[A, R, G, B]`.
    Argb8,
}

impl PixelLayout {
    /// Reads `[R, G, B, A]` from a 4-byte pixel in this layout.
    #[inline]
    pub fn read_rgba(self, px: [u8; 4]) -> [u8; 4] {
        match self {
            Self::Bgra8 => [px[2], px[1], px[0], px[3]],
            Self::Argb8 => [px[1], px[2], px[3], px[0]],
        }
    }

    /// Encodes `[R, G, B, A]` into a 4-byte pixel in this layout.
    #[inline]
    pub fn write_rgba(self, rgba: [u8; 4]) -> [u8; 4] {
        match self {
            Self::Bgra8 => [rgba[2], rgba[1], rgba[0], rgba[3]],
            Self::Argb8 => [rgba[3], rgba[0], rgba[1], rgba[2]],
        }
    }

    /// Opaque black pixel (`R=0, G=0, B=0, A=255`) in this layout.
    #[inline]
    pub fn opaque_black(self) -> [u8; 4] {
        self.write_rgba([0, 0, 0, 255])
    }
}

/// Safe read-only view over a raw strided 4-bpp image buffer (supports negative/padded `rowbytes`).
pub struct StridedFrame<'a> {
    data: *const u8,
    pub width: usize,
    pub height: usize,
    pub rowbytes: isize,
    pub layout: PixelLayout,
    _marker: std::marker::PhantomData<&'a [u8]>,
}

impl<'a> StridedFrame<'a> {
    /// Wraps a safe slice with positive `rowbytes >= width * 4`.
    #[cfg(test)]
    pub fn from_slice(
        buf: &'a [u8],
        width: usize,
        height: usize,
        rowbytes: usize,
        layout: PixelLayout,
    ) -> Self {
        assert!(rowbytes >= width * 4);
        assert!(buf.len() >= rowbytes * height);
        Self {
            data: buf.as_ptr(),
            width,
            height,
            rowbytes: rowbytes as isize,
            layout,
            _marker: std::marker::PhantomData,
        }
    }

    /// Wraps a host `PF_LayerDef` for read-only access.
    ///
    /// # Safety
    /// Caller must guarantee `world` points to a valid host-allocated `PF_LayerDef` for `'a`.
    pub unsafe fn from_world(world: *const PF_LayerDef, layout: PixelLayout) -> Option<Self> {
        if world.is_null() {
            return None;
        }
        let w = unsafe { (*world).width };
        let h = unsafe { (*world).height };
        let rb = unsafe { (*world).rowbytes as isize };
        let data = unsafe { (*world).data as *const u8 };
        if data.is_null() || w <= 0 || h <= 0 {
            return None;
        }
        let width = w as usize;
        let height = h as usize;
        if rb.unsigned_abs() < width.saturating_mul(4) {
            return None;
        }
        Some(Self {
            data,
            width,
            height,
            rowbytes: rb,
            layout,
            _marker: std::marker::PhantomData,
        })
    }

    /// Returns a slice of `width * 4` bytes for scanline `y`.
    #[inline]
    pub fn row(&self, y: usize) -> &[u8] {
        debug_assert!(y < self.height);
        unsafe {
            let ptr = self.data.offset(y as isize * self.rowbytes);
            std::slice::from_raw_parts(ptr, self.width * 4)
        }
    }

    /// Reads `[R, G, B, A]` at `(x, y)`.
    #[inline]
    pub fn get_rgba(&self, x: usize, y: usize) -> [u8; 4] {
        let row = self.row(y);
        let i = x * 4;
        self.layout
            .read_rgba([row[i], row[i + 1], row[i + 2], row[i + 3]])
    }
}

/// Safe mutable view over a raw strided 4-bpp image buffer (supports negative/padded `rowbytes`).
pub struct StridedFrameMut<'a> {
    data: *mut u8,
    pub width: usize,
    pub height: usize,
    pub rowbytes: isize,
    pub layout: PixelLayout,
    _marker: std::marker::PhantomData<&'a mut [u8]>,
}

impl<'a> StridedFrameMut<'a> {
    /// Wraps a safe mutable slice with positive `rowbytes >= width * 4`.
    #[cfg(test)]
    pub fn from_slice(
        buf: &'a mut [u8],
        width: usize,
        height: usize,
        rowbytes: usize,
        layout: PixelLayout,
    ) -> Self {
        assert!(rowbytes >= width * 4);
        assert!(buf.len() >= rowbytes * height);
        Self {
            data: buf.as_mut_ptr(),
            width,
            height,
            rowbytes: rowbytes as isize,
            layout,
            _marker: std::marker::PhantomData,
        }
    }

    /// Wraps a bottom-up (negative `rowbytes`) slice where `buf` ends at scanline 0.
    #[cfg(test)]
    pub fn from_bottom_up_slice(
        buf: &'a mut [u8],
        width: usize,
        height: usize,
        abs_rowbytes: usize,
        layout: PixelLayout,
    ) -> Self {
        assert!(abs_rowbytes >= width * 4);
        assert!(height > 0 && buf.len() >= abs_rowbytes * height);
        // Pointer to scanline 0 (the last row in memory), stepping backwards by -abs_rowbytes.
        let top_ptr = unsafe { buf.as_mut_ptr().add((height - 1) * abs_rowbytes) };
        Self {
            data: top_ptr,
            width,
            height,
            rowbytes: -(abs_rowbytes as isize),
            layout,
            _marker: std::marker::PhantomData,
        }
    }

    /// Wraps a host `PF_LayerDef` for read-write access.
    ///
    /// # Safety
    /// Caller must guarantee `world` points to a valid, exclusively writable `PF_LayerDef` for `'a`.
    pub unsafe fn from_world(world: *mut PF_LayerDef, layout: PixelLayout) -> Option<Self> {
        if world.is_null() {
            return None;
        }
        let w = unsafe { (*world).width };
        let h = unsafe { (*world).height };
        let rb = unsafe { (*world).rowbytes as isize };
        let data = unsafe { (*world).data as *mut u8 };
        if data.is_null() || w <= 0 || h <= 0 {
            return None;
        }
        let width = w as usize;
        let height = h as usize;
        if rb.unsigned_abs() < width.saturating_mul(4) {
            return None;
        }
        Some(Self {
            data,
            width,
            height,
            rowbytes: rb,
            layout,
            _marker: std::marker::PhantomData,
        })
    }

    /// Returns a mutable slice of `width * 4` bytes for scanline `y`.
    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u8] {
        debug_assert!(y < self.height);
        unsafe {
            let ptr = self.data.offset(y as isize * self.rowbytes);
            std::slice::from_raw_parts_mut(ptr, self.width * 4)
        }
    }
}

/// Copies pixels from `src` to `dst`, safely handling positive/negative `rowbytes` and padding.
///
/// # Safety
/// Both `src` and `dst` must be valid `PF_LayerDef` pointers with non-overlapping scanlines.
pub unsafe fn copy_world_8u(src: *const PF_LayerDef, dst: *mut PF_LayerDef) {
    if src.is_null() || dst.is_null() {
        return;
    }
    let w = unsafe { (*dst).width.min((*src).width).max(0) as usize };
    let h = unsafe { (*dst).height.min((*src).height).max(0) as usize };
    let line = w.saturating_mul(4);
    let src_stride = unsafe { (*src).rowbytes as isize };
    let dst_stride = unsafe { (*dst).rowbytes as isize };
    let sptr = unsafe { (*src).data as *const u8 };
    let dptr = unsafe { (*dst).data as *mut u8 };
    if sptr.is_null()
        || dptr.is_null()
        || line == 0
        || h == 0
        || src_stride.unsigned_abs() < line
        || dst_stride.unsigned_abs() < line
    {
        return;
    }
    if src_stride == dst_stride && src_stride == line as isize {
        unsafe { ptr::copy_nonoverlapping(sptr, dptr, line * h) };
    } else {
        for y in 0..h {
            unsafe {
                ptr::copy_nonoverlapping(
                    sptr.offset(y as isize * src_stride),
                    dptr.offset(y as isize * dst_stride),
                    line,
                );
            }
        }
    }
}

/// Copies an ASCII/UTF-8 string into a fixed-size C buffer with NUL termination.
pub fn copy_cstr(dst: &mut [A_char], src: &str) {
    dst.fill(0);
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    for i in 0..n {
        dst[i] = bytes[i] as A_char;
    }
}
