// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One drawn line of code: number, selection, text and cursor.

use gpui::{
    fill, point, px, relative, size, App, Bounds, ContentMask, Element, ElementId, GlobalElementId,
    Hsla, InspectorElementId, LayoutId, Pixels, ShapedLine, Style, TextAlign, Window,
};

use super::margin_view::StripCell;
use super::theme::Palette;

pub const LINE_HEIGHT: Pixels = px(20.);
pub const FONT_SIZE: Pixels = px(13.);
/// Space between the line number and the text.
pub const GUTTER_GAP: Pixels = px(14.);

pub struct Gutter {
    pub number: ShapedLine,
    /// Everything left of the text, before [`GUTTER_GAP`].
    pub width: Pixels,
    /// The strip on the far left, and how wide it is.
    pub strip: Option<(StripCell, Palette)>,
    pub strip_width: Pixels,
    /// A language finding on this line, between the strip and the number.
    pub finding: Option<ShapedLine>,
    /// Covers text scrolled under the number.
    pub background: Hsla,
}

pub struct CodeLine {
    pub text: ShapedLine,
    pub gutter: Option<Gutter>,
    pub background: Option<Hsla>,
    /// Selected part, and its colour. An open end reaches past the text to
    /// show that the line break is selected.
    pub selection: Option<(Pixels, Pixels, Hsla)>,
    pub cursor: Option<(Pixels, Hsla)>,
    /// How far the text is scrolled left by its own container.
    pub shift: Pixels,
    /// How far the whole row was scrolled left by a list: the number is drawn
    /// that much further right, so it stays put.
    pub scrolled: Pixels,
    /// Take the container's width instead of growing to the text's.
    pub fill: bool,
}

impl CodeLine {
    pub fn new(text: ShapedLine) -> Self {
        Self {
            text,
            gutter: None,
            background: None,
            selection: None,
            cursor: None,
            shift: Pixels::ZERO,
            scrolled: Pixels::ZERO,
            fill: false,
        }
    }

    fn text_left(&self) -> Pixels {
        self.gutter
            .as_ref()
            .map_or(Pixels::ZERO, |gutter| gutter.width + GUTTER_GAP)
    }
}

impl Element for CodeLine {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.height = LINE_HEIGHT.into();
        style.min_size.width = relative(1.).into();
        if self.fill {
            style.size.width = relative(1.).into();
        } else {
            // Room past the last character for the cursor.
            style.size.width = (self.text_left() + self.text.width() + px(24.)).into();
        }
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(background) = self.background {
            window.paint_quad(fill(bounds, background));
        }
        let visible_left = bounds.left() + self.scrolled;
        let text_left = bounds.left() + self.text_left() - self.shift;
        let clip = Bounds::from_corners(
            point(
                visible_left + self.text_left() - GUTTER_GAP / 2.,
                bounds.top(),
            ),
            bounds.bottom_right(),
        );
        let clip = if self.gutter.is_some() { clip } else { bounds };
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            if let Some((from, to, colour)) = self.selection {
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(text_left + from, bounds.top()),
                        point(text_left + to, bounds.bottom()),
                    ),
                    colour,
                ));
            }
            let origin = point(text_left, bounds.top());
            // Painting fails only when a glyph cannot be rasterised, and the
            // rest of the frame is still worth showing.
            let _ =
                self.text
                    .paint_background(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
            let _ = self
                .text
                .paint(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
            if let Some((at, colour)) = self.cursor {
                window.paint_quad(fill(
                    Bounds::new(
                        point(text_left + at, bounds.top() + px(2.)),
                        size(px(2.), LINE_HEIGHT - px(4.)),
                    ),
                    colour,
                ));
            }
        });
        if let Some(gutter) = &self.gutter {
            let area = Bounds::new(
                point(visible_left, bounds.top()),
                size(gutter.width, bounds.size.height),
            );
            if self.scrolled != Pixels::ZERO {
                window.paint_quad(fill(area, gutter.background));
            }
            if let Some((cell, palette)) = &gutter.strip {
                let strip = Bounds::new(area.origin, size(gutter.strip_width, area.size.height));
                cell.paint(strip, palette, window, cx);
            }
            if let Some(finding) = &gutter.finding {
                let origin = point(area.left() + gutter.strip_width + px(4.), bounds.top());
                let _ = finding.paint(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
            }
            let origin = point(area.right() - gutter.number.width(), bounds.top());
            let _ = gutter
                .number
                .paint(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
        }
    }
}
