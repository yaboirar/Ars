//! The swap chain of the player window. The video goes straight into its back buffer,
//! and the interface, a premultiplied-alpha BGRA picture, is blended on top. That picture is only
//! uploaded where it changes, and is not there at all while nothing is on the video.
use super::lens::Lens;
use super::*;
use std::sync::OnceLock;

const DXGI_SWAP_EFFECT_DISCARD: u32 = 0;
const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
const DXGI_SCALING_NONE: u32 = 1;
const DXGI_SCALING_STRETCH: u32 = 0;
const DXGI_ALPHA_MODE_IGNORE: u32 = 3;
const DXGI_MWA_NO_ALT_ENTER: u32 = 0x2;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BLEND_ONE: u32 = 2;
const D3D11_BLEND_INV_SRC_ALPHA: u32 = 6;
const D3D11_BLEND_OP_ADD: u32 = 1;
const D3D11_COLOR_WRITE_ENABLE_ALL: u8 = 15;
const D3D11_CULL_NONE: u32 = 1;
const D3D11_FILL_SOLID: u32 = 3;
const D3D11_FILTER_MIN_MAG_MIP_POINT: u32 = 0;
const D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT: u32 = 0x14;
const D3D11_TEXTURE_ADDRESS_CLAMP: u32 = 3;
const D3D11_COMPARISON_NEVER: u32 = 1;
const D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;

const IID_ID3D11_TEXTURE2D: GUID = GUID::from_u128(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c);
const IID_IDXGI_DEVICE: GUID = GUID::from_u128(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);
const IID_IDXGI_FACTORY2: GUID = GUID::from_u128(0x50c83a1c_e072_4c48_87b0_3630fa36a6d0);

/// See `overlay.hlsl`.
const VERTEX_SHADER: &[u8] = include_bytes!("../overlay.vs.cso");
const PIXEL_SHADER: &[u8] = include_bytes!("../overlay.ps.cso");

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RenderTargetBlendDesc {
    blend_enable: i32,
    src_blend: u32,
    dest_blend: u32,
    blend_op: u32,
    src_blend_alpha: u32,
    dest_blend_alpha: u32,
    blend_op_alpha: u32,
    render_target_write_mask: u8,
}
const _: () = assert!(size_of::<RenderTargetBlendDesc>() == 32);

#[repr(C)]
#[derive(Clone, Copy)]
struct BlendDesc {
    alpha_to_coverage_enable: i32,
    independent_blend_enable: i32,
    render_target: [RenderTargetBlendDesc; 8],
}
const _: () = assert!(size_of::<BlendDesc>() == 264);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RasterizerDesc {
    fill_mode: u32,
    cull_mode: u32,
    front_counter_clockwise: i32,
    depth_bias: i32,
    depth_bias_clamp: f32,
    slope_scaled_depth_bias: f32,
    depth_clip_enable: i32,
    scissor_enable: i32,
    multisample_enable: i32,
    antialiased_line_enable: i32,
}
const _: () = assert!(size_of::<RasterizerDesc>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SamplerDesc {
    filter: u32,
    address_u: u32,
    address_v: u32,
    address_w: u32,
    mip_lod_bias: f32,
    max_anisotropy: u32,
    comparison_func: u32,
    border_color: [f32; 4],
    min_lod: f32,
    max_lod: f32,
}
const _: () = assert!(size_of::<SamplerDesc>() == 52);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Viewport {
    top_left_x: f32,
    top_left_y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
}
const _: () = assert!(size_of::<Viewport>() == 24);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SwapChainDesc1 {
    width: u32,
    height: u32,
    format: u32,
    stereo: i32,
    sample_desc: DxgiSampleDesc,
    buffer_usage: u32,
    buffer_count: u32,
    scaling: u32,
    swap_effect: u32,
    alpha_mode: u32,
    flags: u32,
}
const _: () = assert!(size_of::<SwapChainDesc1>() == 48);

/// A video picture, where it goes, and the part of that which is seen.
pub type Shown<'a> = (&'a GpuFrame, [i32; 4], [i32; 4]);

/// What scales the video, for one file and one window size.
struct Scaler {
    input: [u32; 2],
    generation: u64,
    vp_enum: ComPtr,
    vp: ComPtr,
    output: ComPtr,
    /// The surfaces of the decoder, which are the layers of one texture.
    texture: usize,
    inputs: Vec<(u32, ComPtr)>,
}

