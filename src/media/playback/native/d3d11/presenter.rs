//! The swap chain of the player window. The video goes straight into its back buffer,
//! and the interface, a premultiplied-alpha BGRA picture, is blended on top. That picture is only
//! uploaded where it changes, and is not there at all while nothing is on the video.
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

/// The interface on the card.
struct Overlay {
    size: [u32; 2],
    texture: ComPtr,
    view: ComPtr,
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
    scaler: Option<Scaler>,
    vertex_shader: ComPtr,
    pixel_shader: ComPtr,
    blend: ComPtr,
    rasterizer: ComPtr,
    sampler: ComPtr,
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
        let sampler_desc = SamplerDesc {
            filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            address_u: D3D11_TEXTURE_ADDRESS_CLAMP,
            address_v: D3D11_TEXTURE_ADDRESS_CLAMP,
            address_w: D3D11_TEXTURE_ADDRESS_CLAMP,
            comparison_func: D3D11_COMPARISON_NEVER,
            max_lod: f32::MAX,
            ..Default::default()
        };
        let sampler = made(|out| unsafe {
            call!(
                device.device,
                23,
                fn(*const SamplerDesc, *mut *mut c_void) -> HRESULT,
                &sampler_desc,
                out,
            )
        })?;
        let mut presenter = Self {
            device,
            swap_chain,
            back: None,
            overlay: None,
            scaler: None,
            vertex_shader,
            pixel_shader,
            blend,
            rasterizer,
            sampler,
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

    /// Takes over `region` of the interface. `pixels` is all of it.
    pub fn upload(
        &mut self,
        size: [u32; 2],
        pixels: &[[u8; 4]],
        region: [i32; 4],
    ) -> Result<(), String> {
        let [width, height] = size;
        if pixels.len() < width as usize * height as usize {
            return Err("The interface does not fill the window".into());
        }
        let _guard = self.device.lock();
        let mut region = [
            region[0].clamp(0, width as i32),
            region[1].clamp(0, height as i32),
            region[2].clamp(0, width as i32),
            region[3].clamp(0, height as i32),
        ]
        .map(|v| v as u32);
        let overlay = match self.overlay.take().filter(|o| o.size == size) {
            Some(overlay) => overlay,
            None => {
                region = [0, 0, width, height];
                let desc = picture_desc(size, D3D11_BIND_SHADER_RESOURCE);
                let texture = (self.device.create_texture2d(&desc)).ok_or("No overlay")?;
                let view = (self.device.create_srv(&texture)).ok_or("No overlay view")?;
                Overlay {
                    size,
                    texture,
                    view,
                }
            }
        };
        let [left, top, right, bottom] = region;
        if left < right && top < bottom {
            let to = Box3d {
                left,
                top,
                front: 0,
                right,
                bottom,
                back: 1,
            };
            let from = &pixels[top as usize * width as usize + left as usize..];
            unsafe {
                call!(
                    self.device.context,
                    48,
                    fn(*mut c_void, u32, *const Box3d, *const u8, u32, u32),
                    overlay.texture.as_ptr(),
                    0,
                    &to,
                    from.as_ptr().cast(),
                    width * 4,
                    0,
                );
            }
        }
        self.overlay = Some(overlay);
        Ok(())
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
        let whole = [
            0,
            0,
            frame.width.min(desc.width) as i32,
            frame.height.min(desc.height) as i32,
        ];
        let [width, height] = back.size.map(|side| side as i32);
        let seen = [
            seen[0].clamp(0, width),
            seen[1].clamp(0, height),
            seen[2].clamp(0, width),
            seen[3].clamp(0, height),
        ];
        self.device.configure_vp(
            &scaler.vp,
            frame.color,
            rect(whole),
            rect(place),
            rect(seen),
        );
        self.device
            .vp_blt(&scaler.vp, &scaler.output, &scaler.inputs[index].1)
            .ok_or_else(|| "VideoProcessorBlt failed".into())
    }

    fn draw_overlay(&self) {
        let (Some(overlay), Some(back)) = (&self.overlay, &self.back) else {
            return;
        };
        let context = &self.device.context;
        let viewport = Viewport {
            width: back.size[0] as f32,
            height: back.size[1] as f32,
            max_depth: 1.0,
            ..Default::default()
        };
        let (target, view, sampler, nothing) = (
            back.target.as_ptr(),
            overlay.view.as_ptr(),
            self.sampler.as_ptr(),
            null_mut(),
        );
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
                self.blend.as_ptr(),
                null(),
                u32::MAX,
            );
            call!(context, 17, fn(*mut c_void), null_mut());
            call!(context, 24, fn(u32), D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let (vertex, pixel) = (self.vertex_shader.as_ptr(), self.pixel_shader.as_ptr());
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
            call!(context, 8, fn(u32, u32, *const *mut c_void), 0, 1, &view);
            call!(
                context,
                10,
                fn(u32, u32, *const *mut c_void),
                0,
                1,
                &sampler
            );
            call!(context, 13, fn(u32, u32), 3, 0);
            // It must not be in use when the next part is uploaded.
            call!(context, 8, fn(u32, u32, *const *mut c_void), 0, 1, &nothing);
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
                // Only the part that changes is replaced.
                picture.fill([255; 4]);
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
}
