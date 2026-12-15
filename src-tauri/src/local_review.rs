//! Durable SQLite-backed store for local diff review comments and
//! content-hashed viewed-file records.
//!
//! Shared between the Waylode desktop app (Tauri IPC commands) and the
//! `waylode-mcp` server process. Uses WAL mode (`crate::engine::sqlite_wal::enter_wal`)
//! and a 5-second busy timeout so concurrent reads from `waylode-mcp` and
//! writes from desktop windows never fail with `SQLITE_BUSY`.
//!
//! Every entry point enforces repository trust (`crate::repository_trust`) and
//! canonicalizes `repo_path` before reading or writing records.

use crate::ipc_error::CommandError;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DB_FILE_NAME: &str = "local-reviews.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
const WAL_PATIENCE: Duration = Duration::from_secs(5);
const ENV_DB_OVERRIDE: &str = "WAYLODE_LOCAL_REVIEWS_DB";

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalReviewComment {
    pub id: String,
    pub repo_path: String,
    pub scope_key: String,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AddLocalReviewCommentInput {
    #[serde(default)]
    pub id: Option<String>,
    pub repo_path: String,
    pub scope_key: String,
    pub file_path: String,
    pub start_line: i64,
    #[serde(default)]
    pub end_line: Option<i64>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalViewedFile {
    pub repo_path: String,
    pub scope_key: String,
    pub file_path: String,
    pub content_hash: String,
    pub viewed_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolveReviewCommentsResult {
    pub repo_path: String,
    pub resolved: bool,
    pub updated_ids: Vec<String>,
    pub missing_ids: Vec<String>,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn next_comment_id() -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("rc-{}-{pid}-{seq}", now_millis())
}

fn normalize_side(side: Option<&str>) -> String {
    match side.map(str::trim) {
        Some("old") => "old".to_string(),
        Some("ctx") => "ctx".to_string(),
        _ => "new".to_string(),
    }
}

/// Resolves the default SQLite path shared by the desktop app and `waylode-mcp`.
pub fn default_db_path() -> Result<PathBuf, CommandError> {
    if let Some(override_path) = std::env::var_os(ENV_DB_OVERRIDE) {
        let path = PathBuf::from(override_path);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    let dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| CommandError::plain("unable to resolve Waylode config directory"))?;
    Ok(dir.join(DB_FILE_NAME))
}

/// Enforces repository trust and returns the canonicalized `repo_path` string.
///
/// Write operations require explicit trust (`repository_trust::require`);
/// read operations allow inert repositories (`repository_trust::require_git_safe`)
/// while still refusing hostile/untrusted repositories.
pub fn canonicalize_trusted_repo(repo_path: &str, write: bool) -> Result<String, CommandError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("repo_path must not be empty"));
    }
    let path = Path::new(trimmed);
    if write {
        crate::repository_trust::require(path)?;
    } else {
        crate::repository_trust::require_git_safe(path)?;
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| CommandError::plain(format!("cannot canonicalize repository path: {e}")))?;
    Ok(canonical.to_string_lossy().into_owned())
}

pub struct LocalReviewStore {
    conn: Connection,
}

