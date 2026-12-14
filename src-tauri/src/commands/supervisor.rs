//! Tauri IPC commands for the host-wide execution supervisor and persistent
//! policy ledger: listing tripped sessions, inspecting tree-level spend and
//! loop telemetry, updating guardrail policies, granting scoped overrides, and
//! resuming paused sessions across restarts.

use super::*;
use crate::execution_supervisor::{
    ExecutionSupervisor, GrantOverrideRequest, GuardrailPolicy, OverrideApproval,
    ResumeSessionResult, SupervisorStatusView, TreeTelemetryView, TrippedSessionView,
};

/// Returns the current execution supervisor status, active policy, and live
/// session registry telemetry.
#[tauri::command(async)]
pub async fn cmd_supervisor_status() -> Result<SupervisorStatusView, IpcError> {
    off_thread(|| Ok(ExecutionSupervisor::global().status())).await
}

/// Lists all tripped/paused sessions, including paused sessions restored from
/// the persistent policy ledger across restarts.
#[tauri::command(async)]
pub async fn cmd_supervisor_list_tripped() -> Result<Vec<TrippedSessionView>, IpcError> {
    off_thread(|| Ok(ExecutionSupervisor::global().list_tripped())).await
}

/// Inspects aggregate tree-level spend, turns, loop telemetry, trips, and
/// overrides for `session_id` (or its root execution tree).
#[tauri::command(async)]
pub async fn cmd_supervisor_inspect_tree(
    session_id: String,
) -> Result<TreeTelemetryView, IpcError> {
    off_thread(move || Ok(ExecutionSupervisor::global().inspect_tree(&session_id))).await
}

/// Updates and persists the unified guardrail policy (also keeping
/// `spend-breakers.json` synchronized).
#[tauri::command(async)]
pub async fn cmd_supervisor_update_policy(
    policy: GuardrailPolicy,
) -> Result<GuardrailPolicy, IpcError> {
    off_thread(move || {
        ExecutionSupervisor::global()
            .update_policy(policy)
            .map_err(CommandError::plain)
    })
    .await
}

/// Grants and persists a scoped user override approval for a tripped session
/// or execution tree.
#[tauri::command(async)]
pub async fn cmd_supervisor_grant_override(
    request: GrantOverrideRequest,
) -> Result<OverrideApproval, IpcError> {
    off_thread(move || {
        ExecutionSupervisor::global()
            .grant_override(request)
            .map_err(CommandError::plain)
    })
    .await
}

/// Resumes a paused session (or its paused execution tree) after a scoped
/// override has been approved. Works both live and after application restarts.
#[tauri::command(async)]
pub async fn cmd_supervisor_resume_session(
    session_id: String,
    override_id: Option<String>,
) -> Result<ResumeSessionResult, IpcError> {
    off_thread(move || {
        ExecutionSupervisor::global()
            .resume_session(&session_id, override_id.as_deref())
            .map_err(CommandError::plain)
    })
    .await
}
