//! Tauri IPC commands for persisted repo-scoped review sessions and oversized
//! Markdown agent handoff bundles.

use super::*;
use crate::diff::review_session::{self, PersistedReviewComment};
use std::collections::BTreeMap;

/// Loads all persisted review comment scopes for `repo_path`.
#[tauri::command(async)]
pub async fn cmd_review_session_load(
    repo_path: String,
) -> Result<BTreeMap<String, Vec<PersistedReviewComment>>, IpcError> {
    off_thread(move || review_session::load_review_session(&repo_path).map_err(CommandError::from))
        .await
}

/// Atomically persists the comment list for one `scope_key` in `repo_path`.
#[tauri::command(async)]
pub async fn cmd_review_session_save(
    repo_path: String,
    scope_key: String,
    comments: Vec<PersistedReviewComment>,
) -> Result<(), IpcError> {
    off_thread(move || {
        review_session::save_review_session(&repo_path, &scope_key, comments)
            .map_err(CommandError::from)
    })
    .await
}

/// Clears one `scope_key` (or the entire repo session when `scope_key` is `None`).
#[tauri::command(async)]
pub async fn cmd_review_session_clear(
    repo_path: String,
    scope_key: Option<String>,
) -> Result<(), IpcError> {
    off_thread(move || {
        review_session::clear_review_session(&repo_path, scope_key.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

/// Writes an oversized Markdown review bundle into the app-managed bundle directory
/// and returns its absolute path for single-turn agent handoff.
#[tauri::command(async)]
pub async fn cmd_review_session_write_bundle(
    repo_path: String,
    content: String,
    label: Option<String>,
) -> Result<String, IpcError> {
    off_thread(move || {
        review_session::write_review_bundle(&repo_path, &content, label.as_deref())
            .map_err(CommandError::from)
    })
    .await
}
