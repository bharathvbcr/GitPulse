// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parts every view of this crate draws with.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    canvas, div, prelude::*, px, relative, Bounds, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, HighlightStyle, KeyDownEvent, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Role, SharedString, StyledText, UnderlineStyle, Window,
};
use waylode_gpui_views::explorer::text::DrawnLine;
use waylode_gpui_views::explorer::theme::TokenKind;
use waylode_gpui_views::kit::{Dialog, DialogAnswer, DialogSpec, Theme};

use crate::model::Question;

/// What is marked on a line of code, in bytes of the line.
#[derive(Default)]
pub struct Marks<'a> {
    pub colours: &'a [(Range<usize>, TokenKind)],
    /// The words that changed, when the line has a counterpart.
    pub words: Vec<Range<usize>>,
    pub added: bool,
    /// Where the search matched, and whether it is the current match.
    pub matches: Vec<(Range<usize>, bool)>,
    pub link: bool,
}

/// A line of code as it is drawn.
pub fn code_text(body: &str, marks: &Marks, theme: &Theme) -> (StyledText, DrawnLine) {
    let body = body.strip_suffix('\r').unwrap_or(body);
    let line = DrawnLine::new(body);
    let drawn = |range: &Range<usize>| {
        let range = line.to_drawn(range.start)..line.to_drawn(range.end);
        let fits = range.start < range.end
            && line.text.is_char_boundary(range.start)
            && line.text.is_char_boundary(range.end);
        fits.then_some(range)
    };
    let (ground, ink) = if marks.added {
        (theme.added_word, theme.ok)
    } else {
        (theme.removed_word, theme.danger)
    };
    let colours = marks.colours.iter().filter_map(|(range, kind)| {
        let style = HighlightStyle {
            color: Some(theme.token(*kind)),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let words = marks.words.iter().filter_map(|range| {
        let style = HighlightStyle {
            background_color: Some(ground),
            font_weight: Some(FontWeight::SEMIBOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(ink),
                wavy: false,
            }),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let matches = marks.matches.iter().filter_map(|(range, current)| {
        let style = HighlightStyle {
            background_color: Some(theme.warn.opacity(if *current { 1. } else { 0.3 })),
            color: current.then_some(theme.bg),
            ..HighlightStyle::default()
        };
        Some((drawn(range)?, style))
    });
    let all: Vec<_> = colours.chain(words).chain(matches).collect();
    // Later styles win where they overlap.
    let text = StyledText::new(SharedString::from(line.text.clone()))
        .with_highlights(gpui::combine_highlights(all, []));
    (text, line)
}

/// Draws a changed list again without losing the place in it: only the rows
/// that differ are measured anew.
pub fn resplice<T: PartialEq>(state: &ListState, old: &[T], new: &[T]) {
    if state.item_count() != old.len() {
        state.reset(new.len());
        return;
    }
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let rest = old.len().min(new.len()) - head;
    let tail = old.iter().rev().zip(new.iter().rev());
    let tail = tail.take(rest).take_while(|(a, b)| a == b).count();
    if old.len() != new.len() || head < new.len() {
        state.splice(head..old.len() - tail, new.len() - tail - head);
    }
}

/// Asks the question; the answer comes to `then` when it is yes. The caller
/// keeps the dialog and draws it last.
pub fn ask<V: 'static>(
    question: Question,
    window: &mut Window,
    cx: &mut Context<V>,
    close: fn(&mut V),
    then: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Entity<Dialog> {
    let mut spec = DialogSpec::confirm(question.title, question.message, question.confirm);
    if question.destructive {
        spec = spec.destructive();
    }
    let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
    let then = Cell::new(Some(then));
    cx.subscribe_in(&dialog, window, move |this, _, answer, window, cx| {
        close(this);
        if let (DialogAnswer::Confirmed(_), Some(then)) = (answer, then.take()) {
            then(this, window, cx);
        }
        cx.notify();
    })
    .detach();
    dialog
}

/// Moves the focus to what stands around an element that is gone, such as a
/// pressed button that is no longer drawn. Without this the keys of the view
/// would be dead until the next click.
pub fn keep_focus<V: Focusable>(window: &mut Window, cx: &mut Context<V>) {
    cx.on_focus_lost(window, |view, window, cx| {
        let near = window.focus_lost_restore_target(cx);
        let own = view.focus_handle(cx);
        if let Some(near) = near.filter(|near| own.contains(near, window)) {
            window.focus(&near, cx);
        }
    })
    .detach();
}

/// A value from 0 to 100 that is dragged or set with the arrow keys.
pub struct Slider {
    id: &'static str,
    label: &'static str,
    value: f32,
    focus: FocusHandle,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl EventEmitter<f32> for Slider {}

impl Slider {
    pub fn new(id: &'static str, label: &'static str, value: f32, cx: &mut Context<Self>) -> Self {
        Self {
            id,
            label,
            value,
            focus: cx.focus_handle(),
            bounds: Rc::default(),
        }
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    fn set(&mut self, value: f32, cx: &mut Context<Self>) {
        let value = value.round().clamp(0., 100.);
        if value != self.value {
            self.value = value;
            cx.emit(value);
            cx.notify();
        }
    }

    fn follow(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let bounds = self.bounds.get();
        if bounds.size.width > px(0.) {
            self.set((x - bounds.origin.x) / bounds.size.width * 100., cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let value = match event.keystroke.key.as_str() {
            "left" | "down" => self.value - 1.,
            "right" | "up" => self.value + 1.,
            "pagedown" => self.value - 10.,
            "pageup" => self.value + 10.,
            "home" => 0.,
            "end" => 100.,
            _ => return,
        };
        cx.stop_propagation();
        self.set(value, cx);
    }
}

impl Focusable for Slider {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Slider {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let id = self.id;
        let bounds = self.bounds.clone();
        let accent = theme.accent;
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .track_focus(&self.focus)
            .tab_stop(true)
            .role(Role::Slider)
            .aria_label(self.label)
            .aria_numeric_value(self.value.into())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .relative()
            .w_full()
            .h(px(20.))
            .flex()
            .items_center()
            .rounded_full()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(accent))
            .cursor_pointer()
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.follow(event.position.x, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.follow(event.position.x, cx);
                }
            }))
            .child(
                canvas(move |at, _, _| bounds.set(at), |_, _, _, _| ())
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(theme.border)
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(accent)
                            .w(relative(self.value / 100.)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(self.value / 100.))
                    .ml(px(-6.))
                    .size(px(12.))
                    .rounded_full()
                    .bg(accent),
            )
    }
}
