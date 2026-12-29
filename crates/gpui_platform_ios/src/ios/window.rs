//! iOS Window implementation using UIWindow and UIViewController.
//!
//! iOS windows are fundamentally different from desktop windows:
//! - Always fullscreen (or split-screen on iPad)
//! - No title bar or window chrome
//! - Touch-based input
//! - Safe area insets for notch/home indicator
//!
//! The window is backed by a UIWindow containing a UIViewController
//! whose view's layer shows the frames.

use super::events::*;
use super::hosted::{self, HostedView, IosHostedSurface};
use super::text_input::TextInputView;
use super::text_selection::TextSelectionView;
use super::{CallbackSlot, IosDisplay, platform::IosPlatformState};
use crate::active_touches::ActiveTouches;
use gpui::{
    AnyWindowHandle, BackGestureEvent, BackGesturePhase, Bounds, Capslock, Corners, DevicePixels,
    DispatchEventResult, DisplayId, Edges, GpuSpecs, Modifiers, Pixels, PlatformAtlas,
    PlatformDisplay, PlatformInput, PlatformInputHandler, PlatformSelectableText, PlatformWindow,
    Point, PromptButton, PromptLevel, RequestFrameOptions, Scene, Size, TextInputConfiguration,
    TextInputStateChange, TouchEvent, TouchId, TouchPhase, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowInsets, WindowKind,
    WindowParams, WindowVisibility, hosted::PlatformHostedSurface, px, size,
};
use gpui_platform_apple::{main_thread_marker, metal_renderer::MetalRenderer};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSObjectProtocol, NSSet, NSValue,
};
use objc2_quartz_core::CALayer;
use objc2_ui_kit::{
    NSValueUIGeometryExtensions, UIKeyboardFrameEndUserInfoKey,
    UIKeyboardWillChangeFrameNotification, UIKeyboardWillHideNotification, UIStatusBarStyle,
};
use objc2_ui_kit::{
    UICoordinateSpace, UICornerConfiguration, UICornerRadius, UIEvent, UIGestureRecognizer,
    UIGestureRecognizerDelegate, UIPanGestureRecognizer, UIRectCorner, UIRectEdge,
    UISceneDidActivateNotification, UISceneWillEnterForegroundNotification, UIScreen,
    UIScreenEdgePanGestureRecognizer, UIScrollTypeMask, UITouch, UITraitCollection,
    UITraitEnvironment, UIUserInterfaceLayoutDirection, UIUserInterfaceStyle, UIView,
    UIViewAutoresizing, UIViewController, UIWindow, UIWindowScene,
};
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, UiKitDisplayHandle, UiKitWindowHandle};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
    sync::Arc,
    time::Instant,
};

const KEYBOARD_DISMISS_DISTANCE: Pixels = px(24.);

#[derive(Clone, Copy)]
struct KeyboardDismissTouch {
    id: TouchId,
    start_position: Point<Pixels>,
}

/// Global storage for the current status bar style.
/// 0 = default (dark content), 1 = light content.
/// Accessed from the main thread only.
static STATUS_BAR_STYLE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[derive(Default)]
pub(super) struct WindowReference(pub(super) RefCell<Weak<IosWindowState>>);

impl WindowReference {
    pub(super) fn with_window<R>(&self, callback: impl FnOnce(&IosWindowState) -> R) -> Option<R> {
        let window = self.0.borrow().upgrade()?;
        // Keep callback storage and native objects alive even if the callback
        // synchronously closes the platform window.
        Some(callback(&window))
    }
}

define_class!(
    #[unsafe(super = UIViewController)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIViewController"]
    #[ivars = WindowReference]
    struct ViewController;

    impl ViewController {
        #[unsafe(method(preferredStatusBarStyle))]
        fn preferred_status_bar_style(&self) -> UIStatusBarStyle {
            let style = STATUS_BAR_STYLE.load(std::sync::atomic::Ordering::Relaxed);
            if style == 1 {
                UIStatusBarStyle::LightContent
            } else {
                UIStatusBarStyle::DarkContent
            }
        }

        #[unsafe(method(viewDidLayoutSubviews))]
        fn view_did_layout_subviews(&self) {
            unsafe {
                let _: () = msg_send![super(self), viewDidLayoutSubviews];
            }
            self.ivars().with_window(IosWindowState::handle_layout_change);
        }
    }
);

impl ViewController {
    fn new(main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(WindowReference::default());
        unsafe { msg_send![super(this), init] }
    }
}

