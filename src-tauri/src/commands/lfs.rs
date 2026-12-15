//! Tauri IPC commands for Git LFS lifecycle operations and streaming task cancellation.

use super::*;
use crate::engine::lfs::{
    fetch_argv, lock_argv, prune_argv, pull_argv, track_argv, unlock_argv, untrack_argv,
    validate_lfs_path, validate_lfs_pattern, LfsLockList, LfsStatusReport, LfsVersionInfo,
};
use crate::engine::task_runner::{cancel_task, RepoTaskProgressEvent, REPO_TASK_PROGRESS_EVENT};
use crate::ipc_error::CommandError;

/// Probes whether `git-lfs` is installed and returns its version string.
#[tauri::command(async)]
pub async fn cmd_lfs_version(repo_path: String) -> Result<LfsVersionInfo, IpcError> {
    off_thread(move || crate::engine::lfs::version(&repo_path)).await
}

/// Returns Git LFS version, tracked patterns (`.gitattributes`), and tracked files (`ls-files`).
#[tauri::command(async)]
pub async fn cmd_lfs_status(repo_path: String) -> Result<LfsStatusReport, IpcError> {
    off_thread(move || crate::engine::lfs::status(&repo_path)).await
}

/// Lists active Git LFS locks for the repository.
#[tauri::command(async)]
pub async fn cmd_lfs_locks(repo_path: String) -> Result<LfsLockList, IpcError> {
    off_thread(move || crate::engine::lfs::locks(&repo_path)).await
}

/// Tracks a new pattern with Git LFS (`git lfs track -- <pattern>`).
#[tauri::command(async)]
pub async fn cmd_lfs_track(
    repo_path: String,
    pattern: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let valid = validate_lfs_pattern(&pattern)?;
        let argv = track_argv(&valid);
        let (policy, output) = crate::engine::lfs::run_mutating_with(&repo_path, &argv, |refs| {
            guard(&repo_path, refs).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Untracks a pattern from Git LFS (`git lfs untrack -- <pattern>`).
#[tauri::command(async)]
pub async fn cmd_lfs_untrack(
    repo_path: String,
    pattern: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let valid = validate_lfs_pattern(&pattern)?;
        let argv = untrack_argv(&valid);
        let (policy, output) = crate::engine::lfs::run_mutating_with(&repo_path, &argv, |refs| {
            guard(&repo_path, refs).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Pulls Git LFS objects with streamed `repo-task-progress` events and cooperative cancellation.
#[tauri::command(async)]
pub async fn cmd_lfs_pull(
    app: AppHandle,
    repo_path: String,
    operation_id: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let argv = pull_argv();
        let mut on_progress = |event: &RepoTaskProgressEvent| {
            if let Err(err) = app.emit(REPO_TASK_PROGRESS_EVENT, event.clone()) {
                log::debug!("repo-task-progress event not delivered: {err}");
            }
        };
        let (policy, output) = crate::engine::lfs::run_streaming_with(
            &repo_path,
            &argv,
            "lfs_pull",
            operation_id.as_deref(),
            |refs| guard(&repo_path, refs).map_err(CommandError::from),
            &mut on_progress,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Fetches Git LFS objects with streamed `repo-task-progress` events and cooperative cancellation.
#[tauri::command(async)]
pub async fn cmd_lfs_fetch(
    app: AppHandle,
    repo_path: String,
    all: Option<bool>,
    recent: Option<bool>,
    operation_id: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let argv = fetch_argv(all.unwrap_or(false), recent.unwrap_or(false));
        let mut on_progress = |event: &RepoTaskProgressEvent| {
            if let Err(err) = app.emit(REPO_TASK_PROGRESS_EVENT, event.clone()) {
                log::debug!("repo-task-progress event not delivered: {err}");
            }
        };
        let (policy, output) = crate::engine::lfs::run_streaming_with(
            &repo_path,
            &argv,
            "lfs_fetch",
            operation_id.as_deref(),
            |refs| guard(&repo_path, refs).map_err(CommandError::from),
            &mut on_progress,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Prunes old local Git LFS objects with streamed progress and cooperative cancellation.
#[tauri::command(async)]
pub async fn cmd_lfs_prune(
    app: AppHandle,
    repo_path: String,
    dry_run: Option<bool>,
    operation_id: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let argv = prune_argv(dry_run.unwrap_or(false));
        let mut on_progress = |event: &RepoTaskProgressEvent| {
            if let Err(err) = app.emit(REPO_TASK_PROGRESS_EVENT, event.clone()) {
                log::debug!("repo-task-progress event not delivered: {err}");
            }
        };
        let (policy, output) = crate::engine::lfs::run_streaming_with(
            &repo_path,
            &argv,
            "lfs_prune",
            operation_id.as_deref(),
            |refs| guard(&repo_path, refs).map_err(CommandError::from),
            &mut on_progress,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Locks a file in Git LFS (`git lfs lock -- <path>`).
#[tauri::command(async)]
pub async fn cmd_lfs_lock(repo_path: String, path: String) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let valid = validate_lfs_path(&path)?;
        let argv = lock_argv(&valid);
        let (policy, output) = crate::engine::lfs::run_mutating_with(&repo_path, &argv, |refs| {
            guard(&repo_path, refs).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Unlocks a file in Git LFS (`git lfs unlock [--force] -- <path>`).
#[tauri::command(async)]
pub async fn cmd_lfs_unlock(
    repo_path: String,
    path: String,
    force: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let valid = validate_lfs_path(&path)?;
        let argv = unlock_argv(&valid, force.unwrap_or(false));
        let (policy, output) = crate::engine::lfs::run_mutating_with(&repo_path, &argv, |refs| {
            guard(&repo_path, refs).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Cooperatively cancels an in-flight streaming repository task (LFS or submodule).
#[tauri::command(async)]
pub async fn cmd_cancel_repo_task(
    repo_path: String,
    operation_id: Option<String>,
) -> Result<usize, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        Ok(cancel_task(&repo, operation_id.as_deref()))
    })
    .await
}
