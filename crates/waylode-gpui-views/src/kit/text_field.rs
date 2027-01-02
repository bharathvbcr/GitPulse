// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text input: one line, or several that wrap.
//!
//! It sits on the explorer's [`TextBuffer`], so undo, word motions and the
//! platform's input methods behave as they do in the editor. In a one-line
//! field Enter submits; in a wrapping one Enter makes a line and
//! Cmd/Ctrl+Enter submits.

use std::ops::Range;

use gpui::{
    canvas, div, fill, font, point, prelude::*, px, size, Action, App, Bounds, ClipboardItem,
    Context, CursorStyle, ElementInputHandler, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Role, SharedString, TextAlign, TextRun,
    UnderlineStyle, Window, WrappedLine,
};
use waylode_explorer::buffer::{Motion, Position, TextBuffer};

use super::theme::{Theme, CODE_FONT, TEXT_BODY, UI_FONT};
use crate::explorer::input::impl_buffer_input;

const LINE: Pixels = px(18.);
/// Text longer than this is refused, so a paste cannot stall the window.
const MAX_BYTES: usize = 1024 * 1024;

/// What a key does in a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Action)]
#[action(namespace = waylode_kit, no_json)]
pub enum Edit {
    Move(Motion),
    Select(Motion),
    Delete(Motion),
    /// Enter: a new line, or submit in a one-line field.
    Enter,
    /// Shift+Enter: always a new line where there can be one.
    Newline,
    Submit,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
}

