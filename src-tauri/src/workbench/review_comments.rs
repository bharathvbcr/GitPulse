//! Durable local diff review threads stored in the host workbench SQLite
//! profile database (`diff_review_comments`), plus host-side overflow review
//! bundle artifacts for large agent dispatches.
//!
//! These comments live alongside the workbench tables in the profile SQLite
//! file without altering vendored `dc-store`'s `WORKBENCH_SCHEMA`, so existing
//! profiles upgrade cleanly and survive reloads, restarts, WebView storage
//! clears, and multi-window sessions.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "gui")]
use tauri::{Emitter, State};

use super::{is_record_id, WorkbenchError, WorkbenchState};

/// Event emitted whenever a review comment scope changes so all open windows
/// stay synchronized.
#[cfg(feature = "gui")]
pub const REVIEW_COMMENTS_CHANGED_EVENT: &str = "review-comments-changed";

const MAX_SCOPE_KEY_BYTES: usize = 512;
const MAX_REPO_PATH_BYTES: usize = 4096;
const MAX_FILE_PATH_BYTES: usize = 4096;
const MAX_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_NOTE_BYTES: usize = 16 * 1024;
const MAX_BUNDLE_CONTENT_BYTES: usize = 512 * 1024;
const MAX_COMMENTS_PER_SCOPE: usize = 1000;

static NEXT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

const REVIEW_COMMENTS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS diff_review_comments (
    id TEXT PRIMARY KEY,
    scope_key TEXT NOT NULL,
    repo_path TEXT NOT NULL DEFAULT '',
    run_id TEXT,
    file_path TEXT NOT NULL,
    start_line INTEGER NOT NULL CHECK(start_line >= 1),
    end_line INTEGER NOT NULL CHECK(end_line >= start_line),
    side TEXT NOT NULL CHECK(side IN ('old', 'new', 'ctx')),
    snippet TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL,
    resolved INTEGER NOT NULL DEFAULT 0 CHECK(resolved IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS diff_review_comments_scope_idx
    ON diff_review_comments(scope_key, created_at, id);
CREATE INDEX IF NOT EXISTS diff_review_comments_repo_idx
    ON diff_review_comments(repo_path, scope_key);
CREATE INDEX IF NOT EXISTS diff_review_comments_run_idx
    ON diff_review_comments(run_id) WHERE run_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS diff_review_comments_file_idx
    ON diff_review_comments(scope_key, file_path, start_line);
"#;

/// A single anchored local diff review comment persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffReviewComment {
    pub id: String,
    pub scope_key: String,
    pub repo_path: String,
    pub run_id: Option<String>,
    pub file_path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub side: String,
    pub snippet: String,
    pub note: String,
    pub resolved: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Input payload for creating a new anchored review comment.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddReviewCommentPayload {
    pub id: Option<String>,
    pub scope_key: String,
    #[serde(default)]
    pub repo_path: String,
    pub run_id: Option<String>,
    pub file_path: String,
    pub start_line: i64,
    pub end_line: Option<i64>,
    pub side: Option<String>,
    #[serde(default)]
    pub snippet: String,
    pub note: String,
}

/// Metadata returned when an oversized review batch is written as a host-side
/// markdown artifact linked to the review scope / workbench run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewBundleArtifact {
    pub path: String,
    pub bytes: usize,
    pub run_id: Option<String>,
}

/// Idempotently creates the `diff_review_comments` table and its indexes in
/// the workbench profile SQLite database.
pub(crate) fn ensure_schema(conn: &Connection) -> Result<(), WorkbenchError> {
    conn.execute_batch(REVIEW_COMMENTS_SCHEMA_SQL)
        .map_err(|e| WorkbenchError::new("store_error", format!("review comments schema: {e}")))
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn generate_id(now_ms: i64) -> String {
    let seq = NEXT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("rc-{now_ms}-{}-{seq:06x}", std::process::id())
}

fn validate_no_nul(value: &str, field: &str) -> Result<(), WorkbenchError> {
    if value.as_bytes().contains(&0) {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{field} cannot contain NUL bytes"),
        ));
    }
    Ok(())
}

