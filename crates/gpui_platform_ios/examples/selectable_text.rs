//! Paragraphs that GPUI draws and UIKit selects.

#[cfg(target_os = "ios")]
mod app {
    use gpui::{
        App, Bounds, Context, Pixels, Point, ScrollHandle, SelectableText, SelectableTextArea,
        SharedString, StyledText, TextLayout, TextPlace, TextSelectionMenuItem, Window,
        WindowAppearance, WindowOptions, canvas, div, point, prelude::*, px, rgb, size,
    };
    use std::{cell::RefCell, ops::Range, rc::Rc};

    const PARAGRAPHS: [&str; 4] = [
        "Hold a word and UIKit selects it, with its own handles, its loupe and its menu.",
        "Đường về nhà 🇻🇳 bao xa? 日本語の文章も選択できます。 A family: 👨‍👩‍👧.",
        "Drag a handle over these paragraphs, past the bottom of the screen, and the text scrolls. \
         The highlight must stay on the glyphs while it does, and the handles must not lag behind.",
        "fn main() {\n    println!(\"a line of code\");\n}",
    ];

    /// What the paragraphs and their selection share.
    #[derive(Clone, Default)]
    struct Paragraphs(Rc<Shared>);

    #[derive(Default)]
    struct Shared {
        texts: Vec<SharedString>,
        layouts: RefCell<Vec<TextLayout>>,
        selection: RefCell<Option<Range<TextPlace>>>,
        scroll: ScrollHandle,
    }

    struct Screen {
        paragraphs: Paragraphs,
        taps: usize,
    }

    impl Shared {
        fn byte(&self, place: TextPlace) -> usize {
            let text = &self.texts[place.block as usize];
            let mut units = 0;
            text.char_indices()
                .find(|(_, character)| {
                    units += character.len_utf16();
                    units > place.offset
                })
                .map_or(text.len(), |(at, _)| at)
        }

        fn units(&self, block: usize) -> usize {
            self.texts[block].encode_utf16().count()
        }
    }

    impl SelectableText for Paragraphs {
        fn contains(&self, position: Point<Pixels>, _: &mut Window, _: &mut App) -> bool {
            let layouts = self.0.layouts.borrow();
            layouts
                .iter()
                .any(|layout| layout.bounds().contains(&position))
        }

        fn extent(&self, _: &mut Window, _: &mut App) -> Option<Range<TextPlace>> {
            let last = self.0.texts.len().checked_sub(1)?;
            let end = TextPlace::new(last as u64, self.0.units(last));
            Some(TextPlace::default()..end)
        }

        fn block_text(&self, block: u64, _: &mut Window, _: &mut App) -> Option<SharedString> {
            self.0.texts.get(block as usize).cloned()
        }

        fn block_after(&self, block: u64, _: &mut Window, _: &mut App) -> Option<u64> {
            (block as usize + 1 < self.0.texts.len()).then_some(block + 1)
        }

        fn block_before(&self, block: u64, _: &mut Window, _: &mut App) -> Option<u64> {
            block.checked_sub(1)
        }

        fn text_for_range(
            &self,
            range: Range<TextPlace>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            let blocks = range.start.block..=range.end.block;
            let texts: Vec<&str> = blocks
                .map(|block| {
                    let text = &self.0.texts[block as usize];
                    let start = if block == range.start.block {
                        self.0.byte(range.start)
                    } else {
                        0
                    };
                    let end = if block == range.end.block {
                        self.0.byte(range.end)
                    } else {
                        text.len()
                    };
                    &text[start..end]
                })
                .collect();
            Some(texts.join("\n\n"))
        }

        fn selection(&self, _: &mut Window, _: &mut App) -> Option<Range<TextPlace>> {
            self.0.selection.borrow().clone()
        }

        fn set_selection(&self, range: Option<Range<TextPlace>>, _: &mut Window, _: &mut App) {
            self.0.selection.replace(range);
        }

