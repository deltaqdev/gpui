//! UIKit's own text selection over text that GPUI draws and nobody edits.
//!
//! UIKit draws the highlight, the handles and the loupe, and opens the edit menu. It reads the text
//! and its geometry through `UITextInput`, whose coordinates here are the window's.

use gpui::{Bounds, Pixels, PlatformSelectableText, TextPlace, TextSelectionMenuItem, point, px};
use gpui_platform_apple::display_link::DisplayLink;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSAttributedStringKey, NSComparisonResult, NSDictionary, NSObject,
    NSObjectNSDelayedPerforming, NSObjectProtocol, NSRange, NSString,
};
use objc2_ui_kit::*;
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    ptr::NonNull,
    time::{Duration, Instant},
};

/// How near an edge a finger with a handle scrolls the text.
const EDGE: f64 = 60.;
/// How fast it scrolls at the edge itself, in points a second.
const EDGE_SPEED: f64 = 900.;
/// The longest step of one scroll, for a tick that comes late.
const LONGEST_TICK: f64 = 0.05;
/// How long the text rests before a menu that UIKit has not shown comes.
const MENU_REST: f64 = 0.3;

/// How far a finger that holds a word may tremble before it selects on, in points.
const RESTING_FINGER: f64 = 10.;
/// How long after a double tap another tap still makes it a triple one.
const TRIPLE_TAP_WAIT: Duration = Duration::from_millis(400);

/// The names UIKit gives its recognizers of a tap. The rest select, and need no tap to fail.
const TAPS: [&str; 2] = [
    "UITextInteractionNameSingleTap",
    "UITextInteractionNameLinkTap",
];
/// Those that follow a finger which moves an end of the selection.
const DRAGS: [&str; 3] = [
    "UITextInteractionNameRangeAdjustment",
    "UITextInteractionNameInteractiveRefinement",
    "UITextInteractionNameTapAndAHalf",
];

define_class!(
    #[unsafe(super = UITextPosition)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUISelectionPosition"]
    #[ivars = TextPlace]
    struct SelectionPosition;
    unsafe impl NSObjectProtocol for SelectionPosition {}
);

