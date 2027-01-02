// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stage 3 native GPUI views for Waylode.
//!
//! This crate is intentionally isolated from `src-tauri/Cargo.toml` until owner
//! sign-off on Stages 1 & 2. It hosts the first migrated desktop view
//! ([`lappi_settings::LappiSettingsView`]) with direct Rust state binding (no
//! Tauri JSON IPC round-trip), keyboard navigation, baseline AccessKit
//! metadata, and a repeatable headless view benchmark (`--bench-view`). The
//! other views are the file explorer ([`explorer::ExplorerView`], measured by
//! `--bench-explorer`) and a read-only diff viewer ([`diff`]).

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[cfg(test)]
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

pub mod bench;
pub mod diff;
pub mod explorer;
pub mod kit;
pub mod lappi_settings;
pub mod repo_tabs;
pub mod sidebar;
mod strip;
#[cfg(feature = "waylode-backend")]
pub mod waylode_backend;

#[cfg(feature = "waylode-backend")]
pub use waylode_backend::WaylodeLappiBackend;
