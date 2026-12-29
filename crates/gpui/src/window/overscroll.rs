//! Pulling a scroll container past its ends by touch, and its way back.
//!
//! Containers keep their scroll offsets within the content. How far one is pulled past an end is
//! held apart, in a cell that the container adds where it places its children, so everything that
//! reads or sets a scroll offset is unaffected. The window moves one container at a time.

use super::{HitTest, HitboxId, ScrollerKey, Window};
use crate::{
    App, Bounds, EntityId, Instant, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource,
    TouchPhase, px,
};
use std::{cell::Cell, rc::Rc};

/// How much of a finger's movement the content follows when it is only just past its end, as in
/// `UIScrollView`. It follows less the further it is.
const RESISTANCE: f32 = 0.55;

/// The angular frequency of the critically damped spring that brings the content back. Chosen,
/// not measured on `UIScrollView`.
const SPRING_FREQUENCY: f32 = 10.;

/// A bounce this close to its end looks finished, so a touch taps instead of catching it.
const CATCH_DISTANCE: Pixels = px(8.);

/// Less content than this below a container's end is rounding.
const MIN_BELOW: Pixels = px(1.);

/// The container that is, or can be, pulled past its end.
pub(super) struct Overscroll {
    /// How far the content is drawn from its end, positive when it is below its start.
    distance: Rc<Cell<Pixels>>,
    bounds: Bounds<Pixels>,
    scroller: (ScrollerKey, HitboxId),
    view: EntityId,
    /// How far the finger has pulled, before resistance.
    pulled: Pixels,
    /// How far the container could scroll down when it was last painted. None at its end, until
    /// the content grows.
    below: Pixels,
    spring: Option<Spring>,
}

struct Spring {
    started_at: Instant,
    distance: f32,
    velocity: f32,
}

impl Spring {
    /// Where the content is, or `None` once it is back.
    fn distance_at(&self, now: Instant) -> Option<f32> {
        let time = now.saturating_duration_since(self.started_at).as_secs_f32();
        let decay = (-SPRING_FREQUENCY * time).exp();
        let distance =
            (self.distance + (self.velocity + SPRING_FREQUENCY * self.distance) * time) * decay;
        let side = if self.distance == 0. {
            self.velocity
        } else {
            self.distance
        };
        let is_back =
            distance * side < 0. || (time * SPRING_FREQUENCY > 1. && distance.abs() < 0.5);
        (!is_back).then_some(distance)
    }
}

impl Overscroll {
    fn height(&self) -> f32 {
        f32::from(self.bounds.size.height).max(1.)
    }

    fn is_hit(&self, hit_test: &HitTest) -> bool {
        hit_test.ids.contains(&self.scroller.1)
    }

    pub(super) fn update(&mut self, scroller: ScrollerKey, hitbox: HitboxId, below: Pixels) {
        if self.scroller.0 == scroller {
            self.scroller.1 = hitbox;
            self.below = below;
        }
    }

    /// The part of `pulled` that scrolls content which has grown below the end by now.
    fn grown_below(&mut self, pulled: Pixels) -> Pixels {
        if pulled > px(0.) || self.below < MIN_BELOW {
            return px(0.);
        }
        let scrolled = pulled.max(-self.below);
        self.below += scrolled;
        scrolled
    }

    fn pull(&mut self, pulled: Pixels, cx: &mut App) {
        self.pulled = pulled;
        self.spring = None;
        let height = self.height();
        let pulled = f32::from(pulled);
        let distance = height * (1. - 1. / (pulled.abs() * RESISTANCE / height + 1.));
        self.draw_at(distance.copysign(pulled), cx);
    }

    /// Takes the content from the spring, where it is.
    fn catch(&mut self) {
        if self.spring.take().is_some() {
            let height = self.height();
            let distance = f32::from(self.distance.get());
            let remaining = (height - distance.abs()).max(1.);
            self.pulled = px(height * distance / (RESISTANCE * remaining));
        }
    }

