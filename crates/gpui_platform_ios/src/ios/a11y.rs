//! Accessibility on iOS: GPUI's AccessKit tree, exposed through
//! `accesskit_ios`'s [`SubclassingAdapter`].
//!
//! GPUI draws into one Metal view, so UIKit sees no accessibility elements, and
//! the `PlatformWindow::a11y_init` and `a11y_tree_update` defaults do nothing.
//! This module puts an empty, transparent *host* view under the Metal view's
//! other subviews and hands it to the adapter, which swizzles the host's
//! `isAccessibilityElement`, `accessibilityElements` and `accessibilityHitTest:` to
//! answer from the `TreeUpdate`s GPUI pushes through
//! [`PlatformWindow::a11y_tree_update`]. VoiceOver, Switch Control and
//! XCUITest then read the tree like any native view's.
//!
//! The host sits at index 0 and ignores touches, so the keyboard's text view,
//! platform views and web views stay in front of it, and touches still reach
//! the Metal view.
//!
//! `accesskit_ios` makes a node with an action or a value a leaf and hides its
//! descendants, but GPUI nests controls (a row that is a button holds a
//! delete button), so every tree goes through [`lift_nested_controls`] first: the inner
//! controls become the outer one's following siblings, with their own frames.
//!
//! Activation is lazy: the adapter asks GPUI for its tree (the `activation`
//! callback) on the first accessibility query of the window, or when
//! VoiceOver is already running as the host view joins its window. A plain
//! launch builds no tree. GPUI answers that callback with an empty tree and
//! sends the real one with its next frame, so [`Activation`] draws that frame
//! at once: every hosted screen is a window of its own, and each would
//! otherwise answer its first query with nothing on it.
//!
//! Everything here runs on the main thread, which is GPUI's thread on iOS.
//!
//! [`PlatformWindow::a11y_tree_update`]: gpui::PlatformWindow::a11y_tree_update

use super::window::IosWindowState;
use crate::a11y_lift::lift_nested_controls;
use accesskit_ios::SubclassingAdapter;
use gpui::A11yCallbacks;
use gpui::accesskit::{
    self, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Rect, TreeUpdate,
};
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_ui_kit::{NSObjectUIAccessibility as _, UIEvent, UIView, UIViewAutoresizing};
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::{Rc, Weak as RcWeak};

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIAccessibilityHost"]
    struct HostView;

    impl HostView {
        // The adapter overrides `accessibilityHitTest:`, which UIKit does not
        // call, and answers with a container where no element is.
        // `accesskit_ios` 0.3 fixes both:
        // https://github.com/AccessKit/accesskit/pull/888 and
        // https://github.com/AccessKit/accesskit/pull/862.
        #[unsafe(method(accessibilityHitTest:withEvent:))]
        fn accessibility_hit_test(&self, point: CGPoint, _event: Option<&UIEvent>) -> *mut AnyObject {
            // SAFETY: The adapter's subclass implements the method for as long as the
            // adapter exists, and returns an accessibility element or null.
            unsafe {
                if !msg_send![self, respondsToSelector: objc2::sel!(accessibilityHitTest:)] {
                    return std::ptr::null_mut();
                }
                let hit: Option<&AnyObject> = msg_send![self, accessibilityHitTest: point];
                match hit {
                    Some(hit) if msg_send![hit, isAccessibilityElement] => {
                        std::ptr::from_ref(hit).cast_mut()
                    }
                    _ => std::ptr::null_mut(),
                }
            }
        }
    }
);

