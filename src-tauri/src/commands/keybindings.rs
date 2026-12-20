//! Tauri IPC commands for file-backed `~/.config/waylode/keybindings.json`.

use super::{off_thread, CommandError, IpcError};
use crate::keybindings::{
    validate_keybindings_json, KeybindingsState, KeybindingsValidationResult, UserConfigSnapshot,
    UserKeysConfig, EVENT_KEYBINDINGS_CHANGED,
};
use tauri::{AppHandle, Emitter, State};

#[tauri::command(async)]
pub async fn cmd_keybindings_read(
    state: State<'_, KeybindingsState>,
) -> Result<UserConfigSnapshot, IpcError> {
    let store = state.store();
    off_thread(move || Ok(store.read_snapshot())).await
}

#[tauri::command(async)]
pub async fn cmd_keybindings_write(
    app: AppHandle,
    state: State<'_, KeybindingsState>,
    keys: UserKeysConfig,
    force: Option<bool>,
    migrated: Option<bool>,
) -> Result<UserConfigSnapshot, IpcError> {
    let store = state.store();
    let force = force.unwrap_or(false);
    let migrated = migrated.unwrap_or(false);
    let snap = off_thread(move || {
        store
            .write_keys(keys, force, migrated)
            .map_err(CommandError::from)
    })
    .await?;
    let _ = app.emit(EVENT_KEYBINDINGS_CHANGED, snap.clone());
    Ok(snap)
}

#[tauri::command(async)]
pub async fn cmd_keybindings_validate(
    raw: String,
) -> Result<KeybindingsValidationResult, IpcError> {
    off_thread(move || Ok(validate_keybindings_json(&raw))).await
}
