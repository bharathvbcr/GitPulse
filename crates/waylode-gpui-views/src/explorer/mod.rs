// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The file explorer as a native GPUI view.
//!
//! The tree, tabs, text buffer, diff rows and previews come from the headless
//! `waylode-explorer` crate. This module draws them, runs the host's blocking
//! work on background tasks, and turns input into calls on that model.

mod agent;
pub mod backend;
pub mod bench;
mod code_line;
pub mod diff_pane;
pub mod document;
pub mod editor;
pub(crate) mod filter_input;
pub mod guards;
pub mod history;
pub(crate) mod input;
pub mod margin;
mod margin_view;
pub mod preview_pane;
pub mod settings;
pub mod text;
pub mod theme;
mod ui;
pub mod view;
#[cfg(feature = "waylode-backend")]
mod waylode;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate};
use waylode_explorer::buffer::{Direction, Motion};

pub use backend::{ExplorerBackend, InMemoryExplorerBackend};
use diff_pane::DiffCommand;
use editor::EditorCommand;
use history::HistoryCommand;
use margin_view::MarginCommand;
pub use margin_view::{Card, EditorEvent};
pub use view::ExplorerView;
use view::{ExplorerCommand, TreeCommand};
#[cfg(feature = "waylode-backend")]
pub use waylode::WaylodeExplorerBackend;

/// Word motions are on Option on macOS and on Control elsewhere.
#[cfg(target_os = "macos")]
const WORD: &str = "alt";
#[cfg(not(target_os = "macos"))]
const WORD: &str = "ctrl";

