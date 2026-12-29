//! A layer whose contents are frames of our own, for iOS.
//!
//! A `CAMetalLayer` owns at most three drawables. While glass animates, iOS composites a refresh
//! later than usual and keeps each frame for a refresh longer, and it goes on doing so for a second
//! or more afterwards. All three are taken then, `nextDrawable` blocks the main thread, and only two
//! of three refreshes show a new frame. UIKit's own views have no such limit. Neither do the frames
//! here: there are as many as iOS holds on to, and one that is still on the screen is never waited for.

use std::{
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use block2::RcBlock;
use gpui::{DevicePixels, Size};
use objc2::{
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfaceColorSpace,
    kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use objc2_metal::{
    MTLCommandBuffer, MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};
use objc2_quartz_core::{CALayer, CATransaction};
use parking_lot::{Condvar, Mutex};

/// One on the screen, two on their way there, one being drawn, and one to spare.
const MOST_FRAMES: usize = 5;
/// What an idle layer keeps ready, as many as a `CAMetalLayer`.
const IDLE_FRAMES: usize = 3;
/// iOS marks a frame as its own only once it has taken it over, so the last ones shown may still
/// look unused.
const JUST_SHOWN: usize = 2;
/// iOS composites a frame only once the GPU is done with it. Handed over before that, the frame
/// costs iOS a good part of its own time for a refresh, and it falls a refresh behind as soon as
/// something moves. The GPU takes 1 to 3 ms, so the main thread waits for it, but no longer than this.
const LONGEST_WAIT: Duration = Duration::from_millis(4);
const BYTES_PER_PIXEL: usize = 4;

static SHOWN: AtomicU64 = AtomicU64::new(0);

/// How many frames all layers of the process have shown.
pub fn frames_shown() -> u64 {
    SHOWN.load(Ordering::Relaxed)
}

pub(crate) struct FrameLayer {
    layer: Retained<CALayer>,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    size: Size<DevicePixels>,
    /// The ones shown longest ago first.
    frames: Vec<Frame>,
}

pub(crate) struct Frame {
    surface: CFRetained<IOSurfaceRef>,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    drawing: Arc<Drawing>,
}

#[derive(Default)]
struct Drawing {
    is_under_way: Mutex<bool>,
    ended: Condvar,
}

impl Frame {
    pub(crate) fn texture(&self) -> &ProtocolObject<dyn MTLTexture> {
        &self.texture
    }

    fn is_free(&self) -> bool {
        !*self.drawing.is_under_way.lock() && !self.surface.is_in_use()
    }

    /// Commits `commands`, which draw into this frame, and gives the GPU the time to run them.
    pub(crate) fn draw(&self, commands: &ProtocolObject<dyn MTLCommandBuffer>) {
        *self.drawing.is_under_way.lock() = true;
        let drawing = self.drawing.clone();
        let ended = RcBlock::new(move |_: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            *drawing.is_under_way.lock() = false;
            drawing.ended.notify_one();
        });
        // SAFETY: Metal copies the block, and what it holds can be used on any thread.
        unsafe { commands.addCompletedHandler(RcBlock::as_ptr(&ended)) };
        commands.commit();
        // Without this iOS might not know that the GPU has the frame, and show it too soon.
        commands.waitUntilScheduled();
        let mut is_under_way = self.drawing.is_under_way.lock();
        if *is_under_way {
            self.drawing.ended.wait_for(&mut is_under_way, LONGEST_WAIT);
        }
    }
}

impl FrameLayer {
    pub(crate) fn new(
        layer: Retained<CALayer>,
        device: Retained<ProtocolObject<dyn MTLDevice>>,
    ) -> Self {
        Self {
            layer,
            device,
            size: Size::default(),
            frames: Vec::new(),
        }
    }

    pub(crate) fn layer(&self) -> &CALayer {
        &self.layer
    }

    pub(crate) fn size(&self) -> Size<DevicePixels> {
        self.size
    }

    pub(crate) fn set_size(&mut self, size: Size<DevicePixels>) {
        if self.size != size {
            self.size = size;
            // The layer goes on holding the one it shows.
            self.frames.clear();
        }
    }

    /// A frame to draw into, or `None` while iOS holds all of them. Never waits.
    pub(crate) fn take(&mut self) -> Result<Option<Frame>> {
        let older = self.frames.len().saturating_sub(JUST_SHOWN);
        if let Some(index) = self.frames[..older].iter().position(Frame::is_free) {
            return Ok(Some(self.frames.remove(index)));
        }
        if self.frames.len() >= MOST_FRAMES {
            return Ok(None);
        }
        self.new_frame().map(Some)
    }

    /// Shows `frame`, which has been drawn, with the Core Animation transaction under way. The last
    /// one shown in a transaction is the one that appears.
    pub(crate) fn show(&mut self, frame: Frame) {
        let surface: &AnyObject = AsRef::<AnyObject>::as_ref(&*frame.surface);
        CATransaction::begin();
        // Inside of a UIKit animation the old frame would fade into the new one.
        CATransaction::setDisableActions(true);
        // SAFETY: Core Animation takes an IOSurface as a layer's contents.
        unsafe { self.layer.setContents(Some(surface)) };
        CATransaction::commit();
        SHOWN.fetch_add(1, Ordering::Relaxed);
        self.frames.push(frame);
    }

    /// Lets go of the frames that only a busy screen needs.
    pub(crate) fn rest(&mut self) {
        while self.frames.len() > IDLE_FRAMES {
            self.frames.remove(0);
        }
    }

    /// Lets go of every frame, also of the one it shows. Returns whether it showed one.
    pub(crate) fn release(&mut self) -> bool {
        self.frames.clear();
        // SAFETY: only asks whether there are any.
        let showed_one = unsafe { self.layer.contents() }.is_some();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: a layer may have no contents.
        unsafe { self.layer.setContents(None) };
        CATransaction::commit();
        showed_one
    }

    fn new_frame(&self) -> Result<Frame> {
        let (width, height) = (self.size.width.0, self.size.height.0);
        ensure!(width > 0 && height > 0, "a frame of {width} x {height}");
        let (width, height) = (width as usize, height as usize);
        let surface = new_surface(width, height)?;
        // SAFETY: the descriptor is new, and the sizes are those of the surface.
        let texture = unsafe {
            let descriptor =
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    MTLPixelFormat::BGRA8Unorm,
                    width,
                    height,
                    false,
                );
            descriptor.setUsage(MTLTextureUsage::RenderTarget);
            descriptor.setStorageMode(MTLStorageMode::Shared);
            self.device
                .newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, 0)
        }
        .context("a texture of an IOSurface")?;
        Ok(Frame {
            surface,
            texture,
            drawing: Arc::default(),
        })
    }
}

