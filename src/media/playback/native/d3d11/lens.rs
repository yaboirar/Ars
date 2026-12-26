//! Draws a decoded picture with a shader of our own, see `video.hlsl`. It reads what the decoder
//! made, or a copy on the graphics card where the driver does not let shaders read that.
use super::*;

const PIXEL_SHADER: &[u8] = include_bytes!("../video.ps.cso");
const DXGI_FORMAT_NV12: u32 = 103;
const DXGI_FORMAT_P010: u32 = 104;
const DXGI_FORMAT_R8G8_UNORM: u32 = 49;
const DXGI_FORMAT_R8_UNORM: u32 = 61;
const DXGI_FORMAT_R16G16_UNORM: u32 = 35;
const DXGI_FORMAT_R16_UNORM: u32 = 56;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_CONSTANT_BUFFER: u32 = 0x4;
const D3D11_SRV_DIMENSION_TEXTURE2DARRAY: u32 = 5;
/// Direct3D cannot draw onto a larger area. Only a very strong zoom needs one.
const MAX_SIDE: i32 = 32_000;

#[repr(C)]
struct SrvDesc {
    format: u32,
    dimension: u32,
    first_mip: u32,
    mips: u32,
    first_layer: u32,
    layers: u32,
}
const _: () = assert!(size_of::<SrvDesc>() == 24);

#[repr(C)]
struct BufferDesc {
    bytes: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
    stride: u32,
}
const _: () = assert!(size_of::<BufferDesc>() == 24);

/// `Look` in the shader.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Look {
    colors: [[f32; 4]; 3],
    part: [f32; 2],
    last: [f32; 2],
    texel: [f32; 2],
    apart: [f32; 2],
}
const _: () = assert!(size_of::<Look>() == 80);

/// The copy of the picture. It stays the same for all pictures of a file.
struct Copy {
    size: [u32; 2],
    format: u32,
    texture: ComPtr,
}

/// The light and the colors of the pictures in one texture.
#[derive(Default)]
struct Views {
    texture: usize,
    of_layers: Vec<(u32, [ComPtr; 2])>,
    /// Which one is drawn next.
    now: usize,
}

pub struct Lens {
    shader: ComPtr,
    buffer: ComPtr,
    look: Option<Look>,
    copy: Option<Copy>,
    views: Views,
}

/// Lets the decoder make pictures that shaders can read, when the driver knows how to.
pub fn decoder_flags(device: &SharedDevice) -> u32 {
    let can = [DXGI_FORMAT_NV12, DXGI_FORMAT_P010].iter().all(|format| {
        let desc = Texture2dDesc {
            format: *format,
            array_size: 2,
            ..picture_desc([256; 2], D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE)
        };
        let texture = device.create_texture2d(&desc);
        texture.is_some_and(|texture| views(device, texture.as_ptr(), *format, 1).is_some())
    });
    if can { D3D11_BIND_SHADER_RESOURCE } else { 0 }
}

