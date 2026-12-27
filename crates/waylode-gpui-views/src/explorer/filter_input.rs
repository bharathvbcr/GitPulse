// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The single-line filter box over the tree.

use std::ops::Range;

use gpui::{
    canvas, div, point, prelude::*, px, size, App, Bounds, ClipboardItem, Context, CursorStyle,
    ElementInputHandler, EventEmitter, FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels,
    Point, Role, ShapedLine, SharedString, Window,
};
use waylode_explorer::buffer::{Position, TextBuffer};

use super::code_line::{CodeLine, FONT_SIZE, LINE_HEIGHT};
use super::editor::EditorCommand;
use super::input::impl_buffer_input;
use super::text::{text_runs, Decoration, DrawnLine};
use super::theme::Palette;

/// The text changed.
pub struct FilterChanged;

pub struct FilterInput {
    buffer: TextBuffer,
    placeholder: SharedString,
    focus: FocusHandle,
    bounds: Option<Bounds<Pixels>>,
}

impl EventEmitter<FilterChanged> for FilterInput {}

impl FilterInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            buffer: TextBuffer::new(""),
            placeholder: placeholder.into(),
            focus: cx.focus_handle().tab_stop(true),
            bounds: None,
        }
    }

    pub fn text(&self) -> &str {
        self.buffer.line(0)
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer = TextBuffer::new(&single_line(text));
        self.buffer.select_all();
        cx.emit(FilterChanged);
        cx.notify();
    }

    fn read_buffer<R>(&self, _: &App, f: impl FnOnce(&TextBuffer) -> R) -> Option<R> {
        Some(f(&self.buffer))
    }

    fn accepts_text(&self, _: &App) -> bool {
        true
    }

    fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer),
    ) {
        f(&mut self.buffer);
        if self.buffer.line_count() > 1 {
            self.buffer = TextBuffer::new(&single_line(&self.buffer.text()));
            let end = self.buffer.end();
            self.buffer.set_cursor(end);
        }
        window.notify_text_input_changed(&self.focus);
        cx.emit(FilterChanged);
        cx.notify();
    }

    fn navigate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer),
    ) {
        f(&mut self.buffer);
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn run(&mut self, command: &EditorCommand, window: &mut Window, cx: &mut Context<Self>) {
        use EditorCommand as Command;
        match *command {
            Command::Move(motion) => {
                self.navigate(window, cx, |buffer| buffer.move_cursor(motion, false));
            }
            Command::Select(motion) => {
                self.navigate(window, cx, |buffer| buffer.move_cursor(motion, true));
            }
            Command::Delete(motion) => self.change(window, cx, |buffer| buffer.delete(motion)),
            Command::Undo => self.change(window, cx, |buffer| {
                buffer.undo();
            }),
            Command::Redo => self.change(window, cx, |buffer| {
                buffer.redo();
            }),
            Command::SelectAll => self.navigate(window, cx, TextBuffer::select_all),
            Command::Copy | Command::Cut => {
                let text = self.buffer.selected_text();
                if text.is_empty() {
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if *command == Command::Cut {
                    self.change(window, cx, |buffer| buffer.insert(""));
                }
            }
            Command::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.change(window, cx, |buffer| buffer.insert(&single_line(&text)));
                }
            }
            // The rest is about lines, and there is one.
            _ => cx.propagate(),
        }
    }

    fn shape(&self, palette: &Palette, window: &Window) -> (DrawnLine, ShapedLine) {
        let drawn = DrawnLine::new(self.text());
        let marked = self.buffer.marked_utf16().map(|range| {
            let column = |units| self.buffer.utf16_to_position(units).column;
            column(range.start)..column(range.end)
        });
        let decoration = Decoration {
            marked,
            ..Decoration::default()
        };
        let runs = text_runs(&drawn, &[], &decoration, palette);
        let shaped =
            window
                .text_system()
                .shape_line(drawn.text.clone().into(), FONT_SIZE, &runs, None);
        (drawn, shaped)
    }

    /// How far the text is shifted so the cursor stays in the box.
    fn shift(&self, cursor: Pixels) -> Pixels {
        let width = self.bounds.map_or(px(200.), |bounds| bounds.size.width);
        (cursor + px(4.) - width).max(Pixels::ZERO)
    }

    fn cursor_x(&self, window: &Window) -> Pixels {
        let (drawn, shaped) = self.shape(&Palette::of(window), window);
        shaped.x_for_index(drawn.to_drawn(self.buffer.cursor().column))
    }

    fn position_at(&self, at: Point<Pixels>, window: &Window, _: &App) -> Option<Position> {
        let bounds = self.bounds?;
        let (drawn, shaped) = self.shape(&Palette::of(window), window);
        let x = at.x - bounds.left() + self.shift(self.cursor_x(window));
        let column = drawn.from_drawn(shaped.closest_index_for_x(x));
        Some(self.buffer.clamp(Position::new(0, column)))
    }

    fn bounds_of(
        &self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &Window,
        _: &App,
    ) -> Option<Bounds<Pixels>> {
        let (drawn, shaped) = self.shape(&Palette::of(window), window);
        let x = |units: usize| {
            let column = self.buffer.utf16_to_position(units).column;
            shaped.x_for_index(drawn.to_drawn(column))
        };
        let (from, to) = (x(range.start), x(range.end));
        let left = bounds.left() - self.shift(self.cursor_x(window));
        Some(Bounds::new(
            point(left + from, bounds.top()),
            size(to - from, bounds.size.height),
        ))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.focus.clone();
        window.focus(&focus, cx);
        if let Some(position) = self.position_at(event.position, window, cx) {
            self.navigate(window, cx, |buffer| {
                if event.click_count > 1 {
                    buffer.select_all();
                } else {
                    buffer.set_cursor(position);
                }
            });
        }
    }
}

fn single_line(text: &str) -> String {
    text.trim_end_matches(['\r', '\n'])
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
}

impl_buffer_input!(FilterInput);

impl Focusable for FilterInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FilterInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let focused = self.focus.is_focused(window);
        let (drawn, shaped) = self.shape(&palette, window);
        let x = |column: usize| shaped.x_for_index(drawn.to_drawn(column));
        let selection = self.buffer.selection();
        let selected = (focused && !selection.is_empty()).then(|| {
            (
                x(selection.start().column),
                x(selection.end().column),
                palette.selection,
            )
        });
        let cursor = x(selection.head.column);
        let line = CodeLine {
            selection: selected,
            cursor: focused.then_some((cursor, palette.accent)),
            shift: self.shift(cursor),
            fill: true,
            ..CodeLine::new(shaped)
        };
        let (input_focus, view) = (self.focus.clone(), cx.entity());
        div()
            .id("explorer-filter")
            .debug_selector(|| "explorer-filter".to_string())
            .key_context("ExplorerFilter")
            .track_focus(&self.focus)
            .tab_stop(true)
            .role(Role::SearchInput)
            .aria_label(self.placeholder.clone())
            .aria_value(self.text().to_string())
            .relative()
            .flex_1()
            .min_w_0()
            .h(LINE_HEIGHT)
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::run))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .when(self.text().is_empty(), |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(5.))
                        .text_color(palette.muted)
                        .child(self.placeholder.clone()),
                )
            })
            .child(line)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        view.update(cx, |this, _| this.bounds = Some(bounds));
                        window.handle_input(
                            &input_focus,
                            ElementInputHandler::new(bounds, view),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}
