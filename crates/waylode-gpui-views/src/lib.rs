// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stage 3 native GPUI views for Waylode.
//!
//! This crate is intentionally isolated from `src-tauri/Cargo.toml` until owner
//! sign-off on Stages 1 & 2. It hosts the first migrated desktop view
//! ([`lappi_settings::LappiSettingsView`]) with direct Rust state binding (no
//! Tauri JSON IPC round-trip), keyboard navigation, baseline AccessKit
//! metadata, and a repeatable headless view benchmark (`--bench-view`).

pub mod bench;
pub mod lappi_settings;
#[cfg(feature = "waylode-backend")]
pub mod waylode_backend;

#[cfg(feature = "waylode-backend")]
pub use waylode_backend::WaylodeLappiBackend;
