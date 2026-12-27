//! A UIKit application that shows GPUI inside its own navigation controller.
//!
//! UIKit owns the application, the scene and every screen. GPUI fills one view per screen, or
//! two on the split screen. Debug builds print each window's state once a second while
//! `HOSTED_EXAMPLE_LOG` is set.

#[cfg(target_os = "ios")]
mod app {
    use gpui::{
        App, Application, ApplicationHandle, Bounds, Context, ElementInputHandler, Entity,
        EntityInputHandler, FocusHandle, Pixels, Point, Role, UTF16Selection,
        UniformListScrollHandle, Window, WindowAppearance, WindowHandle, WindowKind, WindowOptions,
        canvas, div,
        hosted::{
            HostedAttach, HostedSurfaceState, HostedTarget, PlatformHostedSurface, PresentTiming,
        },
        prelude::*,
        px, rgb, text, uniform_list,
    };
    use gpui_platform_ios::IosPlatform;
    use objc2::{
        ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObjectProtocol},
        sel,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSDictionary, NSObject, NSString};
    use objc2_ui_kit::{
        UIApplication, UIApplicationDelegate, UIApplicationLaunchOptionsKey, UIButton,
        UIButtonType, UIControlEvents, UIControlState, UIEdgeInsets, UINavigationController,
        UIScene, UISceneConfiguration, UISceneConnectionOptions, UISceneDelegate, UISceneSession,
        UIUserInterfaceStyle, UIView, UIViewController, UIWindow, UIWindowScene,
        UIWindowSceneDelegate,
    };
    use raw_window_handle::{RawWindowHandle, UiKitWindowHandle};
    use std::{
        cell::{Cell, OnceCell, RefCell},
        ops::Range,
        ptr::NonNull,
        rc::{Rc, Weak},
    };

    thread_local! {
        static GPUI: OnceCell<(ApplicationHandle, Entity<Taps>)> = const { OnceCell::new() };
        static NAVIGATION: RefCell<Option<Retained<UINavigationController>>> =
            const { RefCell::new(None) };
        /// Every open surface, for changes that reach the whole application.
        static SURFACES: RefCell<Vec<Weak<Surface>>> = const { RefCell::new(Vec::new()) };
    }

    /// State shared by every screen.
    struct Taps(usize);

    struct Screen {
        name: String,
        depth: usize,
        taps: Entity<Taps>,
        note: String,
        focus: FocusHandle,
        scroll: UniformListScrollHandle,
        renders: usize,
    }

    impl Screen {
        fn new(
            name: String,
            depth: usize,
            taps: Entity<Taps>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> Self {
            cx.observe(&taps, |_, _, cx| cx.notify()).detach();
            cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                .detach();
            Self {
                name,
                depth,
                taps,
                note: String::new(),
                focus: cx.focus_handle(),
                scroll: UniformListScrollHandle::new(),
                renders: 0,
            }
        }
    }

    impl Render for Screen {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            let (background, foreground, row) = match (dark, self.depth % 2 == 1) {
                (true, true) => (0x101622, 0xf5f7ff, 0x1c2740),
                (true, false) => (0x1d3557, 0xf5f7ff, 0x2a4a75),
                (false, true) => (0xf5f7ff, 0x101622, 0xdfe5f5),
                (false, false) => (0xe4f3ea, 0x101622, 0xc8e2d3),
            };
            let button = |id: &'static str, label: String| {
                div()
                    .id(id)
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(0x246bfd))
                    .active(|style| style.bg(rgb(0xd62828)))
                    .text_color(rgb(0xffffff))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .child(label)
            };
            let insets = window.insets();
            if self.renders == 1 && std::env::var_os("HOSTED_EXAMPLE_LOG").is_some() {
                let keyboard = insets.ime.bottom;
                eprintln!(
                    "hosted example: {} first drawn over a keyboard of {keyboard}",
                    self.name
                );
            }
            let depth = self.depth;
            let entity = cx.entity();
            let focus = self.focus.clone();
            let note = match (self.note.is_empty(), self.focus.is_focused(window)) {
                (true, false) => "Tap to type".to_string(),
                (_, focused) => format!("{}{}", self.note, if focused { "|" } else { "" }),
            };
            div()
                .size_full()
                .pt(insets.safe_area.top)
                .pb(insets.safe_area.bottom.max(insets.ime.bottom))
                .pl(insets.safe_area.left)
                .pr(insets.safe_area.right)
                .flex()
                .flex_col()
                .gap_2()
                .bg(rgb(background))
                .text_color(rgb(foreground))
                .border(px(4.))
                .border_color(rgb(0xffb703))
                .child(div().px_3().text_2xl().child(text!(self.name.clone())))
                .child(
                    div()
                        .px_3()
                        .flex()
                        .gap_2()
                        .child(
                            button("tap", format!("Taps: {}", self.taps.read(cx).0)).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.taps.update(cx, |taps, cx| {
                                        taps.0 += 1;
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                        // UIKit can call back into GPUI, so leave the update before pushing.
                        .child(button("push", "Push".into()).on_click(cx.listener(
                            move |_, _, _, cx| {
                                cx.spawn(async move |_, _| push(depth + 1)).detach();
                            },
                        )))
                        .child(button("split", "Split".into()).on_click(cx.listener(
                            move |_, _, _, cx| {
                                cx.spawn(async move |_, _| push_split(depth + 1)).detach();
                            },
                        ))),
                )
                .child(
                    div()
                        .id("note")
                        .relative()
                        .mx_3()
                        .p_2()
                        .rounded_lg()
                        .bg(rgb(row))
                        .child(note)
                        .on_click(cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }))
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, cx| {
                                    window.handle_input(
                                        &focus,
                                        ElementInputHandler::new(bounds, entity),
                                        cx,
                                    );
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                        .track_focus(&self.focus),
                )
                .child(
                    uniform_list("rows", 500, move |range, _, _| {
                        range
                            .map(|index| {
                                div().px_3().py_1().child(
                                    div()
                                        .id(index)
                                        .p_2()
                                        .rounded_lg()
                                        .bg(rgb(row))
                                        .active(|style| style.bg(rgb(0xd62828)))
                                        .on_click(|_, _, _| {})
                                        .role(Role::Button)
                                        .aria_label(format!("Row {index}"))
                                        .child(format!("Row {index}")),
                                )
                            })
                            .collect()
                    })
                    .track_scroll(&self.scroll)
                    .flex_1(),
                )
        }
    }

    /// Enough of a text field to raise the keyboard: typing appends, delete removes.
    impl EntityInputHandler for Screen {
        fn text_for_range(
            &mut self,
            range: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<String> {
            let text: Vec<u16> = self.note.encode_utf16().collect();
            String::from_utf16(text.get(range)?).ok()
        }

        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<UTF16Selection> {
            let end = self.note.encode_utf16().count();
            Some(UTF16Selection {
                range: end..end,
                reversed: false,
            })
        }

        fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
            None
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

        fn replace_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            text: &str,
            _: &mut Window,
            cx: &mut Context<Self>,
        ) {
            if text.is_empty() {
                self.note.pop();
            } else {
                self.note.push_str(text);
            }
            cx.notify();
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            _: Option<Range<usize>>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            self.replace_text_in_range(range, text, window, cx);
        }

        fn bounds_for_range(
            &mut self,
            _: Range<usize>,
            element_bounds: Bounds<Pixels>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            Some(element_bounds)
        }

        fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
            Some(self.note.encode_utf16().count())
        }

        fn character_index_for_point(
            &mut self,
            _: Point<Pixels>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<usize> {
            None
        }
    }

    struct Surface {
        window: WindowHandle<Screen>,
        control: Rc<dyn PlatformHostedSurface>,
        /// Whether UIKit shows the screen, which stays true in the background.
        appeared: Cell<bool>,
        name: String,
    }

    impl Surface {
        /// # Safety
        ///
        /// `view` must outlive the surface.
        unsafe fn open(view: &UIView, name: String, depth: usize) -> Rc<Self> {
            let handle = UiKitWindowHandle::new(NonNull::from(view).cast());
            // SAFETY: The caller keeps the view alive until the surface closes in `drop`.
            let target =
                unsafe { HostedTarget::new(RawWindowHandle::UiKit(handle), HostedAttach::Child) };
            let surface = GPUI.with(|gpui| {
                let (app, taps) = gpui.get().expect("GPUI starts before the first scene");
                let (taps, title) = (taps.clone(), name.clone());
                let window = app
                    .open_window(
                        WindowOptions {
                            kind: WindowKind::Hosted(target),
                            inactive_frame_interval: None,
                            ..Default::default()
                        },
                        |window, cx| cx.new(|cx| Screen::new(title, depth, taps, window, cx)),
                    )
                    .expect("opening a hosted window");
                let control = app
                    .update(|cx| window.update(cx, |_, window, _| window.hosted_surface()))
                    .expect("the window was just opened")
                    .expect("a hosted window has a surface");
                Rc::new(Self {
                    window,
                    control,
                    appeared: Cell::new(true),
                    name,
                })
            });
            SURFACES.with_borrow_mut(|surfaces| {
                surfaces.retain(|surface| surface.strong_count() > 0);
                surfaces.push(Rc::downgrade(&surface));
            });
            surface
        }

        fn set_state(&self, state: HostedSurfaceState) {
            self.control.set_state(state);
            self.control.set_active(state == HostedSurfaceState::Live);
        }
    }

    struct ScreenState {
        name: String,
        depth: usize,
        surface: OnceCell<Rc<Surface>>,
    }

    define_class!(
        #[unsafe(super = UIViewController)]
        #[thread_kind = MainThreadOnly]
        #[name = "HostedExampleScreen"]
        #[ivars = ScreenState]
        struct ScreenController;

        impl ScreenController {
            #[unsafe(method(viewDidLoad))]
            fn view_did_load(&self) {
                unsafe {
                    let _: () = msg_send![super(self), viewDidLoad];
                }
                let (name, depth) = (self.ivars().name.clone(), self.ivars().depth);
                let view = self.view().expect("UIKit loads the view first");
                // SAFETY: This controller drops the surface while it still owns the view.
                let surface = unsafe { Surface::open(&view, name, depth) };
                if self.ivars().surface.set(surface).is_err() {
                    unreachable!("a view loads once");
                }
            }

            #[unsafe(method(viewWillAppear:))]
            fn view_will_appear(&self, animated: bool) {
                unsafe {
                    let _: () = msg_send![super(self), viewWillAppear: animated];
                }
                self.set_appeared(true);
            }

            #[unsafe(method(viewDidDisappear:))]
            fn view_did_disappear(&self, animated: bool) {
                unsafe {
                    let _: () = msg_send![super(self), viewDidDisappear: animated];
                }
                self.set_appeared(false);
            }
        }
    );

    impl ScreenController {
        fn new(name: String, depth: usize, main_thread: MainThreadMarker) -> Retained<Self> {
            let title = NSString::from_str(&format!("Native title {depth}"));
            let this = Self::alloc(main_thread).set_ivars(ScreenState {
                name,
                depth,
                surface: OnceCell::new(),
            });
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            this.setTitle(Some(&title));
            this
        }

        fn set_appeared(&self, appeared: bool) {
            if let Some(surface) = self.ivars().surface.get() {
                surface.appeared.set(appeared);
                surface.set_state(if appeared {
                    HostedSurfaceState::Live
                } else {
                    HostedSurfaceState::Frozen
                });
                eprintln!("hosted example: {} appeared: {appeared}", self.ivars().name);
            }
        }
    }

    /// Two surfaces above each other, with a native button over both that resizes them and
    /// flips the lower one between light and dark.
    struct SplitState {
        depth: usize,
        children: OnceCell<[Retained<ScreenController>; 2]>,
        button: OnceCell<Retained<UIButton>>,
        lowered: Cell<bool>,
        /// With `HOSTED_EXAMPLE_COVER`, what the native button opens over the lower half.
        cover: OnceCell<(Rc<Surface>, Retained<UIView>)>,
    }

    define_class!(
        #[unsafe(super = UIViewController)]
        #[thread_kind = MainThreadOnly]
        #[name = "HostedExampleSplit"]
        #[ivars = SplitState]
        struct SplitController;

        impl SplitController {
            #[unsafe(method(viewDidLoad))]
            fn view_did_load(&self) {
                unsafe {
                    let _: () = msg_send![super(self), viewDidLoad];
                }
                let main_thread = self.mtm();
                let view = self.view().expect("UIKit loads the view first");
                let children = ["Upper", "Lower"].map(|name| {
                    let child =
                        ScreenController::new(name.into(), self.ivars().depth, main_thread);
                    self.addChildViewController(&child);
                    let child_view = child.view().expect("UIKit loads the view");
                    // Surfaces must cope with a view that has no size yet.
                    child_view.setFrame(CGRect::new(CGPoint::ZERO, CGSize::ZERO));
                    view.addSubview(&child_view);
                    child.didMoveToParentViewController(Some(self));
                    child
                });
                assert!(self.ivars().children.set(children).is_ok());

                let button = UIButton::buttonWithType(UIButtonType::System, main_thread);
                button.setTitle_forState(
                    Some(&NSString::from_str("Native button")),
                    UIControlState::Normal,
                );
                // SAFETY: This controller implements `toggle:` and outlives its button.
                unsafe {
                    button.addTarget_action_forControlEvents(
                        Some(self),
                        sel!(toggle:),
                        UIControlEvents::TouchUpInside,
                    );
                }
                view.addSubview(&button);
                assert!(self.ivars().button.set(button).is_ok());
            }

            #[unsafe(method(viewDidLayoutSubviews))]
            fn view_did_layout_subviews(&self) {
                unsafe {
                    let _: () = msg_send![super(self), viewDidLayoutSubviews];
                }
                self.place();
            }

            #[unsafe(method(toggle:))]
            fn toggle(&self, _: &AnyObject) {
                let lowered = !self.ivars().lowered.get();
                self.ivars().lowered.set(lowered);
                eprintln!("hosted example: native button tapped");
                if std::env::var_os("HOSTED_EXAMPLE_COVER").is_some() {
                    self.cover();
                    return;
                }
                if std::env::var_os("HOSTED_EXAMPLE_LAYOUT_TWICE").is_some() {
                    self.lay_out_twice(!lowered);
                    return;
                }
                if let Some([_, lower]) = self.ivars().children.get() {
                    lower.setOverrideUserInterfaceStyle(if lowered {
                        UIUserInterfaceStyle::Dark
                    } else {
                        UIUserInterfaceStyle::Unspecified
                    });
                }
                if std::env::var_os("HOSTED_EXAMPLE_LAYOUT_IN_UPDATE").is_some() {
                    // Not advised: GPUI can take the new size only once the update is over.
                    GPUI.with(|gpui| {
                        let (app, _) = gpui.get().expect("GPUI outlives its screens");
                        app.update(|_| {
                            self.place();
                            if let Some(view) = self.view() {
                                view.layoutIfNeeded();
                            }
                        });
                    });
                    return;
                }
                let this: *const Self = self;
                let animations = block2::RcBlock::new(move || {
                    // SAFETY: UIKit runs the block before `animateWithDuration:` returns.
                    let this = unsafe { &*this };
                    this.place();
                    if let Some(view) = this.view() {
                        view.layoutIfNeeded();
                    }
                });
                UIView::animateWithDuration_animations(0.5, &animations, self.mtm());
            }
        }
    );

    impl SplitController {
        fn new(depth: usize, main_thread: MainThreadMarker) -> Retained<Self> {
            let this = Self::alloc(main_thread).set_ivars(SplitState {
                depth,
                children: OnceCell::new(),
                button: OnceCell::new(),
                lowered: Cell::new(false),
                cover: OnceCell::new(),
            });
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            this.setTitle(Some(&NSString::from_str("Two surfaces")));
            this
        }

        /// Opens a surface in a view that is in the window already, laid out while hidden and
        /// shown in the same turn, the way a tab bar opens a tab on the first visit.
        fn cover(&self) {
            let (Some(view), None) = (self.view(), self.ivars().cover.get()) else {
                return;
            };
            let host = UIView::new(self.mtm());
            let size = view.bounds().size;
            let half = size.height / 2.;
            host.setFrame(CGRect::new(
                CGPoint::new(0., half),
                CGSize::new(size.width, half),
            ));
            host.setHidden(true);
            view.addSubview(&host);
            // SAFETY: The cell drops the surface before the view.
            let surface = unsafe { Surface::open(&host, "Cover".into(), self.ivars().depth + 1) };
            host.layoutIfNeeded();
            surface.set_state(HostedSurfaceState::Live);
            host.setHidden(false);
            // The layout above presented with the transaction of this turn.
            surface.control.render_now(PresentTiming::Immediate, true);
            let _ = self.ivars().cover.set((surface, host));
        }

        /// Moves the lower surface's insets away and back in one transaction, as happens on the
        /// way when the phone turns. The picture must stay as it was, also when the application
        /// asks for a frame in between.
        fn lay_out_twice(&self, frame_between: bool) {
            let Some([_, lower]) = self.ivars().children.get() else {
                return;
            };
            for top in [60., 0.] {
                lower.setAdditionalSafeAreaInsets(UIEdgeInsets {
                    top,
                    left: 0.,
                    bottom: 0.,
                    right: 0.,
                });
                if let Some(view) = lower.view() {
                    view.layoutIfNeeded();
                }
                if let Some(surface) = lower.ivars().surface.get()
                    && frame_between
                    && top > 0.
                {
                    let timing = PresentTiming::WithTransaction;
                    surface.control.render_now(timing, false);
                }
            }
            eprintln!("hosted example: laid out twice, frame between: {frame_between}");
        }

        fn place(&self) {
            let (Some(view), Some([upper, lower]), Some(button)) = (
                self.view(),
                self.ivars().children.get(),
                self.ivars().button.get(),
            ) else {
                return;
            };
            let size = view.bounds().size;
            let ratio = if self.ivars().lowered.get() { 0.7 } else { 0.5 };
            let split = (size.height * ratio).round();
            let frame =
                |y, height| CGRect::new(CGPoint::new(0., y), CGSize::new(size.width, height));
            if let Some(upper) = upper.view() {
                upper.setFrame(frame(0., split));
            }
            if let Some(lower) = lower.view() {
                lower.setFrame(frame(split, size.height - split));
            }
            button.setFrame(CGRect::new(
                CGPoint::new(size.width / 2. - 80., split - 22.),
                CGSize::new(160., 44.),
            ));
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            GPUI.with(|gpui| {
                let (app, _) = gpui.get().expect("GPUI outlives its screens");
                app.update(|cx| {
                    self.window
                        .update(cx, |_, window, _| window.remove_window())
                        .expect("only this closes the window");
                });
            });
            eprintln!("hosted example: {} closed", self.name);
        }
    }

    fn push(depth: usize) {
        if let Some(navigation) = NAVIGATION.with_borrow(Clone::clone) {
            let screen = ScreenController::new(format!("Screen {depth}"), depth, navigation.mtm());
            navigation.pushViewController_animated(&screen, true);
        }
    }

    fn push_split(depth: usize) {
        if let Some(navigation) = NAVIGATION.with_borrow(Clone::clone) {
            let split = SplitController::new(depth, navigation.mtm());
            navigation.pushViewController_animated(&split, true);
        }
    }

    /// Stops every surface in the background, and the shown ones start again after it.
    fn set_foreground(foreground: bool) {
        let surfaces = SURFACES.with_borrow(Clone::clone);
        for surface in surfaces.iter().filter_map(Weak::upgrade) {
            surface.set_state(if foreground && surface.appeared.get() {
                HostedSurfaceState::Live
            } else {
                HostedSurfaceState::Frozen
            });
            // Not needed, but shows that a second present in the same turn loses no frame.
            if foreground
                && surface.appeared.get()
                && std::env::var_os("HOSTED_EXAMPLE_PRESENT_TWICE").is_some()
            {
                surface.control.render_now(PresentTiming::Immediate, false);
            }
        }
        eprintln!("hosted example: foreground: {foreground}");
    }

    #[cfg(debug_assertions)]
    fn log_state(cx: &mut App) {
        let surfaces = SURFACES.with_borrow(Clone::clone);
        let state = cx.debug_state();
        for surface in surfaces.iter().filter_map(Weak::upgrade) {
            let hosted = surface.control.state();
            let id = surface.window.window_id().as_u64();
            let platform = state["windows"]
                .as_array()
                .and_then(|windows| windows.iter().find(|window| window["id"] == id))
                .map(|window| window["platform"].to_string())
                .unwrap_or_default();
            surface
                .window
                .update(cx, |screen, window, cx| {
                    let insets = window.insets();
                    eprintln!(
                        "state: {} {hosted:?} active={} size={:?} safe_area={:?} ime={:?} {:?} \
                         renders={} scroll={:?} taps={} note={:?} link={platform}",
                        screen.name,
                        window.is_window_active(),
                        window.viewport_size(),
                        insets.safe_area,
                        insets.ime.bottom,
                        window.appearance(),
                        screen.renders,
                        screen.scroll.0.borrow().base_handle.offset().y,
                        screen.taps.read(cx).0,
                        screen.note,
                    );
                })
                .expect("a live surface has a window");
        }
    }

    #[cfg(not(debug_assertions))]
    fn log_state(_: &mut App) {}

    define_class!(
        #[unsafe(super = NSObject)]
        #[thread_kind = MainThreadOnly]
        #[name = "HostedExampleAppDelegate"]
        struct AppDelegate;

        unsafe impl NSObjectProtocol for AppDelegate {}

        unsafe impl UIApplicationDelegate for AppDelegate {
            #[unsafe(method(application:didFinishLaunchingWithOptions:))]
            unsafe fn did_finish_launching(
                &self,
                _application: &UIApplication,
                _options: Option<&NSDictionary<UIApplicationLaunchOptionsKey, AnyObject>>,
            ) -> bool {
                let app = Application::with_platform(Rc::new(IosPlatform::new_embedded()))
                    .run_embedded(|_| {});
                let taps = app.update(|cx| cx.new(|_| Taps(0)));
                if cfg!(debug_assertions) && std::env::var_os("HOSTED_EXAMPLE_LOG").is_some() {
                    app.update(|cx| {
                        cx.spawn(async move |cx| {
                            loop {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_secs(1))
                                    .await;
                                cx.update(log_state);
                            }
                        })
                        .detach();
                    });
                }
                GPUI.with(|gpui| assert!(gpui.set((app, taps)).is_ok()));
                true
            }

            #[unsafe(method_id(application:configurationForConnectingSceneSession:options:))]
            fn configuration_for_scene(
                &self,
                _application: &UIApplication,
                session: &UISceneSession,
                _options: &UISceneConnectionOptions,
            ) -> Retained<UISceneConfiguration> {
                let configuration = UISceneConfiguration::initWithName_sessionRole(
                    UISceneConfiguration::alloc(self.mtm()),
                    None,
                    &session.role(),
                );
                unsafe { configuration.setDelegateClass(Some(SceneDelegate::class())) };
                configuration
            }
        }
    );

    define_class!(
        #[unsafe(super = NSObject)]
        #[thread_kind = MainThreadOnly]
        #[name = "HostedExampleSceneDelegate"]
        #[ivars = OnceCell<Retained<UIWindow>>]
        struct SceneDelegate;

        impl SceneDelegate {
            #[unsafe(method_id(init))]
            fn init(this: objc2::rc::Allocated<Self>) -> Retained<Self> {
                let this = this.set_ivars(OnceCell::new());
                unsafe { msg_send![super(this), init] }
            }
        }

        unsafe impl NSObjectProtocol for SceneDelegate {}
        unsafe impl UIWindowSceneDelegate for SceneDelegate {}

        unsafe impl UISceneDelegate for SceneDelegate {
            #[unsafe(method(scene:willConnectToSession:options:))]
            fn will_connect(
                &self,
                scene: &UIScene,
                _session: &UISceneSession,
                _options: &UISceneConnectionOptions,
            ) {
                let Some(scene) = scene.downcast_ref::<UIWindowScene>() else {
                    return;
                };
                let main_thread = self.mtm();
                let navigation = UINavigationController::initWithRootViewController(
                    UINavigationController::alloc(main_thread),
                    &ScreenController::new("Screen 1".into(), 1, main_thread),
                );
                let window = UIWindow::initWithWindowScene(UIWindow::alloc(main_thread), scene);
                window.setRootViewController(Some(&navigation));
                window.makeKeyAndVisible();
                NAVIGATION.set(Some(navigation));
                assert!(self.ivars().set(window).is_ok());
            }

            #[unsafe(method(sceneWillEnterForeground:))]
            fn will_enter_foreground(&self, _: &UIScene) {
                set_foreground(true);
            }

            #[unsafe(method(sceneDidEnterBackground:))]
            fn did_enter_background(&self, _: &UIScene) {
                set_foreground(false);
            }
        }
    );

    pub fn main() {
        let main_thread = MainThreadMarker::new().expect("main runs on the main thread");
        SceneDelegate::class();
        let delegate = NSString::from_class(AppDelegate::class());
        UIApplication::main(None, Some(&delegate), main_thread);
    }
}

#[cfg(target_os = "ios")]
fn main() {
    app::main();
}

#[cfg(not(target_os = "ios"))]
fn main() {
    eprintln!("Build this example for an iOS target and package it with build-simulator.sh.");
}
