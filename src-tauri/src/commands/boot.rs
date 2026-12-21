// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Coalesced static boot snapshot command (`cmd_boot_snapshot`).
//!
//! Cold launch previously fired ~19 uncoalesced shell IPCs during mount. This
//! module gathers the static startup shell state in a single IPC call,
//! wrapping each section in an independent result envelope (`ok` / `data` /
//! `error`) so one failing subsystem never rejects the entire boot snapshot.
//!
//! Every section is built by the exact same shared Rust builder used by its
//! corresponding individual command, guaranteeing field-for-field parity.
//! Slow subprocess probes (`cmd_harness_status`, `cmd_ai_status`,
//! `cmd_external_tools_status`) are deliberately excluded and remain deferred
//! until after `cmd_main_ready`.

use super::mods::CONFIG_EXPORT_SCHEMA;
use super::off_thread;
use crate::desktop::accessibility::AccessibilityDisplay;
use crate::desktop::hibernate::IdleMemoryStatus;
use crate::desktop::{take_pending_open_from_state, DesktopState};
use crate::host_platform::HostPlatform;
use crate::ipc_error::IpcError;
pub use crate::logging::crash::{safe_mode_status, SafeModeStatus};
use crate::tool_config::{
    self, DesktopChromeSettings, FeaturesView, NotificationPreferences, SessionAlertSettings,
    ToolConfigView,
};
use crate::workbench::WorkbenchState;
use serde::Serialize;
use tauri::{AppHandle, State};

/// Window-state hub snapshot bundled inside [`BootSnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootWindowStateSnapshot {
    pub host_platform: HostPlatform,
    pub accessibility_display: AccessibilityDisplay,
    pub idle_memory: IdleMemoryStatus,
}

/// Portable user-config snapshot bundled inside [`BootSnapshot`], matching
/// the fields exported by `cmd_config_export`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootUserConfigSnapshot {
    pub schema: String,
    pub session_alerts: SessionAlertSettings,
    pub desktop_chrome: DesktopChromeSettings,
    pub notifications: NotificationPreferences,
    pub muted_repository_ids: Vec<String>,
}

/// Independent result envelope for safe-mode status.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootSafeModeSection {
    pub ok: bool,
    pub data: Option<SafeModeStatus>,
    pub error: Option<String>,
}

/// Independent result envelope for pending external open intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootPendingOpenSection {
    pub ok: bool,
    pub data: Option<String>,
    pub error: Option<String>,
}

/// Independent result envelope for tool config view.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootToolConfigSection {
    pub ok: bool,
    pub data: Option<ToolConfigView>,
    pub error: Option<String>,
}

/// Independent result envelope for feature flags view.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootFeaturesSection {
    pub ok: bool,
    pub data: Option<FeaturesView>,
    pub error: Option<String>,
}

/// Independent result envelope for window-state hub snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootWindowStateSection {
    pub ok: bool,
    pub data: Option<BootWindowStateSnapshot>,
    pub error: Option<String>,
}

/// Independent result envelope for user config snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootUserConfigSection {
    pub ok: bool,
    pub data: Option<BootUserConfigSnapshot>,
    pub error: Option<String>,
}

/// Coalesced static startup shell payload returned by [`cmd_boot_snapshot`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootSnapshot {
    pub safe_mode: BootSafeModeSection,
    pub pending_open: BootPendingOpenSection,
    pub tool_config: BootToolConfigSection,
    pub features: BootFeaturesSection,
    pub window_state: BootWindowStateSection,
    pub user_config: BootUserConfigSection,
}

/// Shared builder for [`BootUserConfigSnapshot`] reading workbench mute
/// settings from the supplied [`WorkbenchState`].
pub fn build_user_config_snapshot_with_workbench(
    workbench: &WorkbenchState,
) -> Result<BootUserConfigSnapshot, String> {
    let cfg = tool_config::load()?;
    let muted_repository_ids = workbench.read_muted_repository_ids()?;
    Ok(BootUserConfigSnapshot {
        schema: CONFIG_EXPORT_SCHEMA.to_string(),
        session_alerts: cfg.session_alerts,
        desktop_chrome: cfg.desktop_chrome,
        notifications: cfg.notifications,
        muted_repository_ids,
    })
}

