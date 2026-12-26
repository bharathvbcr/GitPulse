// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless core of Waylode's file explorer and editor.
//!
//! One implementation, two hosts: the shipping Tauri app reaches the previews
//! and the extension reader through IPC commands, and the isolated GPUI
//! explorer (`crates/waylode-gpui-views`) links the crate directly. It carries
//! no GUI, Tauri, Git or filesystem-write dependency: callers hand it bytes,
//! paths and text, and it hands back bounded data.

pub mod buffer;
pub mod formats;
pub mod groups;
pub mod guards;
pub mod margin;
pub mod split_diff;
pub mod tree;
pub mod vscode;