fn validate_scope_key(scope_key: &str) -> Result<&str, WorkbenchError> {
    let trimmed = scope_key.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCOPE_KEY_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("scopeKey must be 1..={MAX_SCOPE_KEY_BYTES} bytes"),
        ));
    }
    validate_no_nul(trimmed, "scopeKey")?;
    Ok(trimmed)
}

fn validate_id(id: &str) -> Result<&str, WorkbenchError> {
    if !is_record_id(id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "comment id must be a non-empty ASCII record identifier",
        ));
    }
    Ok(id)
}

fn validate_file_path(file_path: &str) -> Result<&str, WorkbenchError> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FILE_PATH_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("filePath must be 1..={MAX_FILE_PATH_BYTES} bytes"),
        ));
    }
    validate_no_nul(trimmed, "filePath")?;
    Ok(trimmed)
}

fn validate_repo_path(repo_path: &str) -> Result<&str, WorkbenchError> {
    if repo_path.len() > MAX_REPO_PATH_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("repoPath exceeds {MAX_REPO_PATH_BYTES} bytes"),
        ));
    }
    validate_no_nul(repo_path, "repoPath")?;
    Ok(repo_path)
}

fn validate_run_id(run_id: Option<&str>) -> Result<Option<String>, WorkbenchError> {
    match run_id.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(id) => {
            if !is_record_id(id) {
                return Err(WorkbenchError::new(
                    "invalid_input",
                    "runId must be a valid ASCII record identifier",
                ));
            }
            Ok(Some(id.to_owned()))
        }
    }
}

fn validate_note(note: &str) -> Result<String, WorkbenchError> {
    let trimmed = note.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NOTE_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("note must be 1..={MAX_NOTE_BYTES} bytes"),
        ));
    }
    validate_no_nul(trimmed, "note")?;
    Ok(trimmed.to_owned())
}

fn validate_snippet(snippet: &str) -> Result<String, WorkbenchError> {
    let trimmed = snippet.trim();
    if trimmed.len() > MAX_SNIPPET_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("snippet exceeds {MAX_SNIPPET_BYTES} bytes"),
        ));
    }
    validate_no_nul(trimmed, "snippet")?;
    Ok(trimmed.to_owned())
}

fn validate_side(side: Option<&str>) -> Result<&'static str, WorkbenchError> {
    match side.unwrap_or("new") {
        "old" => Ok("old"),
        "new" => Ok("new"),
        "ctx" => Ok("ctx"),
        other => Err(WorkbenchError::new(
            "invalid_input",
            format!("invalid review comment side {other:?}"),
        )),
    }
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DiffReviewComment> {
    let resolved_int: i64 = row.get(10)?;
    Ok(DiffReviewComment {
        id: row.get(0)?,
        scope_key: row.get(1)?,
        repo_path: row.get(2)?,
        run_id: row.get(3)?,
        file_path: row.get(4)?,
        start_line: row.get(5)?,
        end_line: row.get(6)?,
        side: row.get(7)?,
        snippet: row.get(8)?,
        note: row.get(9)?,
        resolved: resolved_int != 0,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

/// Lists all review comments for `scope_key`, ordered chronologically.
pub fn list(
    state: &WorkbenchState,
    scope_key: &str,
) -> Result<Vec<DiffReviewComment>, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    state.with_store(|store| {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT id, scope_key, repo_path, run_id, file_path, start_line, end_line,
                        side, snippet, note, resolved, created_at, updated_at
                 FROM diff_review_comments
                 WHERE scope_key = ?1
                 ORDER BY created_at ASC, id ASC
                 LIMIT ?2",
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        let rows = stmt
            .query_map(params![scope_key, MAX_COMMENTS_PER_SCOPE as i64], map_row)
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| WorkbenchError::new("store_error", e.to_string()))?);
        }
        Ok(out)
    })
}

