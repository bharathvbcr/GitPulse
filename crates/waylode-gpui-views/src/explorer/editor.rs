// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The code pane: a virtualized view of a [`Document`]'s text buffer.

use std::ops::Range;

use gpui::{
    canvas, point, prelude::*, px, size, uniform_list, App, Bounds, ClipboardItem, Context,
    CursorStyle, ElementInputHandler, Entity, FocusHandle, Focusable, ListHorizontalSizingBehavior,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollStrategy,
    ShapedLine, SharedString, Subscription, UniformListScrollHandle, Window,
};
use waylode_explorer::buffer::{Direction, Motion, Position, Selection, TextBuffer};

use super::code_line::{CodeLine, Gutter, FONT_SIZE, GUTTER_GAP, LINE_HEIGHT};
use super::document::Document;
use super::guards::Guards;
use super::input::impl_buffer_input;
use super::margin::Margin;
use super::margin_view::{severity_colour, severity_glyph, StripState};
use super::settings::EditorSettings;
use super::text::{text_runs, Decoration, DrawnLine, CODE_FONT};
use super::theme::Palette;

/// What a key does in the code pane.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum EditorCommand {
    Move(Motion),
    Select(Motion),
    PageUp { extend: bool },
    PageDown { extend: bool },
    Delete(Motion),
    Newline,
    Tab,
    Outdent,
    Undo,
    Redo,
    SelectAll,
    Copy,
    Cut,
    Paste,
    ToggleComment,
    MoveLines(Direction),
    DuplicateLines(Direction),
}

/// What an open file has besides its text. Every pane showing it shares them.
#[derive(Clone)]
pub struct Beside {
    pub settings: Entity<EditorSettings>,
    pub margin: Entity<Margin>,
    /// `None` for an old version, which nobody edits.
    pub guards: Option<Entity<Guards>>,
}

pub struct CodeEditor {
    document: Entity<Document>,
    pub(super) settings: Entity<EditorSettings>,
    pub(super) margin: Entity<Margin>,
    pub(super) guards: Option<Entity<Guards>>,
    pub(super) strip: StripState,
    pub(super) margin_focus: FocusHandle,
    pub(super) card_focus: FocusHandle,
    /// The list of language findings is unfolded.
    pub(super) findings_open: bool,
    focus: FocusHandle,
    pub(super) scroll: UniformListScrollHandle,
    /// This pane's own cursor; the buffer holds that of the pane last used.
    selection: Selection,
    dragging: bool,
    _changed: Vec<Subscription>,
}

impl CodeEditor {
    pub fn new(document: Entity<Document>, beside: Beside, cx: &mut Context<Self>) -> Self {
        let Beside {
            settings,
            margin,
            guards,
        } = beside;
        let mut version = document.read(cx).version();
        let mut _changed = vec![
            cx.observe(&document, move |this, document, cx| {
                let now = document.read(cx).version();
                if std::mem::replace(&mut version, now) != now {
                    this.marks_changed();
                }
                cx.notify();
            }),
            cx.observe(&margin, |_, _, cx| cx.notify()),
            cx.observe(&settings, |this, _, cx| {
                this.marks_changed();
                cx.notify();
            }),
        ];
        _changed.extend(
            guards
                .as_ref()
                .map(|it| cx.observe(it, |_, _, cx| cx.notify())),
        );
        Self {
            document,
            settings,
            margin,
            guards,
            strip: StripState::default(),
            margin_focus: cx.focus_handle().tab_stop(true),
            card_focus: cx.focus_handle(),
            findings_open: false,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            selection: Selection::default(),
            dragging: false,
            _changed,
        }
    }

    pub fn document(&self) -> &Entity<Document> {
        &self.document
    }

    pub fn margin(&self) -> &Entity<Margin> {
        &self.margin
    }

    /// This pane's cursor and selection, valid in the text as it is now.
    pub fn selection(&self, cx: &App) -> Selection {
        let Some(buffer) = self.document.read(cx).buffer() else {
            return Selection::default();
        };
        Selection {
            anchor: buffer.clamp(self.selection.anchor),
            head: buffer.clamp(self.selection.head),
        }
    }

    pub fn scroll_handle(&self) -> &UniformListScrollHandle {
        &self.scroll
    }

    pub(super) fn read_buffer<R>(&self, cx: &App, f: impl FnOnce(&TextBuffer) -> R) -> Option<R> {
        self.document.read(cx).buffer().map(f)
    }

    fn accepts_text(&self, cx: &App) -> bool {
        let document = self.document.read(cx);
        document.buffer().is_some() && document.read_only().is_none()
    }

