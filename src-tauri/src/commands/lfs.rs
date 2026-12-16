//! Native Git LFS commands: status, policy-gated actions with transfer progress, and smudge previews.

use super::*;
use crate::engine::lfs::{LfsAction, LfsActionResult, LfsPreview, LfsStatus, LfsTransferProgress};
use crate::ipc_error::CommandError;

/// One step of an LFS batch transfer, sent as the `lfs-transfer-progress` event
/// while [`cmd_lfs_action`] runs. `id` lets each window distinguish its own
/// transfer from another's, matching [`CloneProgressEvent`].
#[derive(Clone, Serialize)]
pub(super) struct LfsTransferProgressEvent {
    id: String,
    #[serde(flatten)]
    progress: LfsTransferProgress,
}

/// Local Git LFS status for a repository: tracked `.gitattributes` patterns,
/// pointer objects, and `.git/lfs/objects` cache statistics. Enforces repository trust.
#[tauri::command(async)]
pub async fn cmd_lfs_status(repo_path: String) -> Result<LfsStatus, IpcError> {
    off_thread(move || crate::engine::lfs::status(&repo_path)).await
}

/// Executes a state-changing or credential-reading Git LFS action (`pull`, `fetch`,
/// `push`, `track`, `untrack`, `lock`, `unlock`, `list_locks`, `prune`).
///
/// Enforces `validate_repo`, `repo_mutation_lock`, and `harness::guard` before reading
/// credentials, writing `.gitattributes`, or mutating `.git/lfs/objects`.
#[tauri::command(async)]
pub async fn cmd_lfs_action(
    app: AppHandle,
    repo_path: String,
    action: LfsAction,
    progress_id: Option<String>,
) -> Result<Guarded<LfsActionResult>, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let mut on_progress = |progress: &LfsTransferProgress| {
            if let Some(id) = &progress_id {
                let event = LfsTransferProgressEvent {
                    id: id.clone(),
                    progress: progress.clone(),
                };
                if let Err(error) = app.emit("lfs-transfer-progress", event) {
                    log::debug!("lfs transfer progress event not delivered: {error}");
                }
            }
        };
        let (policy, output) = crate::engine::lfs::execute_action_with(
            &repo_path,
            &action,
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
            &mut on_progress,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Returns an inline preview for a Git LFS pointer object after verifying its SHA-256 digest.
///
/// When `fetch_if_missing` is `true` and the object is not yet cached locally, enforces
/// `harness::guard` (`git lfs fetch --include <path>`) and `repo_mutation_lock` before
/// reading credentials or mutating `.git/lfs/objects`.
#[tauri::command(async)]
pub async fn cmd_lfs_smudge_preview(
    repo_path: String,
    path: String,
    oid: Option<String>,
    size: Option<u64>,
    fetch_if_missing: Option<bool>,
) -> Result<LfsPreview, IpcError> {
    off_thread(move || {
        crate::engine::lfs::smudge_preview_with(
            &repo_path,
            &path,
            oid.as_deref(),
            size,
            fetch_if_missing.unwrap_or(false),
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
        )
    })
    .await
}
