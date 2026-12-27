// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small pieces every pane uses.

use gpui::{div, prelude::*, px, Div, Role, SharedString, Stateful};

use super::theme::Palette;

/// A text button. The caller adds `on_click`, which Enter and Space also run
/// while it has focus.
pub fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    palette: &Palette,
) -> Stateful<Div> {
    let label = label.into();
    let hover = palette.hover;
    let accent = palette.accent;
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(true)
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(4.))
        .border_1()
        .border_color(palette.border)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .focus(move |style| style.border_color(accent))
        .child(label)
}

/// A strip across a pane that says something about it. One that carries a
/// message sets it as the label too: drawn text alone is not in the
/// accessibility tree.
pub fn banner(id: &'static str, colour: gpui::Hsla, palette: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .py(px(5.))
        .border_b_1()
        .border_color(palette.border)
        .bg(palette.surface)
        .text_color(colour)
}

/// A message in the middle of an otherwise empty pane.
pub fn placeholder(message: impl Into<SharedString>, palette: &Palette) -> Stateful<Div> {
    let message = message.into();
    div()
        .id("placeholder")
        .role(Role::Status)
        // Drawn text alone is not in the accessibility tree.
        .aria_label(message.clone())
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.))
        .text_color(palette.muted)
        .child(message)
}
