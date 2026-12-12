//! Tauri IPC commands for unified readiness preflight and opt-in doctor remediation.

use super::*;
use crate::doctor::SystemDoctorReport;
use crate::readiness::ReadinessReport;

/// Runs all readiness probes (Git capabilities, Git identity, GitHub CLI auth,
/// SSH readiness, Claude credentials, and local doctor checks) in parallel off
/// the UI thread. Read-only: never mutates processes, configs, or credentials.
#[tauri::command(async)]
pub async fn cmd_readiness_check(repo_path: Option<String>) -> Result<ReadinessReport, IpcError> {
    off_thread(move || Ok(crate::readiness::collect_readiness(repo_path.as_deref()))).await
}

/// Runs opt-in safe doctor remediation (`fix: true`), terminating stale MCP
/// processes (SIGTERM) and adding `WAYLODE_MCP_NO_DEVMAP=1` to duplicate host
/// MCP configs. Requires explicit `confirmed: true` from the caller.
#[tauri::command(async)]
pub async fn cmd_doctor_remediate(confirmed: bool) -> Result<SystemDoctorReport, IpcError> {
    if !confirmed {
        return Err(IpcError::from(CommandError::from(
            "Explicit user confirmation is required before applying doctor remediations.",
        )));
    }
    off_thread(|| Ok(crate::doctor::build_doctor_report(true))).await
}
