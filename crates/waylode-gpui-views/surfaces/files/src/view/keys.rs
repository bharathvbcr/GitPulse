// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The keys of the read-only viewers, and what they ask of their pane.

use gpui::App;

use crate::model::markdown::LinkAction;
use waylode_gpui_views::kit::SurfaceEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum ViewKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    /// The first and last of everything, where Home and End keep to a row.
    First,
    Last,
    Enter,
    Copy,
    Find,
    ZoomIn,
    ZoomOut,
    Fit,
    Actual,
    Bounds,
}

pub(super) fn bind_keys(cx: &mut App) {
    let keys: [(&str, ViewKey); 21] = [
        ("up", ViewKey::Up),
        ("down", ViewKey::Down),
        ("left", ViewKey::Left),
        ("right", ViewKey::Right),
        ("pageup", ViewKey::PageUp),
        ("pagedown", ViewKey::PageDown),
        ("home", ViewKey::Home),
        ("end", ViewKey::End),
        ("secondary-home", ViewKey::First),
        ("secondary-end", ViewKey::Last),
        ("enter", ViewKey::Enter),
        ("space", ViewKey::Enter),
        ("secondary-c", ViewKey::Copy),
        ("secondary-f", ViewKey::Find),
        ("+", ViewKey::ZoomIn),
        ("=", ViewKey::ZoomIn),
        ("-", ViewKey::ZoomOut),
        ("0", ViewKey::Fit),
        ("1", ViewKey::Actual),
        ("b", ViewKey::Bounds),
        ("shift-=", ViewKey::ZoomIn),
    ];
    let keys = keys.map(|(key, it)| (key, Box::new(it) as Box<dyn gpui::Action>));
    waylode_gpui_views::kit::bind(cx, "FilesView", keys.into());
}

#[derive(Clone, Debug, PartialEq)]
pub enum ViewerEvent {
    /// Show this place in the source.
    GoTo {
        line: usize,
        column: Option<usize>,
    },
    ShowSource,
    Follow(LinkAction),
    /// Another file of the same root, such as a page that links here.
    Open {
        path: String,
        line: Option<usize>,
    },
    OpenOutside,
    Surface(SurfaceEvent),
}