/// Set the iOS status bar content style (light or dark text/icons).
///
/// This updates the stored style and asks the root view controller
/// to re-query `preferredStatusBarStyle`.
pub fn set_status_bar_style(style: crate::StatusBarContentStyle) {
    use crate::StatusBarContentStyle;

    let value = match style {
        StatusBarContentStyle::Light => 1,
        StatusBarContentStyle::Dark => 0,
    };
    STATUS_BAR_STYLE.store(value, std::sync::atomic::Ordering::Relaxed);

    // This public free function predates explicit platform ownership.
    // Keep its single-application behavior without making runtime events global.
    if let Some(platform) = super::application::current_platform() {
        platform.application.with_windows(|window| {
            if let ViewOwner::Window {
                view_controller, ..
            } = &window.owner
            {
                view_controller.setNeedsStatusBarAppearanceUpdate();
            }
        });
    }
}

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIMetalView"]
    #[ivars = WindowReference]
    pub(super) struct MetalView;

    unsafe impl NSObjectProtocol for MetalView {}

    impl MetalView {
        // `ViewController` reports layout for windows that own their view controller.
        #[unsafe(method(layoutSubviews))]
        fn layout_subviews(&self) {
            unsafe {
                let _: () = msg_send![super(self), layoutSubviews];
            }
            self.ivars().with_window(IosWindowState::handle_hosted_layout);
        }

        #[unsafe(method(displayLayer:))]
        fn display_layer(&self, _layer: &CALayer) {
            self.ivars().with_window(IosWindowState::display_hosted_layer);
        }

        #[unsafe(method(didMoveToWindow))]
        fn did_move_to_window(&self) {
            unsafe {
                let _: () = msg_send![super(self), didMoveToWindow];
            }
            // Moving to another screen can change the scale without changing the size.
            self.setNeedsLayout();
            if self.window().is_none() {
                self.ivars().with_window(IosWindowState::cancel_touches_when_covered);
            }
        }

        #[unsafe(method(safeAreaInsetsDidChange))]
        fn safe_area_insets_did_change(&self) {
            unsafe {
                let _: () = msg_send![super(self), safeAreaInsetsDidChange];
            }
            // The insets can change without the size, for example when a bar appears.
            self.setNeedsLayout();
        }

        // This callback also covers iOS 15/16, before UIKit's trait-registration API.
        #[unsafe(method(traitCollectionDidChange:))]
        fn trait_collection_did_change(&self, previous: Option<&UITraitCollection>) {
            unsafe {
                let _: () = msg_send![super(self), traitCollectionDidChange: previous];
                if self
                    .traitCollection()
                    .hasDifferentColorAppearanceComparedToTraitCollection(previous)
                {
                    self.ivars()
                        .with_window(IosWindowState::notify_appearance_changed);
                }
            }
        }

        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(handleScroll:))]
        fn handle_scroll(&self, recognizer: &UIPanGestureRecognizer) {
            self.ivars()
                .with_window(|window| window.handle_scroll(recognizer));
        }

        #[unsafe(method(handleBackGesture:))]
        fn handle_back_gesture(&self, recognizer: &UIScreenEdgePanGestureRecognizer) {
            self.ivars()
                .with_window(|window| window.handle_back_gesture(recognizer));
        }
    }

    unsafe impl UIGestureRecognizerDelegate for MetalView {
        // UIKit also asks a touched view about its ancestors' recognizers, such as a navigation
        // controller's, so only the view's own back gesture is GPUI's to decide.
        #[unsafe(method(gestureRecognizerShouldBegin:))]
        fn gesture_recognizer_should_begin(&self, recognizer: &UIGestureRecognizer) -> bool {
            let view: &UIView = self;
            let is_back_gesture = recognizer
                .downcast_ref::<UIScreenEdgePanGestureRecognizer>()
                .is_some()
                && recognizer
                    .view()
                    .is_some_and(|owner| std::ptr::eq(&*owner, view));
            if !is_back_gesture {
                return unsafe { msg_send![super(self), gestureRecognizerShouldBegin: recognizer] };
            }
            self.ivars()
                .with_window(|window| window.begin_back_gesture(recognizer))
                .unwrap_or(false)
        }
    }
);

impl MetalView {
    fn new(frame: CGRect, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(WindowReference::default());
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn handle_touches(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
        for touch in touches {
            self.ivars()
                .with_window(|window| window.handle_touch(&touch, event));
        }
    }
}

/// Who the Metal view belongs to.
enum ViewOwner {
    /// GPUI's own window and view controller.
    Window {
        window: Retained<UIWindow>,
        view_controller: Retained<ViewController>,
    },
    /// A view of the embedder's.
    Embedder(HostedView),
}

pub(crate) struct IosWindow {
    state: Rc<IosWindowState>,
}

impl std::ops::Deref for IosWindow {
    type Target = IosWindowState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

pub(crate) struct IosWindowState {
    platform: Weak<IosPlatformState>,
    notification_observers:
        RefCell<Vec<Retained<objc2::runtime::ProtocolObject<dyn NSObjectProtocol>>>>,
    owner: ViewOwner,
    /// The Metal-backed UIView
    view: Retained<MetalView>,
    /// The hidden text input view for keyboard input
    text_input_view: Retained<TextInputView>,
    /// Selects text that is only read. Made once a frame has such text.
    text_selection_view: RefCell<Option<Retained<TextSelectionView>>>,
    /// Current bounds in pixels
    bounds: Cell<Bounds<Pixels>>,
    /// Scale factor
    scale_factor: Cell<f32>,
    /// Input handler for text input
    input_handler: CallbackSlot<PlatformInputHandler>,
    request_frame_callback: CallbackSlot<Box<dyn FnMut(RequestFrameOptions)>>,
    force_next_frame: Cell<bool>,
    /// Whether GPUI read the size since the last resize was delivered. `Window::bounds_changed`
    /// always does. So if nothing has, GPUI was being updated and the resize is lost.
    size_read: Cell<bool>,
    /// Whether a resize has to be delivered again. UIKit can lay the view out while GPUI is
    /// being updated, and GPUI cannot take the new size then.
    resize_missed: Cell<bool>,
    /// Callback for input events
    input_callback: CallbackSlot<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    /// Callback for active status changes
    active_status_callback: CallbackSlot<Box<dyn FnMut(bool)>>,
    visibility: Cell<WindowVisibility>,
    visibility_callback: CallbackSlot<Box<dyn FnMut(WindowVisibility)>>,
    /// Callback for hover status changes (not really applicable on iOS)
    hover_status_callback: CallbackSlot<Box<dyn FnMut(bool)>>,
    /// Callback for resize events
    resize_callback: CallbackSlot<Box<dyn FnMut(Size<Pixels>, f32)>>,
    display_id: Cell<DisplayId>,
    display_changed_callback: CallbackSlot<Box<dyn FnMut()>>,
    /// Callback for move events (not applicable on iOS)
    moved_callback: CallbackSlot<Box<dyn FnMut()>>,
    /// Callback for should close
    should_close_callback: CallbackSlot<Box<dyn FnMut() -> bool>>,
    /// Callback for hit test
    hit_test_callback: CallbackSlot<Box<dyn FnMut() -> Option<WindowControlArea>>>,
    /// Callback for close
    close_callback: CallbackSlot<Box<dyn FnOnce()>>,
    /// Callback for appearance changes
    appearance_changed_callback: CallbackSlot<Box<dyn FnMut()>>,
    insets_changed_callback: CallbackSlot<Box<dyn FnMut(WindowInsets)>>,
    keyboard_dismiss_touch: Cell<Option<KeyboardDismissTouch>>,
    active_touches: RefCell<ActiveTouches<TouchId, Point<Pixels>>>,
    /// Where the back gesture an element claimed started, while it runs.
    back_gesture_start: Cell<Option<Point<Pixels>>>,
    keyboard_height: Cell<f32>,
    /// Current mouse position (from touch)
    mouse_position: Cell<Point<Pixels>>,
    /// Current modifiers
    modifiers: Cell<Modifiers>,
    pub(super) renderer: Mutex<MetalRenderer>,
    /// AccessKit's adapter on a host view under the Metal view, installed by
    /// `a11y_init` (see `a11y.rs`).
    a11y: RefCell<Option<super::a11y::IosA11y>>,
}

impl IosWindow {
    #[allow(deprecated)] // Window construction can precede scene connection.
    pub fn new(
        _handle: AnyWindowHandle,
        params: WindowParams,
        platform: &Rc<IosPlatformState>,
    ) -> anyhow::Result<Self> {
        let main_thread = main_thread_marker().expect("UIKit requires the main thread");
        if let WindowKind::Hosted(target) = &params.kind {
            let container = hosted::container(target)?;
            let screen = container.window().map_or_else(IosDisplay::main, |window| {
                IosDisplay::from_screen(window.screen())
            });
            let frame = CGRect::new(CGPoint::ZERO, container.bounds().size);
            let (view, renderer) =
                Self::create_metal_view(platform, frame, screen.scale() as f64, main_thread)?;
            container.addSubview(&view);
            return Ok(Self::from_parts(
                platform,
                ViewOwner::Embedder(HostedView::default()),
                view,
                renderer,
                &screen,
                main_thread,
            ));
        }

        // Create UIWindow
        let window_scene = platform.application.window_scene();
        let window_scene = window_scene.as_deref();
        let (window, screen_bounds, scale) = if let Some(scene) = window_scene {
            let screen = scene.screen();
            let bounds = screen.bounds();
            let window = UIWindow::initWithWindowScene(UIWindow::alloc(main_thread), scene);
            window.setFrame(bounds);
            (window, bounds, screen.scale())
        } else {
            let screen = UIScreen::mainScreen(main_thread);
            let bounds = screen.bounds();
            let window = UIWindow::initWithFrame(UIWindow::alloc(main_thread), bounds);
            (window, bounds, screen.scale())
        };

        let metal_frame = CGRect::new(CGPoint::ZERO, screen_bounds.size);
        let (view, renderer) = Self::create_metal_view(platform, metal_frame, scale, main_thread)?;

        // UIKit has no public API for the display's corner radius, but since
        // iOS 26 a view filling the window with a container-concentric corner
        // configuration resolves its radii to the display's. This only sets the
        // layer's corner radius; without `masksToBounds` the Metal drawable is
        // not clipped.
        if reports_corner_radii(&view) {
            view.setCornerConfiguration(&UICornerConfiguration::configurationWithRadius(
                &UICornerRadius::containerConcentricRadius(),
            ));
        }

        // The leading-edge swipe is iOS's back gesture. The delegate lets it
        // begin only when an element claims it; it then cancels the touches it
        // took over, so GPUI's own recognizer abandons any pan it had started.
        let back_target: &AnyObject = &view;
        // SAFETY: `MetalView` implements `handleBackGesture:` and owns the recognizer.
        let back_recognizer = unsafe {
            UIScreenEdgePanGestureRecognizer::initWithTarget_action(
                UIScreenEdgePanGestureRecognizer::alloc(main_thread),
                Some(back_target),
                Some(sel!(handleBackGesture:)),
            )
        };
        back_recognizer.setEdges(
            if view.effectiveUserInterfaceLayoutDirection()
                == UIUserInterfaceLayoutDirection::RightToLeft
            {
                UIRectEdge::Right
            } else {
                UIRectEdge::Left
            },
        );
        back_recognizer.setDelegate(Some(ProtocolObject::from_ref(&*view)));
        view.addGestureRecognizer(&back_recognizer);

        let view_controller = ViewController::new(main_thread);
        view_controller.setView(Some(&view));
        window.setRootViewController(Some(&view_controller));

        // Make the window visible
        window.makeKeyAndVisible();

        let screen = IosDisplay::from_screen(window.screen());
        Ok(Self::from_parts(
            platform,
            ViewOwner::Window {
                window,
                view_controller,
            },
            view,
            renderer,
            &screen,
            main_thread,
        ))
    }