    pub(super) fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer),
    ) {
        let (editor, selection) = (cx.entity_id(), self.selection(cx));
        let changed = self.document.update(cx, |document, cx| {
            document.take_cursor(editor, selection);
            document.edit(cx, f).is_some()
        });
        if changed {
            self.after_move(window, cx);
            window.notify_text_input_changed(&self.focus);
        }
    }

    pub(super) fn navigate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer),
    ) {
        let (editor, selection) = (cx.entity_id(), self.selection(cx));
        self.document.update(cx, |document, _| {
            document.take_cursor(editor, selection);
            document.navigate(f);
        });
        self.after_move(window, cx);
        window.notify_text_selection_changed(&self.focus);
    }

    fn after_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selection) = self.read_buffer(cx, TextBuffer::selection) {
            self.selection = selection;
        }
        self.reveal_cursor(window, cx);
        cx.notify();
    }

    /// Selects a range and scrolls to it, for a host that jumps to a place.
    pub fn select(
        &mut self,
        anchor: Position,
        head: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(window, cx, |buffer| buffer.set_selection(anchor, head));
    }

    fn page(&self) -> usize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / LINE_HEIGHT) as usize).saturating_sub(1).max(1)
    }

    pub fn run(&mut self, command: &EditorCommand, window: &mut Window, cx: &mut Context<Self>) {
        use EditorCommand as Command;
        match *command {
            Command::Move(motion) => {
                self.navigate(window, cx, |buffer| buffer.move_cursor(motion, false));
            }
            Command::Select(motion) => {
                self.navigate(window, cx, |buffer| buffer.move_cursor(motion, true));
            }
            Command::PageUp { extend } => {
                let page = self.page();
                self.navigate(window, cx, |b| b.move_cursor(Motion::PageUp(page), extend));
            }
            Command::PageDown { extend } => {
                let page = self.page();
                self.navigate(window, cx, |b| {
                    b.move_cursor(Motion::PageDown(page), extend);
                });
            }
            Command::Delete(motion) => {
                self.change(window, cx, |buffer| buffer.delete(motion));
            }
            Command::Newline => self.change(window, cx, TextBuffer::newline),
            Command::Tab => self.change(window, cx, TextBuffer::tab),
            Command::Outdent => self.change(window, cx, TextBuffer::outdent),
            Command::Undo => self.change(window, cx, |buffer| {
                buffer.undo();
            }),
            Command::Redo => self.change(window, cx, |buffer| {
                buffer.redo();
            }),
            Command::SelectAll => self.navigate(window, cx, TextBuffer::select_all),
            Command::Copy => {
                self.copy(cx);
            }
            Command::Cut => {
                if self.accepts_text(cx) && self.copy(cx) {
                    self.change(window, cx, |buffer| buffer.delete(Motion::Left));
                }
            }
            Command::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.change(window, cx, |buffer| buffer.insert(&text));
                }
            }
            Command::ToggleComment => {
                let token = line_comment(self.document.read(cx).path());
                if let Some(token) = token {
                    self.change(window, cx, |buffer| buffer.toggle_line_comment(token));
                }
            }
            Command::MoveLines(direction) => {
                self.change(window, cx, |buffer| buffer.move_lines(direction));
            }
            Command::DuplicateLines(direction) => {
                self.change(window, cx, |buffer| buffer.duplicate_lines(direction));
            }
        }
    }

    /// Copies the selection; false when there is none.
    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let text = self.selected_text(cx);
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// What this pane has selected, whichever pane the buffer last served.
    pub fn selected_text(&self, cx: &App) -> String {
        let selection = self.selection(cx);
        self.read_buffer(cx, |buffer| {
            let start = buffer.position_to_utf16(selection.start());
            buffer.text_in_utf16(start..buffer.position_to_utf16(selection.end()))
        })
        .unwrap_or_default()
    }

    /// Starts where `other` is, for the new half of a split.
    pub fn start_at(&mut self, other: &CodeEditor) {
        self.selection = other.selection;
        self.scroll
            .scroll_to_item(self.selection.head.line, ScrollStrategy::Center);
    }

    // Geometry

    fn gutter_width(&self, cx: &App) -> Pixels {
        let lines = self.read_buffer(cx, TextBuffer::line_count).unwrap_or(1);
        let digits = lines.to_string().len().max(3);
        // Wide enough in any monospace face at this size.
        self.marks_width(cx) + FONT_SIZE * 0.62 * digits as f32 + px(16.)
    }

    fn shape(
        &self,
        line: usize,
        marked: Option<Range<usize>>,
        palette: &Palette,
        window: &Window,
        cx: &App,
    ) -> (DrawnLine, ShapedLine) {
        let document = self.document.read(cx);
        let drawn = DrawnLine::new(document.buffer().map_or("", |buffer| buffer.line(line)));
        let decoration = Decoration {
            marked,
            ..Decoration::default()
        };
        let runs = text_runs(&drawn, document.colours(line), &decoration, palette);
        let shaped = window.text_system().shape_line(
            SharedString::from(drawn.text.clone()),
            FONT_SIZE,
            &runs,
            None,
        );
        (drawn, shaped)
    }

    /// Where a point falls in the text; past an edge, the nearest place.
    fn position_at(&self, at: Point<Pixels>, window: &Window, cx: &App) -> Option<Position> {
        let count = self.read_buffer(cx, TextBuffer::line_count)?;
        let (bounds, offset) = {
            let state = self.scroll.0.borrow();
            (state.base_handle.bounds(), state.base_handle.offset())
        };
        let y = (at.y - bounds.top() - offset.y).max(Pixels::ZERO);
        let line = (y / LINE_HEIGHT) as usize;
        if line >= count {
            return self.read_buffer(cx, TextBuffer::end);
        }
        let (drawn, shaped) = self.shape(line, None, &Palette::of(window), window, cx);
        let x = at.x - bounds.left() - offset.x - self.gutter_width(cx) - GUTTER_GAP;
        let column = drawn.from_drawn(shaped.closest_index_for_x(x));
        self.read_buffer(cx, |buffer| buffer.clamp(Position::new(line, column)))
    }

    fn x_of(&self, position: Position, window: &Window, cx: &App) -> Pixels {
        let (drawn, shaped) = self.shape(position.line, None, &Palette::of(window), window, cx);
        shaped.x_for_index(drawn.to_drawn(position.column))
    }

    fn bounds_of(
        &self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &App,
    ) -> Option<Bounds<Pixels>> {
        let (start, end) = self.read_buffer(cx, |buffer| {
            (
                buffer.utf16_to_position(range.start),
                buffer.utf16_to_position(range.end),
            )
        })?;
        let offset = self.scroll.0.borrow().base_handle.offset();
        let left = bounds.left() + offset.x + self.gutter_width(cx) + GUTTER_GAP;
        let x = self.x_of(start, window, cx);
        // An input method places its window by the first line of the range.
        let to = if end.line == start.line {
            self.x_of(end, window, cx)
        } else {
            x
        };
        Some(Bounds::new(
            point(
                left + x,
                bounds.top() + offset.y + LINE_HEIGHT * start.line as f32,
            ),
            size(to - x, LINE_HEIGHT),
        ))
    }

    fn reveal_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self.selection.head;
        self.scroll
            .scroll_to_item(head.line, ScrollStrategy::Nearest);
        let handle = self.scroll.0.borrow().base_handle.clone();
        let view = handle.bounds().size.width - self.gutter_width(cx) - GUTTER_GAP;
        if view <= Pixels::ZERO {
            return;
        }
        let x = self.x_of(head, window, cx);
        let mut offset = handle.offset();
        let margin = px(24.);
        if x + offset.x < Pixels::ZERO {
            offset.x = -(x - margin).max(Pixels::ZERO);
        } else if x + offset.x > view - margin {
            offset.x = view - margin - x;
        } else {
            return;
        }
        handle.set_offset(offset);
    }

    // Mouse

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.focus.clone();
        window.focus(&focus, cx);
        let Some(position) = self.position_at(event.position, window, cx) else {
            return;
        };
        self.dragging = event.click_count == 1;
        self.navigate(window, cx, |buffer| match event.click_count {
            2 => buffer.select_word(position),
            3 => {
                let line = position.line;
                let end = Position::new(line, buffer.line(line).len());
                buffer.set_selection(Position::new(line, 0), end);
            }
            _ if event.modifiers.shift => {
                let anchor = buffer.selection().anchor;
                buffer.set_selection(anchor, position);
            }
            _ => buffer.set_cursor(position),
        });
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dragging {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            return;
        }
        if let Some(position) = self.position_at(event.position, window, cx) {
            self.navigate(window, cx, |buffer| {
                let anchor = buffer.selection().anchor;
                buffer.set_selection(anchor, position);
            });
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    // Drawing

    fn draw_lines(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<CodeLine> {
        let palette = Palette::of(window);
        let focused = self.focus.is_focused(window);
        let selection = self.selection(cx);
        let (start, end) = (selection.start(), selection.end());
        let marked = self
            .read_buffer(cx, |buffer| {
                buffer.marked_utf16().map(|range| {
                    (
                        buffer.utf16_to_position(range.start),
                        buffer.utf16_to_position(range.end),
                    )
                })
            })
            .flatten();
        let gutter_width = self.gutter_width(cx);
        let scrolled = -self.scroll.0.borrow().base_handle.offset().x;
        let strip_width = self.strip_width(cx);
        let mut cells = self
            .strip_cells(range.clone(), &palette, window, cx)
            .into_iter();
        let guards = self.guards.as_ref().map(|guards| guards.read(cx));
        let findings = guards.map(|guards| guards.lines(cx)).unwrap_or_default();
        range
            .map(|line| {
                let strip = cells.next().flatten().map(|cell| (cell, palette));
                let finding = findings.get(&line).map(|&severity| {
                    let colour = severity_colour(severity, &palette);
                    code_text(severity_glyph(severity), colour, window)
                });
                let marked = marked
                    .filter(|(from, to)| from.line <= line && line <= to.line)
                    .map(|(from, to)| {
                        let from = if from.line == line { from.column } else { 0 };
                        let to = if to.line == line {
                            to.column
                        } else {
                            usize::MAX
                        };
                        from..to
                    });
                let (drawn, shaped) = self.shape(line, marked, &palette, window, cx);
                let x = |column: usize| shaped.x_for_index(drawn.to_drawn(column));
                let selected = (!selection.is_empty() && start.line <= line && line <= end.line)
                    .then(|| {
                        let from = if start.line == line {
                            x(start.column)
                        } else {
                            Pixels::ZERO
                        };
                        let to = if end.line == line {
                            x(end.column)
                        } else {
                            // The line break is selected too.
                            shaped.width() + px(7.)
                        };
                        (from, to, palette.selection)
                    });
                let is_current = selection.head.line == line;
                let cursor =
                    (focused && is_current).then(|| (x(selection.head.column), palette.accent));
                let number = number_line(
                    line + 1,
                    if is_current && focused {
                        palette.text
                    } else {
                        palette.muted
                    },
                    window,
                );
                CodeLine {
                    gutter: Some(Gutter {
                        number,
                        width: gutter_width,
                        strip,
                        strip_width,
                        finding,
                        background: palette.bg,
                    }),
                    background: (is_current && focused && selection.is_empty())
                        .then_some(palette.current_line),
                    selection: selected,
                    cursor,
                    scrolled,
                    ..CodeLine::new(shaped)
                }
            })
            .collect()
    }
}

impl_buffer_input!(CodeEditor);

/// A shaped line number.
pub fn number_line(number: usize, colour: gpui::Hsla, window: &Window) -> ShapedLine {
    code_text(number.to_string(), colour, window)
}

fn code_text(text: impl Into<SharedString>, colour: gpui::Hsla, window: &Window) -> ShapedLine {
    let text = text.into();
    let run = gpui::TextRun {
        len: text.len(),
        font: gpui::font(CODE_FONT),
        color: colour,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text, FONT_SIZE, &[run], None)
}

/// The line comment of a file's language, for the toggle.
pub fn line_comment(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    Some(match extension.to_ascii_lowercase().as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" | "go" | "c" | "h"
        | "cc" | "cpp" | "hpp" | "java" | "kt" | "kts" | "swift" | "cs" | "scala" | "dart"
        | "php" | "zig" | "proto" | "scss" | "less" | "jsonc" => "//",
        "py" | "sh" | "bash" | "zsh" | "rb" | "toml" | "yaml" | "yml" | "pl" | "r" | "nix"
        | "mk" | "conf" | "tf" | "ex" | "exs" => "#",
        "sql" | "lua" | "hs" | "elm" => "--",
        "" if matches!(name, "Makefile" | "Dockerfile" | "Justfile") => "#",
        _ => return None,
    })
}

