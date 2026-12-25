use super::{TestWindow, TestWindowState};
use crate::{
    RequestFrameOptions, WindowVisibility,
    hosted::{HostedSurfaceState, PlatformHostedSurface, PresentTiming},
};
use parking_lot::Mutex;
use std::rc::Rc;

/// The simulated counterpart of a backend's hosted surface.
pub(super) struct TestHostedSurface(pub(super) Rc<Mutex<TestWindowState>>);

impl PlatformHostedSurface for TestHostedSurface {
    fn state(&self) -> HostedSurfaceState {
        match self.0.lock().visibility {
            WindowVisibility::Visible => HostedSurfaceState::Live,
            WindowVisibility::Hidden => HostedSurfaceState::Frozen,
        }
    }

    fn set_state(&self, state: HostedSurfaceState) {
        if self.state() == state {
            return;
        }
        let visibility = match state {
            HostedSurfaceState::Live => WindowVisibility::Visible,
            HostedSurfaceState::Frozen => WindowVisibility::Hidden,
        };
        let callback = {
            let mut window = self.0.lock();
            window.visibility = visibility;
            window.visibility_callback.take()
        };
        if let Some(mut callback) = callback {
            callback(visibility);
            self.0.lock().visibility_callback = Some(callback);
        }
    }

    fn set_active(&self, active: bool) {
        let callback = {
            let mut window = self.0.lock();
            if window.is_active == active {
                return;
            }
            window.is_active = active;
            window.active_status_change_callback.take()
        };
        if let Some(mut callback) = callback {
            callback(active);
            self.0.lock().active_status_change_callback = Some(callback);
        }
    }

    fn render_now(&self, _timing: PresentTiming, force: bool) -> bool {
        let draws = self.0.lock().draw_count;
        TestWindow(self.0.clone()).simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            force_render: force,
            ..Default::default()
        });
        self.0.lock().draw_count > draws
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, IntoElement, ParentElement as _, Render, TestAppContext, Window,
        WindowKind, WindowOptions, div,
        hosted::{HostedAttach, HostedTarget},
    };
    use raw_window_handle::{RawWindowHandle, UiKitWindowHandle};
    use std::ptr::NonNull;

    struct Counter {
        count: usize,
        renders: usize,
    }

    impl Render for Counter {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div().child(self.count.to_string())
        }
    }

    fn hosted_kind() -> WindowKind {
        let handle = RawWindowHandle::UiKit(UiKitWindowHandle::new(NonNull::dangling()));
        // SAFETY: The test platform never reads the handle.
        WindowKind::Hosted(unsafe { HostedTarget::new(handle, HostedAttach::Child) })
    }

    fn open(
        cx: &mut TestAppContext,
        kind: WindowKind,
    ) -> (
        crate::WindowHandle<Counter>,
        Option<Rc<dyn PlatformHostedSurface>>,
    ) {
        let options = WindowOptions {
            kind,
            ..Default::default()
        };
        let window = cx.update(|cx| {
            cx.open_window(options, |_, cx| {
                cx.new(|_| Counter {
                    count: 0,
                    renders: 0,
                })
            })
        });
        cx.run_until_parked();
        let window = futures::executor::block_on(window).unwrap();
        let surface = window
            .update(cx, |_, window, _| window.hosted_surface())
            .unwrap();
        (window, surface)
    }

    #[crate::test]
    fn only_hosted_windows_have_a_surface(cx: &mut TestAppContext) {
        assert!(open(cx, WindowKind::Normal).1.is_none());
        assert!(open(cx, hosted_kind()).1.is_some());
    }

    #[crate::test]
    fn state_and_focus_follow_the_embedder(cx: &mut TestAppContext) {
        let (window, surface) = open(cx, hosted_kind());
        let surface = surface.unwrap();
        assert_eq!(surface.state(), HostedSurfaceState::Live);

        surface.set_active(true);
        surface.set_state(HostedSurfaceState::Frozen);
        assert_eq!(surface.state(), HostedSurfaceState::Frozen);
        window
            .update(cx, |_, window, _| {
                assert!(window.is_window_active());
                assert_eq!(window.visibility(), WindowVisibility::Hidden);
            })
            .unwrap();
    }

    #[crate::test]
    fn render_now_draws_changes_while_frozen(cx: &mut TestAppContext) {
        let (window, surface) = open(cx, hosted_kind());
        let surface = surface.unwrap();
        surface.set_state(HostedSurfaceState::Frozen);
        let renders = window.read_with(cx, |view, _| view.renders).unwrap();

        window
            .update(cx, |view, _, cx| {
                view.count += 1;
                cx.notify();
            })
            .unwrap();
        assert!(surface.render_now(PresentTiming::WithTransaction, false));
        window
            .read_with(cx, |view, _| assert_eq!(view.renders, renders + 1))
            .unwrap();
    }

    #[crate::test]
    fn render_now_reports_that_it_could_not_draw_during_an_update(cx: &mut TestAppContext) {
        let (window, surface) = open(cx, hosted_kind());
        let surface = surface.unwrap();
        window
            .update(cx, |_, _, _| {
                assert!(!surface.render_now(PresentTiming::Immediate, true));
            })
            .unwrap();
        assert!(surface.render_now(PresentTiming::Immediate, true));
    }
}