/// Installs the explorer's keys. Call once per application.
pub fn bind_keys(cx: &mut App) {
    let mut keys = Vec::new();
    // Every key and context here is a literal, so a parse error is a typo that
    // the first test to bind the keys finds.
    let mut bind = |key: &str, action: Box<dyn Action>, context: &str| {
        let context = KeyBindingContextPredicate::parse(context).expect("explorer key context");
        let key = KeyBinding::load(key, action, Some(Rc::new(context)), false, None, cx);
        keys.push(key.expect("explorer key"));
    };
    for (key, command) in [
        ("secondary-s", ExplorerCommand::Save),
        ("secondary-w", ExplorerCommand::CloseTab),
        ("secondary-shift-t", ExplorerCommand::ReopenTab),
        ("ctrl-tab", ExplorerCommand::NextTab),
        ("ctrl-shift-tab", ExplorerCommand::PreviousTab),
        ("ctrl-pagedown", ExplorerCommand::NextTab),
        ("ctrl-pageup", ExplorerCommand::PreviousTab),
        ("f6", ExplorerCommand::NextGroup),
        ("shift-f6", ExplorerCommand::MoveTabToNextGroup),
        ("secondary-\\", ExplorerCommand::SplitRight),
        ("secondary-shift-e", ExplorerCommand::FocusTree),
        ("secondary-shift-f", ExplorerCommand::FocusFilter),
        ("f5", ExplorerCommand::Refresh),
        ("secondary-shift-d", ExplorerCommand::OpenChanges),
        ("secondary-shift-v", ExplorerCommand::ToggleTextView),
        ("secondary-shift-a", ExplorerCommand::SendToAgent),
        ("escape", ExplorerCommand::Dismiss),
        // The editor and the filter use Tab themselves where they need it.
        ("tab", ExplorerCommand::NextStop),
        ("shift-tab", ExplorerCommand::PreviousStop),
        ("alt-f5", ExplorerCommand::NextChange),
        ("alt-shift-f5", ExplorerCommand::PreviousChange),
        ("alt-shift-m", ExplorerCommand::MarginOptions),
        ("alt-shift-b", ExplorerCommand::FocusMargin),
        ("alt-shift-h", ExplorerCommand::ToggleHistory),
        ("alt-shift-[", ExplorerCommand::OlderVersion),
        ("alt-shift-]", ExplorerCommand::NewerVersion),
        // Some systems report the character that Shift makes instead.
        ("alt-{", ExplorerCommand::OlderVersion),
        ("alt-}", ExplorerCommand::NewerVersion),
    ] {
        bind(key, Box::new(command), "Explorer");
    }
    for key in ["down", "enter"] {
        let command = ExplorerCommand::FocusTree;
        bind(key, Box::new(command), "ExplorerFilter");
    }
    for (key, command) in [
        ("up", TreeCommand::Up),
        ("down", TreeCommand::Down),
        ("pageup", TreeCommand::PageUp),
        ("pagedown", TreeCommand::PageDown),
        ("home", TreeCommand::Home),
        ("end", TreeCommand::End),
        ("left", TreeCommand::Left),
        ("right", TreeCommand::Right),
        ("enter", TreeCommand::Open),
        ("space", TreeCommand::Peek),
    ] {
        bind(key, Box::new(command), "ExplorerTree");
    }
    for (key, command) in [
        ("up", MarginCommand::Previous),
        ("down", MarginCommand::Next),
        ("home", MarginCommand::First),
        ("end", MarginCommand::Last),
        ("enter", MarginCommand::Open),
        ("space", MarginCommand::Open),
        ("escape", MarginCommand::Close),
    ] {
        bind(key, Box::new(command), "ExplorerMargin");
    }
    bind("escape", Box::new(MarginCommand::Close), "ExplorerCard");
    for (key, command) in [
        ("up", HistoryCommand::Up),
        ("down", HistoryCommand::Down),
        ("pageup", HistoryCommand::PageUp),
        ("pagedown", HistoryCommand::PageDown),
        ("home", HistoryCommand::Home),
        ("end", HistoryCommand::End),
        ("enter", HistoryCommand::Open),
        ("space", HistoryCommand::Open),
        ("escape", HistoryCommand::Close),
    ] {
        bind(key, Box::new(command), "ExplorerHistory");
    }
    for (key, command) in [
        ("f7", DiffCommand::NextChange),
        ("shift-f7", DiffCommand::PreviousChange),
        ("down", DiffCommand::NextChange),
        ("up", DiffCommand::PreviousChange),
    ] {
        bind(key, Box::new(command), "ExplorerDiff");
    }

    let word = |key: &str| format!("{WORD}-{key}");
    let mut motions = vec![
        ("left".to_string(), Motion::Left),
        ("right".to_string(), Motion::Right),
        ("up".to_string(), Motion::Up),
        ("down".to_string(), Motion::Down),
        ("home".to_string(), Motion::LineStart),
        ("end".to_string(), Motion::LineEnd),
        ("secondary-home".to_string(), Motion::DocumentStart),
        ("secondary-end".to_string(), Motion::DocumentEnd),
        (word("left"), Motion::WordLeft),
        (word("right"), Motion::WordRight),
    ];
    if cfg!(target_os = "macos") {
        motions.extend([
            ("cmd-left".to_string(), Motion::LineStart),
            ("cmd-right".to_string(), Motion::LineEnd),
            ("cmd-up".to_string(), Motion::DocumentStart),
            ("cmd-down".to_string(), Motion::DocumentEnd),
        ]);
    }
    let shared = [
        ("backspace".to_string(), EditorCommand::Delete(Motion::Left)),
        ("delete".to_string(), EditorCommand::Delete(Motion::Right)),
        (word("backspace"), EditorCommand::Delete(Motion::WordLeft)),
        (word("delete"), EditorCommand::Delete(Motion::WordRight)),
        ("secondary-z".to_string(), EditorCommand::Undo),
        ("secondary-shift-z".to_string(), EditorCommand::Redo),
        ("secondary-y".to_string(), EditorCommand::Redo),
        ("secondary-a".to_string(), EditorCommand::SelectAll),
        ("secondary-c".to_string(), EditorCommand::Copy),
        ("secondary-x".to_string(), EditorCommand::Cut),
        ("secondary-v".to_string(), EditorCommand::Paste),
    ];
    for context in ["ExplorerEditor", "ExplorerFilter"] {
        for (key, motion) in &motions {
            // Up and down leave the one-line filter for the tree instead.
            if context == "ExplorerFilter" && matches!(motion, Motion::Up | Motion::Down) {
                continue;
            }
            bind(key, Box::new(EditorCommand::Move(*motion)), context);
            let extend = format!("shift-{key}");
            bind(&extend, Box::new(EditorCommand::Select(*motion)), context);
        }
        for (key, command) in &shared {
            bind(key, Box::new(*command), context);
        }
    }
    for (key, command) in [
        ("enter", EditorCommand::Newline),
        ("tab", EditorCommand::Tab),
        ("shift-tab", EditorCommand::Outdent),
        ("pageup", EditorCommand::PageUp { extend: false }),
        ("pagedown", EditorCommand::PageDown { extend: false }),
        ("shift-pageup", EditorCommand::PageUp { extend: true }),
        ("shift-pagedown", EditorCommand::PageDown { extend: true }),
        ("secondary-/", EditorCommand::ToggleComment),
        ("alt-up", EditorCommand::MoveLines(Direction::Up)),
        ("alt-down", EditorCommand::MoveLines(Direction::Down)),
        ("shift-alt-up", EditorCommand::DuplicateLines(Direction::Up)),
        (
            "shift-alt-down",
            EditorCommand::DuplicateLines(Direction::Down),
        ),
    ] {
        bind(key, Box::new(command), "ExplorerEditor");
    }
    cx.bind_keys(keys);
}
