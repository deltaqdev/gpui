//! A UIKit application that shows GPUI inside its own navigation controller.
//!
//! UIKit owns the application, the scene and every screen. GPUI fills one view per screen.

#[cfg(target_os = "ios")]
mod app {
    use gpui::{
        Application, ApplicationHandle, Context, Entity, Window, WindowHandle, WindowKind,
        WindowOptions, div,
        hosted::{HostedAttach, HostedSurfaceState, HostedTarget, PlatformHostedSurface},
        prelude::*,
        px, rgb,
    };
    use gpui_platform_ios::IosPlatform;
    use objc2::{
        ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObjectProtocol},
    };
    use objc2_foundation::{NSDictionary, NSObject, NSString};
    use objc2_ui_kit::{
        UIApplication, UIApplicationDelegate, UIApplicationLaunchOptionsKey,
        UINavigationController, UIScene, UISceneConfiguration, UISceneConnectionOptions,
        UISceneDelegate, UISceneSession, UIViewController, UIWindow, UIWindowScene,
        UIWindowSceneDelegate,
    };
    use raw_window_handle::{RawWindowHandle, UiKitWindowHandle};
    use std::{
        cell::{OnceCell, RefCell},
        ptr::NonNull,
        rc::Rc,
    };

    thread_local! {
        static GPUI: OnceCell<(ApplicationHandle, Entity<Taps>)> = const { OnceCell::new() };
        static NAVIGATION: RefCell<Option<Retained<UINavigationController>>> =
            const { RefCell::new(None) };
    }

    /// State shared by every screen.
    struct Taps(usize);

    struct Screen {
        depth: usize,
        taps: Entity<Taps>,
    }

    impl Render for Screen {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let button = |id: &'static str, label: String| {
                div()
                    .id(id)
                    .px_6()
                    .py_3()
                    .rounded_lg()
                    .bg(rgb(0x246bfd))
                    .text_xl()
                    .child(label)
            };
            let insets = window.insets().safe_area;
            div()
                .size_full()
                .pt(insets.top)
                .pb(insets.bottom)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_6()
                .bg(rgb(if self.depth % 2 == 1 {
                    0x101622
                } else {
                    0x1d3557
                }))
                .text_color(rgb(0xf5f7ff))
                .border(px(4.))
                .border_color(rgb(0xffb703))
                .child(div().text_3xl().child(format!("Screen {}", self.depth)))
                .child(
                    button("tap", format!("Taps: {}", self.taps.read(cx).0)).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.taps.update(cx, |taps, cx| {
                                taps.0 += 1;
                                cx.notify();
                            });
                        },
                    )),
                )
                .child(button("push", "Push a screen".into()).on_click(cx.listener(
                    |this, _, _, cx| {
                        let depth = this.depth + 1;
                        // UIKit can call back into GPUI, so leave this update first.
                        cx.spawn(async move |_, _| push(depth)).detach();
                    },
                )))
        }
    }

    struct Surface {
        window: WindowHandle<Screen>,
        control: Rc<dyn PlatformHostedSurface>,
    }

    struct ScreenState {
        depth: usize,
        surface: OnceCell<Surface>,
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
                let depth = self.ivars().depth;
                let view = self.view().expect("UIKit loads the view first");
                let handle = UiKitWindowHandle::new(NonNull::from(&*view).cast());
                // SAFETY: The surface closes in `Drop`, while this controller still owns the view.
                let target = unsafe {
                    HostedTarget::new(RawWindowHandle::UiKit(handle), HostedAttach::Child)
                };
                let surface = GPUI.with(|gpui| {
                    let (app, taps) = gpui.get().expect("GPUI starts before the first scene");
                    let taps = taps.clone();
                    let window = app
                        .open_window(
                            WindowOptions {
                                kind: WindowKind::Hosted(target),
                                inactive_frame_interval: None,
                                ..Default::default()
                            },
                            |_, cx| {
                                cx.new(|cx| {
                                    cx.observe(&taps, |_, _, cx| cx.notify()).detach();
                                    Screen { depth, taps }
                                })
                            },
                        )
                        .expect("opening a hosted window");
                    let control = app
                        .update(|cx| window.update(cx, |_, window, _| window.hosted_surface()))
                        .expect("the window was just opened")
                        .expect("a hosted window has a surface");
                    Surface { window, control }
                });
                if self.ivars().surface.set(surface).is_err() {
                    unreachable!("a view loads once");
                }
            }

            #[unsafe(method(viewWillAppear:))]
            fn view_will_appear(&self, animated: bool) {
                unsafe {
                    let _: () = msg_send![super(self), viewWillAppear: animated];
                }
                self.set_state(HostedSurfaceState::Live);
            }

            #[unsafe(method(viewDidDisappear:))]
            fn view_did_disappear(&self, animated: bool) {
                unsafe {
                    let _: () = msg_send![super(self), viewDidDisappear: animated];
                }
                self.set_state(HostedSurfaceState::Frozen);
            }
        }
    );

    impl ScreenController {
        fn new(depth: usize, main_thread: MainThreadMarker) -> Retained<Self> {
            let this = Self::alloc(main_thread).set_ivars(ScreenState {
                depth,
                surface: OnceCell::new(),
            });
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            this.setTitle(Some(&NSString::from_str(&format!("Native title {depth}"))));
            this
        }

        fn set_state(&self, state: HostedSurfaceState) {
            if let Some(surface) = self.ivars().surface.get() {
                surface.control.set_state(state);
                surface
                    .control
                    .set_active(state == HostedSurfaceState::Live);
                eprintln!("hosted example: screen {} is {state:?}", self.ivars().depth);
            }
        }
    }

    impl Drop for ScreenState {
        fn drop(&mut self) {
            let Some(surface) = self.surface.take() else {
                return;
            };
            GPUI.with(|gpui| {
                let (app, _) = gpui.get().expect("GPUI outlives its screens");
                app.update(|cx| {
                    surface
                        .window
                        .update(cx, |_, window, _| window.remove_window())
                        .expect("only the controller closes its window");
                });
            });
            eprintln!("hosted example: screen {} closed", self.depth);
        }
    }

    fn push(depth: usize) {
        let navigation = NAVIGATION.with_borrow(Clone::clone);
        if let Some(navigation) = navigation {
            let screen = ScreenController::new(depth, navigation.mtm());
            navigation.pushViewController_animated(&screen, true);
        }
    }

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
                    &ScreenController::new(1, main_thread),
                );
                let window = UIWindow::initWithWindowScene(UIWindow::alloc(main_thread), scene);
                window.setRootViewController(Some(&navigation));
                window.makeKeyAndVisible();
                NAVIGATION.set(Some(navigation));
                assert!(self.ivars().set(window).is_ok());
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