impl SelectionPosition {
    fn new(place: TextPlace, main_thread: MainThreadMarker) -> Retained<UITextPosition> {
        let this = Self::alloc(main_thread).set_ivars(place);
        // SAFETY: `UITextPosition` is initialized with `init`.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

define_class!(
    #[unsafe(super = UITextRange)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUISelectionRange"]
    #[ivars = Range<TextPlace>]
    struct SelectionRange;
    unsafe impl NSObjectProtocol for SelectionRange {}
    impl SelectionRange {
        #[unsafe(method_id(start))]
        fn start(&self) -> Retained<UITextPosition> {
            SelectionPosition::new(self.ivars().start, self.mtm())
        }
        #[unsafe(method_id(end))]
        fn end(&self) -> Retained<UITextPosition> {
            SelectionPosition::new(self.ivars().end, self.mtm())
        }
        #[unsafe(method(isEmpty))]
        fn is_empty(&self) -> bool {
            self.ivars().is_empty()
        }
    }
);

impl SelectionRange {
    fn new(range: Range<TextPlace>, main_thread: MainThreadMarker) -> Retained<UITextRange> {
        let this = Self::alloc(main_thread).set_ivars(range);
        // SAFETY: `UITextRange` is initialized with `init`.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

struct HighlightRectIvars {
    rect: CGRect,
    contains_start: bool,
    contains_end: bool,
}

define_class!(
    #[unsafe(super = UITextSelectionRect)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUISelectionHighlightRect"]
    #[ivars = HighlightRectIvars]
    struct HighlightRect;
    unsafe impl NSObjectProtocol for HighlightRect {}
    impl HighlightRect {
        #[unsafe(method(rect))]
        fn rect(&self) -> CGRect {
            self.ivars().rect
        }
        #[unsafe(method(containsStart))]
        fn contains_start(&self) -> bool {
            self.ivars().contains_start
        }
        #[unsafe(method(containsEnd))]
        fn contains_end(&self) -> bool {
            self.ivars().contains_end
        }
        #[unsafe(method(isVertical))]
        fn is_vertical(&self) -> bool {
            false
        }
        #[unsafe(method(writingDirection))]
        fn writing_direction(&self) -> NSWritingDirection {
            NSWritingDirection::Natural
        }
    }
);

/// A finger that moves an end of the selection.
#[derive(Clone, Copy)]
struct SelectionDrag {
    finger: CGPoint,
    /// From the finger to the middle of the end it moves.
    reach: CGPoint,
    /// The end that stays.
    anchor: Option<TextPlace>,
    /// Where a finger came down on the text itself, and on what, until it leaves there.
    held: Option<(CGPoint, TextPlace)>,
    /// When the text last scrolled under it, while it is near an edge.
    scrolled_at: Option<Instant>,
    /// Whether the text scrolled since the finger moved. UIKit's own range is an old one then.
    is_ahead: bool,
}

#[derive(Default)]
pub(super) struct TextSelectionIvars {
    drag: Cell<Option<SelectionDrag>>,
    edge_scroll: RefCell<Option<DisplayLink>>,
    /// The selection drawn last, and where.
    shown: RefCell<(Option<Range<TextPlace>>, Vec<CGRect>)>,
    /// Whether the menu is to come once the text rests.
    menu_waits: Cell<bool>,
    /// When UIKit last asked for its own menu.
    menu_asked_at: Cell<Option<Instant>>,
    double_tapped_at: Cell<Option<Instant>>,
    /// Shows the menu again after a scroll. UIKit's own only opens for a touch.
    menu: RefCell<Option<Retained<UIEditMenuInteraction>>>,
    text: RefCell<Option<PlatformSelectableText>>,
    interaction: RefCell<Option<Retained<UITextInteraction>>>,
    delegate: RefCell<Weak<ProtocolObject<dyn UITextInputDelegate>>>,
    tokenizer: RefCell<Option<Retained<UITextInputStringTokenizer>>>,
    /// The selection as UIKit last heard of it.
    known: RefCell<Option<Range<TextPlace>>>,
}

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUITextSelectionView"]
    #[ivars = TextSelectionIvars]
    pub(super) struct TextSelectionView;

    unsafe impl NSObjectProtocol for TextSelectionView {}

    impl TextSelectionView {
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            self.ivars().text.borrow().is_some()
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: Forwards to `UIView` with the same signature.
            let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            became
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // UIKit hears of the end only while the view has the focus, and would leave its handles.
            self.ivars().menu_waits.set(false);
            self.select(None);
            self.announce();
            // SAFETY: Forwards to `UIView` with the same signature.
            unsafe { msg_send![super(self), resignFirstResponder] }
        }

        #[unsafe(method(pointInside:withEvent:))]
        fn point_inside(&self, point: CGPoint, _event: Option<&UIEvent>) -> bool {
            self.takes_touch(point)
        }

        #[unsafe(method(gestureRecognizerShouldBegin:))]
        fn gesture_should_begin(&self, recognizer: &UIGestureRecognizer) -> bool {
            // SAFETY: Forwards to `UIView` with the same signature.
            let begins: bool =
                unsafe { msg_send![super(self), gestureRecognizerShouldBegin: recognizer] };
            // With nothing selected a tap is the application's, such as one on a link.
            let ours = !is_named(recognizer, &TAPS)
                || (self.selection().is_some() && !self.is_tap_after_double_tap());
            if begins && is_named(recognizer, &["UITextInteractionNameDoubleTap"]) {
                self.ivars().double_tapped_at.set(Some(Instant::now()));
            }
            begins && ours
        }

        #[unsafe(method(gpuiFingerMoved:))]
        fn finger_moved(&self, recognizer: &UIGestureRecognizer) {
            self.follow_finger(recognizer);
        }

        #[unsafe(method(gpuiTripleTapped:))]
        fn triple_tapped(&self, recognizer: &UITapGestureRecognizer) {
            self.select_paragraph(recognizer.locationInView(Some(self)));
        }

        #[unsafe(method(gpuiTextRests))]
        fn text_rests(&self) {
            self.show_menu_again();
        }

        #[unsafe(method(canPerformAction:withSender:))]
        fn can_perform(&self, action: Sel, sender: Option<&AnyObject>) -> bool {
            // SAFETY: Forwards to `UIView` with the same signature.
            let can: bool = unsafe { msg_send![super(self), canPerformAction: action, withSender: sender] };
            let can = can && (action != sel!(copy:) || self.selection().is_some());
            can
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            let text = self.selection().and_then(|range| {
                self.with(|text, window, cx| text.text_for_range(range, window, cx))
            });
            if let Some(text) = text.flatten() {
                // SAFETY: The pasteboard copies the string.
                unsafe {
                    UIPasteboard::generalPasteboard().setString(Some(&NSString::from_str(&text)));
                }
            }
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            let extent = self.with(|text, window, cx| text.extent(window, cx)).flatten();
            self.select(extent);
            self.announce();
            self.show_menu_soon();
        }
    }

    unsafe impl UITextInteractionDelegate for TextSelectionView {
        #[unsafe(method(interactionShouldBegin:atPoint:))]
        fn should_begin(&self, _interaction: &UITextInteraction, point: CGPoint) -> bool {
            let begins = self.takes_touch(point);
            begins
        }
        #[unsafe(method(interactionWillBegin:))]
        fn will_begin(&self, _interaction: &UITextInteraction) {
        }
        #[unsafe(method(interactionDidEnd:))]
        fn did_end(&self, _interaction: &UITextInteraction) {
        }
    }

    unsafe impl UIEditMenuInteractionDelegate for TextSelectionView {
        #[unsafe(method_id(editMenuInteraction:menuForConfiguration:suggestedActions:))]
        fn menu_after_scroll(
            &self,
            _interaction: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
            suggested: &NSArray<UIMenuElement>,
        ) -> Option<Retained<UIMenu>> {
            self.menu(self.selection(), suggested)
        }
        #[unsafe(method(editMenuInteraction:targetRectForConfiguration:))]
        fn menu_target(
            &self,
            _interaction: &UIEditMenuInteraction,
            _configuration: &UIEditMenuConfiguration,
        ) -> CGRect {
            self.shown_selection().unwrap_or(NOWHERE)
        }
    }

    unsafe impl UIKeyInput for TextSelectionView {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            true
        }
        #[unsafe(method(insertText:))]
        fn insert_text(&self, _text: &NSString) {}
        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {}
    }

    unsafe impl UITextInputTraits for TextSelectionView {}

    unsafe impl UITextInput for TextSelectionView {
        #[unsafe(method(isEditable))]
        fn is_editable(&self) -> bool {
            false
        }
        #[unsafe(method_id(textInRange:))]
        fn text_in_range(&self, range: &UITextRange) -> Option<Retained<NSString>> {
            (|| {
                let range = range_of(range)?;
                let text = self.text()?.joined_text(range)?;
                Some(NSString::from_str(&text))
            })()
        }
        #[unsafe(method(replaceRange:withText:))]
        fn replace_range(&self, _range: &UITextRange, _text: &NSString) {}
        #[unsafe(method_id(selectedTextRange))]
        fn selected_text_range(&self) -> Option<Retained<UITextRange>> {
            self.selection().map(|range| SelectionRange::new(range, self.mtm()))
        }
        #[unsafe(method(setSelectedTextRange:))]
        fn set_selected_text_range(&self, range: Option<&UITextRange>) {
            let range = range.and_then(range_of);
            self.select(range.filter(|range| !range.is_empty()));
        }
        #[unsafe(method_id(markedTextRange))]
        fn marked_text_range(&self) -> Option<Retained<UITextRange>> {
            None
        }
        #[unsafe(method_id(markedTextStyle))]
        fn marked_text_style(
            &self,
        ) -> Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>> {
            None
        }
        #[unsafe(method(setMarkedTextStyle:))]
        unsafe fn set_marked_text_style(
            &self,
            _style: Option<&NSDictionary<NSAttributedStringKey, AnyObject>>,
        ) {
        }
        #[unsafe(method(setMarkedText:selectedRange:))]
        fn set_marked_text(&self, _text: Option<&NSString>, _selection: NSRange) {}
        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {}
        #[unsafe(method_id(beginningOfDocument))]
        fn beginning_of_document(&self) -> Retained<UITextPosition> {
            self.new_position(self.extent().start)
        }
        #[unsafe(method_id(endOfDocument))]
        fn end_of_document(&self) -> Retained<UITextPosition> {
            self.new_position(self.extent().end)
        }
        #[unsafe(method_id(textRangeFromPosition:toPosition:))]
        fn text_range(
            &self,
            from: &UITextPosition,
            to: &UITextPosition,
        ) -> Option<Retained<UITextRange>> {
            (|| {
                let (from, to) = (place_of(from)?, place_of(to)?);
                Some(SelectionRange::new(from.min(to)..from.max(to), self.mtm()))
            })()
        }
        #[unsafe(method_id(positionFromPosition:offset:))]
        fn position_after(
            &self,
            position: &UITextPosition,
            offset: isize,
        ) -> Option<Retained<UITextPosition>> {
            (|| {
                let place = self.text()?.place_after(place_of(position)?, offset)?;
                Some(self.new_position(place))
            })()
        }
        #[unsafe(method_id(positionFromPosition:inDirection:offset:))]
        fn position_towards(
            &self,
            position: &UITextPosition,
            direction: UITextLayoutDirection,
            offset: isize,
        ) -> Option<Retained<UITextPosition>> {
            (|| {
                let place = place_of(position)?;
                let lines = match direction {
                    UITextLayoutDirection::Left => {
                        let place = self.text()?.place_after(place, -offset)?;
                        return Some(self.new_position(place));
                    }
                    UITextLayoutDirection::Right => {
                        let place = self.text()?.place_after(place, offset)?;
                        return Some(self.new_position(place));
                    }
                    UITextLayoutDirection::Up => -offset,
                    _ => offset,
                };
                let caret = self.caret(place)?;
                let height = caret.size.height * (0.5 + lines as f64);
                let place = self.place_at(CGPoint::new(caret.origin.x, caret.origin.y + height))?;
                Some(self.new_position(place))
            })()
        }
        #[unsafe(method(comparePosition:toPosition:))]
        fn compare(&self, position: &UITextPosition, other: &UITextPosition) -> NSComparisonResult {
            match place_of(position).cmp(&place_of(other)) {
                std::cmp::Ordering::Less => NSComparisonResult::Ascending,
                std::cmp::Ordering::Equal => NSComparisonResult::Same,
                std::cmp::Ordering::Greater => NSComparisonResult::Descending,
            }
        }
        #[unsafe(method(offsetFromPosition:toPosition:))]
        fn offset(&self, from: &UITextPosition, to: &UITextPosition) -> isize {
            (|| self.text()?.distance(place_of(from)?, place_of(to)?))().unwrap_or(0)
        }
        #[unsafe(method_id(inputDelegate))]
        fn input_delegate(&self) -> Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> {
            self.ivars().delegate.borrow().load()
        }
        #[unsafe(method(setInputDelegate:))]
        fn set_input_delegate(&self, delegate: Option<&ProtocolObject<dyn UITextInputDelegate>>) {
            *self.ivars().delegate.borrow_mut() = delegate.map(Weak::new).unwrap_or_default();
        }
        #[unsafe(method_id(tokenizer))]
        fn input_tokenizer(&self) -> Retained<ProtocolObject<dyn UITextInputTokenizer>> {
            let mut tokenizer = self.ivars().tokenizer.borrow_mut();
            let tokenizer = tokenizer.get_or_insert_with(|| {
                let new = UITextInputStringTokenizer::alloc(self.mtm());
                // SAFETY: The view implements `UITextInput` and owns the tokenizer.
                unsafe { UITextInputStringTokenizer::initWithTextInput(new, self) }
            });
            ProtocolObject::from_retained(tokenizer.clone())
        }
        #[unsafe(method_id(positionWithinRange:farthestInDirection:))]
        fn farthest(
            &self,
            range: &UITextRange,
            direction: UITextLayoutDirection,
        ) -> Option<Retained<UITextPosition>> {
            range_of(range).map(|range| {
                self.new_position(match direction {
                    UITextLayoutDirection::Left | UITextLayoutDirection::Up => range.start,
                    _ => range.end,
                })
            })
        }
        #[unsafe(method_id(characterRangeByExtendingPosition:inDirection:))]
        fn extending(
            &self,
            position: &UITextPosition,
            direction: UITextLayoutDirection,
        ) -> Option<Retained<UITextRange>> {
            (|| {
                let place = place_of(position)?;
                let backwards =
                    matches!(direction, UITextLayoutDirection::Left | UITextLayoutDirection::Up);
                let place = match backwards {
                    true => self.text()?.place_after(place, -1)?,
                    false => place,
                };
                self.character_at(place).map(|range| SelectionRange::new(range, self.mtm()))
            })()
        }
        #[unsafe(method(baseWritingDirectionForPosition:inDirection:))]
        fn writing_direction(
            &self,
            _position: &UITextPosition,
            _direction: UITextStorageDirection,
        ) -> NSWritingDirection {
            NSWritingDirection::Natural
        }
        #[unsafe(method(setBaseWritingDirection:forRange:))]
        fn set_writing_direction(&self, _direction: NSWritingDirection, _range: &UITextRange) {}
        #[unsafe(method(firstRectForRange:))]
        fn first_rect(&self, range: &UITextRange) -> CGRect {
            range_of(range)
                .and_then(|range| self.highlight(range).first().copied())
                .unwrap_or(NOWHERE)
        }
        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect(&self, position: &UITextPosition) -> CGRect {
            place_of(position).and_then(|place| self.caret(place)).unwrap_or(NOWHERE)
        }
        #[unsafe(method_id(selectionRectsForRange:))]
        fn selection_rects(&self, range: &UITextRange) -> Retained<NSArray<UITextSelectionRect>> {
            (|| {
            let Some(range) = range_of(range) else {
                return NSArray::new();
            };
            // Only what is drawn has a rectangle, so an end that scrolled away has no handle.
            let starts = self.caret(range.start).is_some();
            let ends = self.caret(range.end).is_some();
            let rects = self.highlight(range);
            let last = rects.len().saturating_sub(1);
            let rects: Vec<_> = rects
                .into_iter()
                .enumerate()
                .map(|(index, rect)| {
                    let this = HighlightRect::alloc(self.mtm()).set_ivars(HighlightRectIvars {
                        rect,
                        contains_start: starts && index == 0,
                        contains_end: ends && index == last,
                    });
                    // SAFETY: `UITextSelectionRect` is initialized with `init`.
                    let this: Retained<HighlightRect> = unsafe { msg_send![super(this), init] };
                    this.into_super()
                })
                .collect();
            NSArray::from_retained_slice(&rects)
            })()
        }
        #[unsafe(method_id(closestPositionToPoint:))]
        fn closest_position(&self, point: CGPoint) -> Option<Retained<UITextPosition>> {
            self.place_at(point).map(|place| self.new_position(place))
        }
        #[unsafe(method_id(closestPositionToPoint:withinRange:))]
        fn closest_position_within(
            &self,
            point: CGPoint,
            range: &UITextRange,
        ) -> Option<Retained<UITextPosition>> {
            (|| {
                let range = range_of(range)?;
                let place = self.place_at(point)?.clamp(range.start, range.end);
                Some(self.new_position(place))
            })()
        }
        #[unsafe(method_id(characterRangeAtPoint:))]
        fn character_range(&self, point: CGPoint) -> Option<Retained<UITextRange>> {
            self.place_at(point)
                .and_then(|place| self.character_at(place))
                .map(|range| SelectionRange::new(range, self.mtm()))
        }
        #[unsafe(method_id(textInputView))]
        fn text_input_view(&self) -> Retained<UIView> {
            self.retain().into_super()
        }
        #[unsafe(method_id(editMenuForTextRange:suggestedActions:))]
        fn edit_menu(
            &self,
            range: &UITextRange,
            suggested: &NSArray<UIMenuElement>,
        ) -> Option<Retained<UIMenu>> {
            self.ivars().menu_waits.set(false);
            self.ivars().menu_asked_at.set(Some(Instant::now()));
            self.menu(range_of(range), suggested)
        }
    }
);

/// What UIKit takes for "no such place on screen".
const NOWHERE: CGRect = CGRect {
    origin: CGPoint {
        x: f64::INFINITY,
        y: f64::INFINITY,
    },
    size: CGSize::ZERO,
};

impl TextSelectionView {
    pub(super) fn new(parent: &UIView, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(TextSelectionIvars::default());
        // SAFETY: `UIView` is initialized with `initWithFrame:`.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: CGRect::ZERO] };
        this.setClipsToBounds(true);
        // GPUI's own tree already speaks the text below it.
        this.setAccessibilityElementsHidden(true, main_thread);
        parent.addSubview(&this);
        this
    }

