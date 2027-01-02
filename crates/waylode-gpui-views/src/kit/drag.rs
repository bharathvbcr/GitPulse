// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Controls that are dragged, each with a way to do the same from the keyboard,
//! and the rule that keeps the keyboard when a focused control goes away.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, prelude::*, px, relative, App, Bounds, Context, CursorStyle, Div, DragMoveEvent,
    Empty, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Role, SharedString, Stateful, Window,
};

use super::theme::Theme;
use super::widgets::control;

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

/// What is dragged while a [`splitter`] moves.
#[derive(Clone)]
struct Split(SharedString);

/// How far the arrow keys move a [`splitter`].
const STEP: f32 = 16.;

/// The bar between two panes, which a person drags or moves with the arrow
/// keys. `vertical` is a bar between panes side by side. `size` is the size of
/// the pane before the bar now; `set` gets the size asked for, and the view
/// keeps it within its bounds. Put it inside the element that holds both panes
/// and give that element [`on_split`] with the same id.
pub fn splitter(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    vertical: bool,
    size: f32,
    theme: &Theme,
    set: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let over = theme.accent;
    let bar = control(id.clone(), label.into(), theme)
        .role(Role::Splitter)
        .aria_numeric_value(size.into())
        .hover(move |style| style.bg(over))
        .on_drag(Split(id), |_, _, _, cx| cx.new(|_| Empty))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let by = match (event.keystroke.key.as_str(), vertical) {
                ("left", true) | ("up", false) => -STEP,
                ("right", true) | ("down", false) => STEP,
                _ => return,
            };
            cx.stop_propagation();
            set(size + by, window, cx);
        });
    if vertical {
        bar.w(px(5.)).h_full().cursor(CursorStyle::ResizeLeftRight)
    } else {
        bar.h(px(5.)).w_full().cursor(CursorStyle::ResizeUpDown)
    }
}

/// Follows the drag of the [`splitter`] `id` over the element that holds the
/// two panes. `set` gets the distance from its start to the pointer.
pub fn on_split(
    holder: Stateful<Div>,
    id: impl Into<SharedString>,
    vertical: bool,
    set: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    holder.on_drag_move(move |event: &DragMoveEvent<Split>, window, cx| {
        if event.drag(cx).0 != id {
            return;
        }
        let (at, from) = (event.event.position, event.bounds.origin);
        let to = if vertical {
            at.x - from.x
        } else {
            at.y - from.y
        };
        set(f32::from(to), window, cx);
    })
}
