// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text input shared by the editor and the filter box: both sit on a
//! [`TextBuffer`], so one delegation serves the platform's input methods.

/// Implements `EntityInputHandler` for a view with these methods:
/// `read_buffer(cx, f) -> Option<R>`, `change(window, cx, f)`,
/// `navigate(window, cx, f)`, `accepts_text(cx) -> bool`,
/// `bounds_of(utf16 range, element bounds, window, cx)` and
/// `position_at(point, window, cx)`.
macro_rules! impl_buffer_input {
    ($view:ty) => {
        impl gpui::EntityInputHandler for $view {
            fn text_for_range(
                &mut self,
                range: std::ops::Range<usize>,
                adjusted: &mut Option<std::ops::Range<usize>>,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<String> {
                self.read_buffer(cx, |buffer| {
                    let start = buffer.position_to_utf16(buffer.utf16_to_position(range.start));
                    let end = buffer.position_to_utf16(buffer.utf16_to_position(range.end));
                    let range = start..end.max(start);
                    adjusted.replace(range.clone());
                    buffer.text_in_utf16(range)
                })
            }

            fn selected_text_range(
                &mut self,
                _: bool,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<gpui::UTF16Selection> {
                self.read_buffer(cx, |buffer| {
                    let (range, reversed) = buffer.selection_utf16();
                    gpui::UTF16Selection { range, reversed }
                })
            }

            fn set_selected_text_range(
                &mut self,
                range: std::ops::Range<usize>,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) {
                self.navigate(window, cx, |buffer| {
                    let anchor = buffer.utf16_to_position(range.start);
                    let head = buffer.utf16_to_position(range.end);
                    buffer.set_selection(anchor, head);
                });
            }

            fn text_length_utf16(
                &mut self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<usize> {
                self.read_buffer(cx, |buffer| buffer.utf16_len())
            }

            fn marked_text_range(
                &self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<std::ops::Range<usize>> {
                self.read_buffer(cx, |buffer| buffer.marked_utf16())?
            }

            fn unmark_text(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
                self.navigate(window, cx, |buffer| buffer.unmark());
            }

            fn replace_text_in_range(
                &mut self,
                range: Option<std::ops::Range<usize>>,
                text: &str,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) {
                self.change(window, cx, |buffer| buffer.replace_utf16(range, text));
            }

            fn replace_and_mark_text_in_range(
                &mut self,
                range: Option<std::ops::Range<usize>>,
                text: &str,
                selected: Option<std::ops::Range<usize>>,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) {
                self.change(window, cx, |buffer| {
                    buffer.replace_and_mark_utf16(range, text, selected);
                });
            }

            fn bounds_for_range(
                &mut self,
                range: std::ops::Range<usize>,
                bounds: gpui::Bounds<gpui::Pixels>,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<gpui::Bounds<gpui::Pixels>> {
                self.bounds_of(range, bounds, window, cx)
            }

            fn character_index_for_point(
                &mut self,
                point: gpui::Point<gpui::Pixels>,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> Option<usize> {
                let position = self.position_at(point, window, cx)?;
                self.read_buffer(cx, |buffer| buffer.position_to_utf16(position))
            }

            fn accepts_text_input(
                &self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> bool {
                self.accepts_text(cx)
            }
        }
    };
}

pub(super) use impl_buffer_input;