        fn place_for_position(
            &self,
            position: Point<Pixels>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<TextPlace> {
            let layouts = self.0.layouts.borrow();
            let distance = |layout: &TextLayout| {
                let bounds = layout.bounds();
                (bounds.top() - position.y)
                    .max(position.y - bounds.bottom())
                    .max(px(0.))
            };
            let (block, layout) = layouts.iter().enumerate().min_by(|(_, a), (_, b)| {
                f32::from(distance(a)).total_cmp(&f32::from(distance(b)))
            })?;
            let bounds = layout.bounds();
            let inside = point(
                position.x.clamp(bounds.left(), bounds.right()),
                position.y.clamp(bounds.top(), bounds.bottom() - px(1.)),
            );
            let (Ok(byte) | Err(byte)) = layout.index_for_position(inside);
            let text = &self.0.texts[block];
            // The far side of the character when the finger is nearer to it.
            let next = text[byte..]
                .chars()
                .next()
                .map_or(byte, |c| byte + c.len_utf8());
            let x = |byte| {
                layout
                    .position_for_index(byte)
                    .map(|at: Point<Pixels>| at.x)
            };
            let is_past_middle = x(byte)
                .zip(x(next))
                .is_some_and(|(left, right)| left < right && inside.x > (left + right) / 2.);
            let byte = if is_past_middle { next } else { byte };
            let units = text[..byte].encode_utf16().count();
            Some(TextPlace::new(block as u64, units))
        }

        fn bounds_for_place(
            &self,
            place: TextPlace,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Bounds<Pixels>> {
            let layouts = self.0.layouts.borrow();
            let layout = layouts.get(place.block as usize)?;
            let origin = layout.position_for_index(self.0.byte(place))?;
            Some(Bounds::new(origin, size(px(0.), layout.line_height())))
        }

        fn bounds_for_range(
            &self,
            range: Range<TextPlace>,
            _: &mut Window,
            _: &mut App,
        ) -> Vec<Bounds<Pixels>> {
            let layouts = self.0.layouts.borrow();
            let mut rects = Vec::new();
            for block in range.start.block..=range.end.block {
                let (text, layout) = (&self.0.texts[block as usize], &layouts[block as usize]);
                let start = if block == range.start.block {
                    self.0.byte(range.start)
                } else {
                    0
                };
                let end = if block == range.end.block {
                    self.0.byte(range.end)
                } else {
                    text.len()
                };
                let (Some(start), Some(end)) = (
                    layout.position_for_index(start),
                    layout.position_for_index(end),
                ) else {
                    continue;
                };
                let (bounds, line) = (layout.bounds(), layout.line_height());
                let mut top = start.y;
                while top <= end.y + px(0.5) {
                    let left = if top == start.y {
                        start.x
                    } else {
                        bounds.left()
                    };
                    let last = (top - end.y).abs() < px(0.5);
                    let right = if last { end.x } else { bounds.right() };
                    rects.push(Bounds::from_corners(
                        point(left, top),
                        point(right, top + line),
                    ));
                    top += line;
                }
            }
            rects
        }

        fn scroll(&self, distance: Pixels, window: &mut Window, _: &mut App) {
            let scroll = &self.0.scroll;
            let offset = scroll.offset();
            let y = (offset.y - distance).clamp(-scroll.max_offset().y, px(0.));
            scroll.set_offset(point(offset.x, y));
            window.refresh();
        }

        fn menu_items(
            &self,
            _: Range<TextPlace>,
            _: &mut Window,
            _: &mut App,
        ) -> Vec<TextSelectionMenuItem> {
            vec![TextSelectionMenuItem {
                title: "Count".into(),
                icon: Some("number".into()),
                on_select: Rc::new(|_, _| eprintln!("selectable text: counted")),
            }]
        }
    }

    impl Render for Screen {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let dark = matches!(window.appearance(), WindowAppearance::Dark);
            let (background, foreground) = if dark {
                (0x101622, 0xf5f7ff)
            } else {
                (0xffffff, 0x101622)
            };
            let paragraphs = self.paragraphs.clone();
            let texts: Vec<StyledText> = paragraphs
                .0
                .texts
                .iter()
                .map(|text| StyledText::new(text.clone()))
                .collect();
            let layouts = texts.iter().map(|text| text.layout().clone()).collect();
            paragraphs.0.layouts.replace(layouts);
            let insets = window.insets().safe_area;
            div()
                .size_full()
                .bg(rgb(background))
                .text_color(rgb(foreground))
                .child(
                    div()
                        .id("paragraphs")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&paragraphs.0.scroll.clone())
                        .px_4()
                        .pt(insets.top)
                        .pb(insets.bottom)
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(
                            div()
                                .id("tap")
                                .p_3()
                                .bg(rgb(0x246bfd))
                                .child(format!("Taps: {}", self.taps))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.taps += 1;
                                    cx.notify();
                                })),
                        )
                        .children(texts.into_iter().map(|text| div().flex_none().child(text))),
                )
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            let area = SelectableTextArea {
                                bounds,
                                unobscured: bounds.inset(px(50.)),
                            };
                            window.select_text(area, Rc::new(paragraphs), cx);
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
        }
    }

    pub(crate) fn run() {
        gpui_platform::application().run(|cx| {
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| Screen {
                    paragraphs: Paragraphs(Rc::new(Shared {
                        texts: PARAGRAPHS
                            .iter()
                            .cycle()
                            .take(40)
                            .map(|text| (*text).into())
                            .collect(),
                        ..Shared::default()
                    })),
                    taps: 0,
                })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    }
}

#[cfg(target_os = "ios")]
fn main() {
    app::run();
}

#[cfg(not(target_os = "ios"))]
fn main() {
    eprintln!("Build this example for an iOS target and package it with build-simulator.sh.");
}
