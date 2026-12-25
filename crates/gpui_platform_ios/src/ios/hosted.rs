//! Windows drawn into a `UIView` that an embedder owns.

use super::window::{IosWindowState, MetalView};
use gpui::{
    WindowVisibility,
    hosted::{
        HostedAttach, HostedNotSupportedError, HostedSurfaceState, HostedTarget,
        PlatformHostedSurface, PresentTiming,
    },
};
use objc2::{rc::Retained, sel};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::CADisplayLink;
use objc2_ui_kit::UIView;
use raw_window_handle::RawWindowHandle;
use std::{
    cell::{Cell, RefCell},
    rc::Weak,
};

/// What a hosted window tracks in place of its own `UIWindow` and view controller.
#[derive(Default)]
pub(super) struct HostedView {
    // The link retains the Metal view, so closing the window has to invalidate it.
    display_link: RefCell<Option<Retained<CADisplayLink>>>,
    frozen: Cell<bool>,
    active: Cell<bool>,
    /// Whether a scene was submitted since `render_now` last cleared this.
    pub(super) drew: Cell<bool>,
    /// The keyboard's last known frame in screen coordinates, while it is shown.
    pub(super) keyboard_frame: Cell<Option<CGRect>>,
}

impl HostedView {
    pub(super) fn is_active(&self) -> bool {
        self.active.get()
    }

    pub(super) fn is_live(&self) -> bool {
        !self.frozen.get()
    }

    pub(super) fn start(&self, view: &MetalView) {
        // SAFETY: `MetalView` implements `renderFrame:` with a display link argument.
        let display_link = unsafe {
            let display_link =
                CADisplayLink::displayLinkWithTarget_selector(view, sel!(renderFrame:));
            display_link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
            display_link
        };
        *self.display_link.borrow_mut() = Some(display_link);
    }

    pub(super) fn stop(&self) {
        if let Some(display_link) = self.display_link.borrow_mut().take() {
            display_link.invalidate();
        }
    }

    fn set_paused(&self, paused: bool) {
        if let Some(display_link) = &*self.display_link.borrow() {
            display_link.setPaused(paused);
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
            let (frozen, visibility) = match state {
                HostedSurfaceState::Live => (false, WindowVisibility::Visible),
                HostedSurfaceState::Frozen => (true, WindowVisibility::Hidden),
            };
            hosted.frozen.set(frozen);
            hosted.set_paused(frozen);
            window.notify_visibility_change(visibility);
        });
    }

    fn set_active(&self, active: bool) {
        self.with(|window, hosted| {
            if hosted.active.replace(active) != active {
                window.notify_active_status_change(active);
            }
        });
    }

    fn render_now(&self, timing: PresentTiming, force: bool) -> bool {
        self.with(|window, _| window.render_now(timing, force))
            .unwrap_or(false)
    }
}
