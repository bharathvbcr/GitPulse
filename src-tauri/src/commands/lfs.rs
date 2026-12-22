// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tauri IPC commands for Git LFS local object previews and inline pull.

use super::*;
use crate::engine::lfs::{LfsObjectPreview, RepoTaskProgressEvent, REPO_TASK_PROGRESS_EVENT};
use crate::ipc_error::CommandError;

/// Reads bounded local cache status and an optional [`FileBlob`] for a Git LFS object.
#[tauri::command(async)]
pub async fn cmd_lfs_read_object_preview(
    repo_path: String,
    oid: String,
    file_path: Option<String>,
    include_blob: Option<bool>,
) -> Result<LfsObjectPreview, IpcError> {
    off_thread(move || {
        crate::engine::lfs::read_lfs_object_preview(
            &repo_path,
            &oid,
            file_path.as_deref(),
            include_blob.unwrap_or(false),
        )
    })
    .await
}

/// Pulls Git LFS objects for the repository and emits `repo-task-progress` updates.
#[tauri::command(async)]
pub async fn cmd_lfs_pull(
    app: AppHandle,
    repo_path: String,
    operation_id: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let mut on_progress = |event: &RepoTaskProgressEvent| {
            if let Err(err) = app.emit(REPO_TASK_PROGRESS_EVENT, event.clone()) {
                log::debug!("repo-task-progress event not delivered: {err}");
            }
        };
        let (policy, output) = crate::engine::lfs::run_pull_with(
            &repo_path,
            operation_id.as_deref(),
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
            &mut on_progress,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}