/// What the shader has to know: `size` is the picture in a texture of `whole`, and `shown` how
/// large it gets.
fn look(
    color: VideoColorSpace,
    is_deep: bool,
    size: [u32; 2],
    whole: [u32; 2],
    shown: [i32; 2],
) -> Look {
    let (kr, kb, is_full) = match color {
        VideoColorSpace::Bt601Studio => (0.299, 0.114, false),
        VideoColorSpace::Bt601Full => (0.299, 0.114, true),
        VideoColorSpace::Bt709Studio => (0.2126, 0.0722, false),
        VideoColorSpace::Bt709Full => (0.2126, 0.0722, true),
        VideoColorSpace::Bt2020Studio => (0.2627, 0.0593, false),
    };
    // The shader reads values from 0 to 1. Those with 10 bits lie in the upper part of 16.
    let (most, one) = if is_deep {
        (65535.0 / 64.0, 1023.0)
    } else {
        (255.0, 255.0)
    };
    let step = (one + 1.0) / 256.0;
    let (black, light, colorful): (f64, f64, f64) = if is_full {
        (0.0, one, one)
    } else {
        (16.0 * step, 219.0 * step, 224.0 * step)
    };
    let kg = 1.0 - kr - kb;
    let row = |u: f64, v: f64| {
        let (y, u, v) = (most / light, u * most / colorful, v * most / colorful);
        let middle = 128.0 * step / most;
        [y, u, v, -y * black / most - (u + v) * middle].map(|v| v as f32)
    };
    let sides = [0, 1].map(|i| {
        let (size, whole) = (f64::from(size[i]), f64::from(whole[i].max(1)));
        // How many pixels of the picture go into one on the screen. One place is already the mix
        // of two of them.
        let ratio = size / f64::from(shown[i].max(1));
        let apart = ((ratio - 1.0) / 2.0).min(ratio / 4.0);
        let apart = if apart < 0.02 { 0.0 } else { apart };
        [size, size - 0.5, 1.0, apart].map(|v| (v / whole) as f32)
    });
    let both = |i: usize| [sides[0][i], sides[1][i]];
    Look {
        colors: [
            row(0.0, 2.0 * (1.0 - kr)),
            row(-2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg),
            row(2.0 * (1.0 - kb), 0.0),
        ],
        part: both(0),
        last: both(1),
        texel: both(2),
        apart: both(3),
    }
}

impl Lens {
    pub fn new(device: &SharedDevice) -> Option<Self> {
        let shader = made(|out| unsafe {
            call!(
                device.device,
                15,
                fn(*const c_void, usize, *mut c_void, *mut *mut c_void) -> HRESULT,
                PIXEL_SHADER.as_ptr().cast(),
                PIXEL_SHADER.len(),
                null_mut(),
                out,
            )
        })?;
        let desc = BufferDesc {
            bytes: size_of::<Look>() as u32,
            usage: 0,
            bind_flags: D3D11_BIND_CONSTANT_BUFFER,
            cpu_access_flags: 0,
            misc_flags: 0,
            stride: 0,
        };
        let buffer = made(|out| unsafe {
            call!(
                device.device,
                3,
                fn(*const BufferDesc, *const c_void, *mut *mut c_void) -> HRESULT,
                &desc,
                null(),
                out,
            )
        })?;
        Some(Self {
            shader,
            buffer,
            look: None,
            copy: None,
            views: Views::default(),
        })
    }

    /// Gets `frame` ready to be drawn onto `place`. `None` when only the driver can show it.
    pub fn take(
        &mut self,
        device: &SharedDevice,
        frame: &GpuFrame,
        desc: &Texture2dDesc,
        place: [i32; 4],
    ) -> Option<()> {
        // The driver also brings its stronger colors into the range of the screen.
        if frame.color == VideoColorSpace::Bt2020Studio
            || place.iter().any(|side| side.abs() > MAX_SIDE)
        {
            return None;
        }
        let whole = [desc.width, desc.height];
        if !matches!(desc.format, DXGI_FORMAT_NV12 | DXGI_FORMAT_P010) {
            return None;
        }
        let (texture, layer) = if desc.bind_flags & D3D11_BIND_SHADER_RESOURCE != 0 {
            self.copy = None;
            (frame.texture(), frame.array_slice())
        } else {
            (self.copied(device, frame, desc)?, 0)
        };
        if std::mem::replace(&mut self.views.texture, texture as usize) != texture as usize {
            // These would keep the old texture alive, which is by far the biggest thing here.
            self.views.of_layers.clear();
        }
        let known = &mut self.views.of_layers;
        self.views.now = match known.iter().position(|(known, _)| *known == layer) {
            Some(place) => place,
            None => {
                known.push((layer, views(device, texture, desc.format, layer)?));
                known.len() - 1
            }
        };
        let size = [frame.width.min(whole[0]), frame.height.min(whole[1])];
        let shown = [place[2] - place[0], place[3] - place[1]];
        let look = look(
            frame.color,
            desc.format == DXGI_FORMAT_P010,
            size,
            whole,
            shown,
        );
        if self.look.replace(look) != Some(look) {
            unsafe {
                call!(
                    device.context,
                    48,
                    fn(*mut c_void, u32, *const Box3d, *const Look, u32, u32),
                    self.buffer.as_ptr(),
                    0,
                    null(),
                    &look,
                    0,
                    0,
                );
            }
        }
        Some(())
    }

