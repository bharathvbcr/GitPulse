//! Tauri IPC commands for scoped Git commit-signing config and local key discovery.

use super::*;
use crate::engine::signing::{
    GitSigningConfig, GitSigningConfigUpdate, SigningKeyInventory, SigningReadinessReport,
};
use crate::ipc_error::CommandError;

/// Reads effective, local, and global commit-signing configuration for the repository.
#[tauri::command(async)]
pub async fn cmd_git_signing_config(repo_path: String) -> Result<GitSigningConfig, IpcError> {
    off_thread(move || crate::engine::signing::read_signing_config(&repo_path)).await
}

/// Writes commit-signing configuration at local or global scope after judging every `git config` argv.
#[tauri::command(async)]
pub async fn cmd_set_git_signing_config(
    repo_path: String,
    config: GitSigningConfigUpdate,
) -> Result<Guarded<GitSigningConfig>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let (verdicts, output) =
            crate::engine::signing::set_signing_config_with(&repo_path, &config, |argv| {
                guard(&repo_path, argv).map_err(CommandError::from)
            })?;
        for verdict in verdicts {
            fold.record(verdict);
        }
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}

/// Discovers local GPG secret key references and SSH public keys without blocking on pinentry.
#[tauri::command(async)]
pub async fn cmd_list_signing_keys() -> Result<SigningKeyInventory, IpcError> {
    off_thread(|| Ok(crate::engine::signing::list_signing_keys())).await
}

/// Runs a non-destructive readiness check on the repository's active signing configuration.
#[tauri::command(async)]
pub async fn cmd_test_signing_readiness(
    repo_path: String,
) -> Result<SigningReadinessReport, IpcError> {
    off_thread(move || crate::engine::signing::test_signing_readiness(&repo_path)).await
}
