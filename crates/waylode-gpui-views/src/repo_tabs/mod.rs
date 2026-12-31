// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The open repositories as a strip of tabs across the top of the window.
//!
//! [`model`] decides what is on the strip, [`RepoTabsView`] draws it and says
//! what was chosen ([`RepoTabsEvent`]). The open repositories belong to the
//! host, which answers an event by changing them and calling
//! [`RepoTabsView::set_state`].

pub mod arrange;
pub mod color;
pub mod logo;
mod menu;
pub mod model;
#[cfg(test)]
mod tests;
pub mod view;
#[cfg(feature = "waylode-backend")]
pub mod waylode;

use std::rc::Rc;

use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate};

pub use arrange::RepoTabsEvent;
pub use model::{RepoTab, StripState};
pub use view::RepoTabsView;
use view::{MenuCommand, StopCommand, StripCommand};

/// Installs the strip's keys. Call once per application.
pub fn bind_keys(cx: &mut App) {
    let mut keys = Vec::new();
    // Every key and context here is a literal, so a parse error is a typo that
    // the first test to bind the keys finds.
    let mut bind = |key: &str, action: Box<dyn Action>, context: &str| {
        let context = KeyBindingContextPredicate::parse(context).expect("strip key context");
        let key = KeyBinding::load(key, action, Some(Rc::new(context)), false, None, cx);
        keys.push(key.expect("strip key"));
    };
    for (key, command) in [
        ("left", StripCommand::Previous),
        ("right", StripCommand::Next),
        ("home", StripCommand::First),
        ("end", StripCommand::Last),
        ("enter", StripCommand::Choose),
        ("space", StripCommand::Choose),
        ("delete", StripCommand::Close),
        ("+", StripCommand::Unfold),
        ("=", StripCommand::Unfold),
        ("-", StripCommand::Fold),
        ("ctrl-shift-left", StripCommand::MoveLeft),
        ("ctrl-shift-right", StripCommand::MoveRight),
        ("p", StripCommand::Pin),
        ("shift-f10", StripCommand::Menu),
    ] {
        bind(key, Box::new(command), "RepoTabs");
    }
    for (key, command) in [
        ("tab", StopCommand::Next),
        ("shift-tab", StopCommand::Previous),
    ] {
        bind(key, Box::new(command), "RepoStrip");
    }
    for (key, command) in [
        ("up", MenuCommand::Previous),
        ("down", MenuCommand::Next),
        ("home", MenuCommand::First),
        ("end", MenuCommand::Last),
        ("enter", MenuCommand::Choose),
        ("space", MenuCommand::Choose),
        ("escape", MenuCommand::Dismiss),
        ("tab", MenuCommand::Dismiss),
        ("right", MenuCommand::Into),
        ("left", MenuCommand::Back),
    ] {
        bind(key, Box::new(command), "RepoTabsMenu");
    }
    // The box for a group's name keeps every other key.
    for (key, command) in [
        ("enter", MenuCommand::Choose),
        ("escape", MenuCommand::Dismiss),
    ] {
        bind(key, Box::new(command), "RepoTabsName");
    }
    cx.bind_keys(keys);
}