    /// Takes the text of the frame that is being painted. GPUI is updating: ask nothing yet.
    pub(super) fn set_text(&self, text: Option<PlatformSelectableText>) {
        self.ivars().text.replace(text);
    }

    /// Brings UIKit up to date with the frame just drawn.
    pub(super) fn follow_text(&self) {
        let area = self.text().map(|text| native_rect(text.area().bounds));
        self.setHidden(area.is_none());
        let Some(area) = area else {
            return;
        };
        if self.frame() != area {
            self.setFrame(area);
            // Its coordinates are the window's.
            self.setBounds(area);
        }
        if self.ivars().interaction.borrow().is_none() {
            self.install_interaction();
        }
        if self.is_edge_scrolling() {
            // The finger rests, so UIKit does not see that its handle has come to other text.
            self.reach_for_finger();
            self.announce();
        }
        let selection = self.selection();
        if selection != *self.ivars().known.borrow() {
            self.announce();
        }
        let rects = selection
            .clone()
            .map_or_else(Vec::new, |range| self.highlight(range));
        let shown = (selection, rects);
        if shown == *self.ivars().shown.borrow() {
            return;
        }
        let before = self.ivars().shown.replace(shown.clone());
        self.redraw_selection();
        let scrolled = shown.0.is_some() && shown.0 == before.0;
        if scrolled && self.ivars().drag.get().is_none() {
            self.hide_menu_while_moving();
        }
    }