pub(super) fn bind_keys(cx: &mut App) {
    let word = if cfg!(target_os = "macos") {
        "alt"
    } else {
        "ctrl"
    };
    let mut keys: Vec<(String, Edit)> = Vec::new();
    let mut motions = vec![
        ("left".to_string(), Motion::Left),
        ("right".to_string(), Motion::Right),
        ("up".to_string(), Motion::Up),
        ("down".to_string(), Motion::Down),
        ("home".to_string(), Motion::LineStart),
        ("end".to_string(), Motion::LineEnd),
        ("secondary-home".to_string(), Motion::DocumentStart),
        ("secondary-end".to_string(), Motion::DocumentEnd),
        (format!("{word}-left"), Motion::WordLeft),
        (format!("{word}-right"), Motion::WordRight),
    ];
    if cfg!(target_os = "macos") {
        motions.extend([
            ("cmd-left".to_string(), Motion::LineStart),
            ("cmd-right".to_string(), Motion::LineEnd),
            ("cmd-up".to_string(), Motion::DocumentStart),
            ("cmd-down".to_string(), Motion::DocumentEnd),
        ]);
    }
    for (key, motion) in motions {
        keys.push((format!("shift-{key}"), Edit::Select(motion)));
        keys.push((key, Edit::Move(motion)));
    }
    for (key, edit) in [
        ("backspace", Edit::Delete(Motion::Left)),
        ("delete", Edit::Delete(Motion::Right)),
        ("enter", Edit::Enter),
        ("shift-enter", Edit::Newline),
        ("secondary-enter", Edit::Submit),
        ("secondary-a", Edit::SelectAll),
        ("secondary-c", Edit::Copy),
        ("secondary-x", Edit::Cut),
        ("secondary-v", Edit::Paste),
        ("secondary-z", Edit::Undo),
        ("secondary-shift-z", Edit::Redo),
    ] {
        keys.push((key.to_string(), edit));
    }
    keys.push((format!("{word}-backspace"), Edit::Delete(Motion::WordLeft)));
    keys.push((format!("{word}-delete"), Edit::Delete(Motion::WordRight)));
    let keys = keys
        .iter()
        .map(|(key, edit)| (key.as_str(), Box::new(*edit) as Box<dyn Action>))
        .collect();
    super::bind(cx, "TextField", keys);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldEvent {
    Changed,
    Submitted,
    /// Focus left the field.
    Blurred,
}

/// One paragraph, wrapped to the width of the field.
struct Paragraph {
    line: WrappedLine,
    /// From the top of the text.
    top: Pixels,
}

pub struct TextField {
    id: SharedString,
    label: SharedString,
    placeholder: SharedString,
    buffer: TextBuffer,
    focus: FocusHandle,
    multiline: bool,
    rows: (usize, usize),
    masked: bool,
    monospace: bool,
    read_only: bool,
    /// The last place it was drawn, without its padding.
    bounds: Option<Bounds<Pixels>>,
    shift: Point<Pixels>,
    selecting: bool,
    watching_blur: bool,
}

impl EventEmitter<TextFieldEvent> for TextField {}

impl TextField {
    /// A field of one line. `id` is its `debug_selector`; `label` its name for
    /// screen readers.
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            placeholder: SharedString::default(),
            buffer: TextBuffer::new(""),
            focus: cx.focus_handle().tab_stop(true),
            multiline: false,
            rows: (1, 1),
            masked: false,
            monospace: false,
            read_only: false,
            bounds: None,
            shift: Point::default(),
            selecting: false,
            watching_blur: false,
        }
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Several lines that wrap. It grows from `least` rows to `most`, then
    /// scrolls.
    pub fn multiline(mut self, least: usize, most: usize) -> Self {
        self.multiline = true;
        self.rows = (least.max(1), most.max(least).max(1));
        self
    }

    /// Shows dots, and never copies what was typed.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn monospace(mut self) -> Self {
        self.monospace = true;
        self
    }

    pub fn with_text(mut self, text: &str) -> Self {
        self.buffer = TextBuffer::new(&self.accepted(text));
        let end = self.buffer.end();
        self.buffer.set_cursor(end);
        self
    }

    pub fn text(&self) -> String {
        self.buffer.text()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.line_count() == 1 && self.buffer.line(0).is_empty()
    }

    /// Replaces the text without telling the listeners: the caller knows.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer = TextBuffer::new(&self.accepted(text));
        let end = self.buffer.end();
        self.buffer.set_cursor(end);
        self.shift = Point::default();
        cx.notify();
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        self.read_only = read_only;
        cx.notify();
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }

    /// Types `text` at the cursor, as a completion does.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.accepted(text);
        self.change(window, cx, |buffer| buffer.insert(&text));
    }

    /// The text before the cursor on its line, for completions.
    pub fn before_cursor(&self) -> &str {
        let cursor = self.buffer.cursor();
        &self.buffer.line(cursor.line)[..cursor.column]
    }

    /// Replaces the last `bytes` before the cursor, which must be text
    /// [`Self::before_cursor`] returned.
    pub fn replace_before_cursor(
        &mut self,
        bytes: usize,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.buffer.cursor();
        let start = Position::new(cursor.line, cursor.column.saturating_sub(bytes));
        let text = self.accepted(text);
        self.change(window, cx, |buffer| {
            buffer.set_selection(start, cursor);
            buffer.insert(&text);
        });
    }

    fn accepted(&self, text: &str) -> String {
        let mut end = text.len().min(MAX_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let text = &text[..end];
        if self.multiline {
            return text.replace("\r\n", "\n").replace('\r', "\n");
        }
        let text = text.trim_end_matches(['\r', '\n']);
        text.replace("\r\n", " ").replace(['\r', '\n'], " ")
    }

    fn read_buffer<R>(&self, _: &App, f: impl FnOnce(&TextBuffer) -> R) -> Option<R> {
        Some(f(&self.buffer))
    }

    fn accepts_text(&self, _: &App) -> bool {
        !self.read_only
    }

    fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer),
    ) {
        if self.read_only {
            return;
        }
        f(&mut self.buffer);
        // An input method can send a line break to a one-line field.
        if !self.multiline && self.buffer.line_count() > 1 {
            let joined = self.accepted(&self.buffer.text());
            self.buffer = TextBuffer::new(&joined);
            let end = self.buffer.end();
            self.buffer.set_cursor(end);
        }
        window.notify_text_input_changed(&self.focus);
        cx.emit(TextFieldEvent::Changed);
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

    fn run(&mut self, edit: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        match *edit {
            // A one-line field leaves these to what holds it: a list under a
            // search box moves with them.
            Edit::Move(Motion::Up | Motion::Down) | Edit::Select(Motion::Up | Motion::Down)
                if !self.multiline =>
            {
                cx.propagate();
            }
            Edit::Move(motion) => self.step(motion, false, window, cx),
            Edit::Select(motion) => self.step(motion, true, window, cx),
            Edit::Delete(motion) => self.change(window, cx, |buffer| buffer.delete(motion)),
            Edit::Enter | Edit::Newline if self.multiline => {
                self.change(window, cx, |buffer| buffer.insert("\n"));
            }
            Edit::Enter | Edit::Submit => cx.emit(TextFieldEvent::Submitted),
            Edit::Newline => {}
            Edit::SelectAll => self.navigate(window, cx, TextBuffer::select_all),
            Edit::Copy | Edit::Cut => {
                let text = self.buffer.selected_text();
                if text.is_empty() || self.masked {
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if *edit == Edit::Cut {
                    self.change(window, cx, |buffer| buffer.insert(""));
                }
            }
            Edit::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.insert(&text, window, cx);
                }
            }
            Edit::Undo => self.change(window, cx, |buffer| {
                buffer.undo();
            }),
            Edit::Redo => self.change(window, cx, |buffer| {
                buffer.redo();
            }),
        }
    }

    /// Moves the cursor. Up and Down follow the rows as drawn, not the lines.
    fn step(&mut self, motion: Motion, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let by = match motion {
            Motion::Up => -LINE,
            Motion::Down => LINE,
            _ => {
                return self.navigate(window, cx, |buffer| buffer.move_cursor(motion, extend));
            }
        };
        let paragraphs = self.shape(window, cx);
        let cursor = self.buffer.cursor();
        let at = self.point_of(cursor, &paragraphs);
        let target = point(at.x, at.y + LINE / 2. + by);
        let bottom = text_height(&paragraphs);
        let head = if target.y < Pixels::ZERO {
            Position::new(0, 0)
        } else if target.y >= bottom {
            self.buffer.end()
        } else {
            self.position_in(target, &paragraphs)
        };
        self.navigate(window, cx, |buffer| {
            if extend {
                let anchor = buffer.selection().anchor;
                buffer.set_selection(anchor, head);
            } else {
                buffer.set_cursor(head);
            }
        });
    }

    /// What is drawn for a line: itself, or a dot for each character.
    fn drawn(&self, line: usize) -> String {
        let text = self.buffer.line(line);
        if self.masked {
            return "\u{2022}".repeat(text.chars().count());
        }
        text.replace('\t', " ")
    }

    /// Byte offset in the drawn line of a byte column, and back. A tab is one
    /// byte drawn as one space, so only masked text differs.
    fn to_drawn(&self, line: usize, column: usize) -> usize {
        if !self.masked {
            return column;
        }
        self.buffer.line(line)[..column].chars().count() * "\u{2022}".len()
    }

    fn drawn_offset(&self, line: usize, offset: usize) -> usize {
        if !self.masked {
            return offset;
        }
        let text = self.buffer.line(line);
        let skipped = text.char_indices().nth(offset / "\u{2022}".len());
        skipped.map_or(text.len(), |(at, _)| at)
    }

    fn shape(&self, window: &Window, cx: &App) -> Vec<Paragraph> {
        let theme = Theme::of(window, cx);
        let family = if self.monospace { CODE_FONT } else { UI_FONT };
        let width = match (self.multiline, self.bounds) {
            (true, Some(bounds)) => Some(bounds.size.width.max(px(20.))),
            (true, None) => Some(px(320.)),
            (false, _) => None,
        };
        let marked = self.buffer.marked_utf16().map(|range| {
            let at = |units| self.buffer.utf16_to_position(units);
            at(range.start)..at(range.end)
        });
        let mut top = Pixels::ZERO;
        (0..self.buffer.line_count())
            .filter_map(|line| {
                let text = self.drawn(line);
                let run = |len: usize, underline: bool| TextRun {
                    len,
                    font: font(family),
                    color: theme.text,
                    background_color: None,
                    underline: underline.then_some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(theme.accent),
                        wavy: false,
                    }),
                    strikethrough: None,
                };
                let runs = match &marked {
                    Some(range) if range.start.line == line && range.end.line == line => {
                        let from = self.to_drawn(line, range.start.column);
                        let to = self.to_drawn(line, range.end.column);
                        vec![
                            run(from, false),
                            run(to - from, true),
                            run(text.len() - to, false),
                        ]
                    }
                    _ => vec![run(text.len(), false)],
                };
                let runs: Vec<TextRun> = runs.into_iter().filter(|run| run.len > 0).collect();
                let shaped = window
                    .text_system()
                    .shape_text(text.into(), TEXT_BODY, &runs, width, None)
                    .ok()?
                    .into_iter()
                    .next()?;
                let paragraph = Paragraph { line: shaped, top };
                top += paragraph.line.size(LINE).height;
                Some(paragraph)
            })
            .collect()
    }

    /// Where a position is, from the top left of the text.
    fn point_of(&self, at: Position, paragraphs: &[Paragraph]) -> Point<Pixels> {
        let Some(paragraph) = paragraphs.get(at.line) else {
            return Point::default();
        };
        let offset = self.to_drawn(at.line, at.column);
        let place = paragraph.line.position_for_index(offset, LINE);
        let place = place.unwrap_or_default();
        point(place.x, place.y + paragraph.top)
    }

    fn position_in(&self, at: Point<Pixels>, paragraphs: &[Paragraph]) -> Position {
        let line = paragraphs
            .iter()
            .rposition(|paragraph| paragraph.top <= at.y)
            .unwrap_or(0);
        let Some(paragraph) = paragraphs.get(line) else {
            return Position::new(0, 0);
        };
        let inside = point(
            at.x.max(Pixels::ZERO),
            (at.y - paragraph.top).max(Pixels::ZERO),
        );
        let (Ok(offset) | Err(offset)) = paragraph.line.closest_index_for_position(inside, LINE);
        self.buffer
            .clamp(Position::new(line, self.drawn_offset(line, offset)))
    }

    fn position_at(&self, at: Point<Pixels>, window: &Window, cx: &App) -> Option<Position> {
        let bounds = self.bounds?;
        let inside = at - bounds.origin + self.shift;
        Some(self.position_in(inside, &self.shape(window, cx)))
    }

    fn bounds_of(
        &self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &App,
    ) -> Option<Bounds<Pixels>> {
        let paragraphs = self.shape(window, cx);
        let at = |units| self.point_of(self.buffer.utf16_to_position(units), &paragraphs);
        let (from, to) = (at(range.start), at(range.end));
        let width = if from.y == to.y {
            to.x - from.x
        } else {
            px(1.)
        };
        Some(Bounds::new(
            bounds.origin + from - self.shift,
            size(width, LINE),
        ))
    }

    /// Scrolls so that the cursor is in the box.
    fn follow_cursor(&mut self, cursor: Point<Pixels>, text: Pixels) {
        let Some(bounds) = self.bounds else {
            return;
        };
        let room = bounds.size;
        if self.multiline {
            let least = cursor.y + LINE - room.height;
            self.shift.y = self.shift.y.min(cursor.y).max(least);
            self.shift.y = self.shift.y.min(text - room.height).max(Pixels::ZERO);
            self.shift.x = Pixels::ZERO;
        } else {
            let least = cursor.x + px(2.) - room.width;
            self.shift.x = self.shift.x.min(cursor.x).max(least).max(Pixels::ZERO);
            self.shift.y = Pixels::ZERO;
        }
    }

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
        self.selecting = event.click_count == 1;
        let extend = event.modifiers.shift;
        self.navigate(window, cx, |buffer| match event.click_count {
            1 if extend => {
                let anchor = buffer.selection().anchor;
                buffer.set_selection(anchor, position);
            }
            1 => buffer.set_cursor(position),
            2 => buffer.select_word(position),
            _ => buffer.select_all(),
        });
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        if let Some(head) = self.position_at(event.position, window, cx) {
            self.navigate(window, cx, |buffer| {
                let anchor = buffer.selection().anchor;
                buffer.set_selection(anchor, head);
            });
        }
    }
}

