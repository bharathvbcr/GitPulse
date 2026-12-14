//! Central credential readiness IPC command.

use super::*;
use crate::credentials::{get_credential_readiness, CredentialReadinessSnapshot};

/// Returns the cached non-interactive credential readiness snapshot for GitHub,
/// Claude, forge stores, and SSH. Pass `refresh: true` to force a fresh probe.
#[tauri::command(async)]
pub async fn cmd_credential_readiness(
    refresh: Option<bool>,
) -> Result<CredentialReadinessSnapshot, IpcError> {
    let force = refresh.unwrap_or(false);
    off_thread(move || Ok(get_credential_readiness(force))).await
}