    fn install_interaction(&self) {
        let interaction = UITextInteraction::textInteractionForMode(
            UITextInteractionMode::NonEditable,
            self.mtm(),
        );
        interaction.setDelegate(Some(ProtocolObject::from_ref(self)));
        // SAFETY: The view implements `UITextInput`. The interaction holds it weakly.
        unsafe { interaction.setTextInput(Some(self)) };
        self.addInteraction(ProtocolObject::from_ref(&*interaction));
        for gesture in self.gestureRecognizers().iter().flatten() {
            // GPUI scrolls and taps by the same touches, so none of them may come late.
            gesture.setDelaysTouchesBegan(false);
            gesture.setDelaysTouchesEnded(false);
            if is_named(&gesture, &DRAGS) {
                // SAFETY: The view implements the action, and owns the recognizer.
                unsafe { gesture.addTarget_action(self, sel!(gpuiFingerMoved:)) };
            }
        }
        self.ivars().interaction.replace(Some(interaction));
        // UIKit has this one for editable text only.
        // SAFETY: The view implements the action, and owns the recognizer.
        let triple_tap = unsafe {
            UITapGestureRecognizer::initWithTarget_action(
                UITapGestureRecognizer::alloc(self.mtm()),
                Some(self),
                Some(sel!(gpuiTripleTapped:)),
            )
        };
        triple_tap.setNumberOfTapsRequired(3);
        triple_tap.setDelaysTouchesEnded(false);
        self.addGestureRecognizer(&triple_tap);
        let menu = UIEditMenuInteraction::initWithDelegate(
            UIEditMenuInteraction::alloc(self.mtm()),
            Some(ProtocolObject::from_ref(self)),
        );
        self.addInteraction(ProtocolObject::from_ref(&*menu));
        self.ivars().menu.replace(Some(menu));
    }