    fn copied(
        &mut self,
        device: &SharedDevice,
        frame: &GpuFrame,
        desc: &Texture2dDesc,
    ) -> Option<*mut c_void> {
        let size = [desc.width, desc.height];
        let is_known = |copy: &Copy| copy.size == size && copy.format == desc.format;
        if !self.copy.as_ref().is_some_and(is_known) {
            self.copy = None;
            let texture = device.create_texture2d(&Texture2dDesc {
                format: desc.format,
                ..picture_desc(size, D3D11_BIND_SHADER_RESOURCE)
            })?;
            self.copy = Some(Copy {
                size,
                format: desc.format,
                texture,
            });
        }
        let texture = self.copy.as_ref()?.texture.as_ptr();
        unsafe {
            call!(
                device.context,
                46,
                fn(*mut c_void, u32, u32, u32, u32, *mut c_void, u32, *const Box3d),
                texture,
                0,
                0,
                0,
                0,
                frame.texture(),
                frame.array_slice(),
                null(),
            );
        }
        Some(texture)
    }

    /// The shader, what it reads and what it has to know.
    pub fn parts(&self) -> Option<(&ComPtr, &[ComPtr; 2], &ComPtr)> {
        let (_, views) = self.views.of_layers.get(self.views.now)?;
        Some((&self.shader, views, &self.buffer))
    }
}

/// The light and the colors of the picture in one layer of a texture.
fn views(
    device: &SharedDevice,
    texture: *mut c_void,
    format: u32,
    layer: u32,
) -> Option<[ComPtr; 2]> {
    let formats = if format == DXGI_FORMAT_P010 {
        [DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM]
    } else {
        [DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM]
    };
    let [light, color] = formats.map(|format| {
        let desc = SrvDesc {
            format,
            dimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            first_mip: 0,
            mips: 1,
            first_layer: layer,
            layers: 1,
        };
        made(|out| unsafe {
            call!(
                device.device,
                7,
                fn(*mut c_void, *const SrvDesc, *mut *mut c_void) -> HRESULT,
                texture,
                &desc,
                out,
            )
        })
    });
    Some([light?, color?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_come_out_as_the_standards_say() {
        let of = |color, is_deep, yuv: [f64; 3]| {
            let look = look(color, is_deep, [1920, 1080], [1920, 1088], [1920, 1080]);
            let most = if is_deep { 65535.0 / 64.0 } else { 255.0 };
            look.colors.map(|row| {
                let sum = (0..3)
                    .map(|i| f64::from(row[i]) * yuv[i] / most)
                    .sum::<f64>();
                ((sum + f64::from(row[3])) * 255.0).round() as i32
            })
        };
        use VideoColorSpace::*;
        for color in [Bt601Studio, Bt709Studio] {
            assert_eq!(of(color, false, [16.0, 128.0, 128.0]), [0; 3]);
            assert_eq!(of(color, false, [235.0, 128.0, 128.0]), [255; 3]);
            assert_eq!(of(color, true, [64.0, 512.0, 512.0]), [0; 3]);
            assert_eq!(of(color, true, [940.0, 512.0, 512.0]), [255; 3]);
        }
        for color in [Bt601Full, Bt709Full] {
            assert_eq!(of(color, false, [0.0, 128.0, 128.0]), [0; 3]);
            assert_eq!(of(color, false, [255.0, 128.0, 128.0]), [255; 3]);
            assert_eq!(of(color, true, [1023.0, 512.0, 512.0]), [255; 3]);
        }
        // Pure red.
        let near = |a: [i32; 3], b: [i32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2);
        assert!(near(
            of(Bt709Studio, false, [63.0, 102.0, 240.0]),
            [255, 0, 0]
        ));
        assert!(near(
            of(Bt601Studio, false, [81.0, 90.0, 240.0]),
            [254, 0, 0]
        ));
    }
}