    fn create_metal_view(
        platform: &IosPlatformState,
        frame: CGRect,
        scale: f64,
        main_thread: MainThreadMarker,
    ) -> anyhow::Result<(Retained<MetalView>, MetalRenderer)> {
        let view = MetalView::new(frame, main_thread);

        let layer = view.layer();
        layer.setContentsScale(scale);
        let mut renderer =
            MetalRenderer::for_layer(platform.renderer_context.clone(), &layer, false)?;
        let pixel_w = (frame.size.width * scale) as i32;
        let pixel_h = (frame.size.height * scale) as i32;
        renderer.update_drawable_size(size(DevicePixels(pixel_w), DevicePixels(pixel_h)));

        // Auto-resize the Metal view when the parent view changes size
        // (e.g. rotation). UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight
        view.setAutoresizingMask(
            UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
        );

        // Enable user interaction on the Metal view for touch handling
        view.setUserInteractionEnabled(true);
        view.setMultipleTouchEnabled(true);

        // Trackpad and mouse-wheel scrolling reaches UIKit apps only through a
        // pan recognizer that accepts scroll types. With no allowed touch types
        // it never claims finger touches, so those keep reaching `touchesBegan`
        // and GPUI's own recognizer.
        let scroll_target: &AnyObject = &view;
        // SAFETY: `MetalView` implements `handleScroll:` and owns the recognizer.
        let scroll_recognizer = unsafe {
            UIPanGestureRecognizer::initWithTarget_action(
                UIPanGestureRecognizer::alloc(main_thread),
                Some(scroll_target),
                Some(sel!(handleScroll:)),
            )
        };
        scroll_recognizer.setAllowedScrollTypesMask(UIScrollTypeMask::All);
        scroll_recognizer.setAllowedTouchTypes(&NSArray::new());
        scroll_recognizer.setCancelsTouchesInView(false);
        view.addGestureRecognizer(&scroll_recognizer);

        Ok((view, renderer))
    }

    fn from_parts(
        platform: &Rc<IosPlatformState>,
        owner: ViewOwner,
        view: Retained<MetalView>,
        renderer: MetalRenderer,
        screen: &IosDisplay,
        main_thread: MainThreadMarker,
    ) -> Self {
        // Create a hidden text input view for keyboard handling.
        // Uses our custom GPUITextInputView which implements UIKeyInput
        // so iOS actually routes keyboard text to us.
        let text_input_frame = CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0));
        let text_input_view = TextInputView::new(text_input_frame, main_thread);
        text_input_view.setAlpha(0.01);
        text_input_view.setUserInteractionEnabled(true);
        view.addSubview(&text_input_view);