    fn text(&self) -> Option<PlatformSelectableText> {
        self.ivars().text.borrow().clone()
    }

    fn with<R>(
        &self,
        ask: impl FnOnce(&dyn gpui::SelectableText, &mut gpui::Window, &mut gpui::App) -> R,
    ) -> Option<R> {
        self.text()?.with(ask)
    }

    fn takes_touch(&self, point: CGPoint) -> bool {
        let inside = self
            .with(|text, window, cx| {
                text.selection(window, cx).is_some() || text.contains(gpui_point(point), window, cx)
            })
            .unwrap_or(false);
        inside && contains(self.bounds(), point)
    }

    fn extent(&self) -> Range<TextPlace> {
        self.with(|text, window, cx| text.extent(window, cx))
            .flatten()
            .unwrap_or_default()
    }

    fn selection(&self) -> Option<Range<TextPlace>> {
        self.with(|text, window, cx| text.selection(window, cx))
            .flatten()
    }

    fn select(&self, range: Option<Range<TextPlace>>) {
        self.with(|text, window, cx| text.set_selection(range.clone(), window, cx));
        self.ivars().known.replace(range);
    }

    /// Tells UIKit that the application changed the selection. UIKit's own changes stay out: hearing
    /// of them again ends the drag that makes them.
    fn announce(&self) {
        self.ivars().known.replace(self.selection());
        let input = Some(ProtocolObject::from_ref(self));
        if let Some(delegate) = self.inputDelegate() {
            delegate.selectionWillChange(input);
            delegate.selectionDidChange(input);
        }
        self.redraw_selection();
    }

