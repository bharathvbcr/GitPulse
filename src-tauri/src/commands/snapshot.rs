//! Quarantined snapshot import commands (ungated primary quarantine core).
//!
//! Every command enforces repository trust inside [`crate::snapshot`], and there
//! is deliberately no MCP counterpart: accepting a snapshot is a person's
//! decision confirmed through a native OS dialog.

use super::*;
use crate::snapshot::{
    self, AcceptOutcome, ExportResult, ImportOptions, QuarantineEntry, SnapshotReview,
};

/// The native file panel for choosing a snapshot bundle; `None` when cancelled.
#[tauri::command(async)]
pub async fn cmd_snapshot_pick_bundle() -> Result<Option<String>, IpcError> {
    off_thread(move || {
        Ok(rfd::FileDialog::new()
            .set_title("Select a snapshot bundle")
            .add_filter("Git bundle", &["bundle"])
            .pick_file()
            .map(|path| path.to_string_lossy().into_owned()))
    })
    .await
}

/// Cuts the local branch `lane` into a bundle at `output_path`, relative to
/// `base`, with its manifest beside it.
#[tauri::command(async)]
pub async fn cmd_snapshot_export(
    repo_path: String,
    lane: String,
    base: String,
    output_path: String,
) -> Result<ExportResult, IpcError> {
    off_thread(move || {
        snapshot::export(&repo_path, &lane, &base, std::path::Path::new(&output_path))
    })
    .await
}

/// Verifies a bundle and fetches it into quarantine; returns its review.
#[tauri::command(async)]
pub async fn cmd_snapshot_import(
    repo_path: String,
    bundle_path: String,
) -> Result<SnapshotReview, IpcError> {
    off_thread(move || {
        snapshot::import(
            &repo_path,
            std::path::Path::new(&bundle_path),
            ImportOptions::default(),
        )
    })
    .await
}

/// The snapshots waiting in quarantine.
#[tauri::command(async)]
pub async fn cmd_snapshot_list(repo_path: String) -> Result<Vec<QuarantineEntry>, IpcError> {
    off_thread(move || snapshot::list(&repo_path)).await
}

/// The review of one quarantined snapshot.
#[tauri::command(async)]
pub async fn cmd_snapshot_review(
    repo_path: String,
    id: String,
) -> Result<SnapshotReview, IpcError> {
    off_thread(move || snapshot::review(&repo_path, &id)).await
}

/// Moves a local branch to a quarantined snapshot, fast-forward only, after an
/// OS confirmation. Never touches the working tree.
#[tauri::command(async)]
pub async fn cmd_snapshot_accept(
    repo_path: String,
    id: String,
    branch: String,
) -> Result<AcceptOutcome, IpcError> {
    off_thread(move || snapshot::accept(&repo_path, &id, &branch, &crate::desktop::confirm::native))
        .await
}

/// Deletes a quarantined snapshot's refs.
#[tauri::command(async)]
pub async fn cmd_snapshot_reject(repo_path: String, id: String) -> Result<(), IpcError> {
    off_thread(move || snapshot::reject(&repo_path, &id)).await
}