/// Inserts a new review comment and returns the persisted record.
pub fn add(
    state: &WorkbenchState,
    input: AddReviewCommentPayload,
) -> Result<DiffReviewComment, WorkbenchError> {
    let scope_key = validate_scope_key(&input.scope_key)?.to_owned();
    let repo_path = validate_repo_path(&input.repo_path)?.to_owned();
    let run_id = validate_run_id(input.run_id.as_deref())?;
    let file_path = validate_file_path(&input.file_path)?.to_owned();
    let note = validate_note(&input.note)?;
    let snippet = validate_snippet(&input.snippet)?;
    let side = validate_side(input.side.as_deref())?.to_owned();
    if input.start_line < 1 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "startLine must be >= 1",
        ));
    }
    let start_line = input.start_line;
    let end_line = input.end_line.unwrap_or(start_line).max(start_line);
    let now = now_millis();
    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(client_id) => validate_id(client_id)?.to_owned(),
        None => generate_id(now),
    };

    let comment = DiffReviewComment {
        id,
        scope_key,
        repo_path,
        run_id,
        file_path,
        start_line,
        end_line,
        side,
        snippet,
        note,
        resolved: false,
        created_at: now,
        updated_at: now,
    };

    state.with_store(|store| {
        let count: i64 = store
            .connection()
            .query_row(
                "SELECT count(*) FROM diff_review_comments WHERE scope_key = ?1",
                params![&comment.scope_key],
                |r| r.get(0),
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        if count >= MAX_COMMENTS_PER_SCOPE as i64 {
            return Err(WorkbenchError::new(
                "limit_exceeded",
                format!("scope already has the maximum {MAX_COMMENTS_PER_SCOPE} review comments"),
            ));
        }
        store
            .connection()
            .execute(
                "INSERT INTO diff_review_comments (
                    id, scope_key, repo_path, run_id, file_path, start_line, end_line,
                    side, snippet, note, resolved, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?12)",
                params![
                    &comment.id,
                    &comment.scope_key,
                    &comment.repo_path,
                    &comment.run_id,
                    &comment.file_path,
                    comment.start_line,
                    comment.end_line,
                    &comment.side,
                    &comment.snippet,
                    &comment.note,
                    comment.created_at,
                    comment.updated_at,
                ],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(comment)
    })
}

