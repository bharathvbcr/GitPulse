//! Typed Tauri commands for the History Bisect workspace.

use super::*;
use crate::engine::bisect::{self, BisectCommandOutcome, BisectRunOutcome, BisectVerdict};
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_bisect_start(
    repo_path: String,
    bad_ref: Option<String>,
    good_refs: Option<Vec<String>>,
) -> Result<Guarded<BisectCommandOutcome>, IpcError> {
    off_thread(move || {
        let goods = good_refs.unwrap_or_default();
        let (policy, output) =
            bisect::start_with(&repo_path, bad_ref.as_deref(), &goods, |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_bisect_mark(
    repo_path: String,
    verdict: BisectVerdict,
    rev: Option<String>,
) -> Result<Guarded<BisectCommandOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) = bisect::mark_with(&repo_path, verdict, rev.as_deref(), |argv| {
            guard(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_bisect_run(
    app: AppHandle,
    repo_path: String,
    command: String,
    run_id: Option<String>,
) -> Result<Guarded<BisectRunOutcome>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let (policy, output) = bisect::run_with(
            &repo_path,
            &command,
            run_id,
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
            |event| {
                if let Err(error) = app.emit("bisect-run-output", event) {
                    log::debug!("bisect-run-output event not delivered: {error}");
                }
            },
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_bisect_replay(
    repo_path: String,
    log_lines: Option<Vec<String>>,
    undo_last: Option<bool>,
) -> Result<Guarded<BisectCommandOutcome>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let (_verdicts, output) = bisect::replay_with(
            &repo_path,
            log_lines.as_deref(),
            undo_last.unwrap_or(false),
            |argv| {
                let verdict = guard(&repo_path, argv).map_err(CommandError::from)?;
                fold.record(verdict);
                Ok(())
            },
        )?;
        let policy = fold
            .finish()
            .ok_or("Bisect replay did not produce a policy verdict")?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_bisect_reset(
    repo_path: String,
    commit: Option<String>,
) -> Result<Guarded<BisectCommandOutcome>, IpcError> {
    off_thread(move || {
        let (policy, output) = bisect::reset_with(&repo_path, commit.as_deref(), |argv| {
            guard(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}