impl HostView {
    fn new(frame: CGRect, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(());
        // SAFETY: `initWithFrame:` is `UIView`'s designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

/// Where the tree of the frame that an activation draws goes, instead of to
/// the adapter, which is not active yet.
#[derive(Default)]
enum FirstTree {
    #[default]
    NotDrawing,
    Drawing,
    Drawn(TreeUpdate),
}

/// The installed adapter and the host view it subclasses.
pub(super) struct IosA11y {
    adapter: SubclassingAdapter,
    /// Declared after the adapter: the adapter's drop restores the host's class
    /// first, then this reference lets the host go.
    host: Retained<HostView>,
    first_tree: Rc<RefCell<FirstTree>>,
}

impl IosA11y {
    /// Hides the window from assistive technology, whatever is on screen.
    pub(super) fn set_hidden(&self, hidden: bool) {
        self.host
            .setAccessibilityElementsHidden(hidden, self.host.mtm());
    }

    /// Follows the window's scale factor, which the tree's bounds are in.
    pub(super) fn set_scale(&self, scale: f64) {
        self.host.setContentScaleFactor(scale);
    }

    pub(super) fn update(&self, update: TreeUpdate) {
        {
            let mut first_tree = self.first_tree.borrow_mut();
            if !matches!(*first_tree, FirstTree::NotDrawing) {
                *first_tree = FirstTree::Drawn(update);
                return;
            }
        }
        if let Some(events) = self
            .adapter
            .update_if_active(|| prepare(&self.host, update))
        {
            events.raise();
        }
    }
}

impl Drop for IosA11y {
    fn drop(&mut self) {
        self.host.removeFromSuperview();
    }
}

/// Gives the tree's root node the window's bounds when it has none. The
/// initial tree, which an activation returns before the first frame, has a
/// root (`Role::Window`) without bounds, and a hit test needs them. Node
/// bounds are physical pixels from the window's origin; the host view fills
/// the window.
fn with_root_bounds(host: &UIView, mut update: TreeUpdate) -> TreeUpdate {
    let Some(root) = update.tree.as_ref().map(|tree| tree.root) else {
        return update;
    };
    let bounds = host.bounds();
    let scale = host.contentScaleFactor();
    let (width, height) = (bounds.size.width * scale, bounds.size.height * scale);
    for (id, node) in &mut update.nodes {
        if *id == root && node.bounds().is_none() {
            node.set_bounds(Rect {
                x0: 0.0,
                y0: 0.0,
                x1: width,
                y1: height,
            });
        }
    }
    update
}

/// What every tree goes through before the adapter sees it, the initial one
/// and each update: nested controls lifted, root bounds filled in.
fn prepare(host: &UIView, mut update: TreeUpdate) -> TreeUpdate {
    lift_nested_controls(&mut update);
    with_root_bounds(host, update)
}

struct Activation {
    callback: Box<dyn Fn() -> Option<TreeUpdate> + Send + 'static>,
    /// Weak, because the adapter is held by the host's associated object: a strong
    /// reference here would keep the host alive forever.
    host: Weak<HostView>,
    window: RcWeak<IosWindowState>,
    first_tree: Rc<RefCell<FirstTree>>,
}

impl Activation {
    /// Draws a frame, now that GPUI knows accessibility is on, and returns its
    /// tree. `None` when the window cannot draw now, as while it is being
    /// created. The tree then comes with the next frame.
    fn draw_first_tree(&self) -> Option<TreeUpdate> {
        let window = self.window.upgrade()?;
        self.first_tree.replace(FirstTree::Drawing);
        window.draw_for_accessibility();
        match self.first_tree.take() {
            FirstTree::Drawn(update) => Some(update),
            FirstTree::NotDrawing | FirstTree::Drawing => None,
        }
    }
}

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let empty = (self.callback)()?;
        let update = self.draw_first_tree().unwrap_or(empty);
        let host = self.host.load()?;
        Some(prepare(&host, update))
    }
}

struct Action(Box<dyn Fn(ActionRequest) + Send + 'static>);

impl ActionHandler for Action {
    fn do_action(&mut self, request: ActionRequest) {
        // VoiceOver moving to an element is not keyboard focus: on a text field it
        // would raise the keyboard. `accesskit_ios` 0.2.2 stops asking for it:
        // https://github.com/AccessKit/accesskit/pull/815
        if request.action != accesskit::Action::Focus {
            (self.0)(request)
        }
    }
}

struct Deactivation(Box<dyn Fn() + Send + 'static>);

impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        (self.0)()
    }
}

/// Adds the host view under `metal_view`'s subviews and attaches AccessKit's
/// adapter to it. `scale` is GPUI's scale factor: tree bounds are physical
/// pixels and the adapter divides them by the host's `contentScaleFactor`.
pub(super) fn install(
    metal_view: &UIView,
    window: RcWeak<IosWindowState>,
    scale: f64,
    callbacks: A11yCallbacks,
    main_thread: MainThreadMarker,
) -> IosA11y {
    let host = HostView::new(metal_view.bounds(), main_thread);
    host.setUserInteractionEnabled(false);
    host.setAutoresizingMask(
        UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
    );
    host.setContentScaleFactor(scale);
    // At the back: the keyboard's text view, platform views and web views
    // added later (or earlier) stay above it and visible to XCUITest.
    metal_view.insertSubview_atIndex(&host, 0);

    let A11yCallbacks {
        activation,
        action,
        deactivation,
    } = callbacks;
    let first_tree = Rc::<RefCell<FirstTree>>::default();
    // SAFETY: `host` is a live `UIView` and this runs on the main thread (it is
    // called from `PlatformWindow::a11y_init`).
    let adapter = unsafe {
        SubclassingAdapter::new(
            Retained::as_ptr(&host) as *mut c_void,
            Activation {
                callback: activation,
                host: Weak::from_retained(&host),
                window,
                first_tree: first_tree.clone(),
            },
            Action(action),
            Deactivation(deactivation),
        )
    };
    IosA11y {
        adapter,
        host,
        first_tree,
    }
}