/// The driver cannot draw past the edges of the window. Returns the part of a picture of `size` that
/// is seen, and where that goes.
fn part_in_window(
    size: [i32; 2],
    place: [i32; 4],
    seen: [i32; 4],
    window: [u32; 2],
) -> Option<([i32; 4], [i32; 4])> {
    let (mut part, mut to) = ([0; 4], [0; 4]);
    for i in 0..2 {
        let (first, last) = (place[i], place[i + 2]);
        to[i] = seen[i].max(first).max(0);
        to[i + 2] = seen[i + 2].min(last).min(window[i] as i32);
        if to[i] >= to[i + 2] {
            return None;
        }
        let at = |x: i32| f64::from(x - first) * f64::from(size[i]) / f64::from(last - first);
        part[i] = (at(to[i]).round() as i32).clamp(0, size[i] - 1);
        part[i + 2] = (at(to[i + 2]).round() as i32).clamp(part[i] + 1, size[i]);
    }
    Some((part, to))
}

/// The interface on the card.
struct Overlay {
    size: [u32; 2],
    texture: ComPtr,
    view: ComPtr,
    /// What `digest` said about every tile when it was sent, row by row.
    tiles: Vec<u64>,
}

impl Overlay {
    /// The parts that have anything on them, which are not more than a few.
    fn filled(&self) -> Vec<[i32; 4]> {
        let columns = (self.size[0] as usize).div_ceil(TILE);
        let mut parts: Vec<[i32; 4]> = Vec::new();
        for (y, row) in self.tiles.chunks_exact(columns.max(1)).enumerate() {
            let Some(first) = row.iter().position(|tile| *tile != 0) else {
                continue;
            };
            let end = row.iter().rposition(|tile| *tile != 0).unwrap_or(first) + 1;
            let edge = |tile: usize, side: u32| ((tile * TILE) as i32).min(side as i32);
            let [left, right] = [first, end].map(|x| edge(x, self.size[0]));
            let [top, bottom] = [y, y + 1].map(|y| edge(y, self.size[1]));
            match parts.last_mut() {
                Some(last) if [last[0], last[2], last[3]] == [left, right, top] => last[3] = bottom,
                _ => parts.push([left, top, right, bottom]),
            }
        }
        parts
    }
}

/// The interface is sent in squares of this many pixels, and only those that look different.
/// The driver keeps the memory for everything that it was sent for about ten seconds.
const TILE: usize = 64;

