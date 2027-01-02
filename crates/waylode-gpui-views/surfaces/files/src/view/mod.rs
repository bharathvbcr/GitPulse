// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files surface, drawn.

pub mod actions;
pub mod asset;
pub mod blame;
pub mod editor;
pub mod files;
pub mod find;
pub mod hex;
pub mod json;
pub mod keys;
pub mod note;
pub mod pane;
pub mod picture;
pub mod pulse;
pub mod search;
pub mod structured;
pub mod table;
pub mod tree;
pub mod version;

pub use files::FilesView;
use gpui::{div, prelude::*, px, Context, Div, Role, SharedString, Stateful, Window};
use waylode_gpui_views::kit::{Icon, Theme};

use crate::model::formats::{binary_format, text_format, BinaryFormat, TextFormat};

/// Installs the keys of this surface. Call once per application, after
/// `kit::bind_keys` and `explorer::bind_keys`.
pub fn bind_keys(cx: &mut gpui::App) {
    editor::bind_keys(cx);
    files::bind_keys(cx);
    find::bind_keys(cx);
    keys::bind_keys(cx);
    table::bind_keys(cx);
    tree::bind_keys(cx);
}

/// Runs blocking work on a background thread and hands its answer to the view,
/// if there still is one.
pub(crate) fn ask<V: 'static, T: Send + 'static>(
    cx: &mut Context<V>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Context<V>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let answer = cx.background_spawn(async move { work() }).await;
        let _ = this.update(cx, |this, cx| done(this, answer, cx));
    })
    .detach();
}

pub(crate) fn ask_in<V: 'static, T: Send + 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) {
    cx.spawn_in(window, async move |this, cx| {
        let answer = cx.background_spawn(async move { work() }).await;
        let _ = this.update_in(cx, |this, window, cx| done(this, answer, window, cx));
    })
    .detach();
}

/// A row that is pressed like a button: a Tab stop with a ring.
pub(crate) fn pressable(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let id = id.into();
    let (accent, hover) = (theme.accent, theme.hover);
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::Button)
        .aria_label(label.into())
        .focusable()
        .tab_stop(true)
        .flex()
        .items_center()
        .gap(px(7.))
        .min_w_0()
        .min_h(theme.row_height())
        .px(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .focus_visible(move |style| style.border_color(accent))
}

pub(crate) fn file_icon(path: &str) -> Icon {
    match (text_format(path), binary_format(path)) {
        (Some(TextFormat::Table), _) => Icon::Grid3x3,
        (Some(TextFormat::Json), _) => Icon::ListTree,
        (Some(TextFormat::Notebook), _) => Icon::BookOpen,
        (Some(TextFormat::Markdown), _) => Icon::FileText,
        (Some(TextFormat::Html), _) => Icon::Globe,
        (Some(TextFormat::Svg), _) => Icon::Image,
        (_, Some(BinaryFormat::Archive)) => Icon::Archive,
        (_, Some(BinaryFormat::Audio)) => Icon::Music,
        (_, Some(BinaryFormat::Video)) => Icon::Film,
        (_, Some(BinaryFormat::Font)) => Icon::Type,
        _ => Icon::FileCode,
    }
}
