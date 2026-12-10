//! Typed `git bisect` Tauri commands behind the repository mutation lock and
//! Manvi write gate.

use super::*;
use crate::engine::bisect::{BisectOutcome, BisectRunOutcome, BisectRunProgress, BisectVerdict};
use crate::ipc_error::CommandError;

const EVENT_BISECT_RUN_PROGRESS: &str = "bisect-run-progress";

/// Starts a `git bisect` session, optionally marking initial bad and good revisions.
#[tauri::command(async)]
pub async fn cmd_bisect_start(
    repo_path: String,
    bad_rev: Option<String>,
    good_rev: Option<String>,
) -> Result<Guarded<BisectOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::bisect::bisect_start_with(
            &repo_path,
            bad_rev.as_deref(),
            good_rev.as_deref(),
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Marks the current checkout (or `rev`) as `good`, `bad`, or `skip`.
#[tauri::command(async)]
pub async fn cmd_bisect_mark(
    repo_path: String,
    verdict: BisectVerdict,
    rev: Option<String>,
) -> Result<Guarded<BisectOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) =
            crate::engine::bisect::bisect_mark_with(&repo_path, verdict, rev.as_deref(), |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Runs an automated bisect with a shell test command, enforcing a per-step
/// timeout and streaming bounded step progress via `bisect-run-progress`.
#[tauri::command(async)]
pub async fn cmd_bisect_run(
    app: AppHandle,
    repo_path: String,
    command: String,
    timeout_secs: Option<u64>,
    run_id: Option<String>,
) -> Result<Guarded<BisectRunOutcome>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let (policy, output) = crate::engine::bisect::bisect_run_with(
            &repo_path,
            &command,
            timeout_secs,
            run_id,
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
            |progress: BisectRunProgress| {
                if let Err(error) = app.emit(EVENT_BISECT_RUN_PROGRESS, progress) {
                    log::debug!("bisect progress event not delivered: {error}");
                }
            },
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Cancels an in-flight automated bisect run for `repo_path` without leaving
/// orphaned child processes.
#[tauri::command(async)]
pub async fn cmd_bisect_run_cancel(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || crate::engine::bisect::bisect_run_cancel(&repo_path)).await
}

/// Ends the active bisect session and restores the repository to its starting ref.
#[tauri::command(async)]
pub async fn cmd_bisect_reset(
    repo_path: String,
    commit: Option<String>,
) -> Result<Guarded<BisectOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) =
            crate::engine::bisect::bisect_reset_with(&repo_path, commit.as_deref(), |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        Ok(Guarded { policy, output })
    })
    .await
}