    /// Puts UIKit's highlight and handles where the text is now, in the frame that moved it.
    fn redraw_selection(&self) {
        for interaction in self.interactions() {
            let object: &AnyObject = (*interaction).as_ref();
            if let Some(display) = object.downcast_ref::<UITextSelectionDisplayInteraction>() {
                display.setNeedsSelectionUpdate();
                display.layoutManagedSubviews();
            }
        }
    }

    fn follow_finger(&self, recognizer: &UIGestureRecognizer) {
        if !matches!(
            recognizer.state(),
            UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed
        ) {
            let drag = self.ivars().drag.get();
            if drag.is_some_and(|drag| drag.is_ahead) {
                self.reach_for_finger();
                self.announce();
            }
            self.ivars().drag.set(None);
            self.ivars().edge_scroll.replace(None);
            // UIKit asks for the menu itself, before or after this, but not always for the first
            // selection in a window.
            let asked_at = self.ivars().menu_asked_at.get();
            if asked_at.is_none_or(|at| at.elapsed().as_secs_f64() > MENU_REST) {
                self.show_menu_soon();
            }
            return;
        }
        if self.ivars().drag.get().is_none() {
            // UIKit puts away its own menu only.
            self.ivars().menu_waits.set(false);
            self.dismiss_menu();
        }
        // The view's coordinates are the window's.
        let finger = recognizer.locationInView(Some(self));
        let has_handle = is_named(recognizer, &["UITextInteractionNameRangeAdjustment"]);
        let mut drag = self
            .ivars()
            .drag
            .get()
            .unwrap_or_else(|| self.grab(finger, has_handle));
        drag.finger = finger;
        drag.is_ahead = false;
        drag.held = drag.held.filter(|(held_at, _)| rests_at(*held_at, finger));
        // A word near an edge is held there, not dragged there.
        let speed = if drag.held.is_some() {
            0.
        } else {
            self.edge_speed(finger)
        };
        if speed == 0. {
            drag.scrolled_at = None;
            self.ivars().edge_scroll.replace(None);
        } else if !has_handle && drag.scrolled_at.is_none() {
            // A finger that came from the loupe takes the end it leaves by.
            drag.anchor = self
                .selection()
                .map(|range| if speed < 0. { range.end } else { range.start });
        }
        self.ivars().drag.set(Some(drag));
        if has_handle {
            // UIKit tells of the range only when the finger lifts.
            self.reach_for_finger();
        }
        if speed != 0. && self.ivars().edge_scroll.borrow().is_none() {
            let view = Weak::from_retained(&self.retain());
            let link = DisplayLink::for_main_display(self.mtm(), move || {
                if let Some(view) = view.load() {
                    view.scroll_at_edge();
                }
            });
            self.ivars().edge_scroll.replace(Some(link));
        }
    }

    fn is_tap_after_double_tap(&self) -> bool {
        let at = self.ivars().double_tapped_at.get();
        at.is_some_and(|at| at.elapsed() < TRIPLE_TAP_WAIT)
    }

    fn select_paragraph(&self, point: CGPoint) {
        let text = self.place_at(point).and_then(|place| {
            let text = self.with(|text, window, cx| text.block_text(place.block, window, cx))?;
            Some((place, text?))
        });
        let Some((place, text)) = text else {
            return;
        };
        self.select(paragraph_at(&text, place));
        self.announce();
        self.show_menu();
    }

    /// Takes the handle under the finger, or none for a finger that selects without one.
    fn grab(&self, finger: CGPoint, has_handle: bool) -> SelectionDrag {
        let mut drag = SelectionDrag {
            finger,
            reach: CGPoint::ZERO,
            anchor: None,
            held: None,
            scrolled_at: None,
            is_ahead: false,
        };
        if !has_handle {
            drag.held = self.place_at(finger).map(|place| (finger, place));
            return drag;
        }
        let Some(range) = self.selection() else {
            return drag;
        };
        let reach = |place| {
            let caret = self.caret(place)?;
            Some(CGPoint::new(
                caret.origin.x - finger.x,
                caret.origin.y + caret.size.height / 2. - finger.y,
            ))
        };
        let far = |reach: Option<CGPoint>| reach.map_or(f64::INFINITY, |at| at.x.hypot(at.y));
        let (start, end) = (reach(range.start), reach(range.end));
        let (anchor, reach) = if far(start) < far(end) {
            (range.end, start)
        } else {
            (range.start, end)
        };
        drag.anchor = Some(anchor);
        drag.reach = reach.unwrap_or(CGPoint::ZERO);
        drag
    }