        let view_size = view.bounds().size;
        let state = IosWindowState {
            platform: Rc::downgrade(platform),
            notification_observers: RefCell::default(),
            display_id: Cell::new(screen.id()),
            display_changed_callback: CallbackSlot::default(),
            owner,
            bounds: Cell::new(Bounds {
                origin: Point::default(),
                size: size(px(view_size.width as f32), px(view_size.height as f32)),
            }),
            view,
            text_input_view,
            text_selection_view: RefCell::new(None),
            scale_factor: Cell::new(screen.scale()),
            input_handler: CallbackSlot::default(),
            request_frame_callback: CallbackSlot::default(),
            force_next_frame: Cell::new(true),
            size_read: Cell::new(false),
            resize_missed: Cell::new(false),
            input_callback: CallbackSlot::default(),
            active_status_callback: CallbackSlot::default(),
            visibility: Cell::new(WindowVisibility::Visible),
            visibility_callback: CallbackSlot::default(),
            hover_status_callback: CallbackSlot::default(),
            resize_callback: CallbackSlot::default(),
            moved_callback: CallbackSlot::default(),
            should_close_callback: CallbackSlot::default(),
            hit_test_callback: CallbackSlot::default(),
            close_callback: CallbackSlot::default(),
            appearance_changed_callback: CallbackSlot::default(),
            insets_changed_callback: CallbackSlot::default(),
            keyboard_dismiss_touch: Cell::new(None),
            active_touches: RefCell::default(),
            back_gesture_start: Cell::new(None),
            keyboard_height: Cell::new(0.),
            mouse_position: Cell::new(Point::default()),
            modifiers: Cell::new(Modifiers::default()),
            renderer: Mutex::new(renderer),
            a11y: RefCell::new(None),
        };

        Self {
            state: Rc::new(state),
        }
    }

    pub(crate) fn register(&self) {
        let window = Rc::downgrade(&self.state);
        match &self.owner {
            ViewOwner::Window {
                view_controller, ..
            } => {
                // Only GPUI's own windows follow its scene and its lifecycle.
                if let Some(platform) = self.platform.upgrade() {
                    platform.application.register_window(&self.state);
                }
                *view_controller.ivars().0.borrow_mut() = window.clone();
            }
            ViewOwner::Embedder(hosted) => {
                let platform = self.platform.upgrade();
                hosted
                    .keyboard_frame
                    .set(platform.and_then(|platform| platform.keyboard_frame.get()));
                self.keyboard_height.set(self.keyboard_overlap(hosted));
                hosted.start(window.clone(), &self.screen(), self.view.mtm());
                self.state.register_scene_observers();
            }
        }
        *self.view.ivars().0.borrow_mut() = window.clone();
        self.text_input_view.set_window(window);

        self.state.register_keyboard_observers();
    }
}

impl IosWindowState {
    pub(super) fn attach_to_scene(&self, scene: &UIWindowScene) {
        if let ViewOwner::Window { window, .. } = &self.owner {
            window.setWindowScene(Some(scene));
            window.makeKeyAndVisible();
            self.handle_layout_change();
        }
    }

    pub(super) fn hosted(&self) -> Option<&HostedView> {
        match &self.owner {
            ViewOwner::Embedder(hosted) => Some(hosted),
            ViewOwner::Window { .. } => None,
        }
    }

    fn screen(&self) -> IosDisplay {
        match &self.owner {
            ViewOwner::Window { window, .. } => IosDisplay::from_screen(window.screen()),
            // The embedder may not have put its view in a window yet.
            ViewOwner::Embedder(_) => self.view.window().map_or_else(IosDisplay::main, |window| {
                IosDisplay::from_screen(window.screen())
            }),
        }
    }

    fn handle_hosted_layout(&self) {
        let Some(hosted) = self.hosted() else {
            return;
        };
        self.keyboard_height.set(self.keyboard_overlap(hosted));
        let (size, scale) = (self.bounds.get().size, self.scale_factor.get());
        self.handle_layout_change();
        let insets = self.current_insets();
        let changed = (self.bounds.get().size, self.scale_factor.get()) != (size, scale)
            || *hosted.insets.borrow() != insets;
        hosted.insets.replace(insets);
        if changed || self.force_next_frame.get() {
            self.draw_at_commit(hosted);
        }
    }

    /// Draws in the transaction that applies the layout, so UIKit never stretches the previous
    /// frame or shows the view before it has one. A transaction can lay the view out more than
    /// once, but displays its layer only after that.
    pub(super) fn draw_at_commit(&self, hosted: &HostedView) {
        hosted.must_draw.set(true);
        self.view.layer().setNeedsDisplay();
    }

    fn display_hosted_layer(&self) {
        if let Some(hosted) = self.hosted()
            && hosted.is_live()
            && hosted.must_draw.get()
        {
            self.render_now(false);
        }
    }

    /// Serves a tick of a hosted window's display link.
    pub(super) fn request_hosted_frame(&self) {
        let Some(hosted) = self.hosted() else {
            return;
        };
        let Some(frames) = hosted.frames().cloned() else {
            return;
        };
        frames.begin_frame();
        // Without a size there is nothing to present. The first layout draws instead.
        if !self.bounds.get().is_empty() {
            self.request_frame(frames.next_refresh());
        }
        if frames.end_frame() {
            self.renderer.lock().rest();
        }
    }

    /// Draws outside the frame loop. Like every frame it appears with the transaction under way.
    pub(super) fn render_now(&self, force: bool) -> bool {
        let Some(hosted) = self.hosted() else {
            return false;
        };
        hosted.drew.set(false);
        hosted.must_draw.set(false);
        if self.resize_missed.get() {
            self.deliver_resize();
        }
        self.request_frame_callback.with(|callback| {
            callback(RequestFrameOptions {
                require_presentation: true,
                force_render: force || self.force_next_frame.get(),
                ..Default::default()
            });
        });
        self.follow_text_selection();
        let drew = hosted.drew.get();
        if drew {
            self.force_next_frame.set(false);
        } else {
            self.draw_again_at_next_tick();
        }
        drew
    }