fn text_height(paragraphs: &[Paragraph]) -> Pixels {
    let last = paragraphs.last();
    last.map_or(LINE, |last| last.top + last.line.size(LINE).height)
}

impl_buffer_input!(TextField);

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.watching_blur {
            self.watching_blur = true;
            let focus = self.focus.clone();
            cx.on_blur(&focus, window, |this, _, cx| {
                this.selecting = false;
                cx.emit(TextFieldEvent::Blurred);
                cx.notify();
            })
            .detach();
        }
        let theme = Theme::of(window, cx);
        let focused = self.focus.is_focused(window);
        let paragraphs = self.shape(window, cx);
        let height = text_height(&paragraphs);
        let selection = self.buffer.selection();
        let cursor = self.point_of(selection.head, &paragraphs);
        self.follow_cursor(cursor, height);
        let rows = (f32::from(height) / f32::from(LINE)).round() as usize;
        let rows = rows.clamp(self.rows.0, self.rows.1);

        // The selection as one box for each drawn row it crosses.
        let mut marks: Vec<Bounds<Pixels>> = Vec::new();
        if focused && !selection.is_empty() {
            let from = self.point_of(selection.start(), &paragraphs);
            let to = self.point_of(selection.end(), &paragraphs);
            let edge = self.bounds.map_or(px(320.), |bounds| bounds.size.width) + self.shift.x;
            let mut y = from.y;
            while y <= to.y {
                let left = if y == from.y { from.x } else { Pixels::ZERO };
                let right = if y == to.y { to.x } else { edge };
                marks.push(Bounds::new(point(left, y), size(right - left, LINE)));
                y += LINE;
            }
        }

        let (view, focus, shift) = (cx.entity(), self.focus.clone(), self.shift);
        let (ink, mark) = (theme.accent, theme.selection);
        let id = self.id.clone();
        let value = if self.masked {
            String::new()
        } else {
            self.buffer.text()
        };
        div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .key_context("TextField")
            .track_focus(&self.focus)
            .role(match (self.masked, self.multiline) {
                (true, _) => Role::PasswordInput,
                (_, true) => Role::MultilineTextInput,
                _ => Role::TextInput,
            })
            .aria_label(self.label.clone())
            .aria_placeholder(self.placeholder.clone())
            .aria_value(value)
            .w_full()
            .min_w_0()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .bg(theme.bg)
            .text_size(TEXT_BODY)
            .line_height(LINE)
            .cursor(CursorStyle::IBeam)
            .when(self.read_only, |this| this.opacity(0.7))
            .on_action(cx.listener(Self::run))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(LINE * rows)
                    .overflow_hidden()
                    .when(self.is_empty(), |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .truncate()
                                .text_color(theme.muted)
                                .child(self.placeholder.clone()),
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, (), window, cx| {
                                view.update(cx, |this, cx| {
                                    let old = this.bounds.replace(bounds);
                                    // Wrapping follows the width, one frame late.
                                    if old.map(|old| old.size) != Some(bounds.size) {
                                        cx.notify();
                                    }
                                });
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(bounds, view),
                                    cx,
                                );
                                let origin = bounds.origin - shift;
                                for mark_at in marks {
                                    let at = Bounds::new(origin + mark_at.origin, mark_at.size);
                                    window.paint_quad(fill(at, mark));
                                }
                                for paragraph in &paragraphs {
                                    let at = point(origin.x, origin.y + paragraph.top);
                                    // Fails only when a glyph cannot be drawn.
                                    let _ = paragraph.line.paint(
                                        at,
                                        LINE,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                                if focused {
                                    let at = Bounds::new(
                                        origin + cursor + point(px(0.), px(1.)),
                                        size(px(1.5), LINE - px(2.)),
                                    );
                                    window.paint_quad(fill(at, ink));
                                }
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    ),
            )
    }
}
