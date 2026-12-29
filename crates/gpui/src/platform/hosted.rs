//! Windows whose content lives in a native view owned by an embedder.
//!
//! Each hosted window follows the appearance of its own view. As with any window, a change
//! updates [`Window::appearance`](crate::Window::appearance) but doesn't draw: views that
//! depend on it refresh from
//! [`Window::observe_window_appearance`](crate::Window::observe_window_appearance).

use raw_window_handle::RawWindowHandle;
use thiserror::Error;

/// The native view a [`WindowKind::Hosted`](crate::WindowKind::Hosted) window draws into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedTarget {
    handle: RawWindowHandle,
    attach: HostedAttach,
}

impl HostedTarget {
    /// Names `handle` as the native view to draw into, used as `attach` says.
    ///
    /// # Safety
    ///
    /// `handle` must refer to a live native view of this process, and the target must
    /// only be used to open a window on the main thread while that view is alive.
    pub unsafe fn new(handle: RawWindowHandle, attach: HostedAttach) -> Self {
        Self { handle, attach }
    }

    /// The embedder's native view.
    pub fn handle(&self) -> RawWindowHandle {
        self.handle
    }

    /// How GPUI uses the native view.
    pub fn attach(&self) -> HostedAttach {
        self.attach
    }
}

/// How GPUI uses the native view of a [`HostedTarget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedAttach {
    /// GPUI adds a view of its own that fills the target and handles input itself.
    Child,
    /// GPUI renders into the target. The embedder forwards size, input and text input.
    Adopt,
}

/// Whether a hosted window draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedSurfaceState {
    /// The window draws on demand and receives input.
    Live,
    /// The last frame stays on screen. Only [`PlatformHostedSurface::render_now`] draws, and
    /// the window itself when the system may have discarded that frame in the background.
    Frozen,
}

/// When a frame drawn by [`PlatformHostedSurface::render_now`] reaches the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentTiming {
    /// As soon as the GPU finishes it, or after an earlier frame that still waits for its
    /// transaction.
    Immediate,
    /// Together with the native layout changes of the current transaction, on platforms
    /// that have one.
    WithTransaction,
}

/// The embedder's control of one hosted window.
///
/// Call these methods on the main thread, outside of GPUI updates. They can call back
/// into the application before returning, and such a callback is lost if the application
/// is already borrowed.
pub trait PlatformHostedSurface {
    /// The state last set with [`Self::set_state`]. Hosted windows open `Live`.
    fn state(&self) -> HostedSurfaceState;

    /// Starts or stops drawing. The window reports itself as hidden while `Frozen`.
    ///
    /// Going `Live` draws what changed in the meantime, so it needs no
    /// [`Self::render_now`] after it. After the background, the window also draws again by
    /// itself once its scene is active.
    fn set_state(&self, state: HostedSurfaceState);

    /// Sets whether this window has the application's focus. Hosted windows open inactive.
    fn set_active(&self, active: bool);

    /// Draws if anything changed, or always when `force` is set, and presents.
    ///
    /// Returns whether a frame was submitted. It is not when the target has no size yet
    /// or the application is being updated.
    fn render_now(&self, timing: PresentTiming, force: bool) -> bool;

    /// Gives back the memory of the frames of a `Frozen` window, for a system that runs short.
    ///
    /// The window shows nothing after that, so call it only while something covers it. Going
    /// `Live` draws again. Returns whether there were any frames to give back.
    fn release_frames(&self) -> bool {
        false
    }
}

/// Returned when a platform can't open a [`WindowKind::Hosted`](crate::WindowKind::Hosted)
/// window for the given target.
#[derive(Debug, Error)]
#[error("hosted windows are not supported on this platform or for this target")]
pub struct HostedNotSupportedError;
