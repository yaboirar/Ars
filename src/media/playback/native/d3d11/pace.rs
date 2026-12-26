//! Keeps the decoder from running ahead of the graphics card.
//!
//! The driver sets memory aside for every picture that waits to be decoded, and gives it back
//! after about ten seconds. A jump sends up to hundreds of pictures at once, which took 60 MB.
use super::*;
use std::time::{Duration, Instant};

const D3D11_MAP_FLAG_DO_NOT_WAIT: u32 = 0x10_0000;
const DXGI_ERROR_WAS_STILL_DRAWING: HRESULT = 0x887a_000a_u32 as HRESULT;
/// The groups of pictures that the card may have at the same time. With two it never runs out of
/// work.
const AT_ONCE: usize = 2;
/// How many pictures are in a group on the way of a jump. Asking about every single one would take
/// longer than decoding it.
const GROUP: usize = 3;
const CHECK: Duration = Duration::from_micros(200);
/// Nothing stops for a card that needs longer than this for one picture.
const PATIENCE: Duration = Duration::from_millis(100);

/// A few pixels of a picture. They can only be read once it is decoded.
struct Corner {
    format: u32,
    texture: ComPtr,
    is_awaited: bool,
}

pub struct Pace {
    device: Arc<SharedDevice>,
    corners: [Option<Corner>; AT_ONCE],
    next: usize,
    /// How many pictures were sent since the last look.
    sent: usize,
}

impl Pace {
    pub fn new(device: Arc<SharedDevice>) -> Self {
        Self {
            device,
            corners: [const { None }; AT_ONCE],
            next: 0,
            sent: 0,
        }
    }

    /// Takes every picture right after it was sent to the card, and waits until there is room
    /// for more of them.
    pub fn keep(&mut self, picture: &GpuFrame, is_on_the_way: bool) {
        self.sent += 1;
        if is_on_the_way && self.sent < GROUP {
            return;
        }
        self.sent = 0;
        self.follow(picture);
        self.next = (self.next + 1) % AT_ONCE;
        self.wait();
    }

    fn follow(&mut self, picture: &GpuFrame) -> Option<()> {
        let _guard = self.device.lock();
        let format = texture_desc(picture.texture())?.format;
        let place = &mut self.corners[self.next];
        if place.as_ref().is_none_or(|corner| corner.format != format) {
            let desc = Texture2dDesc {
                format,
                usage: D3D11_USAGE_STAGING,
                cpu_access_flags: D3D11_CPU_ACCESS_READ,
                ..picture_desc([2, 2], 0)
            };
            *place = Some(Corner {
                format,
                texture: self.device.create_texture2d(&desc)?,
                is_awaited: false,
            });
        }
        let corner = place.as_mut()?;
        let part = Box3d {
            right: 2,
            bottom: 2,
            back: 1,
            ..Default::default()
        };
        let context = &self.device.context;
        unsafe {
            call!(
                context,
                46,
                fn(*mut c_void, u32, u32, u32, u32, *mut c_void, u32, *const Box3d),
                corner.texture.as_ptr(),
                0,
                0,
                0,
                0,
                picture.texture(),
                picture.array_slice(),
                &part,
            );
            call!(context, 111, fn(),);
        }
        corner.is_awaited = true;
        Some(())
    }

    fn wait(&mut self) {
        let Some(corner) = &mut self.corners[self.next] else {
            return;
        };
        let since = Instant::now();
        while corner.is_awaited && since.elapsed() < PATIENCE {
            if is_there(&self.device, &corner.texture) {
                corner.is_awaited = false;
            } else {
                std::thread::sleep(CHECK);
            }
        }
        corner.is_awaited = false;
    }
}

/// Also when the card is gone, because then nothing ever comes.
fn is_there(device: &SharedDevice, texture: &ComPtr) -> bool {
    let _guard = device.lock();
    let context = &device.context;
    let mut mapped = MappedSubresource::default();
    unsafe {
        let result = call!(
            context,
            14,
            fn(*mut c_void, u32, u32, u32, *mut MappedSubresource) -> HRESULT,
            texture.as_ptr(),
            0,
            D3D11_MAP_READ,
            D3D11_MAP_FLAG_DO_NOT_WAIT,
            &mut mapped,
        );
        if result >= 0 {
            call!(context, 15, fn(*mut c_void, u32), texture.as_ptr(), 0);
        }
        result != DXGI_ERROR_WAS_STILL_DRAWING
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::playback::native::tests::one_picture;

    #[test]
    fn the_card_only_gets_as_many_pictures_as_it_may_have() {
        let Some(device) = SharedDevice::create() else {
            return;
        };
        let Some(picture) = one_picture(&device).and_then(|frame| frame.gpu) else {
            return;
        };
        let mut pace = Pace::new(Arc::clone(&device));
        for _ in 0..5 {
            for _ in 0..GROUP {
                pace.keep(&picture, true);
            }
            let waiting = pace.corners.iter().flatten().filter(|c| c.is_awaited);
            assert_eq!(waiting.count(), AT_ONCE - 1);
        }
        let format = texture_desc(picture.texture()).unwrap().format;
        assert!(pace.corners.iter().flatten().all(|c| c.format == format));
    }
}