    /// For a frame that was refused, or that iOS had no room for.
    fn draw_again_at_next_tick(&self) {
        self.force_next_frame.set(true);
        if let Some(frames) = self.hosted().and_then(HostedView::frames) {
            frames.wake();
        }
    }

    /// Draws a frame outside the frame loop, for the accessibility tree that comes with it.
    pub(super) fn draw_for_accessibility(&self) {
        self.request_frame_callback.with(|callback| {
            callback(RequestFrameOptions {
                require_presentation: true,
                force_render: true,
                ..Default::default()
            });
        });
    }

    /// Hides a frozen window's elements. Its picture can stay on screen under other content.
    pub(super) fn set_accessibility_hidden(&self, hidden: bool) {
        if let Some(a11y) = &*self.a11y.borrow() {
            a11y.set_hidden(hidden);
        }
    }

    /// How much of the bottom of a hosted view the keyboard covers. Unlike a window, the
    /// view can end above the keyboard or be only partly behind it.
    fn keyboard_overlap(&self, hosted: &HostedView) -> f32 {
        let (Some(frame), Some(window)) = (hosted.keyboard_frame.get(), self.view.window()) else {
            return 0.;
        };
        let view: &UIView = &self.view;
        let keyboard = window
            .screen()
            .coordinateSpace()
            .convertRect_toCoordinateSpace(frame, ProtocolObject::from_ref(view));
        let bounds = view.bounds();
        let beside =
            keyboard.origin.x >= bounds.size.width || keyboard.origin.x + keyboard.size.width <= 0.;
        if beside || keyboard.size.height <= 0. {
            return 0.;
        }
        (bounds.size.height - keyboard.origin.y).clamp(0., bounds.size.height) as f32
    }

    fn set_keyboard_frame(&self, frame: Option<CGRect>) {
        let height = match self.hosted() {
            Some(hosted) => {
                hosted.keyboard_frame.set(frame);
                self.keyboard_overlap(hosted)
            }
            None => frame.map_or(0., |frame| frame.size.height as f32),
        };
        self.set_keyboard_height(height);
    }

    /// Watches for the scene around a hosted view returning to the foreground.
    fn register_scene_observers(self: &Rc<Self>) {
        // SAFETY: The names are constants UIKit exports. UIKit posts scene notifications on the
        // main thread, where the window lives, and the observers are removed when it drops.
        unsafe {
            for name in [
                UISceneWillEnterForegroundNotification,
                UISceneDidActivateNotification,
            ] {
                let window = Rc::downgrade(self);
                let block = block2::RcBlock::new(move |notification: NonNull<NSNotification>| {
                    if let Some(window) = window.upgrade() {
                        window.handle_scene_return(notification.as_ref());
                    }
                });
                let observer = NSNotificationCenter::defaultCenter()
                    .addObserverForName_object_queue_usingBlock(Some(name), None, None, &block);
                self.notification_observers.borrow_mut().push(observer);
            }
        }
    }

    /// Draws again after the background, where iOS can discard what the layer shows and
    /// drop a frame presented before the scene is active.
    fn handle_scene_return(&self, notification: &NSNotification) {
        let Some(hosted) = self.hosted() else {
            return;
        };
        let Some(window) = self.view.window() else {
            // A covered screen draws when it is shown again.
            self.force_next_frame.set(true);
            return;
        };
        let is_own_scene = match (notification.object(), window.windowScene()) {
            (Some(returned), Some(own)) => {
                std::ptr::addr_eq(Retained::as_ptr(&returned), Retained::as_ptr(&own))
            }
            _ => true,
        };
        if !is_own_scene {
            return;
        }
        self.force_next_frame.set(true);
        if !hosted.is_live() {
            self.render_now(true);
        } else if let Some(frames) = hosted.frames() {
            frames.wake();
        }
    }

    fn register_keyboard_observers(self: &Rc<Self>) {
        let window = Rc::downgrade(self);
        let observers = observe_keyboard_frame(move |frame| {
            if let Some(window) = window.upgrade() {
                window.set_keyboard_frame(frame);
            }
        });
        self.notification_observers.borrow_mut().extend(observers);
    }

    /// Delivers a UIKit touch through GPUI's platform-neutral touch API.
    pub fn handle_touch(&self, touch: &UITouch, event: Option<&UIEvent>) {
        // Only the newest sample is delivered; UIKit's coalesced samples are
        // not replayed.
        let position = touch_location_in_view(touch, &self.view);
        let touch_event = TouchEvent {
            id: touch_id(touch),
            phase: touch_phase(touch),
            position,
            predicted_position: None,
            force: touch_force(touch),
            timestamp: touch_sampled_at(touch),
        };
        if touch_event.phase == TouchPhase::Started {
            let all_touches = event.and_then(|event| event.allTouches());
            let is_live = |id| {
                all_touches
                    .as_ref()
                    .is_none_or(|touches| touches.iter().any(|touch| touch_id(&touch) == id))
            };
            let lost = self
                .active_touches
                .borrow_mut()
                .take_lost(touch_event.id, is_live);
            self.cancel_touches(lost);
        }
        self.deliver_touch(touch_event);
    }

    /// Cancels the touches that are still down when another screen covers the view. UIKit need
    /// not end them, see [`ActiveTouches`].
    pub(super) fn cancel_touches_when_covered(&self) {
        if self.active_touches.borrow().is_empty() {
            return;
        }
        let Some(platform) = self.platform.upgrade() else {
            return;
        };
        let view = self.view.clone();
        // The view can be moved, and its window closed, while GPUI is updating.
        platform
            .foreground_executor
            .spawn(async move {
                view.ivars().with_window(|window| {
                    let is_live = window.hosted().is_none_or(HostedView::is_live);
                    if window.view.window().is_none() || !is_live {
                        let touches = window.active_touches.borrow_mut().take_all();
                        window.cancel_touches(touches);
                    }
                });
            })
            .detach();
    }

    fn cancel_touches(&self, touches: Vec<(TouchId, Point<Pixels>)>) {
        for (id, position) in touches {
            self.deliver_touch(TouchEvent {
                id,
                phase: TouchPhase::Cancelled,
                position,
                predicted_position: None,
                force: None,
                timestamp: None,
            });
        }
    }