/// Tells whether a tile still looks the same. `rows` are its pixels. It is 0 when nothing is there.
fn digest<'a>(rows: impl Iterator<Item = &'a [[u8; 4]]>) -> u64 {
    let mut digest = 0;
    let mut mix = |value: u64| {
        digest = (digest ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        digest ^= digest >> 32;
    };
    for row in rows {
        let (pairs, last) = row.as_chunks::<2>();
        for [a, b] in pairs {
            mix(u64::from(u32::from_le_bytes(*a)) << 32 | u64::from(u32::from_le_bytes(*b)));
        }
        for pixel in last {
            mix(u64::from(u32::from_le_bytes(*pixel)));
        }
    }
    digest
}

struct BackBuffer {
    size: [u32; 2],
    texture: ComPtr,
    target: ComPtr,
}

pub struct Presenter {
    device: Arc<SharedDevice>,
    swap_chain: ComPtr,
    back: Option<BackBuffer>,
    overlay: Option<Overlay>,
    /// Draws the video. The driver does it instead when this is not there or cannot.
    lens: Option<Lens>,
    scaler: Option<Scaler>,
    vertex_shader: ComPtr,
    pixel_shader: ComPtr,
    blend: ComPtr,
    rasterizer: ComPtr,
    /// One takes the pixels as they are, and the other one mixes them.
    samplers: [ComPtr; 2],
}

impl Presenter {
    pub fn new(device: Arc<SharedDevice>, hwnd: HWND, size: [u32; 2]) -> Option<Self> {
        Self::open(device, hwnd, size, has_game_overlay())
    }

    /// Windows shows the pictures without a copy unless `is_copied`.
    fn open(
        device: Arc<SharedDevice>,
        hwnd: HWND,
        size: [u32; 2],
        is_copied: bool,
    ) -> Option<Self> {
        let [width, height] = size.map(|side| side.max(1));
        let dxgi_device = device.device.query(&IID_IDXGI_DEVICE)?;
        let adapter =
            made(|out| unsafe { call!(dxgi_device, 7, fn(*mut *mut c_void) -> HRESULT, out) })?;
        let factory = made(|out| unsafe {
            call!(
                adapter,
                6,
                fn(*const GUID, *mut *mut c_void) -> HRESULT,
                &IID_IDXGI_FACTORY2,
                out,
            )
        })?;
        let create = |scaling: u32| {
            let desc = SwapChainDesc1 {
                width,
                height,
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                stereo: 0,
                sample_desc: DxgiSampleDesc {
                    count: 1,
                    quality: 0,
                },
                buffer_usage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                buffer_count: if is_copied { 1 } else { 2 },
                scaling,
                swap_effect: if is_copied {
                    DXGI_SWAP_EFFECT_DISCARD
                } else {
                    DXGI_SWAP_EFFECT_FLIP_DISCARD
                },
                alpha_mode: DXGI_ALPHA_MODE_IGNORE,
                flags: 0,
            };
            made(|out| unsafe {
                call!(
                    factory,
                    15,
                    fn(
                        *mut c_void,
                        HWND,
                        *const SwapChainDesc1,
                        *const c_void,
                        *mut c_void,
                        *mut *mut c_void,
                    ) -> HRESULT,
                    device.device.as_ptr(),
                    hwnd,
                    &desc,
                    null(),
                    null_mut(),
                    out,
                )
            })
        };
        // Older WDDM drivers only know the second one.
        let swap_chain = create(DXGI_SCALING_STRETCH).or_else(|| create(DXGI_SCALING_NONE))?;
        let no_alt_enter = DXGI_MWA_NO_ALT_ENTER;
        unsafe { call!(factory, 8, fn(HWND, u32) -> HRESULT, hwnd, no_alt_enter) };

        let shader = |code: &[u8], is_vertex: bool| {
            made(|out| unsafe {
                let (code, length) = (code.as_ptr().cast(), code.len());
                let null = null_mut();
                if is_vertex {
                    call!(
                        device.device,
                        12,
                        fn(*const c_void, usize, *mut c_void, *mut *mut c_void) -> HRESULT,
                        code,
                        length,
                        null,
                        out,
                    )
                } else {
                    call!(
                        device.device,
                        15,
                        fn(*const c_void, usize, *mut c_void, *mut *mut c_void) -> HRESULT,
                        code,
                        length,
                        null,
                        out,
                    )
                }
            })
        };
        let vertex_shader = shader(VERTEX_SHADER, true)?;
        let pixel_shader = shader(PIXEL_SHADER, false)?;
        let on_top = RenderTargetBlendDesc {
            blend_enable: 1,
            src_blend: D3D11_BLEND_ONE,
            dest_blend: D3D11_BLEND_INV_SRC_ALPHA,
            blend_op: D3D11_BLEND_OP_ADD,
            src_blend_alpha: D3D11_BLEND_ONE,
            dest_blend_alpha: D3D11_BLEND_INV_SRC_ALPHA,
            blend_op_alpha: D3D11_BLEND_OP_ADD,
            render_target_write_mask: D3D11_COLOR_WRITE_ENABLE_ALL,
        };
        let blend_desc = BlendDesc {
            alpha_to_coverage_enable: 0,
            independent_blend_enable: 0,
            render_target: [on_top; 8],
        };
        let blend = made(|out| unsafe {
            call!(
                device.device,
                20,
                fn(*const BlendDesc, *mut *mut c_void) -> HRESULT,
                &blend_desc,
                out,
            )
        })?;
        let rasterizer_desc = RasterizerDesc {
            fill_mode: D3D11_FILL_SOLID,
            cull_mode: D3D11_CULL_NONE,
            depth_clip_enable: 1,
            scissor_enable: 1,
            ..Default::default()
        };
        let rasterizer = made(|out| unsafe {
            call!(
                device.device,
                22,
                fn(*const RasterizerDesc, *mut *mut c_void) -> HRESULT,
                &rasterizer_desc,
                out,
            )
        })?;
        let sampler_desc = |filter: u32| SamplerDesc {
            filter,
            address_u: D3D11_TEXTURE_ADDRESS_CLAMP,
            address_v: D3D11_TEXTURE_ADDRESS_CLAMP,
            address_w: D3D11_TEXTURE_ADDRESS_CLAMP,
            comparison_func: D3D11_COMPARISON_NEVER,
            max_lod: f32::MAX,
            ..Default::default()
        };
        let sampler = |filter: u32| {
            made(|out| unsafe {
                call!(
                    device.device,
                    23,
                    fn(*const SamplerDesc, *mut *mut c_void) -> HRESULT,
                    &sampler_desc(filter),
                    out,
                )
            })
        };
        let samplers = [
            sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?,
            sampler(D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT)?,
        ];
        let lens = Lens::new(&device);
        let mut presenter = Self {
            device,
            lens,
            swap_chain,
            back: None,
            overlay: None,
            scaler: None,
            vertex_shader,
            pixel_shader,
            blend,
            rasterizer,
            samplers,
        };
        presenter.fit([width, height]).ok()?;
        Some(presenter)
    }

    pub fn device(&self) -> Arc<SharedDevice> {
        Arc::clone(&self.device)
    }

    /// Makes the back buffer as big as the window.
    fn fit(&mut self, size: [u32; 2]) -> Result<(), String> {
        if self.back.as_ref().is_some_and(|back| back.size == size) {
            return Ok(());
        }
        // It cannot change while anything still uses the old one.
        self.scaler = None;
        if self.back.take().is_some() {
            check("ResizeBuffers", unsafe {
                call!(
                    self.swap_chain,
                    13,
                    fn(u32, u32, u32, u32, u32) -> HRESULT,
                    0,
                    size[0],
                    size[1],
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    0,
                )
            })?;
        }
        let texture = made(|out| unsafe {
            call!(
                self.swap_chain,
                9,
                fn(u32, *const GUID, *mut *mut c_void) -> HRESULT,
                0,
                &IID_ID3D11_TEXTURE2D,
                out,
            )
        })
        .ok_or("GetBuffer failed")?;
        let target = self.device.create_rtv(&texture).ok_or("No render target")?;
        self.back = Some(BackBuffer {
            size,
            texture,
            target,
        });
        Ok(())
    }

    /// Takes over `region` of the interface. `pixels` is all of it. Returns how many pixels were
    /// sent to the card.
    pub fn upload(
        &mut self,
        size: [u32; 2],
        pixels: &[[u8; 4]],
        region: [i32; 4],
    ) -> Result<usize, String> {
        let [width, height] = size.map(|side| side as usize);
        if pixels.len() < width * height {
            return Err("The interface does not fill the window".into());
        }
        let _guard = self.device.lock();
        let (overlay, region) = match self.overlay.take().filter(|o| o.size == size) {
            Some(overlay) => (overlay, region),
            None => (self.create_overlay(size)?, [0, 0, i32::MAX, i32::MAX]),
        };
        let overlay = self.overlay.insert(overlay);
        let [left, right] = [region[0], region[2]].map(|x| x.clamp(0, width as i32) as usize);
        let [top, bottom] = [region[1], region[3]].map(|y| y.clamp(0, height as i32) as usize);
        let mut sent = 0;
        if left >= right || top >= bottom {
            return Ok(sent);
        }
        let columns = width.div_ceil(TILE);
        for tile_y in top / TILE..bottom.div_ceil(TILE) {
            let rows = tile_y * TILE..((tile_y + 1) * TILE).min(height);
            // Neighbours go together. The one behind the last is never there.
            let mut first = None;
            for tile_x in left / TILE..=right.div_ceil(TILE) {
                let part = tile_x * TILE..((tile_x + 1) * TILE).min(width);
                let is_new = tile_x < right.div_ceil(TILE) && {
                    let rows = rows.clone().map(|y| &pixels[y * width..][part.clone()]);
                    let now = digest(rows);
                    std::mem::replace(&mut overlay.tiles[tile_y * columns + tile_x], now) != now
                };
                if is_new {
                    first.get_or_insert(part.start);
                } else if let Some(left) = first.take() {
                    let right = part.start.min(width);
                    let to = Box3d {
                        left: left as u32,
                        top: rows.start as u32,
                        front: 0,
                        right: right as u32,
                        bottom: rows.end as u32,
                        back: 1,
                    };
                    let from = &pixels[rows.start * width + left..];
                    unsafe {
                        call!(
                            self.device.context,
                            48,
                            fn(*mut c_void, u32, *const Box3d, *const u8, u32, u32),
                            overlay.texture.as_ptr(),
                            0,
                            &to,
                            from.as_ptr().cast(),
                            size[0] * 4,
                            0,
                        );
                    }
                    sent += (right - left) * rows.len();
                }
            }
        }
        Ok(sent)
    }

    /// Nothing is on it yet.
    fn create_overlay(&self, size: [u32; 2]) -> Result<Overlay, String> {
        let device = &self.device;
        let desc = picture_desc(size, D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET);
        let texture = device.create_texture2d(&desc).ok_or("No overlay")?;
        let view = device.create_srv(&texture).ok_or("No overlay view")?;
        let target = device.create_rtv(&texture).ok_or("No overlay target")?;
        unsafe {
            call!(
                device.context,
                50,
                fn(*mut c_void, *const [f32; 4]),
                target.as_ptr(),
                &[0.0; 4],
            );
        }
        let [columns, rows] = size.map(|side| (side as usize).div_ceil(TILE));
        Ok(Overlay {
            size,
            texture,
            view,
            tiles: vec![0; columns * rows],
        })
    }

    /// Nothing is on the video any more.
    pub fn remove_overlay(&mut self) {
        self.overlay = None;
    }

    /// Shows the video and the interface on it, or only the interface on `background`, which is
    /// blue, green, red. After an error the graphics card is lost and everything on it.
    pub fn present(
        &mut self,
        size: [u32; 2],
        background: [u8; 4],
        video: Option<Shown>,
    ) -> Result<(), String> {
        self.draw(size.map(|side| side.max(1)), background, video)?;
        check("Present", unsafe {
            call!(self.swap_chain, 8, fn(u32, u32) -> HRESULT, 0, 0)
        })
    }

    fn draw(
        &mut self,
        size: [u32; 2],
        background: [u8; 4],
        video: Option<Shown>,
    ) -> Result<(), String> {
        self.fit(size)?;
        let device = Arc::clone(&self.device);
        let _guard = device.lock();
        let back = self.back.as_ref().ok_or("No back buffer")?;
        let window = [0, 0, size[0] as i32, size[1] as i32];
        let is_filled = video.as_ref().is_some_and(|(_, place, seen)| {
            [place, seen].iter().all(|area| {
                area[0] <= 0 && area[1] <= 0 && area[2] >= window[2] && area[3] >= window[3]
            })
        });
        if !is_filled {
            let [blue, green, red, _] = background.map(|v| f32::from(v) / 255.0);
            let color = [red, green, blue, 1.0];
            unsafe {
                call!(
                    device.context,
                    50,
                    fn(*mut c_void, *const [f32; 4]),
                    back.target.as_ptr(),
                    &color,
                );
            }
        }
        if let Some((frame, place, seen)) = video {
            self.draw_video(frame, place, seen)?;
        }
        self.draw_overlay();
        Ok(())
    }

    fn draw_video(
        &mut self,
        frame: &GpuFrame,
        place: [i32; 4],
        seen: [i32; 4],
    ) -> Result<(), String> {
        let texture = frame.texture();
        let desc = texture_desc(texture).ok_or("An empty picture")?;
        let back = self.back.as_ref().ok_or("No back buffer")?;
        let lens = self.lens.as_mut();
        let is_ready = lens.and_then(|lens| lens.take(&self.device, frame, &desc, place));
        if is_ready.is_some()
            && let Some((shader, views, look)) = self.lens.as_ref().and_then(Lens::parts)
        {
            self.draw_with(shader, views, Some(look), place, &[seen]);
            self.scaler = None;
            return Ok(());
        }
        let input = [desc.width, desc.height];
        let scaler = match self.scaler.take() {
            Some(scaler) if scaler.input == input && scaler.generation == frame.generation => {
                scaler
            }
            _ => {
                let content = scaling(input, back.size);
                let (vp_enum, vp) =
                    (self.device.create_video_processor(&content)).ok_or("No video processor")?;
                let output = (self.device.create_vp_output_view(&back.texture, &vp_enum))
                    .ok_or("No video output")?;
                Scaler {
                    input,
                    generation: frame.generation,
                    vp_enum,
                    vp,
                    output,
                    texture: 0,
                    inputs: Vec::new(),
                }
            }
        };
        let scaler = self.scaler.insert(scaler);
        let slice = frame.array_slice();
        if std::mem::replace(&mut scaler.texture, texture as usize) != texture as usize {
            // These would keep the old texture alive, which is by far the biggest thing here.
            scaler.inputs.clear();
        }
        let index = match scaler.inputs.iter().position(|(known, _)| *known == slice) {
            Some(index) => index,
            None => {
                let view = self
                    .device
                    .create_vp_input_view(texture, &scaler.vp_enum, slice)
                    .ok_or("No video input")?;
                scaler.inputs.push((slice, view));
                scaler.inputs.len() - 1
            }
        };
        let rect = |[left, top, right, bottom]: [i32; 4]| RECT {
            left,
            top,
            right,
            bottom,
        };
        let size = [
            frame.width.min(desc.width) as i32,
            frame.height.min(desc.height) as i32,
        ];
        let Some((part, place)) = part_in_window(size, place, seen, back.size) else {
            return Ok(());
        };
        let (part, place) = (rect(part), rect(place));
        (self.device).configure_vp(&scaler.vp, frame.color, part, place, place);
        self.device
            .vp_blt(&scaler.vp, &scaler.output, &scaler.inputs[index].1)
            .ok_or_else(|| "VideoProcessorBlt failed".into())
    }

    fn draw_overlay(&self) {
        let (Some(overlay), Some(back)) = (&self.overlay, &self.back) else {
            return;
        };
        let window = [0, 0, back.size[0] as i32, back.size[1] as i32];
        let views = std::slice::from_ref(&overlay.view);
        // Most of the interface is empty while a video plays.
        self.draw_with(&self.pixel_shader, views, None, window, &overlay.filled());
    }

    /// Draws what `shader` makes of `views` onto `place`, but only inside of `areas`. A `look` says
    /// that it is a video, which covers what is below it.
    fn draw_with(
        &self,
        shader: &ComPtr,
        views: &[ComPtr],
        look: Option<&ComPtr>,
        place: [i32; 4],
        areas: &[[i32; 4]],
    ) {
        let Some(back) = &self.back else { return };
        let context = &self.device.context;
        let viewport = Viewport {
            top_left_x: place[0] as f32,
            top_left_y: place[1] as f32,
            width: (place[2] - place[0]).max(0) as f32,
            height: (place[3] - place[1]).max(0) as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let (target, look_ptr) = (
            back.target.as_ptr(),
            look.map_or(null_mut(), ComPtr::as_ptr),
        );
        let sampler = self.samplers[usize::from(look.is_some())].as_ptr();
        let blend = look.map_or(self.blend.as_ptr(), |_| null_mut());
        let mut inputs = [null_mut(); 2];
        for (input, view) in inputs.iter_mut().zip(views) {
            *input = view.as_ptr();
        }
        let nothing = [null_mut::<c_void>(); 2];
        unsafe {
            call!(
                context,
                33,
                fn(u32, *const *mut c_void, *mut c_void),
                1,
                &target,
                null_mut(),
            );
            call!(context, 44, fn(u32, *const Viewport), 1, &viewport);
            call!(context, 43, fn(*mut c_void), self.rasterizer.as_ptr());
            call!(
                context,
                35,
                fn(*mut c_void, *const [f32; 4], u32),
                blend,
                null(),
                u32::MAX,
            );
            call!(context, 17, fn(*mut c_void), null_mut());
            call!(context, 24, fn(u32), D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let (vertex, pixel) = (self.vertex_shader.as_ptr(), shader.as_ptr());
            call!(
                context,
                11,
                fn(*mut c_void, *const *mut c_void, u32),
                vertex,
                null(),
                0
            );
            call!(
                context,
                9,
                fn(*mut c_void, *const *mut c_void, u32),
                pixel,
                null(),
                0
            );
            let views = inputs.as_ptr();
            call!(context, 8, fn(u32, u32, *const *mut c_void), 0, 2, views);
            call!(
                context,
                10,
                fn(u32, u32, *const *mut c_void),
                0,
                1,
                &sampler
            );
            call!(
                context,
                16,
                fn(u32, u32, *const *mut c_void),
                0,
                1,
                &look_ptr
            );
            for &[left, top, right, bottom] in areas {
                let area = RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
                call!(context, 45, fn(u32, *const RECT), 1, &area);
                call!(context, 13, fn(u32, u32), 3, 0);
            }
            // They must not be in use when the next picture is copied or uploaded.
            let nothing = nothing.as_ptr();
            call!(context, 8, fn(u32, u32, *const *mut c_void), 0, 2, nothing);
        }
    }
}

impl Drop for Presenter {
    /// A window can only have one swap chain, and the old one is not gone before this.
    fn drop(&mut self) {
        self.scaler = None;
        self.overlay = None;
        self.back = None;
        let _guard = self.device.lock();
        unsafe {
            call!(self.device.context, 110, fn(),);
            call!(self.device.context, 111, fn(),);
        }
    }
}

/// Whether the overlay of the NVIDIA app is in this program. The graphics driver brings it along.
/// It takes every program for a game whose pictures go to the screen without a copy, and puts its
/// message and its recorder on top of the video. There is no other way to tell it.
fn has_game_overlay() -> bool {
    // A window that has shown pictures without a copy cannot go back.
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| !unsafe { GetModuleHandleW(w!("nvspcap64.dll")) }.is_null())
}

fn check(what: &str, result: HRESULT) -> Result<(), String> {
    if result < 0 {
        return Err(format!("{what} failed: {result:#x}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seen(presenter: &Presenter) -> Vec<[u8; 4]> {
        let back = presenter.back.as_ref().unwrap();
        let desc = picture_desc(back.size, 0);
        let pixels = presenter.device.read_back(&back.texture, &desc).unwrap();
        pixels.as_chunks::<4>().0.to_vec()
    }

    #[test]
    fn the_interface_is_blended_and_a_window_can_get_another_presenter() {
        let Some(device) = SharedDevice::create() else {
            return;
        };
        // The second size is what happens after the graphics card was lost.
        let sizes = [[64, 48], [80, 40]];
        for (is_copied, window) in [false, true].map(|copied| (copied, hidden_window())) {
            for size in sizes {
                let presenter = Presenter::open(Arc::clone(&device), window.0, size, is_copied);
                let mut presenter = presenter.expect("a presenter");
                let [width, height] = size.map(|side| side as usize);
                let background = [10, 20, 200, 255];
                presenter.draw(size, background, None).unwrap();
                assert!(seen(&presenter).iter().all(|p| p[..3] == background[..3]));

                // Half of it is a see-through white, the other half is nothing.
                let mut picture = vec![[0; 4]; width * height];
                for row in picture.chunks_exact_mut(width) {
                    row[..width / 2].fill([128; 4]);
                }
                let all = [0, 0, width as i32, height as i32];
                presenter.upload(size, &picture, all).unwrap();
                presenter.draw(size, background, None).unwrap();
                let shown = seen(&presenter);
                assert!(shown[width * 5 + width / 2 + 1][..3] == background[..3]);
                let mixed = shown[width * 5 + 3];
                for (mixed, back) in mixed.iter().zip(&background[..3]) {
                    let right = 128 + u32::from(*back) * 127 / 255;
                    assert!(u32::from(*mixed).abs_diff(right) <= 1, "{mixed} {right}");
                }
                // A part of it changes.
                for y in 4..8 {
                    picture[y * width + 4..y * width + 8].fill([255; 4]);
                }
                presenter.upload(size, &picture, [4, 4, 8, 8]).unwrap();
                presenter.present(size, background, None).unwrap();
                presenter.draw(size, background, None).unwrap();
                let shown = seen(&presenter);
                assert_eq!(shown[width * 5 + 5][..3], [255; 3]);
                assert_eq!(shown[width * 5 + 3], mixed);
                presenter.remove_overlay();
                presenter.draw(size, background, None).unwrap();
                assert!(seen(&presenter).iter().all(|p| p[..3] == background[..3]));
                presenter.present([32, 32], background, None).unwrap();
            }
        }
    }

    /// Also when it gets smaller or larger, and when only a part of it is seen.
    #[test]
    fn a_video_looks_the_same_with_our_shader_and_with_the_driver() {
        let Some(device) = SharedDevice::create() else {
            return;
        };
        let picture = crate::media::playback::native::tests::one_picture(&device);
        let Some(picture) = picture.and_then(|frame| frame.gpu) else {
            return;
        };
        let (w, h) = (picture.width as i32, picture.height as i32);
        let window = hidden_window();
        let places = [
            [0, 0, w, h],
            [0, 0, w / 2, h / 2],
            [10, 5, 10 + w / 3, 5 + h / 3],
            [-w / 2, -h / 2, w + w / 2, h + h / 2],
        ];
        let size = [picture.width, picture.height];
        let mut presenter = Presenter::open(Arc::clone(&device), window.0, size, false).unwrap();
        for place in places {
            let seen_part = [
                place[0].max(0),
                place[1].max(0),
                place[2].min(w),
                place[3].min(h),
            ];
            let mut pictures = Vec::new();
            for is_ours in [true, false] {
                presenter.lens = Lens::new(&device).filter(|_| is_ours);
                let video = Some((&*picture, place, seen_part));
                let drawn = presenter.draw(size, [0, 0, 0, 255], video);
                drawn.unwrap_or_else(|e| panic!("{place:?}, ours {is_ours}: {e}"));
                assert_eq!(presenter.scaler.is_none(), is_ours, "{place:?}");
                pictures.push(seen(&presenter));
            }
            let pixels = pictures[0].iter().zip(&pictures[1]);
            let off = pixels.map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap());
            let off: Vec<u8> = off.collect();
            let mean = off.iter().map(|v| f64::from(*v)).sum::<f64>() / off.len() as f64;
            let far = off.iter().filter(|v| **v > 40).count() as f64 / off.len() as f64;
            assert!(
                mean < 4.0 && far < 0.04,
                "{place:?}: {mean:.2} on average, {far:.3} far off"
            );
            println!("{place:?}: {mean:.2} on average, {far:.4} far off");
        }
    }

    #[test]
    fn only_what_looks_different_is_sent() {
        let Some(device) = SharedDevice::create() else {
            return;
        };
        let window = hidden_window();
        // Two whole tiles and a narrow one, in one whole row and a low one.
        let (width, height) = (TILE * 2 + 10, TILE + 7);
        let size = [width as u32, height as u32];
        let all = [0, 0, width as i32, height as i32];
        let mut presenter = Presenter::open(device, window.0, size, false).expect("a presenter");
        let mut picture = vec![[0; 4]; width * height];
        let mut send = |picture: &[[u8; 4]], region| {
            let sent = presenter.upload(size, picture, region).unwrap();
            presenter.draw(size, [0, 0, 0, 255], None).unwrap();
            let right = seen(&presenter)
                .iter()
                .zip(picture)
                .all(|(a, b)| a[..3] == b[..3]);
            assert!(right, "it does not look like the interface");
            sent
        };
        assert_eq!(send(&picture, all), 0, "there is nothing on it");
        picture.fill([9, 8, 7, 255]);
        assert_eq!(send(&picture, all), width * height);
        assert_eq!(send(&picture, all), 0, "it is still the same");
        // The last pixel is in the smallest tile.
        *picture.last_mut().unwrap() = [1, 2, 3, 255];
        assert_eq!(send(&picture, all), 10 * 7);
        // One change in the middle tile, and one in all three.
        picture[TILE + 5] = [4, 5, 6, 255];
        assert_eq!(
            send(&picture, [TILE as i32 + 5, 0, TILE as i32 + 6, 1]),
            TILE * TILE
        );
        picture[width * 3..width * 4].fill([50, 60, 70, 255]);
        assert_eq!(send(&picture, [0, 3, width as i32, 4]), width * TILE);
        picture.fill([0; 4]);
        assert_eq!(send(&picture, all), width * height);
        // Two pixels that change places are a change as well.
        picture[..2].copy_from_slice(&[[5, 5, 5, 255], [6, 6, 6, 255]]);
        assert_eq!(send(&picture, [0, 0, 2, 1]), TILE * TILE);
        picture.swap(0, 1);
        assert_eq!(send(&picture, [0, 0, 2, 1]), TILE * TILE);
    }
}
