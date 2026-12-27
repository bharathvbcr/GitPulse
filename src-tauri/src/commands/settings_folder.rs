// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settings sync through a folder: see [`crate::settings_folder`].

use super::*;
use crate::ipc_error::CommandError;
use crate::settings_folder::{self, SettingsFolderCommit, SettingsFolderStatus};
use std::path::PathBuf;

fn state_dir() -> Result<PathBuf, CommandError> {
    crate::path_layout::state_dir()
        .ok_or_else(|| CommandError::from("cannot find this computer's data folder".to_string()))
}

#[tauri::command(async)]
pub async fn cmd_settings_folder_status() -> Result<SettingsFolderStatus, IpcError> {
    off_thread(|| settings_folder::status(&state_dir()?).map_err(CommandError::from)).await
}

/// Asks for the folder in the system's dialog. The page cannot name one. A
/// dialog that is closed without an answer changes nothing.
#[tauri::command(async)]
pub async fn cmd_settings_folder_choose() -> Result<SettingsFolderStatus, IpcError> {
    // Not `off_thread`: it waits on a person (see `cmd_pick_folder`).
    let picked = crate::logging::on_blocking_pool(|| {
        rfd::FileDialog::new()
            .set_title("Choose a folder to keep settings in")
            .pick_folder()
    })
    .await
    .map_err(|error| format!("The folder picker stopped unexpectedly: {error}"))?;
    off_thread(move || {
        let state = state_dir()?;
        let answer = match picked {
            Some(folder) => settings_folder::use_folder(&state, &folder),
            None => settings_folder::status(&state),
        };
        answer.map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_settings_folder_stop() -> Result<SettingsFolderStatus, IpcError> {
    off_thread(|| settings_folder::stop(&state_dir()?).map_err(CommandError::from)).await
}

/// `folder` only has to match the chosen one; it cannot change it.
#[tauri::command(async)]
pub async fn cmd_settings_folder_commit(
    folder: String,
    revision: Option<String>,
    text: Option<String>,
    base: String,
) -> Result<SettingsFolderCommit, IpcError> {
    off_thread(move || {
        settings_folder::commit(
            &state_dir()?,
            &folder,
            revision.as_deref(),
            text.as_deref(),
            base,
        )
        .map_err(CommandError::from)
    })
    .await
}