    fn deliver_touch(&self, event: TouchEvent) {
        let (id, phase, position) = (event.id, event.phase, event.position);
        self.mouse_position.set(position);
        self.handle_keyboard_dismiss_touch(&event);
        let delivered = self
            .input_callback
            .with(|callback| callback(PlatformInput::Touch(event)))
            .is_some();
        // An end that GPUI did not get is made up for when the next touch starts.
        let mut active_touches = self.active_touches.borrow_mut();
        if delivered && matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            active_touches.remove(id);
        } else {
            active_touches.insert(id, position);
        }
    }

    /// Delivers one step of a trackpad or mouse-wheel scroll gesture.
    fn handle_scroll(&self, recognizer: &UIPanGestureRecognizer) {
        let Some(event) = scroll_event(recognizer, &self.view) else {
            return;
        };
        self.mouse_position.set(event.position);
        self.modifiers.set(event.modifiers);
        self.input_callback
            .with(|callback| callback(PlatformInput::Scroll(event)));
    }

    /// Offers a starting back gesture to GPUI, returning whether an element
    /// claimed it.
    fn begin_back_gesture(&self, recognizer: &UIGestureRecognizer) -> bool {
        let location = recognizer.locationInView(Some(&self.view));
        let start_position = Point::new(px(location.x as f32), px(location.y as f32));
        let claimed = self
            .input_callback
            .with(|callback| {
                callback(PlatformInput::BackGesture(BackGestureEvent {
                    phase: BackGesturePhase::Started,
                    start_position,
                    progress: 0.,
                }))
            })
            .is_some_and(|result| result.default_prevented);
        self.back_gesture_start
            .set(claimed.then_some(start_position));
        claimed
    }

    /// Delivers a step of a claimed back gesture.
    fn handle_back_gesture(&self, recognizer: &UIScreenEdgePanGestureRecognizer) {
        let Some(start_position) = self.back_gesture_start.get() else {
            return;
        };
        let Some(event) = back_event(recognizer, &self.view, start_position) else {
            return;
        };
        if matches!(
            event.phase,
            BackGesturePhase::Committed | BackGesturePhase::Cancelled
        ) {
            self.back_gesture_start.set(None);
        }
        self.input_callback
            .with(|callback| callback(PlatformInput::BackGesture(event)));
    }

    fn handle_keyboard_dismiss_touch(&self, event: &TouchEvent) {
        if self.keyboard_height.get() <= 0. {
            self.keyboard_dismiss_touch.set(None);
            return;
        }

        match event.phase {
            TouchPhase::Started if self.keyboard_dismiss_touch.get().is_none() => {
                self.keyboard_dismiss_touch.set(Some(KeyboardDismissTouch {
                    id: event.id,
                    start_position: event.position,
                }));
            }
            TouchPhase::Moved => {
                let Some(touch) = self
                    .keyboard_dismiss_touch
                    .get()
                    .filter(|touch| touch.id == event.id)
                else {
                    return;
                };
                let delta = event.position - touch.start_position;
                if delta.y >= KEYBOARD_DISMISS_DISTANCE && delta.y.abs() > delta.x.abs() * 1.25 {
                    self.keyboard_dismiss_touch.set(None);
                    self.hide_keyboard();
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self
                    .keyboard_dismiss_touch
                    .get()
                    .is_some_and(|touch| touch.id == event.id)
                {
                    self.keyboard_dismiss_touch.set(None);
                }
            }
            TouchPhase::Started => {}
        }
    }

    pub(super) fn request_frame(&self, shows_at: Option<Instant>) {
        if self.resize_missed.get() {
            self.deliver_resize();
        }
        self.request_frame_callback.with(|callback| {
            let force_render = self.force_next_frame.replace(false);
            callback(RequestFrameOptions {
                force_render,
                shows_at,
                ..Default::default()
            });
        });
        self.follow_text_selection();
    }

    /// Moves the selection with its text, in the transaction that shows the frame just drawn.
    fn follow_text_selection(&self) {
        let view = self.text_selection_view.borrow().clone();
        if let Some(view) = view {
            view.follow_text();
        }
    }

    /// Query the safe area insets from the UIView.
    ///
    /// Returns `(top, bottom, left, right)` in logical points.
    /// These represent the areas occupied by system UI (status bar,
    /// home indicator, camera notch) that content should avoid.
    fn safe_area_insets(&self) -> (f32, f32, f32, f32) {
        let insets = self.view.safeAreaInsets();
        (
            insets.top as f32,
            insets.bottom as f32,
            insets.left as f32,
            insets.right as f32,
        )
    }

    fn current_insets(&self) -> WindowInsets {
        let (top, bottom, left, right) = self.safe_area_insets();
        WindowInsets {
            safe_area: Edges {
                top: px(top),
                right: px(right),
                bottom: px(bottom),
                left: px(left),
            },
            ime: Edges {
                bottom: px(self.keyboard_height.get()),
                ..Default::default()
            },
            corner_radii: self.display_corner_radii(),
        }
    }

    fn display_corner_radii(&self) -> Corners<Pixels> {
        if !reports_corner_radii(&self.view) {
            return Corners::default();
        }
        let radius = |corner| px(self.view.effectiveRadiusForCorner(corner) as f32);
        Corners {
            top_left: radius(UIRectCorner::TopLeft),
            top_right: radius(UIRectCorner::TopRight),
            bottom_right: radius(UIRectCorner::BottomRight),
            bottom_left: radius(UIRectCorner::BottomLeft),
        }
    }

    fn notify_insets_changed(&self) {
        self.insets_changed_callback
            .with(|callback| callback(self.current_insets()));
    }

    fn notify_appearance_changed(&self) {
        self.appearance_changed_callback.with(|callback| callback());
    }

    fn set_keyboard_height(&self, height: f32) {
        let height = height.max(0.);
        if (self.keyboard_height.get() - height).abs() <= 0.5 {
            return;
        }
        self.keyboard_height.set(height);
        if height <= 0. {
            self.keyboard_dismiss_touch.set(None);
        }
        self.notify_insets_changed();
    }

    pub fn show_keyboard(&self) {
        self.text_input_view.set_keyboard_visible(true);
    }

    pub fn hide_keyboard(&self) {
        self.text_input_view.set_keyboard_visible(false);
    }

    pub(super) fn with_input_handler<R>(
        &self,
        callback: impl FnOnce(&mut PlatformInputHandler) -> R,
    ) -> Option<R> {
        self.input_handler.with(callback)
    }

    /// Notify the window when its UIKit scene becomes active or inactive.
    pub fn notify_active_status_change(&self, is_active: bool) {
        log::info!("GPUI iOS: Window active status changed to: {}", is_active);

        self.active_status_callback
            .with(|callback| callback(is_active));
    }

    pub(crate) fn notify_visibility_change(&self, visibility: WindowVisibility) {
        if self.visibility.replace(visibility) != visibility {
            self.visibility_callback
                .with(|callback| callback(visibility));
        }
    }

    pub fn handle_layout_change(&self) {
        let view_bounds = self.view.bounds();
        let display = self.screen();
        if self.display_id.replace(display.id()) != display.id() {
            self.display_changed_callback.with(|callback| callback());
        }
        let scale = display.scale() as f64;

        let width = view_bounds.size.width as f32;
        let height = view_bounds.size.height as f32;
        let new_scale = scale as f32;

        let old_bounds = self.bounds.get();
        let old_scale = self.scale_factor.get();

        let new_size = size(px(width), px(height));
        self.notify_insets_changed();

        if old_bounds.size == new_size && (old_scale - new_scale).abs() < 0.01 {
            return;
        }

        log::info!(
            "GPUI iOS: Layout changed — {:?} @{:.1}x → {:?} @{:.1}x",
            old_bounds.size,
            old_scale,
            new_size,
            new_scale,
        );

        // Update stored bounds (in logical pixels, matching GPUI convention).
        let new_bounds = Bounds {
            origin: Default::default(),
            size: new_size,
        };
        self.bounds.set(new_bounds);
        self.scale_factor.set(new_scale);
        // Update the Metal layer's contentsScale so the drawable has the
        // correct pixel dimensions.
        self.view.layer().setContentsScale(scale);
        if let Some(a11y) = &*self.a11y.borrow() {
            a11y.set_scale(scale);
        }

        let pixel_width = (width * new_scale) as i32;
        let pixel_height = (height * new_scale) as i32;
        self.renderer
            .lock()
            .update_drawable_size(size(DevicePixels(pixel_width), DevicePixels(pixel_height)));

        self.deliver_resize();
    }

    fn deliver_resize(&self) {
        self.size_read.set(false);
        self.resize_callback
            .with(|callback| callback(self.bounds.get().size, self.scale_factor.get()));
        let missed = !self.size_read.get();
        self.resize_missed.set(missed);
        if missed {
            self.force_next_frame.set(true);
        }
    }
}