impl LocalReviewStore {
    pub fn open(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CommandError::plain(format!("failed to create local review directory: {e}"))
                })?;
            }
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| CommandError::plain(format!("failed to open local review store: {e}")))?;

        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| CommandError::plain(format!("failed to set sqlite busy timeout: {e}")))?;
        crate::engine::sqlite_wal::enter_wal(&conn, WAL_PATIENCE)
            .map_err(|e| CommandError::plain(format!("failed to enable sqlite WAL mode: {e}")))?;

        let store = Self { conn };
        store.ensure_schema()?;
        Ok(store)
    }

    pub fn open_default() -> Result<Self, CommandError> {
        let path = default_db_path()?;
        Self::open(&path)
    }

    fn ensure_schema(&self) -> Result<(), CommandError> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS local_review_comments (
                    id TEXT PRIMARY KEY,
                    repo_path TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    start_line INTEGER NOT NULL,
                    end_line INTEGER NOT NULL,
                    side TEXT NOT NULL,
                    snippet TEXT NOT NULL,
                    note TEXT NOT NULL,
                    resolved INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_local_review_comments_scope
                    ON local_review_comments (repo_path, scope_key, file_path);

                CREATE TABLE IF NOT EXISTS local_viewed_files (
                    repo_path TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    viewed_at INTEGER NOT NULL,
                    PRIMARY KEY (repo_path, scope_key, file_path)
                );
                CREATE INDEX IF NOT EXISTS idx_local_viewed_files_scope
                    ON local_viewed_files (repo_path, scope_key, file_path);",
            )
            .map_err(|e| {
                CommandError::plain(format!("failed to initialize local review schema: {e}"))
            })
    }

    fn row_to_comment(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalReviewComment> {
        let resolved_int: i64 = row.get(9)?;
        Ok(LocalReviewComment {
            id: row.get(0)?,
            repo_path: row.get(1)?,
            scope_key: row.get(2)?,
            file_path: row.get(3)?,
            start_line: row.get(4)?,
            end_line: row.get(5)?,
            side: row.get(6)?,
            snippet: row.get(7)?,
            note: row.get(8)?,
            resolved: resolved_int != 0,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
        })
    }

    pub fn list_comments(
        &self,
        canonical_repo: &str,
        scope_key: Option<&str>,
        file_path: Option<&str>,
        include_resolved: bool,
    ) -> Result<Vec<LocalReviewComment>, CommandError> {
        let mut sql = String::from(
            "SELECT id, repo_path, scope_key, file_path, start_line, end_line, side, snippet, note, resolved, created_at, updated_at
             FROM local_review_comments
             WHERE repo_path = ?1",
        );
        let mut bind_values: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(canonical_repo.to_string())];

        if let Some(scope) = scope_key.filter(|s| !s.is_empty()) {
            bind_values.push(rusqlite::types::Value::Text(scope.to_string()));
            sql.push_str(&format!(" AND scope_key = ?{}", bind_values.len()));
        }
        if let Some(file) = file_path.filter(|f| !f.is_empty()) {
            bind_values.push(rusqlite::types::Value::Text(file.to_string()));
            sql.push_str(&format!(" AND file_path = ?{}", bind_values.len()));
        }
        if !include_resolved {
            sql.push_str(" AND resolved = 0");
        }
        sql.push_str(
            " ORDER BY file_path ASC, start_line ASC, end_line ASC, created_at ASC, id ASC",
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| CommandError::plain(format!("failed to prepare comment query: {e}")))?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(bind_values.iter()),
                Self::row_to_comment,
            )
            .map_err(|e| CommandError::plain(format!("failed to query review comments: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row.map_err(|e| {
                    CommandError::plain(format!("failed to read review comment: {e}"))
                })?,
            );
        }
        Ok(out)
    }

    pub fn add_comment(
        &mut self,
        canonical_repo: &str,
        input: AddLocalReviewCommentInput,
    ) -> Result<LocalReviewComment, CommandError> {
        let scope_key = input.scope_key.trim().to_string();
        let file_path = input.file_path.trim().to_string();
        let note = input.note.trim().to_string();
        if scope_key.is_empty() || file_path.is_empty() || note.is_empty() {
            return Err(CommandError::plain(
                "scope_key, file_path, and note must not be empty",
            ));
        }
        let start_line = input.start_line.max(1);
        let end_line = input.end_line.unwrap_or(start_line).max(start_line);
        let side = normalize_side(input.side.as_deref());
        let snippet = input.snippet.unwrap_or_default().trim().to_string();
        let id = input
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(next_comment_id);
        let now = now_millis();

        self.conn
            .execute(
                "INSERT INTO local_review_comments
                    (id, repo_path, scope_key, file_path, start_line, end_line, side, snippet, note, resolved, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
                params![
                    &id,
                    canonical_repo,
                    &scope_key,
                    &file_path,
                    start_line,
                    end_line,
                    &side,
                    &snippet,
                    &note,
                    now,
                    now,
                ],
            )
            .map_err(|e| CommandError::plain(format!("failed to insert review comment: {e}")))?;

        Ok(LocalReviewComment {
            id,
            repo_path: canonical_repo.to_string(),
            scope_key,
            file_path,
            start_line,
            end_line,
            side,
            snippet,
            note,
            resolved: false,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn update_comment(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
        id: &str,
        note: &str,
    ) -> Result<Option<LocalReviewComment>, CommandError> {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            let _ = self.delete_comment(canonical_repo, scope_key, id)?;
            return Ok(None);
        }
        let now = now_millis();
        let updated = self
            .conn
            .execute(
                "UPDATE local_review_comments
                 SET note = ?1, updated_at = ?2
                 WHERE repo_path = ?3 AND scope_key = ?4 AND id = ?5",
                params![trimmed, now, canonical_repo, scope_key, id],
            )
            .map_err(|e| CommandError::plain(format!("failed to update review comment: {e}")))?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_comment(canonical_repo, scope_key, id)
    }

    pub fn set_comment_resolved(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
        id: &str,
        resolved: bool,
    ) -> Result<Option<LocalReviewComment>, CommandError> {
        let now = now_millis();
        let resolved_int: i64 = if resolved { 1 } else { 0 };
        let updated = self
            .conn
            .execute(
                "UPDATE local_review_comments
                 SET resolved = ?1, updated_at = ?2
                 WHERE repo_path = ?3 AND scope_key = ?4 AND id = ?5",
                params![resolved_int, now, canonical_repo, scope_key, id],
            )
            .map_err(|e| CommandError::plain(format!("failed to resolve review comment: {e}")))?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_comment(canonical_repo, scope_key, id)
    }

    pub fn resolve_comments_by_ids(
        &mut self,
        canonical_repo: &str,
        ids: &[String],
        resolved: bool,
    ) -> Result<ResolveReviewCommentsResult, CommandError> {
        let now = now_millis();
        let resolved_int: i64 = if resolved { 1 } else { 0 };
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::plain(format!("failed to start transaction: {e}")))?;
        let mut updated_ids = Vec::new();
        let mut missing_ids = Vec::new();
        for raw_id in ids {
            let id = raw_id.trim();
            if id.is_empty() {
                continue;
            }
            let changed = tx
                .execute(
                    "UPDATE local_review_comments
                     SET resolved = ?1, updated_at = ?2
                     WHERE repo_path = ?3 AND id = ?4",
                    params![resolved_int, now, canonical_repo, id],
                )
                .map_err(|e| {
                    CommandError::plain(format!("failed to update review comment status: {e}"))
                })?;
            if changed > 0 {
                updated_ids.push(id.to_string());
            } else {
                missing_ids.push(id.to_string());
            }
        }
        tx.commit().map_err(|e| {
            CommandError::plain(format!("failed to commit resolve transaction: {e}"))
        })?;
        Ok(ResolveReviewCommentsResult {
            repo_path: canonical_repo.to_string(),
            resolved,
            updated_ids,
            missing_ids,
        })
    }

    pub fn delete_comment(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
        id: &str,
    ) -> Result<bool, CommandError> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM local_review_comments
                 WHERE repo_path = ?1 AND scope_key = ?2 AND id = ?3",
                params![canonical_repo, scope_key, id],
            )
            .map_err(|e| CommandError::plain(format!("failed to delete review comment: {e}")))?;
        Ok(deleted > 0)
    }

    pub fn clear_comments_scope(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
    ) -> Result<usize, CommandError> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM local_review_comments
                 WHERE repo_path = ?1 AND scope_key = ?2",
                params![canonical_repo, scope_key],
            )
            .map_err(|e| CommandError::plain(format!("failed to clear review scope: {e}")))?;
        Ok(deleted)
    }

    fn get_comment(
        &self,
        canonical_repo: &str,
        scope_key: &str,
        id: &str,
    ) -> Result<Option<LocalReviewComment>, CommandError> {
        self.conn
            .query_row(
                "SELECT id, repo_path, scope_key, file_path, start_line, end_line, side, snippet, note, resolved, created_at, updated_at
                 FROM local_review_comments
                 WHERE repo_path = ?1 AND scope_key = ?2 AND id = ?3",
                params![canonical_repo, scope_key, id],
                Self::row_to_comment,
            )
            .optional()
            .map_err(|e| CommandError::plain(format!("failed to fetch review comment: {e}")))
    }

    pub fn list_viewed_files(
        &self,
        canonical_repo: &str,
        scope_key: &str,
    ) -> Result<Vec<LocalViewedFile>, CommandError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT repo_path, scope_key, file_path, content_hash, viewed_at
                 FROM local_viewed_files
                 WHERE repo_path = ?1 AND scope_key = ?2
                 ORDER BY file_path ASC",
            )
            .map_err(|e| {
                CommandError::plain(format!("failed to prepare viewed files query: {e}"))
            })?;
        let rows = stmt
            .query_map(params![canonical_repo, scope_key], |row| {
                Ok(LocalViewedFile {
                    repo_path: row.get(0)?,
                    scope_key: row.get(1)?,
                    file_path: row.get(2)?,
                    content_hash: row.get(3)?,
                    viewed_at: row.get(4)?,
                })
            })
            .map_err(|e| CommandError::plain(format!("failed to query viewed files: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row.map_err(|e| CommandError::plain(format!("failed to read viewed file: {e}")))?,
            );
        }
        Ok(out)
    }

    pub fn set_viewed_file(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
        file_path: &str,
        content_hash: &str,
        viewed: bool,
    ) -> Result<(), CommandError> {
        let scope = scope_key.trim();
        let file = file_path.trim();
        if scope.is_empty() || file.is_empty() {
            return Err(CommandError::plain(
                "scope_key and file_path must not be empty",
            ));
        }
        if viewed {
            let now = now_millis();
            self.conn
                .execute(
                    "INSERT INTO local_viewed_files (repo_path, scope_key, file_path, content_hash, viewed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(repo_path, scope_key, file_path)
                     DO UPDATE SET content_hash = excluded.content_hash, viewed_at = excluded.viewed_at",
                    params![canonical_repo, scope, file, content_hash, now],
                )
                .map_err(|e| CommandError::plain(format!("failed to upsert viewed file: {e}")))?;
        } else {
            self.conn
                .execute(
                    "DELETE FROM local_viewed_files
                     WHERE repo_path = ?1 AND scope_key = ?2 AND file_path = ?3",
                    params![canonical_repo, scope, file],
                )
                .map_err(|e| CommandError::plain(format!("failed to delete viewed file: {e}")))?;
        }
        Ok(())
    }

    pub fn clear_viewed_files_scope(
        &mut self,
        canonical_repo: &str,
        scope_key: &str,
    ) -> Result<usize, CommandError> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM local_viewed_files
                 WHERE repo_path = ?1 AND scope_key = ?2",
                params![canonical_repo, scope_key],
            )
            .map_err(|e| CommandError::plain(format!("failed to clear viewed files scope: {e}")))?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wal_mode_and_comment_lifecycle_persist_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("local-reviews.sqlite");

        let mut store = LocalReviewStore::open(&db_path).unwrap();
        let mode: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");

        let c1 = store
            .add_comment(
                "/repo/a",
                AddLocalReviewCommentInput {
                    id: None,
                    repo_path: "/repo/a".into(),
                    scope_key: "diff:/repo/a\0\0".into(),
                    file_path: "src/b.ts".into(),
                    start_line: 20,
                    end_line: Some(25),
                    side: Some("new".into()),
                    snippet: Some("+ foo()".into()),
                    note: "Check edge case".into(),
                },
            )
            .unwrap();
        let c2 = store
            .add_comment(
                "/repo/a",
                AddLocalReviewCommentInput {
                    id: Some("custom-id".into()),
                    repo_path: "/repo/a".into(),
                    scope_key: "diff:/repo/a\0\0".into(),
                    file_path: "src/a.ts".into(),
                    start_line: 5,
                    end_line: None,
                    side: Some("old".into()),
                    snippet: None,
                    note: "Keep compat".into(),
                },
            )
            .unwrap();
        assert_eq!(c2.id, "custom-id");
        drop(store);

        // Reopen from disk to verify persistence and deterministic ordering.
        let mut reopened = LocalReviewStore::open(&db_path).unwrap();
        let list = reopened
            .list_comments("/repo/a", Some("diff:/repo/a\0\0"), None, false)
            .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].file_path, "src/a.ts");
        assert_eq!(list[1].file_path, "src/b.ts");

        // Update note and resolve c1.
        let updated = reopened
            .update_comment("/repo/a", "diff:/repo/a\0\0", &c1.id, "Updated note")
            .unwrap()
            .unwrap();
        assert_eq!(updated.note, "Updated note");

        let resolved = reopened
            .set_comment_resolved("/repo/a", "diff:/repo/a\0\0", &c1.id, true)
            .unwrap()
            .unwrap();
        assert!(resolved.resolved);

        // Unresolved listing excludes c1; include_resolved includes both.
        let unresolved = reopened
            .list_comments("/repo/a", None, None, false)
            .unwrap();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].id, "custom-id");

        let all = reopened.list_comments("/repo/a", None, None, true).unwrap();
        assert_eq!(all.len(), 2);

        // Resolve by IDs (MCP flow).
        let batch = reopened
            .resolve_comments_by_ids("/repo/a", &["custom-id".into(), "nonexistent".into()], true)
            .unwrap();
        assert_eq!(batch.updated_ids, vec!["custom-id".to_string()]);
        assert_eq!(batch.missing_ids, vec!["nonexistent".to_string()]);
        assert!(reopened
            .list_comments("/repo/a", None, None, false)
            .unwrap()
            .is_empty());

        // Delete & clear.
        assert!(reopened
            .delete_comment("/repo/a", "diff:/repo/a\0\0", &c1.id)
            .unwrap());
        assert_eq!(
            reopened
                .clear_comments_scope("/repo/a", "diff:/repo/a\0\0")
                .unwrap(),
            1
        );
    }

    #[test]
    fn viewed_files_store_content_hashes_and_clear_scope() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("local-reviews.sqlite");
        let mut store = LocalReviewStore::open(&db_path).unwrap();

        store
            .set_viewed_file("/repo/a", "scope-1", "src/main.rs", "hash-v1", true)
            .unwrap();
        let list = store.list_viewed_files("/repo/a", "scope-1").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content_hash, "hash-v1");

        // Updating hash overwrites in place.
        store
            .set_viewed_file("/repo/a", "scope-1", "src/main.rs", "hash-v2", true)
            .unwrap();
        let list = store.list_viewed_files("/repo/a", "scope-1").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content_hash, "hash-v2");

        // Unmarking removes row.
        store
            .set_viewed_file("/repo/a", "scope-1", "src/main.rs", "", false)
            .unwrap();
        assert!(store
            .list_viewed_files("/repo/a", "scope-1")
            .unwrap()
            .is_empty());

        store
            .set_viewed_file("/repo/a", "scope-1", "a.rs", "h1", true)
            .unwrap();
        store
            .set_viewed_file("/repo/a", "scope-1", "b.rs", "h2", true)
            .unwrap();
        assert_eq!(
            store
                .clear_viewed_files_scope("/repo/a", "scope-1")
                .unwrap(),
            2
        );
    }
}
