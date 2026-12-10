//! Tauri commands for the journaled multi-forge stack sync engine.

use super::*;
use crate::engine::stack_sync::{
    execute_stack_sync, plan_stack_sync, resume_stack_sync, StackSyncExecutionResult,
    StackSyncPlan, StackSyncPlanOptions, StackSyncProgressEvent,
};
use crate::ipc_error::CommandError;
use tauri::Emitter;

pub const EVENT_STACK_SYNC_PROGRESS: &str = "stack-sync-progress";

/// Plans a deterministic multi-phase stack sync across GitHub, GitLab, or Bitbucket.
/// Read-only and ungated; detects diverged branches, existing PRs/MRs, merged branches,
/// and any unfinished local sync journal.
#[tauri::command(async)]
pub async fn cmd_stack_plan_sync(
    repo_path: String,
    options: Option<StackSyncPlanOptions>,
) -> Result<StackSyncPlan, IpcError> {
    off_thread(move || plan_stack_sync(&repo_path, &options.unwrap_or_default())).await
}

/// Executes a planned stack sync with per-step journaling, `VerdictFold` policy
/// aggregation, and live `stack-sync-progress` event streaming.
#[tauri::command(async)]
pub async fn cmd_stack_execute_sync(
    app: AppHandle,
    repo_path: String,
    plan: StackSyncPlan,
    allow_secrets: Option<bool>,
) -> Result<Guarded<StackSyncExecutionResult>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |argv: &[&str]| -> Result<(), CommandError> {
            let verdict = guard(&repo_path, argv).map_err(CommandError::from)?;
            fold.record(verdict);
            Ok(())
        };
        let emit_progress = |event: StackSyncProgressEvent| {
            if let Err(err) = app.emit(EVENT_STACK_SYNC_PROGRESS, event) {
                log::warn!(target: "stack_sync", "failed to emit stack-sync-progress: {err}");
            }
        };
        let output = execute_stack_sync(
            &repo_path,
            plan,
            super::staging::secret_policy(allow_secrets),
            &gate,
            &emit_progress,
        )?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}

/// Resumes an interrupted or secret-scan-paused stack sync from
/// `.git/waylode/stack-sync-journal.json`, or discards it when `abort` is true.
#[tauri::command(async)]
pub async fn cmd_stack_resume_sync(
    app: AppHandle,
    repo_path: String,
    allow_secrets: Option<bool>,
    abort: Option<bool>,
) -> Result<Guarded<StackSyncExecutionResult>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |argv: &[&str]| -> Result<(), CommandError> {
            let verdict = guard(&repo_path, argv).map_err(CommandError::from)?;
            fold.record(verdict);
            Ok(())
        };
        let emit_progress = |event: StackSyncProgressEvent| {
            if let Err(err) = app.emit(EVENT_STACK_SYNC_PROGRESS, event) {
                log::warn!(target: "stack_sync", "failed to emit stack-sync-progress: {err}");
            }
        };
        let output = resume_stack_sync(
            &repo_path,
            super::staging::secret_policy(allow_secrets),
            abort.unwrap_or(false),
            &gate,
            &emit_progress,
        )?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}
