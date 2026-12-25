//! BGRA framebuffers shared through IOSurface: a producer thread writes them in
//! place and three `surface` elements show them, without copying the pixels.
//!
//! The producer can also be another process: it sends its IOSurface over XPC or
//! a Mach port, and `CVPixelBufferCreateWithIOSurface` wraps it for `surface`.
//!
//! The mode button switches between three buffers in rotation and one buffer,
//! which tears because the GPU reads while the producer writes.

#[cfg(target_os = "macos")]
#[path = "example_support/fonts.rs"]
mod example_support;

#[cfg(target_os = "macos")]
fn main() {
    example::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The shared_framebuffer example is only available on macOS.");
}

#[cfg(target_os = "macos")]
mod example {
    use std::ptr::{self, NonNull};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use gpui::{
        App, Bounds, Context, ObjectFit, SharedString, Window, WindowBounds, WindowOptions, div,
        prelude::*, px, rgb, size, surface,
    };
    use gpui_platform::application;
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType};
    use objc2_core_video::{
        CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress,
        CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
        CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
        kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
        kCVPixelFormatType_32BGRA, kCVReturnSuccess,
    };
    use parking_lot::Mutex;

    use crate::example_support;

    const WIDTH: usize = 640;
    const HEIGHT: usize = 400;
    const FRAME_INTERVAL: Duration = Duration::from_millis(16);

    /// The pixel buffer handed to the producer thread.
    struct SharedBuffer(CFRetained<CVPixelBuffer>);

    // SAFETY: CoreVideo retains and releases pixel buffers atomically, and the
    // UI thread only reads the buffer's fixed size. The producer is the only CPU
    // writer of its pixels.
    unsafe impl Send for SharedBuffer {}
    // SAFETY: See the `Send` impl above.
    unsafe impl Sync for SharedBuffer {}

    struct Producer {
        buffers: [SharedBuffer; 3],
        rotation: Mutex<Rotation>,
        triple_buffered: AtomicBool,
        frames: AtomicU64,
        running: AtomicBool,
    }

    /// Which buffers are taken, as indices into `buffers`. One lock covers them
    /// all, so the producer can't pick a buffer while the UI is taking it.
    #[derive(Default)]
    struct Rotation {
        /// The newest finished buffer, which the UI draws next.
        front: usize,
        /// The buffer the UI drew last.
        last: usize,
        /// The buffer the UI drew before `last`, which the GPU may still be
        /// reading: the renderer does not wait for a frame to finish.
        previous: usize,
    }

    impl Rotation {
        /// The buffer for the UI to draw now.
        fn take_front(&mut self) -> usize {
            if self.front != self.last {
                self.previous = self.last;
                self.last = self.front;
            }
            self.front
        }

        /// The buffer for the producer to write, if one is free.
        fn free(&self) -> Option<usize> {
            (0..3).find(|index| ![self.front, self.last, self.previous].contains(index))
        }
    }

    struct FramebufferDemo {
        buffers: [CFRetained<CVPixelBuffer>; 3],
        producer: Arc<Producer>,
        started: Instant,
    }

    impl FramebufferDemo {
        fn new() -> Self {
            let buffers = [(); 3].map(|_| framebuffer(WIDTH, HEIGHT));
            let producer = Arc::new(Producer {
                buffers: buffers.clone().map(SharedBuffer),
                rotation: Mutex::default(),
                triple_buffered: AtomicBool::new(true),
                frames: AtomicU64::new(0),
                running: AtomicBool::new(true),
            });
            thread::spawn({
                let producer = producer.clone();
                move || produce(&producer)
            });
            Self {
                buffers,
                producer,
                started: Instant::now(),
            }
        }

        fn stats(&self) -> Vec<(SharedString, SharedString)> {
            let frames = self.producer.frames.load(Ordering::Relaxed);
            let seconds = self.started.elapsed().as_secs_f64().max(0.001);
            let buffer = &self.buffers[0];
            let row = CVPixelBufferGetBytesPerRow(buffer);
            let frame_bytes = row * CVPixelBufferGetHeight(buffer);
            let mode = if self.producer.triple_buffered.load(Ordering::Relaxed) {
                "three: shown, in flight, being written"
            } else {
                "one, written while the GPU reads it"
            };
            vec![
                (
                    "buffers".into(),
                    format!("{WIDTH} × {HEIGHT} BGRA, allocated once").into(),
                ),
                ("in use".into(), mode.into()),
                (
                    "bytes per row".into(),
                    format!("{row} ({} pixel + {} padding)", WIDTH * 4, row - WIDTH * 4).into(),
                ),
                (
                    "frames written in place".into(),
                    format!("{frames} ({:.0} per second)", frames as f64 / seconds).into(),
                ),
                (
                    "pixel bytes GPUI copies".into(),
                    "0: the GPU samples the IOSurface".into(),
                ),
                (
                    "bytes an image upload would copy".into(),
                    format!("{:.1} MB per frame", frame_bytes as f64 / 1_000_000.0).into(),
                ),
            ]
        }
    }

    /// An IOSurface-backed, Metal-compatible BGRA pixel buffer.
    fn framebuffer(width: usize, height: usize) -> CFRetained<CVPixelBuffer> {
        // SAFETY: CoreVideo initializes these keys before any of its functions can be called.
        let (surface_properties_key, metal_compatibility_key) = unsafe {
            (
                kCVPixelBufferIOSurfacePropertiesKey,
                kCVPixelBufferMetalCompatibilityKey,
            )
        };
        let surface_properties = CFDictionary::<CFType, CFType>::empty();
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[surface_properties_key, metal_compatibility_key],
            &[&surface_properties, CFBoolean::new(true)],
        );
        let mut buffer = ptr::null_mut();
        // SAFETY: The attributes are a live dictionary and the output pointer is writable.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                width,
                height,
                kCVPixelFormatType_32BGRA,
                Some(attributes.as_opaque()),
                NonNull::from(&mut buffer),
            )
        };
        assert_eq!(status, kCVReturnSuccess, "creating a pixel buffer");
        let buffer = NonNull::new(buffer).expect("CoreVideo returned no pixel buffer");
        // SAFETY: The successful create call transfers ownership of this non-null buffer.
        unsafe { CFRetained::from_raw(buffer) }
    }

    /// Writes a moving pattern until the window closes: into the free buffer when
    /// triple buffered, else into the buffer on screen.
    fn produce(producer: &Producer) {
        let mut tick = 0usize;
        while producer.running.load(Ordering::Relaxed) {
            if producer.triple_buffered.load(Ordering::Relaxed) {
                let free = producer.rotation.lock().free();
                let Some(free) = free else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                draw(&producer.buffers[free].0, tick);
                producer.rotation.lock().front = free;
            } else {
                let front = producer.rotation.lock().front;
                draw(&producer.buffers[front].0, tick);
            }
            producer.frames.fetch_add(1, Ordering::Relaxed);
            tick = tick.wrapping_add(1);
            thread::sleep(FRAME_INTERVAL);
        }
    }

    fn draw(buffer: &CVPixelBuffer, tick: usize) {
        let (width, height) = (
            CVPixelBufferGetWidth(buffer),
            CVPixelBufferGetHeight(buffer),
        );
        // SAFETY: The buffer is a live, non-planar pixel buffer.
        let status =
            unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::empty()) };
        assert_eq!(status, kCVReturnSuccess, "locking a pixel buffer");
        let row = CVPixelBufferGetBytesPerRow(buffer);
        // SAFETY: While the buffer is locked, its base address points at `row * height`
        // writable bytes, and this thread is their only CPU writer.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(
                CVPixelBufferGetBaseAddress(buffer).cast::<u8>(),
                row * height,
            )
        };
        for y in 0..height {
            for x in 0..width {
                let at = y * row + x * 4;
                let wave = ((x + tick * 3) ^ (y + tick)) as u8;
                pixels[at..at + 4].copy_from_slice(&[
                    wave,
                    (y * 255 / height) as u8,
                    (x * 255 / width) as u8,
                    255,
                ]);
            }
        }
        // SAFETY: The buffer was locked above with the same flags.
        unsafe { CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::empty()) };
    }

    impl Drop for FramebufferDemo {
        fn drop(&mut self) {
            self.producer.running.store(false, Ordering::Relaxed);
        }
    }

    impl Render for FramebufferDemo {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            // The pixels change on another thread; ask for the next frame to show them.
            window.request_animation_frame();
            let front = self.producer.rotation.lock().take_front();
            let buffer = self.buffers[front].clone();
            let triple_buffered = self.producer.triple_buffered.load(Ordering::Relaxed);
            let view = |label: &'static str, fit: ObjectFit, width: f32, height: f32| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(0x9a9a9a)).child(label))
                    .child(
                        // Cover paints past the element's bounds, so the parent clips it.
                        div()
                            .overflow_hidden()
                            .w(px(width))
                            .h(px(height))
                            .bg(rgb(0x000000))
                            .child(surface(buffer.clone()).object_fit(fit).size_full()),
                    )
            };
            div()
                .flex()
                .flex_col()
                .gap_4()
                .p_4()
                .size_full()
                .bg(rgb(0x1e1e1e))
                .text_color(rgb(0xe0e0e0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child("IOSurfaces written in place, shown three times")
                        .child(
                            div()
                                .id("mode")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(0x3a3a3a))
                                .hover(|style| style.bg(rgb(0x4a4a4a)))
                                .cursor_pointer()
                                .child(if triple_buffered {
                                    "Triple buffered"
                                } else {
                                    "Single buffer (tears)"
                                })
                                .on_click(cx.listener(|demo, _, _, _| {
                                    demo.producer
                                        .triple_buffered
                                        .fetch_xor(true, Ordering::Relaxed);
                                })),
                        ),
                )
                .child(view("contain", ObjectFit::Contain, 480., 300.))
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .child(view("cover", ObjectFit::Cover, 140., 140.))
                        .child(view("fill", ObjectFit::Fill, 220., 80.)),
                )
                .child(div().flex().flex_col().gap_1().text_sm().children(
                    self.stats().into_iter().map(|(name, value)| {
                        div()
                            .flex()
                            .gap_2()
                            .child(div().w(px(240.)).text_color(rgb(0x9a9a9a)).child(name))
                            .child(value)
                    }),
                ))
        }
    }

    pub(super) fn run() {
        application().run(|cx: &mut App| {
            if !example_support::load_fonts(cx) {
                return;
            }
            let bounds = Bounds::centered(None, size(px(560.), px(800.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| FramebufferDemo::new()),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    }
}