impl Focusable for CodeEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CodeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let document = self.document.read(cx);
        let count = document.buffer().map_or(0, TextBuffer::line_count);
        let longest = document.longest_line();
        let label = SharedString::from(document.path().to_string());
        let read_only = document.read_only().is_some();
        let current = document.buffer().map_or(SharedString::default(), |buffer| {
            // What a screen reader is on, not the whole file every frame.
            SharedString::from(DrawnLine::new(buffer.line(self.selection.head.line)).text)
        });
        let (input_focus, view) = (self.focus.clone(), cx.entity());
        let code = gpui::div()
            .id("code-editor")
            .debug_selector(|| "code-editor".to_string())
            .key_context("ExplorerEditor")
            .track_focus(&self.focus)
            .role(Role::MultilineTextInput)
            .aria_label(label)
            .aria_value(current)
            .when(read_only, |this| this.aria_description("Read-only"))
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::run))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(
                uniform_list("code-lines", count, cx.processor(Self::draw_lines))
                    .track_scroll(&self.scroll)
                    .with_width_from_item(Some(longest))
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .size_full(),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &input_focus,
                            ElementInputHandler::new(bounds, view),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            );
        let strip = self.render_strip(&palette, window, cx);
        let card = self.render_card(self.strip_width(cx), &palette, cx);
        let overview = self.render_overview(&palette, cx);
        let findings = self.render_findings(&palette, cx);
        gpui::div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                gpui::div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .child(code)
                    .children(strip)
                    .children(card)
                    .children(overview),
            )
            .children(findings)
    }
}
