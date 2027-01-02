// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What every native view is built from.
//!
//! - [`theme`]: colours, type sizes and spacing, from the tokens in `src/app.css`.
//! - [`widgets`]: buttons, chips, switches, tabs, cards, notices, progress.
//! - [`text_field`]: one-line and wrapping text input with platform input methods.
//! - [`menu`], [`dialog`], [`toast`]: what floats over a view.
//! - [`drag`]: sliders and the bars between panes.
//! - [`chart`], [`markdown`], [`icon`]: drawing.
//! - [`load`]: a read that can be pending, failed, or old but still shown.
//! - [`event`]: what a view asks of the window that holds it.
//! - [`prefs`]: small settings kept between runs.
//! - [`format`]: dates, counts and sizes, ported from `src/lib/format.ts`.
//! - [`testing`]: driving a view through its real input in a headless window.

pub mod chart;
pub mod dialog;
pub mod drag;
pub mod event;
pub mod format;
pub mod icon;
mod icon_data;
pub mod load;
pub mod markdown;
pub mod menu;
pub mod prefs;
pub mod testing;
pub mod text_field;
pub mod theme;
pub mod toast;
pub mod widgets;

pub use dialog::{Dialog, DialogAnswer, DialogSpec};
pub use event::{Destination, SurfaceEvent, ToastKind, ToastRequest};
pub use icon::{icon, Icon};
pub use load::Load;
pub use menu::{Menu, MenuEntry, OpenMenu};
pub use prefs::{FilePrefs, MemoryPrefs, Prefs};
pub use text_field::{TextField, TextFieldEvent};
pub use theme::Theme;
pub use toast::ToastStack;

use std::rc::Rc;

use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate};

/// Installs the keys of the shared widgets. Call once per application, before
/// any view binds its own.
pub fn bind_keys(cx: &mut App) {
    text_field::bind_keys(cx);
    menu::bind_keys(cx);
    dialog::bind_keys(cx);
    widgets::bind_keys(cx);
}

/// Binds `(key, action)` pairs in one key context.
///
/// Keys and contexts are literals, so a parse error is a typo that the first
/// test to bind them finds.
pub fn bind(cx: &mut App, context: &str, keys: Vec<(&str, Box<dyn Action>)>) {
    let context = Rc::new(KeyBindingContextPredicate::parse(context).expect("key context"));
    let keys = keys
        .into_iter()
        .map(|(key, action)| {
            KeyBinding::load(key, action, Some(context.clone()), false, None, cx).expect("key")
        })
        .collect::<Vec<_>>();
    cx.bind_keys(keys);
}
