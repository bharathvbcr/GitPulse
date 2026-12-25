// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Production [`LappiBackend`] adapter backed by `waylode_lib`.
//!
//! Reads live Lappi telemetry (`LAPPI_COLLECT=0`, local socket path, and
//! in-process held-out store status) from [`waylode_lib::lappi::view`] and
//! persists switch updates atomically to `tools.json` via
//! [`waylode_lib::tool_config::set_lappi_settings`].
//!
//! All struct conversions between `waylode_lib` and `waylode_gpui_views` use
//! exhaustive field destructuring so any field added, removed, or renamed on
//! either side fails to compile rather than drifting silently.

use crate::lappi_settings::{LappiBackend, LappiSettings, LappiViewState, StoreStatus};

impl From<waylode_lib::tool_config::LappiSettings> for LappiSettings {
    fn from(src: waylode_lib::tool_config::LappiSettings) -> Self {
        let waylode_lib::tool_config::LappiSettings {
            ask_on_ambiguous_commit_type,
            ask_on_pr_triage,
            record_caller_data,
            // Keys from a newer build. The view cannot show them, and
            // `WaylodeLappiBackend::save` carries them over from disk.
            extra: _,
        } = src;
        Self {
            ask_on_ambiguous_commit_type,
            ask_on_pr_triage,
            record_caller_data,
        }
    }
}

impl From<LappiSettings> for waylode_lib::tool_config::LappiSettings {
    fn from(src: LappiSettings) -> Self {
        let LappiSettings {
            ask_on_ambiguous_commit_type,
            ask_on_pr_triage,
            record_caller_data,
        } = src;
        Self {
            ask_on_ambiguous_commit_type,
            ask_on_pr_triage,
            record_caller_data,
            extra: Default::default(),
        }
    }
}

impl From<waylode_lib::lappi::record::StoreStatus> for StoreStatus {
    fn from(src: waylode_lib::lappi::record::StoreStatus) -> Self {
        let waylode_lib::lappi::record::StoreStatus {
            dir,
            written,
            dropped,
            stopped,
            last_error,
        } = src;
        Self {
            dir,
            written,
            dropped,
            stopped,
            last_error,
        }
    }
}

impl From<waylode_lib::lappi::LappiView> for LappiViewState {
    fn from(src: waylode_lib::lappi::LappiView) -> Self {
        let waylode_lib::lappi::LappiView {
            settings,
            collect_forced_off,
            socket,
            socket_available,
            store,
            transport_supported,
        } = src;
        Self {
            settings: settings.into(),
            collect_forced_off,
            socket,
            socket_available,
            store: store.map(Into::into),
            transport_supported,
        }
    }
}

/// Production [`LappiBackend`] wired directly to `waylode_lib::lappi` and
/// `waylode_lib::tool_config`.
///
/// Validates `tools.json` readability on [`LappiBackend::load`] so corrupt or
/// unreadable config files surface through [`crate::lappi_settings::LappiSettingsView`]'s
/// Retry flow instead of silently falling back to `false` defaults that could
/// overwrite persisted settings on a subsequent save.
#[derive(Debug, Default, Clone, Copy)]
pub struct WaylodeLappiBackend;

impl WaylodeLappiBackend {
    /// Creates a production backend bound to the process's `waylode_lib` state.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl LappiBackend for WaylodeLappiBackend {
    fn load(&self) -> Result<LappiViewState, String> {
        let _ = waylode_lib::tool_config::load()?;
        Ok(LappiViewState::from(waylode_lib::lappi::view()))
    }

    fn save(&self, settings: LappiSettings) -> Result<LappiViewState, String> {
        let mut next = waylode_lib::tool_config::LappiSettings::from(settings);
        next.extra = waylode_lib::tool_config::load()?.lappi.extra;
        waylode_lib::tool_config::set_lappi_settings(next)?;
        Ok(LappiViewState::from(waylode_lib::lappi::view()))
    }
}
