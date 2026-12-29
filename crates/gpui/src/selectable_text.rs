//! Lets the platform select text that an application draws but nobody edits.
//!
//! Text that is edited goes through [`InputHandler`](crate::InputHandler) instead. An element that
//! wants the platform's own selection implements [`SelectableText`] and hands itself over with
//! [`Window::select_text`] in every frame it paints. On iOS the platform then draws the highlight,
//! the handles and the loupe, and opens its edit menu. Other platforms ignore it.

use crate::{App, AsyncWindowContext, Bounds, Pixels, Point, SharedString, Window};
use std::{ops::Range, rc::Rc};

/// A place between two characters of a [`SelectableText`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPlace {
    /// The block of text. Blocks are numbered in reading order, and the numbers may have gaps.
    pub block: u64,
    /// UTF-16 code units from the start of the block's text.
    pub offset: usize,
}

impl TextPlace {
    /// The place `offset` UTF-16 code units into `block`.
    pub fn new(block: u64, offset: usize) -> Self {
        Self { block, offset }
    }
}

/// Where a [`SelectableText`] shows, in the window's coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SelectableTextArea {
    /// Where its text can be touched. The highlight and the handles are cut off at its edges.
    pub bounds: Bounds<Pixels>,
    /// The part of `bounds` that nothing lies over, such as a bar. A handle dragged past its top or
    /// bottom scrolls the text.
    pub unobscured: Bounds<Pixels>,
}

/// An application's own item in the platform's menu for a selection.
pub struct TextSelectionMenuItem {
    /// What the item says.
    pub title: SharedString,
    /// The platform's name for the item's icon: an SF Symbol on Apple's platforms.
    pub icon: Option<SharedString>,
    /// What choosing it does.
    pub on_select: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// Text that the platform can select, made of blocks such as paragraphs and code blocks.
///
/// The platform asks between frames, never while the application is being updated. Only the text
/// that is drawn has bounds. A selection can reach past it, and stays while it scrolls away.
///
/// A [`TextPlace`] must keep its meaning while there is a selection, also when the text grows.
pub trait SelectableText: 'static {
    /// Whether a touch at `position` is on text. Anywhere else the platform leaves it alone.
    fn contains(&self, position: Point<Pixels>, window: &mut Window, cx: &mut App) -> bool;

    /// The first and the last place of all the text.
    fn extent(&self, window: &mut Window, cx: &mut App) -> Option<Range<TextPlace>>;

    /// The text of one block, as it is drawn.
    fn block_text(&self, block: u64, window: &mut Window, cx: &mut App) -> Option<SharedString>;

    /// The block that follows `block`.
    fn block_after(&self, block: u64, window: &mut Window, cx: &mut App) -> Option<u64>;

    /// The block that `block` follows.
    fn block_before(&self, block: u64, window: &mut Window, cx: &mut App) -> Option<u64>;