/// Shared builder for [`BootUserConfigSnapshot`], matching `cmd_config_export`
/// plus workbench notification mute settings from the default profile.
pub fn build_user_config_snapshot() -> Result<BootUserConfigSnapshot, String> {
    let workbench = WorkbenchState::default();
    build_user_config_snapshot_with_workbench(&workbench)
}

/// Builds [`BootSnapshot`] from injectable per-section closures so unit and
/// integration tests can verify both field parity and independent per-section
/// error isolation without mocking Tauri internals.
pub fn build_boot_snapshot_with(
    read_safe_mode: impl FnOnce() -> Result<SafeModeStatus, String>,
    read_pending_open: impl FnOnce() -> Result<Option<String>, String>,
    read_tool_config: impl FnOnce() -> Result<ToolConfigView, String>,
    read_features: impl FnOnce() -> Result<FeaturesView, String>,
    read_window_state: impl FnOnce() -> Result<BootWindowStateSnapshot, String>,
    read_user_config: impl FnOnce() -> Result<BootUserConfigSnapshot, String>,
) -> BootSnapshot {
    let safe_mode = match read_safe_mode() {
        Ok(data) => BootSafeModeSection {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => BootSafeModeSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };
    let pending_open = match read_pending_open() {
        Ok(data) => BootPendingOpenSection {
            ok: true,
            data,
            error: None,
        },
        Err(error) => BootPendingOpenSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };
    let tool_config = match read_tool_config() {
        Ok(data) => BootToolConfigSection {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => BootToolConfigSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };
    let features = match read_features() {
        Ok(data) => BootFeaturesSection {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => BootFeaturesSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };
    let window_state = match read_window_state() {
        Ok(data) => BootWindowStateSection {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => BootWindowStateSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };
    let user_config = match read_user_config() {
        Ok(data) => BootUserConfigSection {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => BootUserConfigSection {
            ok: false,
            data: None,
            error: Some(error),
        },
    };

    BootSnapshot {
        safe_mode,
        pending_open,
        tool_config,
        features,
        window_state,
        user_config,
    }
}

/// Builds a [`BootSnapshot`] directly from `DesktopState` without a Tauri
/// `AppHandle`, using the same shared builders as [`cmd_boot_snapshot`].
///
/// Used by parity tests and the `startup_boot` benchmark harness.
pub fn build_boot_snapshot_standalone(desktop: &DesktopState) -> BootSnapshot {
    let pending_open = take_pending_open_from_state(desktop);
    let idle_memory = desktop.hibernation.status();
    build_boot_snapshot_with(
        || Ok(safe_mode_status()),
        || Ok(pending_open),
        tool_config::view,
        || Ok(tool_config::features_view()),
        || {
            Ok(BootWindowStateSnapshot {
                host_platform: HostPlatform::detect(),
                accessibility_display: crate::desktop::accessibility::current_without_observer(),
                idle_memory,
            })
        },
        build_user_config_snapshot,
    )
}

/// Gathers static startup shell state in a single IPC call.
///
/// Each section carries its own `ok` / `data` / `error` envelope so a corrupt
/// config file or unavailable subsystem degrades independently without
/// rejecting the whole boot snapshot.
#[tauri::command(async)]
pub async fn cmd_boot_snapshot(
    app: AppHandle,
    desktop: State<'_, DesktopState>,
    workbench: State<'_, WorkbenchState>,
) -> Result<BootSnapshot, IpcError> {
    let pending_open = take_pending_open_from_state(&desktop);
    let idle_memory = desktop.hibernation.status();
    let accessibility_display = crate::desktop::accessibility::current(&app);
    let workbench = workbench.inner().clone();
    off_thread(move || {
        Ok(build_boot_snapshot_with(
            || Ok(safe_mode_status()),
            || Ok(pending_open),
            tool_config::view,
            || Ok(tool_config::features_view()),
            || {
                Ok(BootWindowStateSnapshot {
                    host_platform: HostPlatform::detect(),
                    accessibility_display,
                    idle_memory,
                })
            },
            || build_user_config_snapshot_with_workbench(&workbench),
        ))
    })
    .await
}
