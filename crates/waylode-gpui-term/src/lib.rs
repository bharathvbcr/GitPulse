// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stage 1 standalone GPUI terminal pane prototype (`crates/waylode-gpui-term`).
//!
//! Strictly isolated outside `src-tauri/` so the shipping Tauri build,
//! `src-tauri/Cargo.toml`, and `src-tauri/Cargo.lock` remain untouched.

pub mod bench;
pub mod osc52;
pub mod ptyd;
pub mod replies;
pub mod terminal;
pub mod view;
