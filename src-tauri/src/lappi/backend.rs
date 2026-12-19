// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Production Rust backend for Lappi settings.
//!
//! Mirrors the `LappiBackend` trait in `crates/waylode-gpui-views/src/lappi_settings.rs`
//! and binds it directly to `crate::tool_config::{lappi_settings, set_lappi_settings}`
//! and live `crate::lappi::view()` store/socket status.
//!
//! Used by both the thin Tauri IPC bridge (`cmd_lappi_settings` /
//! `cmd_lappi_settings_save`) and — once the Stage 3 GPUI merge gate is signed
//! off under the `gpui-views` feature — `LappiSettingsView`.

use super::{view, LappiView};
use crate::tool_config::LappiSettings;

/// Direct Rust state boundary for Lappi settings views.
pub trait LappiBackend: Send + Sync + 'static {
    /// Reads the current switches, socket availability, and local store status.
    fn load(&self) -> Result<LappiView, String>;

    /// Persists updated switches to `tools.json` and returns the refreshed view.
    fn save(&self, settings: LappiSettings) -> Result<LappiView, String>;
}

/// Production backend backed by `tool_config.rs` and live `lappi::view()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProductionLappiBackend;

impl ProductionLappiBackend {
    pub const fn new() -> Self {
        Self
    }
}

impl LappiBackend for ProductionLappiBackend {
    fn load(&self) -> Result<LappiView, String> {
        // Verify tools.json is readable so a broken config surfaces an error
        // instead of silently overwriting persisted switches with defaults.
        let _ = crate::tool_config::load()?;
        Ok(view())
    }

    fn save(&self, settings: LappiSettings) -> Result<LappiView, String> {
        crate::tool_config::set_lappi_settings(settings)?;
        Ok(view())
    }
}