    /// How fast the text scrolls for a finger there, in points a second; below zero towards its start.
    fn edge_speed(&self, finger: CGPoint) -> f64 {
        let Some(text) = self.text() else {
            return 0.;
        };
        let shown = native_rect(text.area().unobscured);
        edge_depth(finger.y, shown.origin.y, shown.origin.y + shown.size.height) * EDGE_SPEED
    }

    fn scroll_at_edge(&self) {
        let Some(mut drag) = self.ivars().drag.get() else {
            return;
        };
        let now = Instant::now();
        let elapsed = drag
            .scrolled_at
            .replace(now)
            .map_or(0., |before| (now - before).as_secs_f64().min(LONGEST_TICK));
        self.ivars().drag.set(Some(drag));
        let distance = px((self.edge_speed(drag.finger) * elapsed) as f32);
        if distance != px(0.) {
            drag.is_ahead = true;
            self.ivars().drag.set(Some(drag));
            self.with(|text, window, cx| text.scroll(distance, window, cx));
        }
    }

    fn is_edge_scrolling(&self) -> bool {
        let drag = self.ivars().drag.get();
        drag.is_some_and(|drag| drag.scrolled_at.is_some())
    }

    /// Moves the dragged end to the text that has scrolled under the finger.
    fn reach_for_finger(&self) {
        let Some((drag, anchor)) = self.ivars().drag.get().and_then(|d| Some((d, d.anchor?)))
        else {
            return;
        };
        let at = CGPoint::new(drag.finger.x + drag.reach.x, drag.finger.y + drag.reach.y);
        if let Some(place) = self.place_at(at).filter(|place| *place != anchor) {
            self.select(Some(anchor.min(place)..anchor.max(place)));
        }
    }

    fn dismiss_menu(&self) {
        for interaction in self.interactions() {
            let object: &AnyObject = (*interaction).as_ref();
            if let Some(menu) = object.downcast_ref::<UIEditMenuInteraction>() {
                menu.dismissMenu();
            }
        }
    }

    /// Hides the menu while the text scrolls, as UIKit does in its own scroll views.
    fn hide_menu_while_moving(&self) {
        if !self.ivars().menu_waits.get() {
            self.dismiss_menu();
        }
        self.show_menu_soon();
    }

    /// Unless UIKit asks for the menu before that.
    fn show_menu_soon(&self) {
        self.ivars().menu_waits.set(true);
        // SAFETY: The view implements the selector, which takes no argument.
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                self,
                sel!(gpuiTextRests),
                None,
            );
            self.performSelector_withObject_afterDelay(sel!(gpuiTextRests), None, MENU_REST);
        }
    }

    /// The first line of the selection that is in sight.
    fn shown_selection(&self) -> Option<CGRect> {
        let area = native_rect(self.text()?.area().unobscured);
        let mut rects = self.highlight(self.selection()?).into_iter();
        rects.find(|rect| {
            let (top, bottom) = (rect.origin.y, rect.origin.y + rect.size.height);
            top < area.origin.y + area.size.height && bottom > area.origin.y
        })
    }

    fn show_menu_again(&self) {
        if !self.ivars().menu_waits.replace(false) || !self.isFirstResponder() {
            return;
        }
        self.show_menu();
    }

    fn show_menu(&self) {
        let menu = self.ivars().menu.borrow().clone();
        let (Some(rect), Some(menu)) = (self.shown_selection(), menu) else {
            return;
        };
        let at = CGPoint::new(rect.origin.x + rect.size.width / 2., rect.origin.y);
        // SAFETY: A configuration needs no identifier.
        let configuration = unsafe {
            UIEditMenuConfiguration::configurationWithIdentifier_sourcePoint(None, at, self.mtm())
        };
        menu.presentEditMenuWithConfiguration(&configuration);
    }

    fn place_at(&self, point: CGPoint) -> Option<TextPlace> {
        // The text can move under a finger that rests, as when the keyboard goes away.
        if let Some((held_at, place)) = self.ivars().drag.get().and_then(|drag| drag.held)
            && rests_at(held_at, point)
        {
            return Some(place);
        }
        self.with(|text, window, cx| text.place_for_position(gpui_point(point), window, cx))
            .flatten()
    }

    fn caret(&self, place: TextPlace) -> Option<CGRect> {
        let mut caret = self
            .with(|text, window, cx| text.bounds_for_place(place, window, cx))
            .flatten()
            .map(native_rect)?;
        caret.size.width = caret.size.width.max(2.);
        Some(caret)
    }

    fn highlight(&self, range: Range<TextPlace>) -> Vec<CGRect> {
        self.with(|text, window, cx| text.bounds_for_range(range, window, cx))
            .unwrap_or_default()
            .into_iter()
            .map(native_rect)
            .collect()
    }

    /// The whole character at `place`, which can be more than one UTF-16 code unit.
    fn character_at(&self, place: TextPlace) -> Option<Range<TextPlace>> {
        let text = self
            .with(|text, window, cx| text.block_text(place.block, window, cx))
            .flatten()?;
        let text = NSString::from_str(&text);
        if place.offset >= text.length() {
            return None;
        }
        let range = text.rangeOfComposedCharacterSequenceAtIndex(place.offset);
        let start = TextPlace::new(place.block, range.location);
        Some(start..TextPlace::new(place.block, range.location + range.length))
    }

    fn menu(
        &self,
        range: Option<Range<TextPlace>>,
        suggested: &NSArray<UIMenuElement>,
    ) -> Option<Retained<UIMenu>> {
        if self.selection().is_none() {
            // UIKit asks once more as a tap ends the selection, and shows no menu without items.
            return Some(UIMenu::menuWithChildren(&NSArray::new(), self.mtm()));
        }
        let range = range?;
        let items = self.with(|text, window, cx| text.menu_items(range, window, cx))?;
        let mut elements = suggested.to_vec();
        // After Copy and Select All, which come first as one group. The menu shows three items at a
        // time on a phone.
        let place = elements.len().min(1);
        let items = items.into_iter().map(|item| self.menu_item(item));
        elements.splice(place..place, items);
        let elements = NSArray::from_retained_slice(&elements);
        Some(UIMenu::menuWithChildren(&elements, self.mtm()))
    }

    fn menu_item(&self, item: TextSelectionMenuItem) -> Retained<UIMenuElement> {
        let icon = item
            .icon
            .and_then(|name| UIImage::systemImageNamed(&NSString::from_str(&name)));
        let view = Weak::from_retained(&self.retain());
        let chosen = block2::RcBlock::new(move |_: NonNull<UIAction>| {
            if let Some(view) = view.load() {
                view.with(|_, window, cx| (item.on_select)(window, cx));
            }
        });
        // SAFETY: The block takes the action that UIKit passes, and UIKit copies it.
        let action = unsafe {
            UIAction::actionWithTitle_image_identifier_handler(
                &NSString::from_str(&item.title),
                icon.as_deref(),
                None,
                block2::RcBlock::as_ptr(&chosen),
                self.mtm(),
            )
        };
        action.into_super()
    }

    fn new_position(&self, place: TextPlace) -> Retained<UITextPosition> {
        SelectionPosition::new(place, self.mtm())
    }
}

