// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tauri IPC commands for Git LFS previews, status, tracking, pull, and locking.

use super::*;
use crate::engine::lfs::{
    LfsLocksReport, LfsObjectPreview, LfsStatusReport, RepoTaskProgressEvent,
    REPO_TASK_PROGRESS_EVENT,
};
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

/// Reads local Git LFS availability, tracking patterns, and bounded tracked files.
#[tauri::command(async)]
pub async fn cmd_lfs_status(repo_path: String) -> Result<LfsStatusReport, IpcError> {
    off_thread(move || crate::engine::lfs::read_lfs_status(&repo_path)).await
}

/// Tracks a glob pattern with Git LFS under the repository mutation lock and policy gate.
#[tauri::command(async)]
pub async fn cmd_lfs_track(
    repo_path: String,
    pattern: String,
    lockable: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::lfs::run_track_with(
            &repo_path,
            &pattern,
            lockable.unwrap_or(false),
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Untracks a Git LFS glob pattern under the repository mutation lock and policy gate.
#[tauri::command(async)]
pub async fn cmd_lfs_untrack(
    repo_path: String,
    pattern: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) =
            crate::engine::lfs::run_untrack_with(&repo_path, &pattern, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Lists remote Git LFS file locks on demand via `git lfs locks --json`.
#[tauri::command(async)]
pub async fn cmd_lfs_list_locks(
    repo_path: String,
    path: Option<String>,
) -> Result<LfsLocksReport, IpcError> {
    off_thread(move || crate::engine::lfs::list_lfs_locks(&repo_path, path.as_deref())).await
}

/// Acquires a remote Git LFS file lock under the repository mutation lock and policy gate.
#[tauri::command(async)]
pub async fn cmd_lfs_lock(repo_path: String, path: String) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::lfs::run_lock_with(&repo_path, &path, |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Releases a remote Git LFS file lock (by lock ID or path, optionally forced)
/// under the repository mutation lock and policy gate.
#[tauri::command(async)]
pub async fn cmd_lfs_unlock(
    repo_path: String,
    path: Option<String>,
    id: Option<String>,
    force: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::lfs::run_unlock_with(
            &repo_path,
            path.as_deref(),
            id.as_deref(),
            force.unwrap_or(false),
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}