    /// `velocity` is the content's, in pixels per second.
    fn release(&mut self, velocity: f32, now: Instant) {
        self.spring = Some(Spring {
            started_at: now,
            distance: self.distance.get().into(),
            velocity,
        });
    }

    fn draw_at(&self, distance: f32, cx: &mut App) {
        let distance = px(distance);
        if self.distance.replace(distance) != distance {
            cx.notify(self.view);
        }
    }
}

impl Window {
    /// Called by a scroll container that can scroll vertically, or bounces while its content fits,
    /// for each step it receives. If no container moves for the step, the first one to call this
    /// is pulled past its end.
    ///
    /// Returns whether it can be. The container must then keep its offset within the content.
    pub(crate) fn offer_overscroll(
        &mut self,
        event: &ScrollEvent,
        distance: &Rc<Cell<Pixels>>,
        bounds: Bounds<Pixels>,
        scroller: (ScrollerKey, HitboxId),
        view: EntityId,
    ) -> bool {
        if !self.touch_gestures.bounces()
            || event.source != ScrollSource::Touch
            || event_delta(event).y == px(0.)
        {
            return false;
        }
        self.overscroll_offer.get_or_insert_with(|| Overscroll {
            distance: distance.clone(),
            bounds,
            scroller,
            view,
            pulled: px(0.),
            below: px(0.),
            spring: None,
        });
        true
    }

    /// Dispatches a step of a pan or a fling, less what it moves content past its end.
    pub(super) fn dispatch_touch_scroll(&mut self, mut event: ScrollEvent, cx: &mut App) {
        self.overscroll_offer = None;
        let hit_test = self.rendered_frame.hit_test(event.position);
        // While something else is panned, a bounce goes on.
        if let Some(overscroll) = self.overscroll.as_mut()
            && (overscroll.spring.is_none() || overscroll.is_hit(&hit_test))
        {
            overscroll.catch();
            let mut delta = event_delta(&event);
            let pulled = overscroll.pulled + delta.y;
            let is_back = f32::from(overscroll.pulled) * f32::from(pulled) <= 0.;
            // Back at its end, the content scrolls by what is left of the step.
            delta.y = if is_back {
                pulled
            } else {
                overscroll.grown_below(pulled)
            };
            if delta.y == pulled {
                self.end_overscroll(cx);
            } else {
                overscroll.pull(pulled - delta.y, cx);
            }
            event.delta = ScrollDelta::Pixels(delta);
        }

        self.dispatch_mouse_event(&event, cx);

        // A fling into the end bounces instead, see `bounce`.
        if self.momentum_step_moved == Some(false)
            && !self.touch_gestures.has_momentum()
            && let Some(mut overscroll) = self.overscroll_offer.take()
        {
            self.end_overscroll(cx);
            overscroll.pull(event_delta(&event).y, cx);
            self.overscroll = Some(overscroll);
        }
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled)
            && let Some(overscroll) = self.overscroll.as_mut()
            && overscroll.spring.is_none()
        {
            let now = Instant::now();
            let velocity = f32::from(self.touch_gestures.momentum_velocity_at(now).y);
            // A fling back into the content goes on, and takes the content along.
            if velocity * f32::from(overscroll.pulled) >= 0. {
                self.touch_gestures.end_momentum();
                // The slope of the curve in `pull`: how far the content moves here for each
                // pixel of the finger.
                let pull = f32::from(overscroll.pulled).abs() * RESISTANCE / overscroll.height();
                overscroll.release(velocity * RESISTANCE / (pull + 1.).powi(2), now);
                self.schedule_overscroll_tick();
            }
        }
    }

    /// Bounces a container that a fling reached the end of at `velocity`.
    pub(super) fn bounce(&mut self, mut overscroll: Overscroll, velocity: Pixels, cx: &mut App) {
        self.end_overscroll(cx);
        overscroll.release(velocity.into(), Instant::now());
        self.overscroll = Some(overscroll);
        self.schedule_overscroll_tick();
    }

    /// Whether a touch stops a bounce, as it does a fling.
    pub(super) fn touch_catches_overscroll(&self, hit_test: &HitTest) -> bool {
        self.overscroll.as_ref().is_some_and(|overscroll| {
            overscroll.is_hit(hit_test) && overscroll.distance.get().abs() >= CATCH_DISTANCE
        })
    }

    fn end_overscroll(&mut self, cx: &mut App) {
        if let Some(overscroll) = self.overscroll.take() {
            overscroll.draw_at(0., cx);
        }
    }

    pub(super) fn tick_overscroll(&mut self, now: Instant, cx: &mut App) {
        let Some(overscroll) = self.overscroll.as_ref() else {
            return;
        };
        let Some(spring) = overscroll.spring.as_ref() else {
            return;
        };
        match spring.distance_at(now) {
            Some(distance) => {
                overscroll.draw_at(distance, cx);
                self.schedule_overscroll_tick();
            }
            None => self.end_overscroll(cx),
        }
    }

    fn schedule_overscroll_tick(&mut self) {
        if !std::mem::replace(&mut self.overscroll_tick_scheduled, true) {
            self.on_next_frame(|window, cx| {
                window.overscroll_tick_scheduled = false;
                window.tick_overscroll(window.frame_time(), cx);
            });
        }
    }
}