/// Updates the note text of an existing review comment.
pub fn update(
    state: &WorkbenchState,
    scope_key: &str,
    id: &str,
    note: &str,
) -> Result<DiffReviewComment, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    let id = validate_id(id)?;
    let note = validate_note(note)?;
    let updated_at = now_millis();

    state.with_store(|store| {
        let changed = store
            .connection()
            .execute(
                "UPDATE diff_review_comments
                 SET note = ?1, updated_at = ?2
                 WHERE scope_key = ?3 AND id = ?4",
                params![&note, updated_at, scope_key, id],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        if changed == 0 {
            return Err(WorkbenchError::new(
                "not_found",
                "review comment does not exist",
            ));
        }
        store
            .connection()
            .query_row(
                "SELECT id, scope_key, repo_path, run_id, file_path, start_line, end_line,
                        side, snippet, note, resolved, created_at, updated_at
                 FROM diff_review_comments
                 WHERE scope_key = ?1 AND id = ?2",
                params![scope_key, id],
                map_row,
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
    })
}

/// Toggles or explicitly sets the resolved state of a review comment.
pub fn toggle_resolved(
    state: &WorkbenchState,
    scope_key: &str,
    id: &str,
    resolved: Option<bool>,
) -> Result<DiffReviewComment, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    let id = validate_id(id)?;
    let updated_at = now_millis();

    state.with_store(|store| {
        let current: Option<i64> = store
            .connection()
            .query_row(
                "SELECT resolved FROM diff_review_comments WHERE scope_key = ?1 AND id = ?2",
                params![scope_key, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        let Some(current) = current else {
            return Err(WorkbenchError::new(
                "not_found",
                "review comment does not exist",
            ));
        };
        let next_resolved: i64 = match resolved {
            Some(flag) => i64::from(flag),
            None => i64::from(current == 0),
        };
        store
            .connection()
            .execute(
                "UPDATE diff_review_comments
                 SET resolved = ?1, updated_at = ?2
                 WHERE scope_key = ?3 AND id = ?4",
                params![next_resolved, updated_at, scope_key, id],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        store
            .connection()
            .query_row(
                "SELECT id, scope_key, repo_path, run_id, file_path, start_line, end_line,
                        side, snippet, note, resolved, created_at, updated_at
                 FROM diff_review_comments
                 WHERE scope_key = ?1 AND id = ?2",
                params![scope_key, id],
                map_row,
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
    })
}

/// Deletes a single review comment by `(scope_key, id)`.
pub fn remove(state: &WorkbenchState, scope_key: &str, id: &str) -> Result<bool, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    let id = validate_id(id)?;
    state.with_store(|store| {
        let deleted = store
            .connection()
            .execute(
                "DELETE FROM diff_review_comments WHERE scope_key = ?1 AND id = ?2",
                params![scope_key, id],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(deleted > 0)
    })
}

/// Deletes all review comments in `scope_key`, returning the deleted row count.
pub fn clear_scope(state: &WorkbenchState, scope_key: &str) -> Result<u64, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    state.with_store(|store| {
        let deleted = store
            .connection()
            .execute(
                "DELETE FROM diff_review_comments WHERE scope_key = ?1",
                params![scope_key],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(deleted as u64)
    })
}

fn sanitize_filename_part(raw: &str, max_len: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(max_len)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "review".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn bundles_dir(state: &WorkbenchState) -> Result<PathBuf, WorkbenchError> {
    let profile = state.profile_path()?;
    let parent = profile.parent().ok_or_else(|| {
        WorkbenchError::new("store_error", "profile path has no parent directory")
    })?;
    Ok(parent.join("review-bundles"))
}

/// Persists a full markdown review bundle next to the workbench profile so
/// oversized agent prompts can cite an on-disk path instead of silently
/// dropping feedback past `AGENT_MESSAGE_MAX_BYTES`.
pub fn write_bundle(
    state: &WorkbenchState,
    scope_key: &str,
    repo_path: &str,
    run_id: Option<&str>,
    label: Option<&str>,
    content: &str,
) -> Result<ReviewBundleArtifact, WorkbenchError> {
    let scope_key = validate_scope_key(scope_key)?;
    let _repo_path = validate_repo_path(repo_path)?;
    let run_id = validate_run_id(run_id)?;
    if content.trim().is_empty() || content.len() > MAX_BUNDLE_CONTENT_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("bundle content must be 1..={MAX_BUNDLE_CONTENT_BYTES} bytes"),
        ));
    }
    validate_no_nul(content, "content")?;
    let dir = bundles_dir(state)?;
    std::fs::create_dir_all(&dir).map_err(|e| {
        WorkbenchError::new("store_error", format!("create review-bundles dir: {e}"))
    })?;

    let now = now_millis();
    let seq = NEXT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let prefix = if let Some(ref rid) = run_id {
        format!("run-{}", sanitize_filename_part(rid, 32))
    } else if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
        sanitize_filename_part(lbl, 32)
    } else {
        sanitize_filename_part(scope_key, 32)
    };
    let file_path = dir.join(format!("{prefix}-{now}-{seq:04x}.md"));
    std::fs::write(&file_path, content.as_bytes())
        .map_err(|e| WorkbenchError::new("store_error", format!("write review bundle: {e}")))?;

    Ok(ReviewBundleArtifact {
        path: file_path.to_string_lossy().into_owned(),
        bytes: content.len(),
        run_id,
    })
}

#[cfg(feature = "gui")]
fn emit_changed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, scope_key: &str) {
    if let Err(error) = app.emit(
        REVIEW_COMMENTS_CHANGED_EVENT,
        json!({ "scopeKey": scope_key }),
    ) {
        log::warn!(target: "workbench", "review-comments-changed emit failed: {error}");
    }
}