    /// What copying `range` gives.
    fn text_for_range(
        &self,
        range: Range<TextPlace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String>;

    /// What is selected.
    fn selection(&self, window: &mut Window, cx: &mut App) -> Option<Range<TextPlace>>;

    /// Selects `range`, or nothing. The platform draws the selection.
    fn set_selection(&self, range: Option<Range<TextPlace>>, window: &mut Window, cx: &mut App);

    /// The place nearest to `position`.
    fn place_for_position(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<TextPlace>;

    /// A caret at `place`, as tall as its line. `None` where the text is not drawn.
    fn bounds_for_place(
        &self,
        place: TextPlace,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>>;

    /// What to highlight for `range`, one rectangle a line in reading order.
    fn bounds_for_range(
        &self,
        range: Range<TextPlace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<Bounds<Pixels>>;

    /// Moves the text up by `distance`, or down by a negative one, as a handle is held at an edge.
    fn scroll(&self, _distance: Pixels, _window: &mut Window, _cx: &mut App) {}

    /// Items to add to the platform's menu for `range`.
    fn menu_items(
        &self,
        _range: Range<TextPlace>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Vec<TextSelectionMenuItem> {
        Vec::new()
    }
}

/// A [`SelectableText`] as a platform's window reads it.
#[derive(Clone)]
pub struct PlatformSelectableText {
    area: SelectableTextArea,
    text: Rc<dyn SelectableText>,
    cx: AsyncWindowContext,
}

impl PlatformSelectableText {
    pub(crate) fn new(
        area: SelectableTextArea,
        text: Rc<dyn SelectableText>,
        cx: AsyncWindowContext,
    ) -> Self {
        Self { area, text, cx }
    }

    /// Where the text shows.
    pub fn area(&self) -> SelectableTextArea {
        self.area
    }

    /// Asks the text. `None` while the application is being updated, or once the window is closed.
    pub fn with<R>(
        &self,
        ask: impl FnOnce(&dyn SelectableText, &mut Window, &mut App) -> R,
    ) -> Option<R> {
        self.cx
            .clone()
            .update(|window, cx| ask(&*self.text, window, cx))
            .ok()
    }

    /// The text of `range` with one line break between blocks. Its UTF-16 code units are those
    /// that [`Self::distance`] and [`Self::place_after`] count.
    pub fn joined_text(&self, range: Range<TextPlace>) -> Option<String> {
        self.with(|text, window, cx| {
            let mut joined = String::new();
            let mut block = range.start.block;
            loop {
                let units: Vec<u16> = text.block_text(block, window, cx)?.encode_utf16().collect();
                let start = if block == range.start.block {
                    range.start.offset
                } else {
                    0
                };
                let end = if block == range.end.block {
                    range.end.offset
                } else {
                    units.len()
                };
                let end = end.min(units.len());
                joined.push_str(&String::from_utf16_lossy(&units[start.min(end)..end]));
                if block >= range.end.block {
                    return Some(joined);
                }
                block = text.block_after(block, window, cx)?;
                joined.push('\n');
            }
        })
        .flatten()
    }

    /// How many UTF-16 code units `to` lies after `from`; negative when it lies before.
    pub fn distance(&self, from: TextPlace, to: TextPlace) -> Option<isize> {
        if from.block == to.block {
            return Some(to.offset as isize - from.offset as isize);
        }
        if to < from {
            return self.distance(to, from).map(|distance| -distance);
        }
        self.with(|text, window, cx| {
            let mut block = from.block;
            let mut distance = -(from.offset as isize);
            while block < to.block {
                distance += utf16_len(&text.block_text(block, window, cx)?) as isize + 1;
                block = text.block_after(block, window, cx)?;
            }
            Some(distance + to.offset as isize)
        })
        .flatten()
    }

    /// The place `distance` UTF-16 code units after `place`, or before it if negative. `None` past
    /// either end of the text.
    pub fn place_after(&self, place: TextPlace, distance: isize) -> Option<TextPlace> {
        self.with(|text, window, cx| {
            let TextPlace { mut block, offset } = place;
            let mut offset = offset as isize + distance;
            while offset < 0 {
                block = text.block_before(block, window, cx)?;
                offset += utf16_len(&text.block_text(block, window, cx)?) as isize + 1;
            }
            loop {
                let length = utf16_len(&text.block_text(block, window, cx)?) as isize;
                if offset <= length {
                    return Some(TextPlace::new(block, offset as usize));
                }
                offset -= length + 1;
                block = text.block_after(block, window, cx)?;
            }
        })
        .flatten()
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        self as gpui, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, canvas,
        div,
    };
    use std::cell::{Cell, RefCell};

    /// Blocks whose numbers have gaps, as an application's can.
    struct Blocks(RefCell<Option<Range<TextPlace>>>);

    const TEXTS: [(u64, &str); 4] = [(3, "Đường 👨‍👩‍👧"), (4, ""), (9, "code"), (12, "end")];

    impl Blocks {
        fn text(block: u64) -> Option<&'static str> {
            TEXTS
                .iter()
                .find(|(id, _)| *id == block)
                .map(|(_, text)| *text)
        }
    }

    impl SelectableText for Blocks {
        fn contains(&self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> bool {
            true
        }
        fn extent(&self, _: &mut Window, _: &mut App) -> Option<Range<TextPlace>> {
            Some(TextPlace::new(3, 0)..TextPlace::new(12, 3))
        }
        fn block_text(&self, block: u64, _: &mut Window, _: &mut App) -> Option<SharedString> {
            Self::text(block).map(Into::into)
        }
        fn block_after(&self, block: u64, _: &mut Window, _: &mut App) -> Option<u64> {
            TEXTS.iter().map(|(id, _)| *id).find(|id| *id > block)
        }
        fn block_before(&self, block: u64, _: &mut Window, _: &mut App) -> Option<u64> {
            TEXTS.iter().rev().map(|(id, _)| *id).find(|id| *id < block)
        }
        fn text_for_range(
            &self,
            _: Range<TextPlace>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            None
        }
        fn selection(&self, _: &mut Window, _: &mut App) -> Option<Range<TextPlace>> {
            self.0.borrow().clone()
        }
        fn set_selection(&self, range: Option<Range<TextPlace>>, _: &mut Window, _: &mut App) {
            self.0.replace(range);
        }
        fn place_for_position(
            &self,
            _: Point<Pixels>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<TextPlace> {
            None
        }
        fn bounds_for_place(
            &self,
            _: TextPlace,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Bounds<Pixels>> {
            None
        }
        fn bounds_for_range(
            &self,
            _: Range<TextPlace>,
            _: &mut Window,
            _: &mut App,
        ) -> Vec<Bounds<Pixels>> {
            Vec::new()
        }
    }

    fn read(cx: &mut TestAppContext) -> PlatformSelectableText {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            PlatformSelectableText::new(
                SelectableTextArea::default(),
                Rc::new(Blocks(RefCell::default())),
                window.to_async(cx),
            )
        })
    }

    #[gpui::test]
    fn every_place_is_as_far_as_the_joined_text_is_long(cx: &mut TestAppContext) {
        let text = read(cx);
        let start = TextPlace::new(3, 0);
        let joined = text.joined_text(start..TextPlace::new(12, 3)).unwrap();
        assert_eq!(joined, "Đường 👨‍👩‍👧\n\ncode\nend");

        let units: Vec<u16> = joined.encode_utf16().collect();
        for distance in 0..=units.len() {
            let place = text.place_after(start, distance as isize).unwrap();
            assert_eq!(text.distance(start, place), Some(distance as isize));
            assert_eq!(text.distance(place, start), Some(-(distance as isize)));
            assert_eq!(text.place_after(place, -(distance as isize)), Some(start));
            let before = text.joined_text(start..place).unwrap();
            assert_eq!(before, String::from_utf16_lossy(&units[..distance]));
        }
    }

    #[gpui::test]
    fn no_place_lies_past_an_end(cx: &mut TestAppContext) {
        let text = read(cx);
        assert_eq!(text.place_after(TextPlace::new(3, 0), -1), None);
        assert_eq!(text.place_after(TextPlace::new(12, 3), 1), None);
        assert_eq!(
            text.joined_text(TextPlace::new(12, 0)..TextPlace::new(13, 0)),
            None
        );
    }

    #[gpui::test]
    fn the_text_is_not_asked_during_an_update(cx: &mut TestAppContext) {
        let text = read(cx);
        cx.update(|_| assert!(text.with(|_, _, _| ()).is_none()));
        assert!(text.with(|_, _, _| ()).is_some());
    }

    struct Page {
        text: Rc<Blocks>,
        offers: Rc<Cell<bool>>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (text, offers) = (self.text.clone(), self.offers.get());
            div().size_full().child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let area = SelectableTextArea {
                            bounds,
                            unobscured: bounds,
                        };
                        if offers {
                            window.select_text(area, text, cx);
                        }
                    },
                )
                .size_full(),
            )
        }
    }

    #[gpui::test]
    fn a_frame_offers_the_text_it_painted(cx: &mut TestAppContext) {
        let offers = Rc::new(Cell::new(true));
        let (page, cx) = cx.add_window_view(|_, _| Page {
            text: Rc::new(Blocks(RefCell::default())),
            offers: offers.clone(),
        });
        let size = cx.selectable_text().map(|text| text.area().bounds.size);
        assert_eq!(size, Some(cx.update(|window, _| window.viewport_size())));

        offers.set(false);
        page.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.selectable_text().is_none());
    }
}
