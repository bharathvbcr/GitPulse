//! Tauri IPC handlers for macOS lid-closed Keep Awake (`cmd_awake_*`).

use super::model::{AwakeConfig, AwakeSnapshot, RunningAppInfo, SudoersSetupInfo};

/// Runs one Keep Awake call on the blocking pool; a JoinError reaches the
/// caller as its error. Shared by these commands and the tray popover.
pub(crate) async fn run_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|err| format!("Keep Awake worker task failed: {err}"))?
}

#[tauri::command]
pub async fn cmd_awake_status(
    flights: tauri::State<'_, crate::singleflight::IpcSingleFlight>,
) -> Result<AwakeSnapshot, String> {
    flights
        .awake_status
        .run((), || run_blocking(|| super::global().status()))
        .await
}

#[tauri::command]
pub async fn cmd_awake_start(
    duration_secs: Option<u64>,
    auto_agents: Option<bool>,
    screen_awake: Option<bool>,
) -> Result<AwakeSnapshot, String> {
    run_blocking(move || super::global().start(duration_secs, auto_agents, screen_awake)).await
}

#[tauri::command]
pub async fn cmd_awake_extend(add_secs: u64) -> Result<AwakeSnapshot, String> {
    run_blocking(move || super::global().extend(add_secs)).await
}

#[tauri::command]
pub async fn cmd_awake_end() -> Result<AwakeSnapshot, String> {
    run_blocking(|| super::global().end_from_user()).await
}

#[tauri::command]
pub async fn cmd_awake_settings_get() -> Result<AwakeConfig, String> {
    run_blocking(|| Ok(crate::tool_config::awake_settings())).await
}

#[tauri::command]
pub async fn cmd_awake_settings_save(config: AwakeConfig) -> Result<AwakeConfig, String> {
    run_blocking(move || super::global().save_settings(config)).await
}

#[tauri::command]
pub async fn cmd_awake_setup_commands() -> Result<SudoersSetupInfo, String> {
    run_blocking(|| Ok(super::global().setup_info())).await
}

#[tauri::command]
pub async fn cmd_awake_relaunch_browser(
    pid: i32,
    bundle_id: String,
) -> Result<AwakeSnapshot, String> {
    run_blocking(move || super::global().relaunch_browser(pid, &bundle_id)).await
}

#[tauri::command]
pub async fn cmd_awake_dismiss_audio_device(save_id: u64) -> Result<AwakeSnapshot, String> {
    run_blocking(move || super::global().dismiss_audio_device(save_id)).await
}

#[tauri::command]
pub async fn cmd_awake_hotspot_secret_save(ssid: String, password: String) -> Result<(), String> {
    run_blocking(move || super::global().save_hotspot_secret(&ssid, &password)).await
}

#[tauri::command]
pub async fn cmd_awake_hotspot_secret_delete(ssid: String) -> Result<(), String> {
    run_blocking(move || super::global().delete_hotspot_secret(&ssid)).await
}

#[tauri::command]
pub async fn cmd_awake_running_apps(
    flights: tauri::State<'_, crate::singleflight::IpcSingleFlight>,
) -> Result<Vec<RunningAppInfo>, String> {
    flights
        .awake_running_apps
        .run((), || run_blocking(|| super::global().running_apps()))
        .await
}