/// Lists all persisted diff review comments for `scope_key`.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_list(
    state: State<'_, WorkbenchState>,
    scope_key: String,
) -> Result<Vec<DiffReviewComment>, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        list(&state, &scope_key)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))?
}

/// Adds a new anchored diff review comment and notifies open windows.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_add(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    input: AddReviewCommentPayload,
) -> Result<DiffReviewComment, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let created = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        add(&state, input)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    emit_changed(&app, &created.scope_key);
    Ok(created)
}

/// Updates an existing diff review comment note and notifies open windows.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_update(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    scope_key: String,
    id: String,
    note: String,
) -> Result<DiffReviewComment, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        update(&state, &scope_key, &id, &note)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    emit_changed(&app, &updated.scope_key);
    Ok(updated)
}

/// Toggles or sets the resolved status of a review comment and notifies open windows.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_toggle_resolved(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    scope_key: String,
    id: String,
    resolved: Option<bool>,
) -> Result<DiffReviewComment, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        toggle_resolved(&state, &scope_key, &id, resolved)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    emit_changed(&app, &updated.scope_key);
    Ok(updated)
}

/// Removes a single review comment and notifies open windows.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_remove(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    scope_key: String,
    id: String,
) -> Result<bool, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let emit_scope = scope_key.clone();
    let removed = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        remove(&state, &scope_key, &id)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    if removed {
        emit_changed(&app, &emit_scope);
    }
    Ok(removed)
}

/// Clears all review comments for `scope_key` and notifies open windows.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_clear_scope(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    scope_key: String,
) -> Result<u64, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let emit_scope = scope_key.clone();
    let cleared = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        clear_scope(&state, &scope_key)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    if cleared > 0 {
        emit_changed(&app, &emit_scope);
    }
    Ok(cleared)
}

