// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Drives a view through its real mouse and keyboard paths in a headless
//! window.
//!
//! The headless text system measures text but does not shape it, so these tests
//! say what is drawn and what input does, never how text looks.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    point, px, size, App, Context, Entity, EventEmitter, Focusable, KeyUpEvent, Keystroke,
    Modifiers, MouseButton, Render, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext,
    Window,
};

pub struct Ui<'a, V, E> {
    pub view: Entity<V>,
    events: Rc<RefCell<Vec<E>>>,
    pub cx: &'a mut VisualTestContext,
}

/// Opens a view in a window of 1000 by 700 and records its events.
pub fn open<'a, V, E>(
    keys: impl FnOnce(&mut App),
    cx: &'a mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
) -> Ui<'a, V, E>
where
    V: Render + Focusable + EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    cx.update(super::bind_keys);
    cx.update(keys);
    let (view, cx) = cx.add_window_view(build);
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|window, cx| {
        cx.subscribe(&view, move |_, event: &E, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        let focus = view.focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.run_until_parked();
    Ui { view, events, cx }
}

impl<V: 'static, E: Clone + 'static> Ui<'_, V, E> {
    /// Lets background work and the next frames finish.
    pub fn settle(&mut self) {
        self.cx.run_until_parked();
    }

    /// Presses and releases each key: a focused button acts on the release.
    pub fn keys(&mut self, keys: &str) {
        let os = self.cx.update(|_, cx| cx.platform_info().os);
        for key in keys.split_whitespace() {
            self.cx.simulate_keystrokes(key);
            let keystroke = Keystroke::parse_with_os(key, os)
                .unwrap_or_else(|_| panic!("no key is called {key}"));
            self.cx.simulate_event(KeyUpEvent { keystroke });
            self.settle();
        }
    }

    /// Types into the focused field.
    pub fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.settle();
    }

    /// Whether an element with this `debug_selector` was drawn.
    pub fn has(&mut self, selector: &str) -> bool {
        self.cx.debug_bounds(leak(selector)).is_some()
    }

    /// Clicks the middle of an element, which must be drawn.
    pub fn click(&mut self, selector: &str) {
        let bounds = self.cx.debug_bounds(leak(selector));
        let at = bounds.unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_click(at.center(), Modifiers::default());
        self.settle();
    }

    pub fn right_click(&mut self, selector: &str) {
        let bounds = self.cx.debug_bounds(leak(selector));
        let at = bounds.unwrap_or_else(|| panic!("{selector} is not drawn"));
        let at = at.center();
        self.cx
            .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        self.cx
            .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        self.settle();
    }

    pub fn scroll(&mut self, selector: &str, y: f32) {
        let bounds = self.cx.debug_bounds(leak(selector));
        let at = bounds.unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_event(ScrollEvent {
            position: at.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        });
        self.settle();
    }

    /// Drags an element by its middle, in a few moves as a hand does.
    pub fn drag(&mut self, selector: &str, x: f32, y: f32) {
        let bounds = self.cx.debug_bounds(leak(selector));
        let from = bounds.unwrap_or_else(|| panic!("{selector} is not drawn"));
        let (from, by) = (from.center(), point(px(x), px(y)));
        let none = Modifiers::default();
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        for step in [0.3, 0.7, 1.] {
            let at = from + by * step;
            self.cx.simulate_mouse_move(at, MouseButton::Left, none);
            self.settle();
        }
        self.cx
            .simulate_mouse_up(from + by, MouseButton::Left, none);
        self.settle();
    }

    pub fn update<R>(&mut self, f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R) -> R {
        let view = self.view.clone();
        let out = self
            .cx
            .update(|window, cx| view.update(cx, |view, cx| f(view, window, cx)));
        self.settle();
        out
    }

    pub fn read<R>(&mut self, f: impl FnOnce(&V, &App) -> R) -> R {
        self.view.read_with(self.cx, f)
    }

    pub fn events(&self) -> Vec<E> {
        self.events.borrow().clone()
    }

    pub fn last_event(&self) -> Option<E> {
        self.events.borrow().last().cloned()
    }
}

/// `debug_bounds` wants a name that lives as long as the process.
fn leak(name: &str) -> &'static str {
    Box::leak(name.to_string().into_boxed_str())
}
