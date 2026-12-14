//! Tauri IPC commands for the unified `<config_dir>/settings.json` store.

use crate::commands::off_thread;
use crate::ipc_error::{CommandError, IpcError};
use crate::settings::{self, SettingsExportPayload, UserSettingsSnapshot, EVENT_SETTINGS_CHANGED};
use serde_json::Value;
use tauri::{AppHandle, Emitter};

/// Returns the current versioned `UserSettings` snapshot from `<config_dir>/settings.json`.
#[tauri::command(async)]
pub async fn cmd_settings_get() -> Result<UserSettingsSnapshot, IpcError> {
    off_thread(|| settings::get_snapshot().map_err(CommandError::from)).await
}

/// Applies a validated partial patch (dotted canonical keys, nested objects, or
/// one-time `legacyImport`) atomically to `<config_dir>/settings.json` and emits
/// `settings-changed`.
#[tauri::command(async)]
pub async fn cmd_settings_patch(
    app: AppHandle,
    patch: Value,
) -> Result<UserSettingsSnapshot, IpcError> {
    let snap =
        off_thread(move || settings::patch_snapshot(&patch).map_err(CommandError::from)).await?;
    let _ = app.emit(EVENT_SETTINGS_CHANGED, ());
    Ok(snap)
}

/// Resets specific canonical keys (or all user settings when `keys` is omitted or empty)
/// atomically in `<config_dir>/settings.json` and emits `settings-changed`.
#[tauri::command(async)]
pub async fn cmd_settings_reset(
    app: AppHandle,
    keys: Option<Vec<String>>,
) -> Result<UserSettingsSnapshot, IpcError> {
    let snap =
        off_thread(move || settings::reset_snapshot(keys).map_err(CommandError::from)).await?;
    let _ = app.emit(EVENT_SETTINGS_CHANGED, ());
    Ok(snap)
}

/// Exports the canonical pretty-printed `settings.json` document and file path.
#[tauri::command(async)]
pub async fn cmd_settings_export_json() -> Result<SettingsExportPayload, IpcError> {
    off_thread(|| settings::export_json_payload().map_err(CommandError::from)).await
}
