//! Tauri IPC commands for native disk-backed custom video wallpapers.

use super::off_thread;
use crate::ipc_error::{CommandError, IpcError};
use crate::wallpaper::{self, wallpaper_dir_from_app_data, WallpaperVideoMeta};
use std::path::PathBuf;
use tauri::{AppHandle, Manager as _};

fn resolve_wallpaper_dir(app: &AppHandle) -> Result<PathBuf, IpcError> {
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| IpcError::from(format!("Couldn't resolve Waylode app-data directory: {e}")))?;
    Ok(wallpaper_dir_from_app_data(&app_data))
}

/// Imports a custom video wallpaper directly into Waylode's app-data directory
/// without reading video bytes into the WebView JS heap.
///
/// When `source_path` is `None`, opens a native file picker filtered to MP4,
/// WebM, and MOV videos. Returns `Ok(None)` if the user cancels the dialog.
#[tauri::command(async)]
pub async fn cmd_wallpaper_import_video(
    app: AppHandle,
    source_path: Option<String>,
) -> Result<Option<WallpaperVideoMeta>, IpcError> {
    let wallpaper_dir = resolve_wallpaper_dir(&app)?;
    let chosen: PathBuf = match source_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                return Err(IpcError::from("Invalid video file path."));
            }
            PathBuf::from(raw)
        }
        None => {
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Choose wallpaper video")
                .add_filter("Videos", &["mp4", "webm", "mov", "m4v"]);
            let Some(handle) = dialog.pick_file().await else {
                return Ok(None);
            };
            handle.path().to_path_buf()
        }
    };

    let meta = off_thread(move || {
        wallpaper::import_video(&wallpaper_dir, &chosen).map_err(CommandError::from)
    })
    .await?;
    Ok(Some(meta))
}

/// Inspects metadata for the active custom video wallpaper without reading the
/// video file payload.
#[tauri::command(async)]
pub async fn cmd_wallpaper_inspect_video(
    app: AppHandle,
) -> Result<Option<WallpaperVideoMeta>, IpcError> {
    let wallpaper_dir = resolve_wallpaper_dir(&app)?;
    off_thread(move || wallpaper::inspect_video(&wallpaper_dir).map_err(CommandError::from)).await
}

/// Deletes the stored custom video wallpaper and its metadata from app-data.
#[tauri::command(async)]
pub async fn cmd_wallpaper_delete_video(app: AppHandle) -> Result<(), IpcError> {
    let wallpaper_dir = resolve_wallpaper_dir(&app)?;
    off_thread(move || wallpaper::delete_video(&wallpaper_dir).map_err(CommandError::from)).await
}
