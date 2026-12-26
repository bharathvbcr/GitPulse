// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only commands behind the asset viewer: audio, video, game files and
//! the other binaries the text viewer cannot show.
//!
//! `folder` says `root_path` is a folder being browsed, not a repository.

use super::*;
use crate::asset::AssetInspection;
use crate::engine::asset_read;

/// What a binary file is, read from its headers.
#[tauri::command(async)]
pub async fn cmd_inspect_asset(
    root_path: String,
    file_path: String,
    folder: bool,
) -> Result<AssetInspection, IpcError> {
    off_thread(move || asset_read::inspect_asset(&root_path, &file_path, folder)).await
}

/// The raw bytes of a file the webview can play or draw, up to 64 MiB.
#[tauri::command(async)]
pub async fn cmd_read_asset_bytes(
    root_path: String,
    file_path: String,
    folder: bool,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes =
        off_thread(move || asset_read::read_asset_bytes(&root_path, &file_path, folder)).await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A game texture decoded to RGBA, for the formats no browser engine reads.
#[tauri::command(async)]
pub async fn cmd_read_asset_texture(
    root_path: String,
    file_path: String,
    folder: bool,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes =
        off_thread(move || asset_read::read_asset_texture(&root_path, &file_path, folder)).await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A 3D model decoded to triangles.
#[tauri::command(async)]
pub async fn cmd_read_asset_model(
    root_path: String,
    file_path: String,
    folder: bool,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes =
        off_thread(move || asset_read::read_asset_model(&root_path, &file_path, folder)).await?;
    Ok(tauri::ipc::Response::new(bytes))
}
