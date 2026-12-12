//! SQLite PR review cache and durable local inline draft comment store.
//!
//! Stores PR reviews, inline review threads, structured checks, and durable
//! local draft comments in the Waylode workbench profile SQLite database
//! (`workbench.sqlite`) using dedicated `pr_review_*` tables, without touching
//! vendored `dc-store` schemas.

use super::{intake, WorkbenchError};
use crate::github::{
    PullRequestCheck, PullRequestIssueComment, PullRequestReview, PullRequestReviewThread,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PR_REVIEW_CACHE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS pr_review_cache (
    repo_key TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_oid TEXT NOT NULL DEFAULT '',
    review_decision TEXT NOT NULL DEFAULT '',
    ci_status TEXT NOT NULL DEFAULT '',
    reviews_json TEXT NOT NULL DEFAULT '[]',
    comments_json TEXT NOT NULL DEFAULT '[]',
    synced_at INTEGER NOT NULL,
    PRIMARY KEY (repo_key, pr_number)
);

CREATE TABLE IF NOT EXISTS pr_review_threads (
    repo_key TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    thread_id TEXT NOT NULL,
    file_path TEXT NOT NULL DEFAULT '',
    line INTEGER,
    is_resolved INTEGER NOT NULL DEFAULT 0,
    thread_json TEXT NOT NULL,
    synced_at INTEGER NOT NULL,
    PRIMARY KEY (repo_key, pr_number, thread_id)
);
CREATE INDEX IF NOT EXISTS idx_pr_review_threads_lookup
    ON pr_review_threads (repo_key, pr_number, thread_id);

CREATE TABLE IF NOT EXISTS pr_review_checks (
    repo_key TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    check_name TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT '',
    conclusion TEXT NOT NULL DEFAULT '',
    details_url TEXT NOT NULL DEFAULT '',
    workflow_name TEXT NOT NULL DEFAULT '',
    synced_at INTEGER NOT NULL,
    PRIMARY KEY (repo_key, pr_number, check_name)
);

CREATE TABLE IF NOT EXISTS pr_review_drafts (
    id TEXT PRIMARY KEY,
    scope_key TEXT NOT NULL,
    repo_key TEXT NOT NULL DEFAULT '',
    pr_number INTEGER NOT NULL DEFAULT 0,
    file_path TEXT NOT NULL,
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    side TEXT NOT NULL DEFAULT 'new',
    snippet TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_review_drafts_scope
    ON pr_review_drafts (scope_key, file_path, start_line);
"#;

/// Cached snapshot of a PR's reviews, comments, threads, and checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPrReviewSnapshot {
    pub repo_key: String,
    pub pr_number: u64,
    pub head_oid: String,
    pub review_decision: String,
    pub ci_status: String,
    pub reviews: Vec<PullRequestReview>,
    pub comments: Vec<PullRequestIssueComment>,
    pub review_threads: Vec<PullRequestReviewThread>,
    pub checks: Vec<PullRequestCheck>,
    pub synced_at: i64,
}

/// Durable local inline draft comment persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewDraft {
    pub id: String,
    pub scope_key: String,
    #[serde(default)]
    pub repo_key: String,
    #[serde(default)]
    pub pr_number: u64,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub side: String,
    pub snippet: String,
    pub note: String,
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
thread_local! {
    static TEST_CACHE_DB_PATH: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn use_test_cache_db(path: &Path) -> impl Drop {
    TEST_CACHE_DB_PATH.with(|slot| *slot.borrow_mut() = Some(path.to_path_buf()));
    std::mem::DropGuard::new((), |()| {
        TEST_CACHE_DB_PATH.with(|slot| *slot.borrow_mut() = None)
    })
}

fn resolve_db_path() -> Result<PathBuf, WorkbenchError> {
    #[cfg(test)]
    if let Some(path) = TEST_CACHE_DB_PATH.with(|slot| slot.borrow().clone()) {
        return Ok(path);
    }
    intake::default_profile_path()
}

/// Opens the workbench profile SQLite database and ensures `pr_review_*` tables exist.
pub fn open_cache_db(path: &Path) -> Result<Connection, WorkbenchError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            WorkbenchError::new(
                "store_error",
                format!("failed to create workbench profile directory: {e}"),
            )
        })?;
    }
    let conn = Connection::open(path).map_err(|e| {
        WorkbenchError::new(
            "store_error",
            format!("failed to open workbench SQLite database: {e}"),
        )
    })?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    conn.execute_batch(PR_REVIEW_CACHE_DDL).map_err(|e| {
        WorkbenchError::new(
            "store_error",
            format!("failed to initialize PR review cache schema: {e}"),
        )
    })?;
    Ok(conn)
}