/// Calls back with the keyboard's frame in screen coordinates whenever it changes, and with
/// `None` when the keyboard hides. The caller removes the observers.
pub(super) fn observe_keyboard_frame(
    on_change: impl Fn(Option<CGRect>) + 'static,
) -> [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2] {
    let on_change = Rc::new(on_change);
    let on_hide = on_change.clone();
    let frame_change_block = block2::RcBlock::new(move |notification: NonNull<NSNotification>| {
        // SAFETY: The notification lives for the call, and the key is a constant UIKit exports.
        let (user_info, key) = unsafe {
            (
                notification.as_ref().userInfo(),
                UIKeyboardFrameEndUserInfoKey,
            )
        };
        let Some(frame) = user_info.and_then(|info| info.objectForKey(key)) else {
            return;
        };
        if let Some(frame) = frame.downcast_ref::<NSValue>() {
            // SAFETY: UIKit documents this value as a `CGRect`.
            on_change(Some(unsafe { frame.CGRectValue() }));
        }
    });
    let hide_block = block2::RcBlock::new(move |_: NonNull<NSNotification>| on_hide(None));

    let notification_center = NSNotificationCenter::defaultCenter();
    // SAFETY: The names are constants UIKit exports, and the blocks take the notification that
    // the center passes. UIKit posts both on the main thread, where the callback belongs.
    unsafe {
        [
            notification_center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillChangeFrameNotification),
                None,
                None,
                &frame_change_block,
            ),
            notification_center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillHideNotification),
                None,
                None,
                &hide_block,
            ),
        ]
    }
}

/// Whether UIKit can resolve corner configurations, which arrived in iOS 26.
fn reports_corner_radii(view: &UIView) -> bool {
    view.respondsToSelector(sel!(effectiveRadiusForCorner:))
}

impl Drop for IosWindow {
    fn drop(&mut self) {
        if let Some(platform) = self.platform.upgrade() {
            platform.application.unregister_window(&self.state);
        }
        let observers = std::mem::take(&mut *self.notification_observers.borrow_mut());
        for observer in observers {
            unsafe { NSNotificationCenter::defaultCenter().removeObserver((&*observer).as_ref()) };
        }

        if let ViewOwner::Window {
            view_controller, ..
        } = &self.owner
        {
            *view_controller.ivars().0.borrow_mut() = Weak::new();
        }
        *self.view.ivars().0.borrow_mut() = Weak::new();
        self.text_input_view.set_window(Weak::new());
        self.text_input_view.removeFromSuperview();
        if let Some(view) = self.text_selection_view.take() {
            view.set_text(None);
            view.removeFromSuperview();
        }
        if let ViewOwner::Embedder(hosted) = &self.owner {
            hosted.stop();
            self.view.removeFromSuperview();
        }
    }
}

impl HasWindowHandle for IosWindow {
    fn window_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        let view = NonNull::new(Retained::as_ptr(&self.view).cast_mut().cast::<c_void>())
            .ok_or(raw_window_handle::HandleError::Unavailable)?;
        let handle = UiKitWindowHandle::new(view);
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl HasDisplayHandle for IosWindow {
    fn display_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
    {
        let handle = UiKitDisplayHandle::new();
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(handle.into()) })
    }
}

