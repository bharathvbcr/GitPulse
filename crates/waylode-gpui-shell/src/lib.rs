// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Isolated Stage 2 GPUI + `wry` shell prototype for Waylode.
//!
//! This crate lives outside `src-tauri/` with its own `Cargo.toml` and `Cargo.lock`
//! so the shipping Tauri application remains untouched and shippable while Stage 2
//! evaluates:
//! - hosting the existing Svelte frontend inside a `wry` webview attached to a
//!   GPUI `Window` handle (`handle` and `shell`),
//! - dispatching the Diagnostics, Health & Platform command family directly in
//!   Rust without Tauri's `generate_handler![]` macro or JSON IPC plumbing
//!   (`bridge`), and
//! - measuring repeated-run latency, resident memory, and idle CPU against a
//!   Tauri-equivalent JSON IPC baseline (`bench`).

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[cfg(test)]
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

pub mod bench;
pub mod bridge;
pub mod explorer;
pub mod handle;
pub mod repo_window;
pub mod shell;