fn is_named(recognizer: &UIGestureRecognizer, names: &[&str]) -> bool {
    recognizer
        .name()
        .is_some_and(|name| names.contains(&name.to_string().as_str()))
}

fn rests_at(held_at: CGPoint, point: CGPoint) -> bool {
    (point.x - held_at.x).hypot(point.y - held_at.y) < RESTING_FINGER
}

/// How far `at` is into the zone at an edge that scrolls: 0 outside it to 1 at the edge and past it,
/// below zero at the top.
fn edge_depth(at: f64, top: f64, bottom: f64) -> f64 {
    let zone = EDGE.min((bottom - top) / 3.).max(1.);
    let above = ((top + zone - at) / zone).clamp(0., 1.);
    let below = ((at - (bottom - zone)) / zone).clamp(0., 1.);
    below - above
}

/// The line of `text` around `place`, without its line break. `None` for an empty one.
fn paragraph_at(text: &str, place: TextPlace) -> Option<Range<TextPlace>> {
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.encode_utf16().count();
        if place.offset <= end {
            return (start < end)
                .then(|| TextPlace::new(place.block, start)..TextPlace::new(place.block, end));
        }
        start = end + 1;
    }
    None
}

fn place_of(position: &UITextPosition) -> Option<TextPlace> {
    Some(*position.downcast_ref::<SelectionPosition>()?.ivars())
}

fn range_of(range: &UITextRange) -> Option<Range<TextPlace>> {
    Some(range.downcast_ref::<SelectionRange>()?.ivars().clone())
}

fn gpui_point(at: CGPoint) -> gpui::Point<Pixels> {
    point(px(at.x as f32), px(at.y as f32))
}

fn native_rect(bounds: Bounds<Pixels>) -> CGRect {
    CGRect::new(
        CGPoint::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y)),
        CGSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height)),
    )
}

fn contains(rect: CGRect, point: CGPoint) -> bool {
    let (x, y) = (point.x - rect.origin.x, point.y - rect.origin.y);
    x >= 0. && y >= 0. && x < rect.size.width && y < rect.size.height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paragraph_ends_at_its_line_break() {
        let text = "một 👩\n\nthree";
        let at = |offset| paragraph_at(text, TextPlace::new(7, offset));
        let range = |start, end| Some(TextPlace::new(7, start)..TextPlace::new(7, end));
        assert_eq!(at(0), range(0, 6));
        assert_eq!(at(6), range(0, 6));
        assert_eq!(at(7), None);
        assert_eq!(at(8), range(8, 13));
        assert_eq!(at(13), range(8, 13));
        assert_eq!(at(14), None);
    }

    #[test]
    fn a_finger_scrolls_faster_nearer_the_edge() {
        let depth = |at| edge_depth(at, 100., 700.);
        assert_eq!(depth(400.), 0.);
        assert_eq!(depth(160.), 0.);
        assert_eq!(depth(130.), -0.5);
        assert_eq!(depth(20.), -1.);
        assert_eq!(depth(670.), 0.5);
        assert_eq!(depth(800.), 1.);
    }
}