impl PlatformWindow for IosWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds.get()
    }

    fn is_maximized(&self) -> bool {
        true // iOS windows are always "maximized"
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Fullscreen(self.bounds.get())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.size_read.set(true);
        self.bounds.get().size
    }

    fn resize(&mut self, _size: Size<Pixels>) {
        // iOS windows cannot be resized programmatically
    }

    fn scale_factor(&self) -> f32 {
        self.scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        match unsafe { self.view.traitCollection().userInterfaceStyle() } {
            UIUserInterfaceStyle::Dark => WindowAppearance::Dark,
            _ => WindowAppearance::Light,
        }
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(self.screen()))
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.display_changed_callback.set(callback);
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.mouse_position.get()
    }

    fn modifiers(&self) -> Modifiers {
        self.modifiers.get()
    }

    fn capslock(&self) -> Capslock {
        // Would need to check UIKeyModifierFlags
        Capslock { on: false }
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.text_input_view
            .set_input_field(input_handler.focus_id());
        self.input_handler.set(input_handler);
        self.text_input_view.refresh_keyboard();
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        let handler = self.input_handler.take();
        self.text_input_view.refresh_keyboard();
        handler
    }

    fn set_selectable_text(&self, text: Option<PlatformSelectableText>) {
        let mut view = self.text_selection_view.borrow_mut();
        if view.is_none() && text.is_some() {
            let main_thread = main_thread_marker().expect("UIKit requires the main thread");
            *view = Some(TextSelectionView::new(&self.view, main_thread));
        }
        if let Some(view) = &*view {
            view.set_text(text);
        }
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {
        // The embedder decides which of its views has focus.
        if let ViewOwner::Window { window, .. } = &self.owner {
            window.makeKeyAndVisible();
        }
    }

    fn is_active(&self) -> bool {
        match &self.owner {
            ViewOwner::Window { window, .. } => window.isKeyWindow(),
            ViewOwner::Embedder(hosted) => hosted.is_active(),
        }
    }

    fn is_hovered(&self) -> bool {
        // Hover isn't really applicable on iOS
        false
    }

    fn set_title(&mut self, _title: &str) {
        // iOS apps don't have window titles
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {
        // Could adjust view background color
    }

    fn minimize(&self) {
        // iOS apps cannot be minimized
    }

    fn zoom(&self) {
        // iOS apps cannot be zoomed
    }

    fn toggle_fullscreen(&self) {
        // iOS apps are always fullscreen
    }

    fn is_fullscreen(&self) -> bool {
        true
    }

    fn debug_state(&self) -> serde_json::Value {
        let Some(frames) = self.hosted().and_then(HostedView::frames) else {
            return serde_json::Value::Null;
        };
        let display_link = frames.debug_state();
        serde_json::json!({
            "display_link_attached": display_link.attached,
            "display_link_paused": display_link.paused,
        })
    }

    fn schedule_frame(&self) {
        if let Some(frames) = self.hosted().and_then(HostedView::frames) {
            frames.wake();
        }
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let frames = Rc::downgrade(self.hosted()?.frames()?);
        Some(Rc::new(move || {
            if let Some(frames) = frames.upgrade() {
                frames.wake();
            }
        }))
    }

    fn hosted_surface(&self) -> Option<Rc<dyn PlatformHostedSurface>> {
        self.hosted()?;
        Some(Rc::new(IosHostedSurface(Rc::downgrade(&self.state))))
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.request_frame_callback.set(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.input_callback.set(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.active_status_callback.set(callback);
    }

    fn visibility(&self) -> WindowVisibility {
        self.visibility.get()
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.visibility_callback.set(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.hover_status_callback.set(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.resize_callback.set(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.moved_callback.set(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.should_close_callback.set(callback);
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.hit_test_callback.set(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.close_callback.set(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.appearance_changed_callback.set(callback);
    }

    fn draw(&self, scene: &Scene) {
        if let Some(hosted) = self.hosted() {
            // The embedder may not have laid out its view yet. Its first layout draws.
            if self.bounds.get().is_empty() {
                return;
            }
            hosted.drew.set(true);
            if let Some(frames) = hosted.frames() {
                frames.did_present();
            }
        }
        let draws_again = self.renderer.lock().draw(scene);
        if draws_again {
            if let Some(hosted) = self.hosted() {
                hosted.drew.set(false);
            }
            self.draw_again_at_next_tick();
        }
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.renderer.lock().sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {
        // iOS handles IME positioning automatically
    }

    fn insets(&self) -> WindowInsets {
        self.current_insets()
    }

    fn on_insets_changed(&self, callback: Box<dyn FnMut(WindowInsets)>) {
        self.insets_changed_callback.set(callback);
    }

    fn show_soft_keyboard(&self) {
        self.show_keyboard();
    }

    fn hide_soft_keyboard(&self) {
        self.hide_keyboard();
    }

    fn text_input_state_changed(&self, change: TextInputStateChange) {
        self.text_input_view.state_changed(change);
    }

    fn set_text_input_configuration(&mut self, configuration: TextInputConfiguration) {
        self.text_input_view.set_configuration(&configuration);
    }

    // GPUI calls `a11y_init` once, when it creates the window, and
    // `a11y_tree_update` with every tree it builds (the bridge is in `a11y.rs`).
    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        // Drop the old adapter first: a view takes one adapter.
        let previous = self.a11y.borrow_mut().take();
        drop(previous);
        let main_thread = main_thread_marker().expect("UIKit requires the main thread");
        let installed = super::a11y::install(
            &self.view,
            Rc::downgrade(&self.state),
            f64::from(self.scale_factor.get()),
            callbacks,
            main_thread,
        );
        *self.a11y.borrow_mut() = Some(installed);
    }

    fn a11y_tree_update(&self, tree_update: gpui::accesskit::TreeUpdate) {
        if let Some(a11y) = self.a11y.borrow().as_ref() {
            a11y.update(tree_update);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CallbackSlot;

    #[test]
    fn callback_is_unavailable_during_dispatch_and_restored_afterward() {
        let slot = CallbackSlot::default();
        slot.set(1);
        assert_eq!(
            slot.with(|value| {
                *value += 1;
                assert!(
                    slot.with(|_| panic!("reentered the same handler"))
                        .is_none()
                );
                *value
            }),
            Some(2)
        );
        assert_eq!(slot.with(|value| *value), Some(2));
    }

    #[test]
    fn callback_replacement_during_dispatch_is_preserved() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| {
            slot.set(2);
            slot.with(|value| *value += 1);
        });
        assert_eq!(slot.take(), Some(3));
    }

    #[test]
    fn withdrawing_an_in_flight_handler_does_not_restore_it() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| assert!(slot.take().is_none()));
        assert!(
            slot.with(|_| panic!("restored a withdrawn handler"))
                .is_none()
        );
    }

    #[test]
    fn removing_a_replacement_does_not_resurrect_the_previous_handler() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| {
            slot.set(2);
            assert_eq!(slot.take(), Some(2));
        });
        assert!(slot.take().is_none());
    }
}
