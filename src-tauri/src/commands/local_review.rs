//! Tauri IPC commands for durable local diff review comments, content-hashed
//! viewed-file records, and host-relayed dispatch from detached popout windows.

use super::off_thread;
use crate::ipc_error::IpcError;
use crate::local_review::{
    canonicalize_trusted_repo, AddLocalReviewCommentInput, LocalReviewComment, LocalReviewStore,
    LocalViewedFile,
};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

pub const REVIEW_COMMENTS_CHANGED_EVENT: &str = "review-comments-changed";
pub const REVIEW_DISPATCH_REQUEST_EVENT: &str = "review-dispatch-request";

fn emit_review_changed(app: &AppHandle, repo_path: &str, scope_key: &str, kind: &str) {
    if let Err(error) = app.emit(
        REVIEW_COMMENTS_CHANGED_EVENT,
        json!({
            "repoPath": repo_path,
            "scopeKey": scope_key,
            "kind": kind,
            "source": "local",
        }),
    ) {
        log::warn!(target: "local_review", "review-comments-changed emit failed: {error}");
    }
}

#[tauri::command]
pub async fn cmd_review_comments_list(
    repo_path: String,
    scope_key: Option<String>,
    include_resolved: Option<bool>,
) -> Result<Vec<LocalReviewComment>, IpcError> {
    off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, false)?;
        let store = LocalReviewStore::open_default()?;
        store.list_comments(
            &canonical,
            scope_key.as_deref(),
            None,
            include_resolved.unwrap_or(true),
        )
    })
    .await
    .map_err(Into::into)
}

#[tauri::command]
pub async fn cmd_review_comments_add(
    app: AppHandle,
    input: AddLocalReviewCommentInput,
) -> Result<LocalReviewComment, IpcError> {
    let created = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&input.repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        store.add_comment(&canonical, input)
    })
    .await
    .map_err(IpcError::from)?;
    emit_review_changed(&app, &created.repo_path, &created.scope_key, "comments");
    Ok(created)
}

#[tauri::command]
pub async fn cmd_review_comments_update(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
    id: String,
    note: String,
) -> Result<Option<LocalReviewComment>, IpcError> {
    let scope_for_emit = scope_key.clone();
    let (canonical, updated) = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        let updated = store.update_comment(&canonical, &scope_key, &id, &note)?;
        Ok((canonical, updated))
    })
    .await
    .map_err(IpcError::from)?;
    emit_review_changed(&app, &canonical, &scope_for_emit, "comments");
    Ok(updated)
}

#[tauri::command]
pub async fn cmd_review_comments_set_resolved(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
    id: String,
    resolved: bool,
) -> Result<Option<LocalReviewComment>, IpcError> {
    let scope_for_emit = scope_key.clone();
    let (canonical, updated) = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        let updated = store.set_comment_resolved(&canonical, &scope_key, &id, resolved)?;
        Ok((canonical, updated))
    })
    .await
    .map_err(IpcError::from)?;
    emit_review_changed(&app, &canonical, &scope_for_emit, "comments");
    Ok(updated)
}

#[tauri::command]
pub async fn cmd_review_comments_delete(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
    id: String,
) -> Result<bool, IpcError> {
    let scope_for_emit = scope_key.clone();
    let (canonical, deleted) = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        let deleted = store.delete_comment(&canonical, &scope_key, &id)?;
        Ok((canonical, deleted))
    })
    .await
    .map_err(IpcError::from)?;
    if deleted {
        emit_review_changed(&app, &canonical, &scope_for_emit, "comments");
    }
    Ok(deleted)
}

#[tauri::command]
pub async fn cmd_review_comments_clear_scope(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
) -> Result<usize, IpcError> {
    let scope_for_emit = scope_key.clone();
    let (canonical, deleted) = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        let deleted = store.clear_comments_scope(&canonical, &scope_key)?;
        Ok((canonical, deleted))
    })
    .await
    .map_err(IpcError::from)?;
    if deleted > 0 {
        emit_review_changed(&app, &canonical, &scope_for_emit, "comments");
    }
    Ok(deleted)
}

#[tauri::command]
pub async fn cmd_viewed_files_list(
    repo_path: String,
    scope_key: String,
) -> Result<Vec<LocalViewedFile>, IpcError> {
    off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, false)?;
        let store = LocalReviewStore::open_default()?;
        store.list_viewed_files(&canonical, &scope_key)
    })
    .await
    .map_err(Into::into)
}

#[tauri::command]
pub async fn cmd_viewed_files_set(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
    file_path: String,
    content_hash: Option<String>,
    viewed: bool,
) -> Result<(), IpcError> {
    let scope_for_emit = scope_key.clone();
    let canonical = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        store.set_viewed_file(
            &canonical,
            &scope_key,
            &file_path,
            content_hash.as_deref().unwrap_or(""),
            viewed,
        )?;
        Ok(canonical)
    })
    .await
    .map_err(IpcError::from)?;
    emit_review_changed(&app, &canonical, &scope_for_emit, "viewed");
    Ok(())
}

#[tauri::command]
pub async fn cmd_viewed_files_clear_scope(
    app: AppHandle,
    repo_path: String,
    scope_key: String,
) -> Result<usize, IpcError> {
    let scope_for_emit = scope_key.clone();
    let (canonical, deleted) = off_thread(move || {
        let canonical = canonicalize_trusted_repo(&repo_path, true)?;
        let mut store = LocalReviewStore::open_default()?;
        let deleted = store.clear_viewed_files_scope(&canonical, &scope_key)?;
        Ok((canonical, deleted))
    })
    .await
    .map_err(IpcError::from)?;
    if deleted > 0 {
        emit_review_changed(&app, &canonical, &scope_for_emit, "viewed");
    }
    Ok(deleted)
}

/// Relays a review-comment dispatch request from a detached popout window
/// (`PopoutShell`) to the main window so `sendToAgentFromPage` or
/// `composeMaviThread` runs there with delivery confirmation.
#[tauri::command]
pub async fn cmd_review_dispatch_to_main(
    app: AppHandle,
    repo_path: String,
    target: String,
    text: String,
    checkout: Option<String>,
) -> Result<bool, IpcError> {
    let normalized_target = match target.trim() {
        "mavi" => "mavi",
        "terminal" => "terminal",
        _ => {
            return Err(IpcError::from("target must be 'terminal' or 'mavi'"));
        }
    };
    if text.trim().is_empty() {
        return Ok(false);
    }
    let canonical = off_thread(move || canonicalize_trusted_repo(&repo_path, true))
        .await
        .map_err(IpcError::from)?;

    let Some(main_window) = app.get_webview_window("main") else {
        return Ok(false);
    };
    let _ = main_window.show();
    let _ = main_window.set_focus();
    app.emit_to(
        "main",
        REVIEW_DISPATCH_REQUEST_EVENT,
        json!({
            "repoPath": canonical,
            "target": normalized_target,
            "text": text,
            "checkout": checkout.unwrap_or_else(|| canonical.clone()),
        }),
    )
    .map_err(|e| IpcError::from(e.to_string()))?;
    Ok(true)
}