fn event_delta(event: &ScrollEvent) -> Point<Pixels> {
    // Touches scroll by pixels, so there are no lines to convert.
    event.delta.pixel_delta(px(0.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, FollowMode, InputEvent as _, InteractiveElement as _,
        IntoElement, ListAlignment, ListState, ParentElement as _, Render, ScrollHandle,
        StatefulInteractiveElement as _, Styled as _, TestAppContext, TouchEvent, TouchId,
        UniformListScrollHandle, WindowHandle, canvas, div, list, point,
        prelude::FluentBuilder as _, size, uniform_list,
    };
    use std::time::Duration;

    #[derive(Clone)]
    enum Kind {
        Div(ScrollHandle),
        UniformList(UniformListScrollHandle),
        List(ListState),
    }

    impl Kind {
        fn all() -> [Self; 3] {
            Self::with_rows(10)
        }

        fn with_rows(rows: usize) -> [Self; 3] {
            [
                Self::Div(ScrollHandle::new()),
                Self::UniformList(UniformListScrollHandle::new()),
                Self::List(ListState::new(rows, ListAlignment::Top, px(1000.))),
            ]
        }

        /// The offset that applications see, 0 at the start and negative below it.
        fn offset(&self) -> Pixels {
            match self {
                Self::Div(handle) => handle.offset().y,
                Self::UniformList(handle) => handle.0.borrow().base_handle.offset().y,
                Self::List(state) => state.scroll_px_offset_for_scrollbar().y,
            }
        }
    }

    /// Rows of 100 px in a view of 300 px. The top of the first and tenth row are recorded
    /// where they are drawn.
    struct Page {
        kind: Kind,
        rows: usize,
        always_bounces: bool,
        first: Rc<Cell<Pixels>>,
        last: Rc<Cell<Pixels>>,
        clicks: Rc<Cell<usize>>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (first, last) = (self.first.clone(), self.last.clone());
            let clicks = self.clicks.clone();
            let row = move |index: usize| {
                let (first, last, clicks) = (first.clone(), last.clone(), clicks.clone());
                div()
                    .id(index)
                    .h(px(100.))
                    .w_full()
                    .flex_none()
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
                    .child(canvas(
                        move |bounds, _, _| match index {
                            0 => first.set(bounds.top()),
                            9 => last.set(bounds.top()),
                            _ => {}
                        },
                        |_, _, _, _| {},
                    ))
            };
            let (rows, always) = (self.rows, self.always_bounces);
            match &self.kind {
                Kind::Div(handle) => div()
                    .id("page")
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(handle)
                    .when(always, |page| page.always_bounce())
                    .children((0..rows).map(row))
                    .into_any_element(),
                Kind::UniformList(handle) => {
                    uniform_list("page", rows, move |range, _, _| range.map(&row).collect())
                        .size_full()
                        .track_scroll(handle)
                        .when(always, |page| page.always_bounce())
                        .into_any_element()
                }
                Kind::List(state) => list(state.clone(), move |index, _, _| {
                    row(index).into_any_element()
                })
                .size_full()
                .when(always, |page| page.always_bounce())
                .into_any_element(),
            }
        }
    }

    struct Test {
        window: WindowHandle<Page>,
        kind: Kind,
        first: Rc<Cell<Pixels>>,
        last: Rc<Cell<Pixels>>,
        clicks: Rc<Cell<usize>>,
    }

    impl Test {
        fn new(kind: Kind, bounces: bool, cx: &mut TestAppContext) -> Self {
            Self::with_rows(kind, 10, false, bounces, cx)
        }

        fn with_rows(
            kind: Kind,
            rows: usize,
            always_bounces: bool,
            bounces: bool,
            cx: &mut TestAppContext,
        ) -> Self {
            let first = Rc::new(Cell::new(px(-1.)));
            let last = Rc::new(Cell::new(px(-1.)));
            let clicks = Rc::new(Cell::new(0));
            let window = cx.open_window(size(px(200.), px(300.)), |window, _| {
                window.touch_gestures.set_bounces(bounces);
                Page {
                    kind: kind.clone(),
                    rows,
                    always_bounces,
                    first: first.clone(),
                    last: last.clone(),
                    clicks: clicks.clone(),
                }
            });
            let test = Self {
                window,
                kind,
                first,
                last,
                clicks,
            };
            test.update(cx, |_, _| {});
            test
        }

        fn update<R>(
            &self,
            cx: &mut TestAppContext,
            update: impl FnOnce(&mut Window, &mut App) -> R,
        ) -> R {
            cx.update_window(self.window.into(), |_, window, cx| {
                let result = update(window, cx);
                window.draw(cx).clear(cx);
                result
            })
            .unwrap()
        }

        fn touch(&self, cx: &mut TestAppContext, phase: TouchPhase, y: f32, at: Option<Instant>) {
            self.update(cx, |window, cx| {
                let event = TouchEvent {
                    id: TouchId(1),
                    phase,
                    position: point(px(100.), px(y)),
                    predicted_position: None,
                    force: None,
                    timestamp: at,
                };
                window.dispatch_event(event.to_platform_input(), cx);
            });
        }

        /// Drags without releasing. The first 8 px are the slop.
        fn drag(&self, cx: &mut TestAppContext, from: f32, to: f32) {
            self.touch(cx, TouchPhase::Started, from, None);
            for step in 1..=10 {
                let y = from + (to - from) * step as f32 / 10.;
                self.touch(cx, TouchPhase::Moved, y, None);
            }
        }

        /// 2,000 px per second, on the touch's own clock.
        fn flick(&self, cx: &mut TestAppContext, step: f32) {
            let released = Instant::now();
            let at = |n: u64| Some(released - Duration::from_millis(50 - 10 * n));
            self.touch(cx, TouchPhase::Started, 150., at(0));
            for n in 1..=5 {
                self.touch(cx, TouchPhase::Moved, 150. + step * n as f32, at(n));
            }
            self.touch(cx, TouchPhase::Ended, 150. + step * 5., at(5));
        }

        fn scroll_to_end(&self, cx: &mut TestAppContext) {
            match &self.kind {
                Kind::Div(handle) => handle.scroll_to_bottom(),
                Kind::UniformList(handle) => handle.scroll_to_bottom(),
                Kind::List(state) => state.scroll_to_end(),
            }
            self.update(cx, |window, _| window.refresh());
            self.update(cx, |window, _| window.refresh());
        }

        fn is_pulled(&self, cx: &mut TestAppContext) -> bool {
            self.update(cx, |window, _| window.overscroll.is_some())
        }

        /// The distances of a bounce, frame by frame, as `position` is drawn.
        fn bounce(&self, cx: &mut TestAppContext, position: impl Fn() -> Pixels) -> Vec<f32> {
            let start = Instant::now();
            let mut distances = Vec::new();
            for frame in 1..200 {
                self.update(cx, |window, cx| {
                    window.tick_overscroll(start + Duration::from_millis(16 * frame), cx);
                });
                distances.push(position().into());
                if self.update(cx, |window, _| window.overscroll.is_none()) {
                    return distances;
                }
            }
            panic!("the bounce does not end: {distances:?}");
        }
    }

    #[gpui::test]
    fn a_drag_pulls_content_past_both_ends(cx: &mut TestAppContext) {
        for kind in Kind::all() {
            let test = Test::new(kind, true, cx);

            // 100 px less the slop, with UIKit's resistance: 300 * (1 - 1 / (92 * 0.55 / 300 + 1)).
            test.drag(cx, 100., 200.);
            assert!((f32::from(test.first.get()) - 43.3).abs() < 0.5);
            assert_eq!(test.kind.offset(), px(0.));
            // The finger takes the content back the same way, and then scrolls it.
            test.touch(cx, TouchPhase::Moved, 98., None);
            assert!((f32::from(test.first.get()) + 10.).abs() < 0.1);
            assert!((f32::from(test.kind.offset()) + 10.).abs() < 0.1);
            test.touch(cx, TouchPhase::Moved, 108., None);
            test.touch(cx, TouchPhase::Moved, 208., None);
            assert!((f32::from(test.first.get()) - 46.5).abs() < 0.5);
            test.touch(cx, TouchPhase::Cancelled, 208., None);

            // Without a fling, as when the system takes the touch away, it comes back straight.
            let distances = test.bounce(cx, || test.first.get());
            assert!(distances.is_sorted_by(|a, b| a >= b), "{distances:?}");
            assert_eq!(distances.last(), Some(&0.));

            // The same at the other end.
            test.scroll_to_end(cx);
            assert_eq!((test.last.get(), test.kind.offset()), (px(200.), px(-700.)));
            test.drag(cx, 200., 100.);
            assert!((f32::from(test.last.get()) - (200. - 43.3)).abs() < 0.5);
            assert_eq!(test.kind.offset(), px(-700.));
            test.touch(cx, TouchPhase::Cancelled, 100., None);
            let distances = test.bounce(cx, || test.last.get());
            assert_eq!(distances.last(), Some(&200.));
            assert_eq!(test.clicks.get(), 0);
        }
    }

    /// Steps below what `Window::record_scroll` records say nothing about the end.
    #[gpui::test]
    fn a_tiny_step_between_the_ends_pulls_nothing(cx: &mut TestAppContext) {
        for tiny in [0.05, -0.05] {
            for kind in Kind::all() {
                let test = Test::new(kind, true, cx);
                test.drag(cx, 250., 42.);
                test.touch(cx, TouchPhase::Cancelled, 42., None);
                let before = test.kind.offset();
                assert_eq!(before, px(-200.));

                let past_slop = f32::signum(tiny) * 8. + tiny;
                test.touch(cx, TouchPhase::Started, 150., None);
                test.touch(cx, TouchPhase::Moved, 150. + past_slop, None);
                test.touch(cx, TouchPhase::Moved, 150. + past_slop + 50., None);
                assert!(test.update(cx, |window, _| window.overscroll.is_none()));
                assert!((f32::from(test.kind.offset() - before) - 50.).abs() < 0.2);
                test.touch(cx, TouchPhase::Cancelled, 0., None);
            }
        }
    }

    #[gpui::test]
    fn a_fling_bounces_at_the_end(cx: &mut TestAppContext) {
        for kind in Kind::all() {
            let test = Test::new(kind, true, cx);
            test.scroll_to_end(cx);
            test.flick(cx, 20.);
            let start = Instant::now();
            for frame in 1..200 {
                test.update(cx, |window, cx| {
                    window.tick_touch_momentum(start + Duration::from_millis(16 * frame), cx);
                });
                if test.update(cx, |window, _| !window.touch_gestures.has_momentum()) {
                    break;
                }
            }
            assert_eq!(test.kind.offset(), px(0.));
            let distances = test.bounce(cx, || test.first.get());
            let furthest = distances.iter().copied().fold(0., f32::max);
            assert!((5. ..70.).contains(&furthest), "{distances:?}");
            assert_eq!(distances.last(), Some(&0.));

            // A touch stops a bounce, and the content stays under the finger.
            test.drag(cx, 100., 200.);
            test.touch(cx, TouchPhase::Ended, 200., None);
            let released = Instant::now();
            test.update(cx, |window, cx| {
                window.tick_overscroll(released + Duration::from_millis(50), cx);
            });
            let caught = test.first.get();
            assert!(caught > px(20.));
            test.touch(cx, TouchPhase::Started, 150., None);
            test.update(cx, |window, cx| {
                window.tick_overscroll(released + Duration::from_millis(500), cx);
            });
            assert_eq!(test.first.get(), caught);
            test.touch(cx, TouchPhase::Moved, 155., None);
            assert!(test.first.get() > caught && test.first.get() < caught + px(4.));
            test.touch(cx, TouchPhase::Cancelled, 155., None);
            assert_eq!(test.clicks.get(), 0);
            test.bounce(cx, || test.first.get());

            // At rest, a touch taps again.
            test.touch(cx, TouchPhase::Started, 150., None);
            test.touch(cx, TouchPhase::Ended, 150., None);
            assert_eq!(test.clicks.get(), 1);
        }
    }

    #[gpui::test]
    fn only_touches_pull_and_only_where_the_platform_bounces(cx: &mut TestAppContext) {
        for kind in Kind::all() {
            let test = Test::new(kind, false, cx);
            test.drag(cx, 100., 200.);
            assert_eq!(test.first.get(), px(0.));
            test.touch(cx, TouchPhase::Ended, 200., None);

            test.update(cx, |window, _| window.touch_gestures.set_bounces(true));
            for delta in [50., -30.] {
                test.update(cx, |window, cx| {
                    let event = ScrollEvent {
                        position: point(px(100.), px(100.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                        source: ScrollSource::Pointer,
                        ..Default::default()
                    };
                    window.dispatch_event(event.to_platform_input(), cx);
                });
                assert!(test.update(cx, |window, _| window.overscroll.is_none()));
            }
            assert_eq!(test.first.get(), px(-30.));
        }
    }

    #[gpui::test]
    fn a_list_keeps_following_its_tail(cx: &mut TestAppContext) {
        let state = ListState::new(10, ListAlignment::Bottom, px(1000.));
        state.set_follow_mode(FollowMode::Tail);
        let test = Test::new(Kind::List(state.clone()), true, cx);
        assert_eq!(test.last.get(), px(200.));

        test.drag(cx, 200., 100.);
        let pulled = test.last.get();
        assert!(pulled < px(160.));
        assert!(state.is_following_tail());
        test.touch(cx, TouchPhase::Moved, 110., None);
        assert!(test.last.get() > pulled);
        assert!(state.is_following_tail());

        // A row that comes in takes the last one's place, and the pull stays as it is.
        let pulled = test.last.get();
        state.splice(10..10, 1);
        test.update(cx, |window, _| window.refresh());
        assert_eq!(test.last.get(), pulled - px(100.));
        test.touch(cx, TouchPhase::Cancelled, 110., None);
        let distances = test.bounce(cx, || test.last.get());
        assert!(distances.is_sorted(), "{distances:?}");
        assert_eq!(distances.last(), Some(&100.));
        assert!(state.is_following_tail());
    }

    #[gpui::test]
    fn content_that_fits_bounces_only_where_it_asks(cx: &mut TestAppContext) {
        for asks in [false, true] {
            for kind in Kind::with_rows(2) {
                let test = Test::with_rows(kind, 2, asks, true, cx);
                for (from, to, distance) in [(100., 200., 43.3), (200., 100., -43.3)] {
                    test.drag(cx, from, to);
                    let expected = if asks { distance } else { 0. };
                    assert!((f32::from(test.first.get()) - expected).abs() < 0.5);
                    test.touch(cx, TouchPhase::Cancelled, to, None);
                    assert_eq!(test.is_pulled(cx), asks);
                    if asks {
                        let distances = test.bounce(cx, || test.first.get());
                        assert_eq!(distances.last(), Some(&0.));
                    }
                }
                test.flick(cx, 20.);
                assert_eq!(test.is_pulled(cx), asks);
                assert_eq!((test.clicks.get(), test.kind.offset()), (0, px(0.)));
                if !asks {
                    assert_eq!(test.first.get(), px(0.));
                    continue;
                }
                test.bounce(cx, || test.first.get());

                // At rest, a touch taps again.
                test.touch(cx, TouchPhase::Started, 50., None);
                test.touch(cx, TouchPhase::Ended, 50., None);
                assert_eq!(test.clicks.get(), 1);
            }
        }
    }

    /// As if it had been so long all along: the finger's whole way scrolls it, up to its new end.
    #[gpui::test]
    fn content_that_grows_below_a_pull_scrolls(cx: &mut TestAppContext) {
        // The first 8 px of the way are the slop.
        for (rows, scrolled, pulled) in [(10, -192_f32, 0_f32), (4, -100., -43.3)] {
            for kind in Kind::with_rows(2) {
                let test = Test::with_rows(kind, 2, true, true, cx);
                test.drag(cx, 250., 200.);
                assert!(test.is_pulled(cx));
                assert_eq!(test.kind.offset(), px(0.));

                if let Kind::List(state) = &test.kind {
                    state.splice(2..2, rows - 2);
                }
                let grow = |page: &mut Page, _: &mut Window, cx: &mut Context<Page>| {
                    page.rows = rows;
                    cx.notify();
                };
                test.window.update(cx, grow).unwrap();
                test.update(cx, |_, _| {});
                test.touch(cx, TouchPhase::Moved, 50., None);
                assert!((f32::from(test.kind.offset()) - scrolled).abs() < 0.1);
                let distance = test.update(cx, |window, _| {
                    let overscroll = window.overscroll.as_ref();
                    overscroll.map_or(0., |overscroll| f32::from(overscroll.distance.get()))
                });
                assert!((distance - pulled).abs() < 0.1, "{distance}");
                test.touch(cx, TouchPhase::Cancelled, 50., None);
            }
        }
    }

    /// A chat that fits still follows its tail once it grows, whichever way it was pulled.
    #[gpui::test]
    fn a_pulled_list_that_fits_follows_its_tail(cx: &mut TestAppContext) {
        for (from, to) in [(100., 200.), (200., 100.)] {
            let state = ListState::new(2, ListAlignment::Bottom, px(1000.));
            state.set_follow_mode(FollowMode::Tail);
            let test = Test::with_rows(Kind::List(state.clone()), 2, true, true, cx);
            let rest = test.first.get();
            test.drag(cx, from, to);
            assert_ne!(test.first.get(), rest);

            // Eight more rows come in under the finger.
            state.splice(2..2, 8);
            test.update(cx, |window, _| window.refresh());
            assert!(state.is_following_tail());
            test.touch(cx, TouchPhase::Cancelled, to, None);
            test.bounce(cx, || test.last.get());
            assert_eq!(test.last.get(), px(200.));
            assert!(state.is_following_tail());
        }
    }
}
