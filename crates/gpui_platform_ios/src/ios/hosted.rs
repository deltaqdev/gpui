//! Windows drawn into a `UIView` that an embedder owns.

use super::{IosDisplay, window::IosWindowState};
use gpui::{
    WindowInsets, WindowVisibility,
    hosted::{
        HostedAttach, HostedNotSupportedError, HostedSurfaceState, HostedTarget,
        PlatformHostedSurface, PresentTiming,
    },
};
use gpui_platform_apple::display_link::{CADisplayLink, DisplayLinkFrames};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_core_foundation::CGRect;
use objc2_quartz_core::CAFrameRateRange;
use objc2_ui_kit::UIView;
use raw_window_handle::RawWindowHandle;
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::{Rc, Weak},
};

/// What a hosted window tracks in place of its own `UIWindow` and view controller.
#[derive(Default)]
pub(super) struct HostedView {
    /// The display link, which pauses while the window has nothing to draw.
    frames: OnceCell<Rc<DisplayLinkFrames>>,
    frozen: Cell<bool>,
    active: Cell<bool>,
    /// Whether a scene was submitted since the last `render_now` began.
    pub(super) drew: Cell<bool>,
    /// Whether to draw when the layer is displayed next.
    pub(super) must_draw: Cell<bool>,
    /// The keyboard's last known frame in screen coordinates, while it is shown.
    pub(super) keyboard_frame: Cell<Option<CGRect>>,
    /// The insets of the last layout.
    pub(super) insets: RefCell<WindowInsets>,
}

impl HostedView {
    pub(super) fn is_active(&self) -> bool {
        self.active.get()
    }

    pub(super) fn is_live(&self) -> bool {
        !self.frozen.get()
    }

    pub(super) fn frames(&self) -> Option<&Rc<DisplayLinkFrames>> {
        self.frames.get()
    }

    pub(super) fn start(
        &self,
        window: Weak<IosWindowState>,
        screen: &IosDisplay,
        main_thread: MainThreadMarker,
    ) {
        let frames = self.frames.get_or_init(|| {
            Rc::new(DisplayLinkFrames::new(
                main_thread,
                |target, selector| {
                    // SAFETY: `DisplayLinkFrames` supplies a target implementing `selector`.
                    let link =
                        unsafe { CADisplayLink::displayLinkWithTarget_selector(target, selector) };
                    // UIKit otherwise caps the link at 60 Hz on ProMotion displays. iPhones
                    // also need `CADisableMinimumFrameDurationOnPhone` in the Info.plist.
                    let maximum = screen.maximum_frames_per_second();
                    link.setPreferredFrameRateRange(CAFrameRateRange {
                        minimum: maximum.min(80.),
                        maximum,
                        preferred: maximum,
                    });
                    link
                },
                move || {
                    if let Some(window) = window.upgrade() {
                        window.request_hosted_frame();
                    }
                },
            ))
        });
        frames.resume();
    }

    pub(super) fn stop(&self) {
        if let Some(frames) = self.frames.get() {
            frames.invalidate();
        }
    }
}

/// Resolves the embedder's view from a target this backend supports.
pub(super) fn container(
    target: &HostedTarget,
) -> Result<Retained<UIView>, HostedNotSupportedError> {
    match (target.handle(), target.attach()) {
        (RawWindowHandle::UiKit(handle), HostedAttach::Child) => {
            // SAFETY: `HostedTarget::new` requires a live view, used on the main thread.
            unsafe { Retained::retain(handle.ui_view.as_ptr().cast::<UIView>()) }
                .ok_or(HostedNotSupportedError)
        }
        (_, HostedAttach::Child | HostedAttach::Adopt) => Err(HostedNotSupportedError),
    }
}

/// Does nothing once its window is closed.
pub(super) struct IosHostedSurface(pub(super) Weak<IosWindowState>);

impl IosHostedSurface {
    fn with<R>(&self, f: impl FnOnce(&IosWindowState, &HostedView) -> R) -> Option<R> {
        let window = self.0.upgrade()?;
        let hosted = window.hosted()?;
        Some(f(&window, hosted))
    }
}

impl PlatformHostedSurface for IosHostedSurface {
    fn state(&self) -> HostedSurfaceState {
        match self.with(|_, hosted| hosted.is_live()) {
            Some(true) => HostedSurfaceState::Live,
            Some(false) | None => HostedSurfaceState::Frozen,
        }
    }

    fn set_state(&self, state: HostedSurfaceState) {
        self.with(|window, hosted| {
            let frozen = state == HostedSurfaceState::Frozen;
            if hosted.frozen.replace(frozen) == frozen {
                return;
            }
            window.set_accessibility_hidden(frozen);
            match (state, hosted.frames()) {
                (HostedSurfaceState::Live, Some(frames)) => frames.resume(),
                (HostedSurfaceState::Frozen, Some(frames)) => frames.stop(),
                (_, None) => {}
            }
            match state {
                HostedSurfaceState::Live => {
                    window.notify_visibility_change(WindowVisibility::Visible);
                    // Catch up on what changed while frozen before the view is shown again.
                    window.draw_at_commit(hosted);
                }
                HostedSurfaceState::Frozen => {
                    window.notify_visibility_change(WindowVisibility::Hidden);
                    window.cancel_touches_when_covered();
                    window.renderer.lock().rest();
                }
            }
        });
    }

    fn set_active(&self, active: bool) {
        self.with(|window, hosted| {
            if hosted.active.replace(active) != active {
                window.notify_active_status_change(active);
            }
        });
    }

    /// Every frame is part of the transaction under way, so the timing makes no difference.
    fn render_now(&self, _timing: PresentTiming, force: bool) -> bool {
        self.with(|window, _| window.render_now(force))
            .unwrap_or(false)
    }

    fn release_frames(&self) -> bool {
        self.with(|window, hosted| !hosted.is_live() && window.renderer.lock().release_frames())
            .unwrap_or(false)
    }
}