fn new_surface(width: usize, height: usize) -> Result<CFRetained<IOSurfaceRef>> {
    // SAFETY: constants of the system, and a dictionary of what `IOSurfaceCreate` documents.
    unsafe {
        let bytes_per_row =
            IOSurfaceRef::align_property(kIOSurfaceBytesPerRow, width * BYTES_PER_PIXEL);
        let pixel_format = i32::from_be_bytes(*b"BGRA");
        let keys: [&CFString; 5] = [
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfacePixelFormat,
            kIOSurfaceBytesPerElement,
            kIOSurfaceBytesPerRow,
        ];
        let values = [
            CFNumber::new_i64(width as i64),
            CFNumber::new_i64(height as i64),
            CFNumber::new_i32(pixel_format),
            CFNumber::new_i64(BYTES_PER_PIXEL as i64),
            CFNumber::new_i64(bytes_per_row as i64),
        ];
        let values: Vec<&CFNumber> = values.iter().map(|value| &**value).collect();
        let properties = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &values);
        let surface = IOSurfaceRef::new(properties.as_opaque()).context("an IOSurface")?;
        surface.set_value(
            kIOSurfaceColorSpace,
            AsRef::<CFType>::as_ref(kCGColorSpaceSRGB),
        );
        Ok(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;
    use objc2_metal::{MTLCommandQueue, MTLCreateSystemDefaultDevice};

    fn frame_layer() -> Option<FrameLayer> {
        let mut frame_layer = FrameLayer::new(CALayer::new(), MTLCreateSystemDefaultDevice()?);
        frame_layer.set_size(size(DevicePixels(30), DevicePixels(20)));
        Some(frame_layer)
    }

    fn show_next(frame_layer: &mut FrameLayer) -> CFRetained<IOSurfaceRef> {
        let frame = frame_layer.take().unwrap().expect("a free frame");
        let surface = frame.surface.clone();
        frame_layer.show(frame);
        surface
    }

    #[test]
    fn a_frame_is_drawn_into_again_only_once_two_others_were_shown_after_it() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        let shown_before = frames_shown();
        let surfaces: Vec<_> = (0..4).map(|_| show_next(&mut frame_layer)).collect();
        assert!(surfaces[0] != surfaces[1] && surfaces[1] != surfaces[2]);
        assert!(surfaces[0] != surfaces[2]);
        assert!(surfaces[3] == surfaces[0]);
        assert!(frames_shown() - shown_before >= 4);
        // SAFETY: only asks whether there are any.
        assert!(unsafe { frame_layer.layer().contents() }.is_some());
    }

    #[test]
    fn frames_that_ios_holds_are_left_alone_and_never_waited_for() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        for _ in 0..MOST_FRAMES {
            show_next(&mut frame_layer).increment_use_count();
        }
        assert_eq!(frame_layer.frames.len(), MOST_FRAMES);
        assert!(frame_layer.take().unwrap().is_none());

        frame_layer.frames[1].surface.decrement_use_count();
        let free = frame_layer.frames[1].surface.clone();
        assert!(show_next(&mut frame_layer) == free);
    }

    #[test]
    fn an_idle_layer_keeps_the_frames_shown_last() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        for _ in 0..MOST_FRAMES {
            show_next(&mut frame_layer).increment_use_count();
        }
        let last = frame_layer.frames[MOST_FRAMES - 1].surface.clone();
        frame_layer.rest();
        assert_eq!(frame_layer.frames.len(), IDLE_FRAMES);
        assert!(frame_layer.frames[IDLE_FRAMES - 1].surface == last);
    }

    #[test]
    fn a_released_layer_holds_nothing_until_it_shows_the_next_frame() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        assert!(!frame_layer.release());
        show_next(&mut frame_layer);
        // A covered layer that got another size holds only the frame it shows.
        frame_layer.set_size(size(DevicePixels(20), DevicePixels(30)));
        assert!(frame_layer.release());
        // SAFETY: only asks whether there are any.
        let has_contents = |layer: &CALayer| unsafe { layer.contents() }.is_some();
        assert!(!has_contents(frame_layer.layer()) && frame_layer.frames.is_empty());
        assert!(!frame_layer.release());
        show_next(&mut frame_layer);
        assert!(has_contents(frame_layer.layer()));
    }

    #[test]
    fn another_size_starts_with_new_frames() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        show_next(&mut frame_layer);
        frame_layer.set_size(frame_layer.size());
        assert_eq!(frame_layer.frames.len(), 1);
        frame_layer.set_size(size(DevicePixels(20), DevicePixels(30)));
        assert!(frame_layer.frames.is_empty());
        let frame = frame_layer.take().unwrap().unwrap();
        assert_eq!(
            (frame.texture().width(), frame.texture().height()),
            (20, 30)
        );
        let surface = show_next(&mut frame_layer);
        assert_eq!((surface.width(), surface.height()), (20, 30));
        assert!(surface.bytes_per_row() >= 20 * BYTES_PER_PIXEL);
    }

    #[test]
    fn a_frame_is_free_again_once_the_gpu_is_done_with_it() {
        let Some(mut frame_layer) = frame_layer() else {
            return;
        };
        let queue = frame_layer.device.newCommandQueue().unwrap();
        let commands = queue.commandBuffer().unwrap();
        let frame = frame_layer.take().unwrap().unwrap();
        *frame.drawing.is_under_way.lock() = true;
        assert!(!frame.is_free());
        frame.draw(&commands);
        commands.waitUntilCompleted();
        assert!(frame.is_free());
    }
}