/// Writes an overflow review bundle markdown file linked to the current scope
/// or workbench run.
#[cfg(feature = "gui")]
#[tauri::command]
pub async fn cmd_review_comments_write_bundle(
    state: State<'_, WorkbenchState>,
    scope_key: String,
    repo_path: String,
    run_id: Option<String>,
    label: Option<String>,
    content: String,
) -> Result<ReviewBundleArtifact, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        write_bundle(
            &state,
            &scope_key,
            &repo_path,
            run_id.as_deref(),
            label.as_deref(),
            &content,
        )
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;

    fn state_on(path: &Path) -> WorkbenchState {
        WorkbenchState(Arc::new(super::super::Inner {
            path: Some(path.to_path_buf()),
            ..super::super::Inner::default()
        }))
    }

    #[test]
    fn crud_round_trip_survives_reopen_and_isolates_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("workbench.sqlite");
        let scope_a = "diff:/repo/a|HEAD|main";
        let scope_b = "pr:/repo/a:42:deadbeef";

        let state = state_on(&profile);
        let c1 = add(
            &state,
            AddReviewCommentPayload {
                id: Some("cmt-one".into()),
                scope_key: scope_a.into(),
                repo_path: "/repo/a".into(),
                run_id: Some("run_123".into()),
                file_path: "src/lib.rs".into(),
                start_line: 10,
                end_line: Some(14),
                side: Some("new".into()),
                snippet: "+ let x = 1;".into(),
                note: "Rename x to count.".into(),
            },
        )
        .unwrap();
        assert_eq!(c1.id, "cmt-one");
        assert!(!c1.resolved);
        assert_eq!(c1.run_id.as_deref(), Some("run_123"));

        let c2 = add(
            &state,
            AddReviewCommentPayload {
                id: None,
                scope_key: scope_b.into(),
                repo_path: "/repo/a".into(),
                run_id: None,
                file_path: "src/other.rs".into(),
                start_line: 5,
                end_line: None,
                side: Some("old".into()),
                snippet: "- old()".into(),
                note: "Keep fallback.".into(),
            },
        )
        .unwrap();
        assert_eq!(c2.end_line, 5);
        assert_eq!(c2.side, "old");

        // Update and toggle resolved.
        let edited = update(&state, scope_a, &c1.id, "Rename x to item_count.").unwrap();
        assert_eq!(edited.note, "Rename x to item_count.");
        assert!(edited.updated_at >= c1.created_at);

        let resolved = toggle_resolved(&state, scope_a, &c1.id, None).unwrap();
        assert!(resolved.resolved);
        let reopened = toggle_resolved(&state, scope_a, &c1.id, Some(false)).unwrap();
        assert!(!reopened.resolved);

        // Drop state completely to simulate full app restart / WebView reset.
        drop(state);

        let reopened_state = state_on(&profile);
        let list_a = list(&reopened_state, scope_a).unwrap();
        assert_eq!(list_a.len(), 1);
        assert_eq!(list_a[0].id, "cmt-one");
        assert_eq!(list_a[0].note, "Rename x to item_count.");
        assert_eq!(list_a[0].run_id.as_deref(), Some("run_123"));
        assert!(!list_a[0].resolved);

        let list_b = list(&reopened_state, scope_b).unwrap();
        assert_eq!(list_b.len(), 1);
        assert_eq!(list_b[0].id, c2.id);

        assert!(remove(&reopened_state, scope_a, &c1.id).unwrap());
        assert!(!remove(&reopened_state, scope_a, &c1.id).unwrap());
        assert!(list(&reopened_state, scope_a).unwrap().is_empty());
        assert_eq!(clear_scope(&reopened_state, scope_b).unwrap(), 1);
        assert!(list(&reopened_state, scope_b).unwrap().is_empty());
    }

    #[test]
    fn validates_bounds_and_rejects_invalid_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("workbench.sqlite");
        let state = state_on(&profile);

        // Empty note rejected.
        let err = add(
            &state,
            AddReviewCommentPayload {
                id: None,
                scope_key: "diff:repo".into(),
                repo_path: "/repo".into(),
                run_id: None,
                file_path: "a.ts".into(),
                start_line: 1,
                end_line: None,
                side: Some("new".into()),
                snippet: "".into(),
                note: "   ".into(),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_input");

        // Invalid side rejected.
        let err = add(
            &state,
            AddReviewCommentPayload {
                id: None,
                scope_key: "diff:repo".into(),
                repo_path: "/repo".into(),
                run_id: None,
                file_path: "a.ts".into(),
                start_line: 1,
                end_line: None,
                side: Some("both".into()),
                snippet: "".into(),
                note: "hi".into(),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_input");

        // NUL byte in file_path rejected.
        let err = add(
            &state,
            AddReviewCommentPayload {
                id: None,
                scope_key: "diff:repo".into(),
                repo_path: "/repo".into(),
                run_id: None,
                file_path: "a\0b.ts".into(),
                start_line: 1,
                end_line: None,
                side: Some("new".into()),
                snippet: "".into(),
                note: "hi".into(),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_input");

        // Oversized note rejected.
        let err = add(
            &state,
            AddReviewCommentPayload {
                id: None,
                scope_key: "diff:repo".into(),
                repo_path: "/repo".into(),
                run_id: None,
                file_path: "a.ts".into(),
                start_line: 1,
                end_line: None,
                side: Some("new".into()),
                snippet: "".into(),
                note: "x".repeat(MAX_NOTE_BYTES + 1),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_input");
    }

    #[test]
    fn writes_run_linked_review_bundle_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("workbench.sqlite");
        let state = state_on(&profile);
        let markdown = "# Review Bundle\n\n1. src/a.ts:12\nNote: Fix edge case.\n";

        let artifact = write_bundle(
            &state,
            "diff:/repo|HEAD|main",
            "/repo",
            Some("run_abc123"),
            Some("feature/fix"),
            markdown,
        )
        .unwrap();

        assert_eq!(artifact.run_id.as_deref(), Some("run_abc123"));
        assert_eq!(artifact.bytes, markdown.len());
        let saved = std::fs::read_to_string(&artifact.path).unwrap();
        assert_eq!(saved, markdown);
        assert!(artifact.path.contains("review-bundles"));
        assert!(artifact.path.contains("run-run_abc123"));
    }
}