fn open_default_cache_db() -> Result<Connection, WorkbenchError> {
    let path = resolve_db_path()?;
    open_cache_db(&path)
}

/// Normalizes a repository path/key for cache lookup.
pub fn normalize_repo_key(repo_path: &str) -> String {
    std::fs::canonicalize(repo_path)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| repo_path.trim().to_string())
}

/// Persists a PR's reviews, comments, threads, and checks into SQLite.
pub fn sync_pr_snapshot_in(
    conn: &mut Connection,
    snapshot: &CachedPrReviewSnapshot,
) -> Result<(), WorkbenchError> {
    let synced_at = if snapshot.synced_at > 0 {
        snapshot.synced_at
    } else {
        now_unix_ms()
    };
    let reviews_json = serde_json::to_string(&snapshot.reviews)
        .map_err(|e| WorkbenchError::new("serialize_error", e.to_string()))?;
    let comments_json = serde_json::to_string(&snapshot.comments)
        .map_err(|e| WorkbenchError::new("serialize_error", e.to_string()))?;

    let tx = conn
        .transaction()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    tx.execute(
        "INSERT INTO pr_review_cache (repo_key, pr_number, head_oid, review_decision, ci_status, reviews_json, comments_json, synced_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(repo_key, pr_number) DO UPDATE SET
           head_oid = excluded.head_oid,
           review_decision = excluded.review_decision,
           ci_status = excluded.ci_status,
           reviews_json = excluded.reviews_json,
           comments_json = excluded.comments_json,
           synced_at = excluded.synced_at",
        params![
            snapshot.repo_key,
            snapshot.pr_number as i64,
            snapshot.head_oid,
            snapshot.review_decision,
            snapshot.ci_status,
            reviews_json,
            comments_json,
            synced_at,
        ],
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    tx.execute(
        "DELETE FROM pr_review_threads WHERE repo_key = ?1 AND pr_number = ?2",
        params![snapshot.repo_key, snapshot.pr_number as i64],
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    for thread in &snapshot.review_threads {
        let thread_json = serde_json::to_string(thread)
            .map_err(|e| WorkbenchError::new("serialize_error", e.to_string()))?;
        tx.execute(
            "INSERT OR REPLACE INTO pr_review_threads
                (repo_key, pr_number, thread_id, file_path, line, is_resolved, thread_json, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                snapshot.repo_key,
                snapshot.pr_number as i64,
                thread.id,
                thread.path,
                thread.line.map(|l| l as i64),
                if thread.is_resolved { 1i64 } else { 0i64 },
                thread_json,
                synced_at,
            ],
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    }

    tx.execute(
        "DELETE FROM pr_review_checks WHERE repo_key = ?1 AND pr_number = ?2",
        params![snapshot.repo_key, snapshot.pr_number as i64],
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    for check in &snapshot.checks {
        tx.execute(
            "INSERT OR REPLACE INTO pr_review_checks
                (repo_key, pr_number, check_name, status, conclusion, details_url, workflow_name, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                snapshot.repo_key,
                snapshot.pr_number as i64,
                check.name,
                check.status,
                check.conclusion,
                check.details_url,
                check.workflow_name,
                synced_at,
            ],
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    }

    tx.commit()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    Ok(())
}

/// Loads a cached PR review snapshot from SQLite if present.
pub fn load_pr_snapshot_in(
    conn: &Connection,
    repo_key: &str,
    pr_number: u64,
) -> Result<Option<CachedPrReviewSnapshot>, WorkbenchError> {
    let mut stmt = conn
        .prepare(
            "SELECT head_oid, review_decision, ci_status, reviews_json, comments_json, synced_at
             FROM pr_review_cache WHERE repo_key = ?1 AND pr_number = ?2",
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    let header: Option<(String, String, String, String, String, i64)> = stmt
        .query_row(params![repo_key, pr_number as i64], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .ok();

    let Some((head_oid, review_decision, ci_status, reviews_json, comments_json, synced_at)) =
        header
    else {
        return Ok(None);
    };

    let reviews: Vec<PullRequestReview> = serde_json::from_str(&reviews_json).unwrap_or_default();
    let comments: Vec<PullRequestIssueComment> =
        serde_json::from_str(&comments_json).unwrap_or_default();

    let mut thread_stmt = conn
        .prepare(
            "SELECT thread_json FROM pr_review_threads
             WHERE repo_key = ?1 AND pr_number = ?2
             ORDER BY is_resolved ASC, file_path ASC, line ASC, thread_id ASC",
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    let review_threads = thread_stmt
        .query_map(params![repo_key, pr_number as i64], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?
        .filter_map(|r| r.ok())
        .filter_map(|raw| serde_json::from_str::<PullRequestReviewThread>(&raw).ok())
        .collect();

    let mut check_stmt = conn
        .prepare(
            "SELECT check_name, status, conclusion, details_url, workflow_name
             FROM pr_review_checks
             WHERE repo_key = ?1 AND pr_number = ?2
             ORDER BY check_name ASC",
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    let checks = check_stmt
        .query_map(params![repo_key, pr_number as i64], |row| {
            Ok(PullRequestCheck {
                name: row.get(0)?,
                status: row.get(1)?,
                conclusion: row.get(2)?,
                details_url: row.get(3)?,
                workflow_name: row.get(4)?,
            })
        })
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();

    Ok(Some(CachedPrReviewSnapshot {
        repo_key: repo_key.to_string(),
        pr_number,
        head_oid,
        review_decision,
        ci_status,
        reviews,
        comments,
        review_threads,
        checks,
        synced_at,
    }))
}

pub fn sync_pr_snapshot(snapshot: &CachedPrReviewSnapshot) -> Result<(), WorkbenchError> {
    let mut conn = open_default_cache_db()?;
    sync_pr_snapshot_in(&mut conn, snapshot)
}

pub fn load_pr_snapshot(
    repo_path: &str,
    pr_number: u64,
) -> Result<Option<CachedPrReviewSnapshot>, WorkbenchError> {
    let conn = open_default_cache_db()?;
    let key = normalize_repo_key(repo_path);
    load_pr_snapshot_in(&conn, &key, pr_number)
}

pub fn list_drafts_in(
    conn: &Connection,
    scope_key: &str,
) -> Result<Vec<PrReviewDraft>, WorkbenchError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, scope_key, repo_key, pr_number, file_path, start_line, end_line, side, snippet, note, created_at, updated_at
             FROM pr_review_drafts
             WHERE scope_key = ?1
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    let rows = stmt
        .query_map(params![scope_key], |row| {
            Ok(PrReviewDraft {
                id: row.get(0)?,
                scope_key: row.get(1)?,
                repo_key: row.get(2)?,
                pr_number: row.get::<_, i64>(3)?.max(0) as u64,
                file_path: row.get(4)?,
                start_line: row.get::<_, i64>(5)?.max(1) as u32,
                end_line: row.get::<_, i64>(6)?.max(1) as u32,
                side: row.get(7)?,
                snippet: row.get(8)?,
                note: row.get(9)?,
                created_at: row.get(10)?,
                updated_at: row.get(11)?,
            })
        })
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn upsert_draft_in(
    conn: &Connection,
    draft: &PrReviewDraft,
) -> Result<PrReviewDraft, WorkbenchError> {
    if draft.id.trim().is_empty()
        || draft.scope_key.trim().is_empty()
        || draft.file_path.trim().is_empty()
        || draft.note.trim().is_empty()
    {
        return Err(WorkbenchError::new(
            "invalid_input",
            "draft comment requires id, scope_key, file_path, and non-empty note",
        ));
    }
    let now = now_unix_ms();
    let created = if draft.created_at > 0 {
        draft.created_at
    } else {
        now
    };
    let updated = now;
    let start_line = draft.start_line.max(1);
    let end_line = draft.end_line.max(start_line);
    let side = match draft.side.as_str() {
        "old" | "new" | "ctx" => draft.side.as_str(),
        _ => "new",
    };

    conn.execute(
        "INSERT INTO pr_review_drafts
            (id, scope_key, repo_key, pr_number, file_path, start_line, end_line, side, snippet, note, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
            scope_key = excluded.scope_key,
            file_path = excluded.file_path,
            start_line = excluded.start_line,
            end_line = excluded.end_line,
            side = excluded.side,
            snippet = excluded.snippet,
            note = excluded.note,
            updated_at = excluded.updated_at",
        params![
            draft.id,
            draft.scope_key,
            draft.repo_key,
            draft.pr_number as i64,
            draft.file_path,
            start_line as i64,
            end_line as i64,
            side,
            draft.snippet,
            draft.note.trim(),
            created,
            updated,
        ],
    )
    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;

    Ok(PrReviewDraft {
        id: draft.id.clone(),
        scope_key: draft.scope_key.clone(),
        repo_key: draft.repo_key.clone(),
        pr_number: draft.pr_number,
        file_path: draft.file_path.clone(),
        start_line,
        end_line,
        side: side.to_string(),
        snippet: draft.snippet.clone(),
        note: draft.note.trim().to_string(),
        created_at: created,
        updated_at: updated,
    })
}

pub fn delete_draft_in(
    conn: &Connection,
    scope_key: &str,
    id: &str,
) -> Result<bool, WorkbenchError> {
    let affected = conn
        .execute(
            "DELETE FROM pr_review_drafts WHERE scope_key = ?1 AND id = ?2",
            params![scope_key, id],
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    Ok(affected > 0)
}

pub fn clear_drafts_in(conn: &Connection, scope_key: &str) -> Result<usize, WorkbenchError> {
    let affected = conn
        .execute(
            "DELETE FROM pr_review_drafts WHERE scope_key = ?1",
            params![scope_key],
        )
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    Ok(affected)
}

pub fn list_drafts(scope_key: &str) -> Result<Vec<PrReviewDraft>, WorkbenchError> {
    let conn = open_default_cache_db()?;
    list_drafts_in(&conn, scope_key)
}

pub fn upsert_draft(draft: &PrReviewDraft) -> Result<PrReviewDraft, WorkbenchError> {
    let conn = open_default_cache_db()?;
    upsert_draft_in(&conn, draft)
}

pub fn delete_draft(scope_key: &str, id: &str) -> Result<bool, WorkbenchError> {
    let conn = open_default_cache_db()?;
    delete_draft_in(&conn, scope_key, id)
}

pub fn clear_drafts(scope_key: &str) -> Result<usize, WorkbenchError> {
    let conn = open_default_cache_db()?;
    clear_drafts_in(&conn, scope_key)
}

/// Combined payload returned to the frontend when hydrating a PR review view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewCacheBundle {
    pub snapshot: Option<CachedPrReviewSnapshot>,
    pub drafts: Vec<PrReviewDraft>,
}

pub fn load_bundle(
    repo_path: &str,
    pr_number: u64,
    scope_key: &str,
) -> Result<PrReviewCacheBundle, WorkbenchError> {
    let conn = open_default_cache_db()?;
    let key = normalize_repo_key(repo_path);
    let snapshot = load_pr_snapshot_in(&conn, &key, pr_number)?;
    let drafts = list_drafts_in(&conn, scope_key)?;
    Ok(PrReviewCacheBundle { snapshot, drafts })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::PullRequestThreadComment;

    #[test]
    fn persists_pr_snapshot_and_drafts_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("workbench.sqlite");

        {
            let mut conn = open_cache_db(&db_path).unwrap();
            let snapshot = CachedPrReviewSnapshot {
                repo_key: "/repo/demo".into(),
                pr_number: 142,
                head_oid: "8f3a21c000000000000000000000000000000000".into(),
                review_decision: "CHANGES_REQUESTED".into(),
                ci_status: "failure".into(),
                reviews: vec![PullRequestReview {
                    id: "rev-1".into(),
                    author: "devcouncil-bot".into(),
                    state: "CHANGES_REQUESTED".into(),
                    body: "Please move HMAC verification.".into(),
                    submitted_at: "2026-12-12T10:00:00Z".into(),
                    url: "https://github.com/o/r/pull/142#pullrequestreview-1".into(),
                }],
                comments: vec![],
                review_threads: vec![PullRequestReviewThread {
                    id: "PRRT_kwDO1".into(),
                    path: "src-tauri/src/github/mod.rs".into(),
                    line: Some(2873),
                    original_line: Some(2873),
                    side: "RIGHT".into(),
                    is_resolved: false,
                    is_outdated: false,
                    comments: vec![PullRequestThreadComment {
                        id: "PRRC_1".into(),
                        database_id: Some(101),
                        author: "devcouncil-bot".into(),
                        body: "Move HMAC check above is_bot_noise() filter.".into(),
                        created_at: "2026-12-12T10:01:00Z".into(),
                        url: "https://github.com/o/r/pull/142#discussion_r101".into(),
                    }],
                }],
                checks: vec![PullRequestCheck {
                    name: "DevCouncil / Security & Architecture".into(),
                    status: "COMPLETED".into(),
                    conclusion: "FAILURE".into(),
                    details_url: "https://github.com/o/r/actions/runs/1".into(),
                    workflow_name: "DevCouncil".into(),
                }],
                synced_at: 1_700_000_000_000,
            };
            sync_pr_snapshot_in(&mut conn, &snapshot).unwrap();

            upsert_draft_in(
                &conn,
                &PrReviewDraft {
                    id: "draft-1".into(),
                    scope_key: "pr:/repo/demo:142:8f3a21c".into(),
                    repo_key: "/repo/demo".into(),
                    pr_number: 142,
                    file_path: "src-tauri/src/github/mod.rs".into(),
                    start_line: 2873,
                    end_line: 2873,
                    side: "new".into(),
                    snippet: "+ for comment in payload.comments".into(),
                    note: "Moving verify_webhook_hmac() before parsing.".into(),
                    created_at: 1_700_000_001_000,
                    updated_at: 1_700_000_001_000,
                },
            )
            .unwrap();
        }

        // Re-open connection to verify durability across restarts.
        let conn = open_cache_db(&db_path).unwrap();
        let loaded = load_pr_snapshot_in(&conn, "/repo/demo", 142)
            .unwrap()
            .expect("snapshot should persist");
        assert_eq!(loaded.reviews.len(), 1);
        assert_eq!(loaded.review_threads.len(), 1);
        assert_eq!(loaded.review_threads[0].id, "PRRT_kwDO1");
        assert_eq!(loaded.checks.len(), 1);
        assert_eq!(loaded.checks[0].conclusion, "FAILURE");

        let drafts = list_drafts_in(&conn, "pr:/repo/demo:142:8f3a21c").unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(
            drafts[0].note,
            "Moving verify_webhook_hmac() before parsing."
        );

        assert!(delete_draft_in(&conn, "pr:/repo/demo:142:8f3a21c", "draft-1").unwrap());
        assert!(list_drafts_in(&conn, "pr:/repo/demo:142:8f3a21c")
            .unwrap()
            .is_empty());
    }
}
