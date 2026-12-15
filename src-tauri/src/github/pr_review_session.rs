//! Durable SQLite pull-request review session store with GitHub Pending Review
//! synchronization.
//!
//! Review drafts, anchored inline comments, per-file viewed flags, and sync
//! cursors live in `workbench.sqlite` alongside the `dc-store` tables. Access
//! always goes through [`WorkbenchState::open_writable_upgraded`] so the single
//! backed-up `dc-store` schema upgrade gate runs first and `work_meta` is never
//! mutated by PR review tables.
//!
//! Fail closed and loud: a newer `pr_review_meta.version` refuses to open, a
//! moved remote `head_oid` marks local drafts `outdated`, and an external edit
//! to the remote GitHub Pending Review raises an explicit `conflict` rather
//! than silently overwriting or dropping local drafts.

use super::{
    api_host_flags, bounded_error, capture_gh_args, discover_github_remote, gh_api_error_message,
    gh_unavailable_reason, probe_gh_cli, sanitize_gh_body, GitHubRepoRef, PrReviewVerdict,
};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use crate::workbench::WorkbenchState;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current schema version for `pr_review_*` tables inside `workbench.sqlite`.
pub const PR_REVIEW_SCHEMA_VERSION: i64 = 1;

const GRAPHQL_SESSION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DRAFT_BODY_BYTES: usize = 64 * 1024;
const MAX_SNIPPET_BYTES: usize = 4 * 1024;
const MAX_COMMENT_ID_BYTES: usize = 128;

/// GraphQL query fetching PR node id, head/base OIDs, viewer login, submitted
/// and pending reviews, and inline review threads.
const PR_REVIEW_SESSION_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id
      headRefOid
      baseRefOid
      reviews(last: 50) {
        nodes {
          id
          state
          body
          submittedAt
          updatedAt
          author { login }
          commit { oid }
        }
      }
      reviewThreads(first: 100) {
        nodes {
          id
          isResolved
          isOutdated
          path
          line
          originalLine
          startLine
          diffSide
          comments(first: 50) {
            nodes {
              id
              databaseId
              body
              createdAt
              updatedAt
              url
              isMinimized
              author { login }
              pullRequestReview { id state }
            }
          }
        }
      }
    }
  }
}"#;

/// One local or pending-synced inline review comment stored in `workbench.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDraftComment {
    pub id: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    /// `"old"` | `"new"` | `"ctx"`
    pub side: String,
    pub snippet: String,
    pub body: String,
    pub head_oid: String,
    pub remote_thread_id: Option<String>,
    pub remote_comment_id: Option<String>,
    /// `"local_draft"` | `"pending_synced"` | `"conflict"` | `"outdated"` | `"sync_error"`
    pub sync_status: String,
    pub sync_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One comment inside a GitHub pull request conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    pub is_pending: bool,
    pub is_minimized: bool,
}

/// One GitHub pull request review conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub start_line: Option<u32>,
    /// `"LEFT"` | `"RIGHT"`
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PrReviewThreadComment>,
}

/// One submitted (non-pending) review on the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSubmittedReview {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub commit_oid: String,
}

/// Canonical Rust-owned review session snapshot returned to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewSessionSnapshot {
    pub repo_slug: String,
    pub pr_number: u64,
    pub pr_node_id: String,
    pub head_oid: String,
    pub base_oid: String,
    pub viewer_login: String,
    pub pending_review_id: Option<String>,
    pub pending_review_updated_at: Option<String>,
    pub draft_verdict: PrReviewVerdict,
    pub draft_body: String,
    /// `"idle"` | `"synced"` | `"conflict"` | `"outdated"` | `"error"`
    pub sync_state: String,
    pub conflict_reason: Option<String>,
    pub remote_error: Option<String>,
    pub draft_comments: Vec<PrDraftComment>,
    pub threads: Vec<PrReviewThread>,
    pub reviews: Vec<PrSubmittedReview>,
    pub viewed_files: Vec<String>,
}

/// Local SQLite review session mutation dispatched via `cmd_github_pr_session_mutate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrReviewSessionMutation {
    SaveDraftSummary {
        verdict: PrReviewVerdict,
        body: String,
    },
    UpsertDraftComment {
        id: String,
        file_path: String,
        start_line: u32,
        end_line: u32,
        side: String,
        snippet: String,
        body: String,
        head_oid: String,
    },
    DeleteDraftComment {
        id: String,
    },
    SetFileViewed {
        file_path: String,
        viewed: bool,
        head_oid: String,
    },
    RecordPendingReview {
        pending_review_id: Option<String>,
        pending_review_updated_at: Option<String>,
        head_oid: String,
    },
    MarkCommentSynced {
        id: String,
        remote_thread_id: Option<String>,
        remote_comment_id: Option<String>,
        sync_status: String,
        sync_error: Option<String>,
    },
    AcknowledgeConflict {
        new_head_oid: String,
        pending_review_id: Option<String>,
        pending_review_updated_at: Option<String>,
    },
    ClearSubmittedReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalSessionRow {
    pr_node_id: String,
    head_oid: String,
    base_oid: String,
    pending_review_id: Option<String>,
    pending_review_updated_at: Option<String>,
    draft_verdict: PrReviewVerdict,
    draft_body: String,
    sync_cursor: String,
    sync_state: String,
    conflict_reason: Option<String>,
}

/// Parsed remote GraphQL state for one pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemotePrReviewState {
    pub pr_node_id: String,
    pub head_oid: String,
    pub base_oid: String,
    pub viewer_login: String,
    pub pending_review_id: Option<String>,
    pub pending_review_updated_at: Option<String>,
    pub pending_review_body: Option<String>,
    pub threads: Vec<PrReviewThread>,
    pub reviews: Vec<PrSubmittedReview>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn verdict_to_str(v: PrReviewVerdict) -> &'static str {
    match v {
        PrReviewVerdict::Approve => "approve",
        PrReviewVerdict::RequestChanges => "request_changes",
        PrReviewVerdict::Comment => "comment",
    }
}

fn verdict_from_str(raw: &str) -> PrReviewVerdict {
    match raw {
        "approve" => PrReviewVerdict::Approve,
        "request_changes" => PrReviewVerdict::RequestChanges,
        _ => PrReviewVerdict::Comment,
    }
}

fn short_oid(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

fn normalize_side(side: &str) -> Result<&'static str, CommandError> {
    match side {
        "old" | "LEFT" => Ok("old"),
        "new" | "RIGHT" => Ok("new"),
        "ctx" => Ok("ctx"),
        _ => Err(CommandError::plain(format!(
            "Invalid review comment side: {side}"
        ))),
    }
}

fn validate_comment_id(id: &str) -> Result<(), CommandError> {
    if id.is_empty()
        || id.len() > MAX_COMMENT_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CommandError::plain("Invalid review comment id"));
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), CommandError> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.starts_with('/')
        || path.split('/').any(|seg| seg == "..")
    {
        return Err(CommandError::plain("Invalid pull request file path"));
    }
    Ok(())
}

/// Ensures the `pr_review_*` tables exist in `workbench.sqlite` without
/// touching `dc-store`'s `work_meta` or `schema_version` tables.
///
/// Fails closed if `pr_review_meta.version` is newer than
/// [`PR_REVIEW_SCHEMA_VERSION`].
pub fn ensure_pr_review_schema(conn: &Connection) -> Result<(), CommandError> {
    let has_meta: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='pr_review_meta')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| CommandError::plain(format!("SQLite error inspecting pr_review_meta: {e}")))?;

    if has_meta {
        let existing_version: Option<i64> = conn
            .query_row("SELECT version FROM pr_review_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| {
                CommandError::plain(format!("SQLite error reading pr_review_meta: {e}"))
            })?;
        if let Some(version) = existing_version {
            if version > PR_REVIEW_SCHEMA_VERSION {
                return Err(CommandError::plain(format!(
                    "PR review session schema version {version} is newer than this build supports ({PR_REVIEW_SCHEMA_VERSION}); refusing to open."
                )));
            }
            if version == PR_REVIEW_SCHEMA_VERSION {
                return Ok(());
            }
        }
    }

    conn.execute_batch(
        r#"
        BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS pr_review_meta (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            version INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS pr_review_sessions (
            repo_slug TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            pr_node_id TEXT NOT NULL DEFAULT '',
            head_oid TEXT NOT NULL DEFAULT '',
            base_oid TEXT NOT NULL DEFAULT '',
            pending_review_id TEXT,
            pending_review_updated_at TEXT,
            draft_verdict TEXT NOT NULL DEFAULT 'comment',
            draft_body TEXT NOT NULL DEFAULT '',
            sync_cursor TEXT NOT NULL DEFAULT '',
            sync_state TEXT NOT NULL DEFAULT 'idle',
            conflict_reason TEXT,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (repo_slug, pr_number)
        );
        CREATE TABLE IF NOT EXISTS pr_review_draft_comments (
            id TEXT PRIMARY KEY,
            repo_slug TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            file_path TEXT NOT NULL,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            side TEXT NOT NULL,
            snippet TEXT NOT NULL DEFAULT '',
            body TEXT NOT NULL,
            head_oid TEXT NOT NULL DEFAULT '',
            remote_thread_id TEXT,
            remote_comment_id TEXT,
            sync_status TEXT NOT NULL DEFAULT 'local_draft',
            sync_error TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_pr_review_draft_comments_scope
            ON pr_review_draft_comments (repo_slug, pr_number, created_at);
        CREATE TABLE IF NOT EXISTS pr_review_file_states (
            repo_slug TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            file_path TEXT NOT NULL,
            viewed INTEGER NOT NULL DEFAULT 0,
            viewed_head_oid TEXT NOT NULL DEFAULT '',
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (repo_slug, pr_number, file_path)
        );
        INSERT INTO pr_review_meta (id, version) VALUES (1, 1)
            ON CONFLICT(id) DO UPDATE SET version = excluded.version;
        COMMIT;
        "#,
    )
    .map_err(|e| {
        let _ = conn.execute_batch("ROLLBACK;");
        CommandError::plain(format!("SQLite error migrating pr_review schema: {e}"))
    })?;

    Ok(())
}

fn read_local_session(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
) -> Result<Option<LocalSessionRow>, CommandError> {
    conn.query_row(
        "SELECT pr_node_id, head_oid, base_oid, pending_review_id, pending_review_updated_at,
                draft_verdict, draft_body, sync_cursor, sync_state, conflict_reason
         FROM pr_review_sessions
         WHERE repo_slug = ?1 AND pr_number = ?2",
        params![repo_slug, pr_number as i64],
        |row| {
            let verdict_raw: String = row.get(5)?;
            Ok(LocalSessionRow {
                pr_node_id: row.get(0)?,
                head_oid: row.get(1)?,
                base_oid: row.get(2)?,
                pending_review_id: row.get(3)?,
                pending_review_updated_at: row.get(4)?,
                draft_verdict: verdict_from_str(&verdict_raw),
                draft_body: row.get(6)?,
                sync_cursor: row.get(7)?,
                sync_state: row.get(8)?,
                conflict_reason: row.get(9)?,
            })
        },
    )
    .optional()
    .map_err(|e| CommandError::plain(format!("SQLite error reading PR review session: {e}")))
}

fn upsert_local_session(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
    row: &LocalSessionRow,
) -> Result<(), CommandError> {
    conn.execute(
        "INSERT INTO pr_review_sessions (
            repo_slug, pr_number, pr_node_id, head_oid, base_oid,
            pending_review_id, pending_review_updated_at, draft_verdict,
            draft_body, sync_cursor, sync_state, conflict_reason, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
        ON CONFLICT(repo_slug, pr_number) DO UPDATE SET
            pr_node_id = excluded.pr_node_id,
            head_oid = excluded.head_oid,
            base_oid = excluded.base_oid,
            pending_review_id = excluded.pending_review_id,
            pending_review_updated_at = excluded.pending_review_updated_at,
            draft_verdict = excluded.draft_verdict,
            draft_body = excluded.draft_body,
            sync_cursor = excluded.sync_cursor,
            sync_state = excluded.sync_state,
            conflict_reason = excluded.conflict_reason,
            updated_at = excluded.updated_at",
        params![
            repo_slug,
            pr_number as i64,
            row.pr_node_id,
            row.head_oid,
            row.base_oid,
            row.pending_review_id,
            row.pending_review_updated_at,
            verdict_to_str(row.draft_verdict),
            row.draft_body,
            row.sync_cursor,
            row.sync_state,
            row.conflict_reason,
            now_epoch_ms(),
        ],
    )
    .map_err(|e| CommandError::plain(format!("SQLite error writing PR review session: {e}")))?;
    Ok(())
}

fn read_draft_comments(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
) -> Result<Vec<PrDraftComment>, CommandError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, file_path, start_line, end_line, side, snippet, body,
                    head_oid, remote_thread_id, remote_comment_id, sync_status,
                    sync_error, created_at, updated_at
             FROM pr_review_draft_comments
             WHERE repo_slug = ?1 AND pr_number = ?2
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| CommandError::plain(format!("SQLite error preparing draft comments: {e}")))?;
    let rows = stmt
        .query_map(params![repo_slug, pr_number as i64], |r| {
            Ok(PrDraftComment {
                id: r.get(0)?,
                file_path: r.get(1)?,
                start_line: r.get::<_, i64>(2)?.max(1) as u32,
                end_line: r.get::<_, i64>(3)?.max(1) as u32,
                side: r.get(4)?,
                snippet: r.get(5)?,
                body: r.get(6)?,
                head_oid: r.get(7)?,
                remote_thread_id: r.get(8)?,
                remote_comment_id: r.get(9)?,
                sync_status: r.get(10)?,
                sync_error: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
            })
        })
        .map_err(|e| CommandError::plain(format!("SQLite error querying draft comments: {e}")))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| {
            CommandError::plain(format!("SQLite error reading draft comment row: {e}"))
        })?);
    }
    Ok(out)
}

fn read_viewed_files(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
) -> Result<Vec<String>, CommandError> {
    let mut stmt = conn
        .prepare(
            "SELECT file_path FROM pr_review_file_states
             WHERE repo_slug = ?1 AND pr_number = ?2 AND viewed = 1
             ORDER BY file_path ASC",
        )
        .map_err(|e| CommandError::plain(format!("SQLite error preparing viewed files: {e}")))?;
    let rows = stmt
        .query_map(params![repo_slug, pr_number as i64], |r| {
            r.get::<_, String>(0)
        })
        .map_err(|e| CommandError::plain(format!("SQLite error querying viewed files: {e}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| {
            CommandError::plain(format!("SQLite error reading viewed file row: {e}"))
        })?);
    }
    Ok(out)
}

/// Builds the read-only `gh api graphql` argv for loading a PR's review session.
pub(crate) fn pr_review_session_graphql_args(remote: &GitHubRepoRef, number: u64) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("owner={}", remote.owner),
        "-f".to_string(),
        format!("name={}", remote.name),
        "-F".to_string(),
        format!("number={number}"),
        "-f".to_string(),
        format!("query={PR_REVIEW_SESSION_QUERY}"),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Parses the GraphQL JSON response from [`pr_review_session_graphql_args`].
pub(crate) fn parse_remote_pr_review_state(raw: &str) -> Result<RemotePrReviewState, String> {
    let value: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("Could not parse GitHub review session response: {e}"))?;

    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let messages: Vec<&str> = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect();
            let joined = if messages.is_empty() {
                "GitHub GraphQL returned an error".to_string()
            } else {
                messages.join("; ")
            };
            return Err(bounded_error(joined));
        }
    }

    let data = value
        .get("data")
        .ok_or_else(|| "GitHub GraphQL response omitted `data`".to_string())?;
    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pr_val = data
        .pointer("/repository/pullRequest")
        .filter(|v| v.is_object())
        .ok_or_else(|| "Pull request not found in GitHub GraphQL response".to_string())?;
    let pr = pr_val;

    let pr_node_id = pr
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let head_oid = pr
        .get("headRefOid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let base_oid = pr
        .get("baseRefOid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut pending_review_id: Option<String> = None;
    let mut pending_review_updated_at: Option<String> = None;
    let mut pending_review_body: Option<String> = None;
    let mut reviews = Vec::new();

    if let Some(nodes) = pr.pointer("/reviews/nodes").and_then(Value::as_array) {
        for node in nodes {
            let Some(id) = node.get("id").and_then(Value::as_str) else {
                continue;
            };
            let state = node
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let author = node
                .pointer("/author/login")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let body =
                sanitize_gh_body(node.get("body").and_then(Value::as_str).unwrap_or_default());
            let updated_at = node
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let submitted_at = node
                .get("submittedAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let commit_oid = node
                .pointer("/commit/oid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();

            if state == "PENDING"
                && (viewer_login.is_empty() || author.eq_ignore_ascii_case(&viewer_login))
            {
                pending_review_id = Some(id.to_string());
                pending_review_updated_at = (!updated_at.is_empty()).then_some(updated_at);
                pending_review_body = Some(body);
            } else if state != "PENDING" {
                reviews.push(PrSubmittedReview {
                    id: id.to_string(),
                    author,
                    state,
                    body,
                    submitted_at,
                    commit_oid,
                });
            }
        }
    }

    let mut threads = Vec::new();
    if let Some(nodes) = pr.pointer("/reviewThreads/nodes").and_then(Value::as_array) {
        for node in nodes {
            let Some(id) = node.get("id").and_then(Value::as_str) else {
                continue;
            };
            let path = node
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let line = node
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let original_line = node
                .get("originalLine")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let start_line = node
                .get("startLine")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let diff_side = node
                .get("diffSide")
                .and_then(Value::as_str)
                .unwrap_or("RIGHT")
                .to_string();
            let is_resolved = node
                .get("isResolved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_outdated = node
                .get("isOutdated")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut comments = Vec::new();
            if let Some(cnodes) = node.pointer("/comments/nodes").and_then(Value::as_array) {
                for c in cnodes {
                    let Some(cid) = c.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let review_state = c
                        .pointer("/pullRequestReview/state")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    comments.push(PrReviewThreadComment {
                        id: cid.to_string(),
                        author: c
                            .pointer("/author/login")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        body: sanitize_gh_body(
                            c.get("body").and_then(Value::as_str).unwrap_or_default(),
                        ),
                        created_at: c
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        updated_at: c
                            .get("updatedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        url: c
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        is_pending: review_state == "PENDING",
                        is_minimized: c
                            .get("isMinimized")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    });
                }
            }

            threads.push(PrReviewThread {
                id: id.to_string(),
                path,
                line,
                original_line,
                start_line,
                diff_side,
                is_resolved,
                is_outdated,
                comments,
            });
        }
    }

    Ok(RemotePrReviewState {
        pr_node_id,
        head_oid,
        base_oid,
        viewer_login,
        pending_review_id,
        pending_review_updated_at,
        pending_review_body,
        threads,
        reviews,
    })
}

/// Reconciles local SQLite session state against freshly fetched remote GitHub
/// state without ever dropping local drafts or silently overwriting external
/// edits to a GitHub Pending Review.
pub(crate) fn reconcile_session_with_remote(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
    remote: RemotePrReviewState,
) -> Result<PrReviewSessionSnapshot, CommandError> {
    ensure_pr_review_schema(conn)?;
    let existing = read_local_session(conn, repo_slug, pr_number)?;
    let mut draft_comments = read_draft_comments(conn, repo_slug, pr_number)?;
    let viewed_files = read_viewed_files(conn, repo_slug, pr_number)?;

    let has_local_drafts = !draft_comments.is_empty()
        || existing
            .as_ref()
            .is_some_and(|s| !s.draft_body.trim().is_empty());

    let mut sync_state = "synced".to_string();
    let mut conflict_reason: Option<String> = None;

    let mut next_pending_id = remote.pending_review_id.clone();
    let mut next_pending_updated = remote.pending_review_updated_at.clone();
    let mut next_draft_body = existing
        .as_ref()
        .map(|s| s.draft_body.clone())
        .unwrap_or_default();
    let next_verdict = existing
        .as_ref()
        .map(|s| s.draft_verdict)
        .unwrap_or(PrReviewVerdict::Comment);
    let mut next_head_oid = remote.head_oid.clone();

    if let Some(local) = existing.as_ref() {
        // 1. Detect new commits pushed to the PR while drafts exist.
        if !local.head_oid.is_empty()
            && !remote.head_oid.is_empty()
            && local.head_oid != remote.head_oid
            && has_local_drafts
        {
            sync_state = "outdated".to_string();
            conflict_reason = Some(format!(
                "New commits were pushed to PR #{pr_number} ({} → {}). Refresh or re-anchor affected draft comments before submitting.",
                short_oid(&local.head_oid),
                short_oid(&remote.head_oid),
            ));
            // Keep local head_oid recorded until user acknowledges/re-anchors,
            // and mark affected comments as outdated in SQLite.
            next_head_oid = local.head_oid.clone();
            for comment in &mut draft_comments {
                if !comment.head_oid.is_empty() && comment.head_oid != remote.head_oid {
                    comment.sync_status = "outdated".to_string();
                    conn.execute(
                        "UPDATE pr_review_draft_comments
                         SET sync_status = 'outdated', updated_at = ?1
                         WHERE id = ?2",
                        params![now_epoch_ms(), comment.id],
                    )
                    .map_err(|e| {
                        CommandError::plain(format!(
                            "SQLite error marking draft comment outdated: {e}"
                        ))
                    })?;
                }
            }
        }

        // 2. Detect external edits to the GitHub Pending Review.
        let pending_id_changed = match (&local.pending_review_id, &remote.pending_review_id) {
            (Some(local_id), Some(remote_id)) => local_id != remote_id,
            (Some(_), None) => has_local_drafts,
            _ => false,
        };
        let pending_revision_changed = match (
            &local.pending_review_id,
            &remote.pending_review_id,
            &local.pending_review_updated_at,
            &remote.pending_review_updated_at,
        ) {
            (Some(lid), Some(rid), Some(l_upd), Some(r_upd)) if lid == rid => l_upd != r_upd,
            _ => false,
        };

        if pending_id_changed || pending_revision_changed {
            sync_state = "conflict".to_string();
            conflict_reason = Some(
                if pending_id_changed && remote.pending_review_id.is_none() {
                    format!(
                    "Your GitHub pending review for PR #{pr_number} was submitted or discarded externally. Local drafts were preserved in Waylode; review or re-attach before submitting."
                )
                } else {
                    format!(
                    "Your GitHub pending review for PR #{pr_number} was edited externally (e.g. in the browser). Refresh or acknowledge the conflict before submitting so nothing is overwritten."
                )
                },
            );
            // Preserve local pending_review_id/updated_at until acknowledged so
            // repeated loads stay fail-closed.
            next_pending_id = local.pending_review_id.clone();
            next_pending_updated = local.pending_review_updated_at.clone();
        }
    } else if next_draft_body.is_empty() {
        // First time opening this PR locally: if GitHub already has a pending
        // review with body text, hydrate it into the local session.
        if let Some(remote_body) = remote.pending_review_body.as_deref() {
            if !remote_body.trim().is_empty() {
                next_draft_body = remote_body.to_string();
            }
        }
    }

    // Also reflect remote pending thread comments that aren't yet in local drafts
    // if there is no conflict, so cross-device pending reviews appear immediately.
    let existing_remote_ids: HashSet<String> = draft_comments
        .iter()
        .filter_map(|c| c.remote_comment_id.clone())
        .collect();
    if sync_state == "synced" && remote.pending_review_id.is_some() {
        for thread in &remote.threads {
            for comment in &thread.comments {
                if comment.is_pending && !existing_remote_ids.contains(&comment.id) {
                    let line = thread.line.or(thread.original_line).unwrap_or(1);
                    let start = thread.start_line.unwrap_or(line).min(line);
                    let side = if thread.diff_side == "LEFT" {
                        "old"
                    } else {
                        "new"
                    };
                    let now = now_epoch_ms();
                    let local_id = format!(
                        "gh-pending-{}",
                        comment
                            .id
                            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
                    );
                    let local_id: String = local_id.chars().take(MAX_COMMENT_ID_BYTES).collect();
                    conn.execute(
                        "INSERT OR IGNORE INTO pr_review_draft_comments (
                            id, repo_slug, pr_number, file_path, start_line, end_line, side,
                            snippet, body, head_oid, remote_thread_id, remote_comment_id,
                            sync_status, sync_error, created_at, updated_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, ?9, ?10, ?11, 'pending_synced', NULL, ?12, ?12)",
                        params![
                            local_id,
                            repo_slug,
                            pr_number as i64,
                            thread.path,
                            start as i64,
                            line as i64,
                            side,
                            comment.body,
                            remote.head_oid,
                            thread.id,
                            comment.id,
                            now,
                        ],
                    )
                    .map_err(|e| {
                        CommandError::plain(format!(
                            "SQLite error hydrating remote pending comment: {e}"
                        ))
                    })?;
                }
            }
        }
        draft_comments = read_draft_comments(conn, repo_slug, pr_number)?;
    }

    let next_row = LocalSessionRow {
        pr_node_id: remote.pr_node_id.clone(),
        head_oid: next_head_oid,
        base_oid: remote.base_oid.clone(),
        pending_review_id: next_pending_id.clone(),
        pending_review_updated_at: next_pending_updated.clone(),
        draft_verdict: next_verdict,
        draft_body: next_draft_body.clone(),
        sync_cursor: remote
            .pending_review_updated_at
            .clone()
            .unwrap_or_else(|| remote.head_oid.clone()),
        sync_state: sync_state.clone(),
        conflict_reason: conflict_reason.clone(),
    };
    upsert_local_session(conn, repo_slug, pr_number, &next_row)?;

    Ok(PrReviewSessionSnapshot {
        repo_slug: repo_slug.to_string(),
        pr_number,
        pr_node_id: remote.pr_node_id,
        head_oid: remote.head_oid,
        base_oid: remote.base_oid,
        viewer_login: remote.viewer_login,
        pending_review_id: next_pending_id,
        pending_review_updated_at: next_pending_updated,
        draft_verdict: next_verdict,
        draft_body: next_draft_body,
        sync_state,
        conflict_reason,
        remote_error: None,
        draft_comments,
        threads: remote.threads,
        reviews: remote.reviews,
        viewed_files,
    })
}

/// Applies one local SQLite mutation to the PR review session and returns the
/// updated local snapshot fields (preserving remote threads/reviews on the
/// frontend or on next load).
pub(crate) fn apply_local_mutation(
    conn: &Connection,
    repo_slug: &str,
    pr_number: u64,
    mutation: PrReviewSessionMutation,
) -> Result<PrReviewSessionSnapshot, CommandError> {
    ensure_pr_review_schema(conn)?;
    let mut row = read_local_session(conn, repo_slug, pr_number)?.unwrap_or(LocalSessionRow {
        pr_node_id: String::new(),
        head_oid: String::new(),
        base_oid: String::new(),
        pending_review_id: None,
        pending_review_updated_at: None,
        draft_verdict: PrReviewVerdict::Comment,
        draft_body: String::new(),
        sync_cursor: String::new(),
        sync_state: "idle".to_string(),
        conflict_reason: None,
    });

    match mutation {
        PrReviewSessionMutation::SaveDraftSummary { verdict, body } => {
            if body.len() > MAX_DRAFT_BODY_BYTES {
                return Err(CommandError::plain(format!(
                    "Review summary exceeds maximum size ({MAX_DRAFT_BODY_BYTES} bytes)"
                )));
            }
            row.draft_verdict = verdict;
            row.draft_body = body;
            upsert_local_session(conn, repo_slug, pr_number, &row)?;
        }
        PrReviewSessionMutation::UpsertDraftComment {
            id,
            file_path,
            start_line,
            end_line,
            side,
            snippet,
            body,
            head_oid,
        } => {
            validate_comment_id(&id)?;
            validate_relative_path(&file_path)?;
            let side = normalize_side(&side)?;
            let trimmed_body = body.trim();
            if trimmed_body.is_empty() {
                return Err(CommandError::plain("Review comment cannot be empty"));
            }
            if trimmed_body.len() > MAX_DRAFT_BODY_BYTES {
                return Err(CommandError::plain("Review comment is too long"));
            }
            let start = start_line.max(1);
            let end = end_line.max(start);
            let bounded_snippet = if snippet.len() > MAX_SNIPPET_BYTES {
                let mut cut = MAX_SNIPPET_BYTES;
                while cut > 0 && !snippet.is_char_boundary(cut) {
                    cut -= 1;
                }
                snippet[..cut].to_string()
            } else {
                snippet
            };
            let now = now_epoch_ms();
            conn.execute(
                "INSERT INTO pr_review_draft_comments (
                    id, repo_slug, pr_number, file_path, start_line, end_line, side,
                    snippet, body, head_oid, sync_status, sync_error, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'local_draft', NULL, ?11, ?11)
                ON CONFLICT(id) DO UPDATE SET
                    file_path = excluded.file_path,
                    start_line = excluded.start_line,
                    end_line = excluded.end_line,
                    side = excluded.side,
                    snippet = excluded.snippet,
                    body = excluded.body,
                    head_oid = excluded.head_oid,
                    updated_at = excluded.updated_at",
                params![
                    id,
                    repo_slug,
                    pr_number as i64,
                    file_path,
                    start as i64,
                    end as i64,
                    side,
                    bounded_snippet,
                    trimmed_body,
                    head_oid,
                    now,
                ],
            )
            .map_err(|e| CommandError::plain(format!("SQLite error saving draft comment: {e}")))?;
            if row.head_oid.is_empty() && !head_oid.is_empty() {
                row.head_oid = head_oid;
            }
            upsert_local_session(conn, repo_slug, pr_number, &row)?;
        }
        PrReviewSessionMutation::DeleteDraftComment { id } => {
            validate_comment_id(&id)?;
            conn.execute(
                "DELETE FROM pr_review_draft_comments
                 WHERE id = ?1 AND repo_slug = ?2 AND pr_number = ?3",
                params![id, repo_slug, pr_number as i64],
            )
            .map_err(|e| {
                CommandError::plain(format!("SQLite error deleting draft comment: {e}"))
            })?;
        }
        PrReviewSessionMutation::SetFileViewed {
            file_path,
            viewed,
            head_oid,
        } => {
            validate_relative_path(&file_path)?;
            conn.execute(
                "INSERT INTO pr_review_file_states (
                    repo_slug, pr_number, file_path, viewed, viewed_head_oid, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(repo_slug, pr_number, file_path) DO UPDATE SET
                    viewed = excluded.viewed,
                    viewed_head_oid = excluded.viewed_head_oid,
                    updated_at = excluded.updated_at",
                params![
                    repo_slug,
                    pr_number as i64,
                    file_path,
                    if viewed { 1i64 } else { 0i64 },
                    head_oid,
                    now_epoch_ms(),
                ],
            )
            .map_err(|e| {
                CommandError::plain(format!("SQLite error saving file viewed state: {e}"))
            })?;
        }
        PrReviewSessionMutation::RecordPendingReview {
            pending_review_id,
            pending_review_updated_at,
            head_oid,
        } => {
            row.pending_review_id = pending_review_id;
            row.pending_review_updated_at = pending_review_updated_at;
            if !head_oid.is_empty() {
                row.head_oid = head_oid;
            }
            row.sync_state = "synced".to_string();
            row.conflict_reason = None;
            upsert_local_session(conn, repo_slug, pr_number, &row)?;
        }
        PrReviewSessionMutation::MarkCommentSynced {
            id,
            remote_thread_id,
            remote_comment_id,
            sync_status,
            sync_error,
        } => {
            validate_comment_id(&id)?;
            conn.execute(
                "UPDATE pr_review_draft_comments
                 SET remote_thread_id = COALESCE(?1, remote_thread_id),
                     remote_comment_id = COALESCE(?2, remote_comment_id),
                     sync_status = ?3,
                     sync_error = ?4,
                     updated_at = ?5
                 WHERE id = ?6 AND repo_slug = ?7 AND pr_number = ?8",
                params![
                    remote_thread_id,
                    remote_comment_id,
                    sync_status,
                    sync_error,
                    now_epoch_ms(),
                    id,
                    repo_slug,
                    pr_number as i64,
                ],
            )
            .map_err(|e| {
                CommandError::plain(format!("SQLite error updating comment sync status: {e}"))
            })?;
        }
        PrReviewSessionMutation::AcknowledgeConflict {
            new_head_oid,
            pending_review_id,
            pending_review_updated_at,
        } => {
            if !new_head_oid.is_empty() {
                row.head_oid = new_head_oid.clone();
                conn.execute(
                    "UPDATE pr_review_draft_comments
                     SET head_oid = ?1,
                         sync_status = CASE WHEN sync_status = 'outdated' THEN 'local_draft' ELSE sync_status END,
                         updated_at = ?2
                     WHERE repo_slug = ?3 AND pr_number = ?4",
                    params![new_head_oid, now_epoch_ms(), repo_slug, pr_number as i64],
                )
                .map_err(|e| {
                    CommandError::plain(format!("SQLite error re-anchoring draft comments: {e}"))
                })?;
            }
            row.pending_review_id = pending_review_id;
            row.pending_review_updated_at = pending_review_updated_at;
            row.sync_state = "synced".to_string();
            row.conflict_reason = None;
            upsert_local_session(conn, repo_slug, pr_number, &row)?;
        }
        PrReviewSessionMutation::ClearSubmittedReview => {
            conn.execute(
                "DELETE FROM pr_review_draft_comments WHERE repo_slug = ?1 AND pr_number = ?2",
                params![repo_slug, pr_number as i64],
            )
            .map_err(|e| {
                CommandError::plain(format!(
                    "SQLite error clearing submitted draft comments: {e}"
                ))
            })?;
            row.pending_review_id = None;
            row.pending_review_updated_at = None;
            row.draft_body.clear();
            row.draft_verdict = PrReviewVerdict::Comment;
            row.sync_state = "synced".to_string();
            row.conflict_reason = None;
            upsert_local_session(conn, repo_slug, pr_number, &row)?;
        }
    }

    let draft_comments = read_draft_comments(conn, repo_slug, pr_number)?;
    let viewed_files = read_viewed_files(conn, repo_slug, pr_number)?;
    Ok(PrReviewSessionSnapshot {
        repo_slug: repo_slug.to_string(),
        pr_number,
        pr_node_id: row.pr_node_id,
        head_oid: row.head_oid,
        base_oid: row.base_oid,
        viewer_login: String::new(),
        pending_review_id: row.pending_review_id,
        pending_review_updated_at: row.pending_review_updated_at,
        draft_verdict: row.draft_verdict,
        draft_body: row.draft_body,
        sync_state: row.sync_state,
        conflict_reason: row.conflict_reason,
        remote_error: None,
        draft_comments,
        threads: Vec::new(),
        reviews: Vec::new(),
        viewed_files,
    })
}

/// Loads and reconciles the pull request review session from `workbench.sqlite`
/// and GitHub GraphQL. If GitHub is unreachable or returns a GraphQL/HTTP error,
/// durable local SQLite drafts are still returned alongside `remote_error` so
/// reviewers never lose drafted comments and see the exact failure loudly.
pub fn load_pr_review_session(
    repo_path: &str,
    number: u64,
    workbench: &WorkbenchState,
) -> Result<PrReviewSessionSnapshot, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    validate_repo(repo_path)?;
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    let slug = remote.slug();

    let store = workbench.open_writable_upgraded().map_err(|e| {
        CommandError::plain(format!("Could not open workbench.sqlite: {}", e.message))
    })?;
    let conn = store.connection();
    ensure_pr_review_schema(conn)?;

    let remote_result: Result<RemotePrReviewState, String> = (|| {
        if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
            return Err(reason);
        }
        let args = pr_review_session_graphql_args(&remote, number);
        let out = capture_gh_args(&args, GRAPHQL_SESSION_TIMEOUT)
            .map_err(|e| bounded_error(e.into_message()))?;
        let stdout = out.stdout_text();
        if out.success
            || serde_json::from_str::<Value>(stdout.trim())
                .is_ok_and(|v| v.get("errors").is_some() || v.get("data").is_some())
        {
            parse_remote_pr_review_state(&stdout)
        } else {
            Err(bounded_error(gh_api_error_message(&out)))
        }
    })();

    match remote_result {
        Ok(remote_state) => reconcile_session_with_remote(conn, &slug, number, remote_state),
        Err(err_msg) => {
            let local = read_local_session(conn, &slug, number)?;
            let draft_comments = read_draft_comments(conn, &slug, number)?;
            let viewed_files = read_viewed_files(conn, &slug, number)?;
            let row = local.unwrap_or(LocalSessionRow {
                pr_node_id: String::new(),
                head_oid: String::new(),
                base_oid: String::new(),
                pending_review_id: None,
                pending_review_updated_at: None,
                draft_verdict: PrReviewVerdict::Comment,
                draft_body: String::new(),
                sync_cursor: String::new(),
                sync_state: "error".to_string(),
                conflict_reason: None,
            });
            Ok(PrReviewSessionSnapshot {
                repo_slug: slug,
                pr_number: number,
                pr_node_id: row.pr_node_id,
                head_oid: row.head_oid,
                base_oid: row.base_oid,
                viewer_login: String::new(),
                pending_review_id: row.pending_review_id,
                pending_review_updated_at: row.pending_review_updated_at,
                draft_verdict: row.draft_verdict,
                draft_body: row.draft_body,
                sync_state: "error".to_string(),
                conflict_reason: row.conflict_reason,
                remote_error: Some(err_msg),
                draft_comments,
                threads: Vec::new(),
                reviews: Vec::new(),
                viewed_files,
            })
        }
    }
}

/// Applies a local SQLite mutation to the PR review session in `workbench.sqlite`.
pub fn mutate_pr_review_session(
    repo_path: &str,
    number: u64,
    mutation: PrReviewSessionMutation,
    workbench: &WorkbenchState,
) -> Result<PrReviewSessionSnapshot, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    validate_repo(repo_path)?;
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    let slug = remote.slug();

    let store = workbench.open_writable_upgraded().map_err(|e| {
        CommandError::plain(format!("Could not open workbench.sqlite: {}", e.message))
    })?;
    apply_local_mutation(store.connection(), &slug, number, mutation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn sample_remote(
        head_oid: &str,
        pending_id: Option<&str>,
        pending_updated: Option<&str>,
    ) -> RemotePrReviewState {
        RemotePrReviewState {
            pr_node_id: "PR_kwDO_123".to_string(),
            head_oid: head_oid.to_string(),
            base_oid: "0".repeat(40),
            viewer_login: "ada".to_string(),
            pending_review_id: pending_id.map(str::to_string),
            pending_review_updated_at: pending_updated.map(str::to_string),
            pending_review_body: Some("Initial summary".to_string()),
            threads: vec![PrReviewThread {
                id: "PRRT_1".to_string(),
                path: "src/auth.ts".to_string(),
                line: Some(14),
                original_line: Some(14),
                start_line: None,
                diff_side: "RIGHT".to_string(),
                is_resolved: false,
                is_outdated: false,
                comments: vec![PrReviewThreadComment {
                    id: "PRRC_1".to_string(),
                    author: "grace".to_string(),
                    body: "Please handle null token".to_string(),
                    created_at: "2026-04-01T10:00:00Z".to_string(),
                    updated_at: "2026-04-01T10:00:00Z".to_string(),
                    url: "https://github.com/acme/repo/pull/7#discussion_r1".to_string(),
                    is_pending: false,
                    is_minimized: false,
                }],
            }],
            reviews: vec![],
        }
    }

    #[test]
    fn schema_upgrades_cleanly_over_existing_workbench_sqlite_without_touching_work_meta() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("workbench.sqlite");
        let store = dc_store::Store::open(&db_path).unwrap();
        store.upgrade_workbench_profile().unwrap();
        let before_version: i64 = store
            .connection()
            .query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();

        ensure_pr_review_schema(store.connection()).unwrap();
        // Idempotent second call
        ensure_pr_review_schema(store.connection()).unwrap();

        let after_version: i64 = store
            .connection()
            .query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(before_version, after_version);

        let pr_schema_ver: i64 = store
            .connection()
            .query_row("SELECT version FROM pr_review_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(pr_schema_ver, PR_REVIEW_SCHEMA_VERSION);
    }

    #[test]
    fn schema_fails_closed_when_newer_pr_review_schema_version_is_present() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_pr_review_schema(&conn).unwrap();
        conn.execute(
            "UPDATE pr_review_meta SET version = ?1 WHERE id = 1",
            [PR_REVIEW_SCHEMA_VERSION + 1],
        )
        .unwrap();
        let err = ensure_pr_review_schema(&conn).expect_err("newer schema must fail closed");
        assert!(err.message().contains("newer than this build supports"));
    }

    #[test]
    fn draft_comments_summary_and_viewed_files_persist_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("workbench.sqlite");
        let head = "a".repeat(40);
        {
            let conn = Connection::open(&db_path).unwrap();
            apply_local_mutation(
                &conn,
                "acme/gitpulse",
                42,
                PrReviewSessionMutation::SaveDraftSummary {
                    verdict: PrReviewVerdict::RequestChanges,
                    body: "Needs error handling".to_string(),
                },
            )
            .unwrap();
            apply_local_mutation(
                &conn,
                "acme/gitpulse",
                42,
                PrReviewSessionMutation::UpsertDraftComment {
                    id: "c-1".to_string(),
                    file_path: "src/auth.ts".to_string(),
                    start_line: 11,
                    end_line: 12,
                    side: "new".to_string(),
                    snippet: "+ throw new Error()".to_string(),
                    body: "Use typed DomainError".to_string(),
                    head_oid: head.clone(),
                },
            )
            .unwrap();
            apply_local_mutation(
                &conn,
                "acme/gitpulse",
                42,
                PrReviewSessionMutation::SetFileViewed {
                    file_path: "src/auth.ts".to_string(),
                    viewed: true,
                    head_oid: head.clone(),
                },
            )
            .unwrap();
        }

        // Reopen from disk to prove persistence across app restarts / WebView clears.
        let conn = Connection::open(&db_path).unwrap();
        let snap = reconcile_session_with_remote(
            &conn,
            "acme/gitpulse",
            42,
            sample_remote(&head, Some("PRR_99"), Some("2026-04-02T12:00:00Z")),
        )
        .unwrap();
        assert_eq!(snap.draft_verdict, PrReviewVerdict::RequestChanges);
        assert_eq!(snap.draft_body, "Needs error handling");
        assert_eq!(snap.draft_comments.len(), 1);
        assert_eq!(snap.draft_comments[0].body, "Use typed DomainError");
        assert_eq!(snap.viewed_files, vec!["src/auth.ts".to_string()]);
        assert_eq!(snap.pending_review_id.as_deref(), Some("PRR_99"));
        assert_eq!(snap.sync_state, "synced");
    }

    #[test]
    fn reconcile_detects_new_push_head_oid_drift_without_dropping_drafts() {
        let conn = Connection::open_in_memory().unwrap();
        let old_head = "1".repeat(40);
        let new_head = "2".repeat(40);

        apply_local_mutation(
            &conn,
            "acme/gitpulse",
            7,
            PrReviewSessionMutation::UpsertDraftComment {
                id: "c-1".to_string(),
                file_path: "src/lib.rs".to_string(),
                start_line: 5,
                end_line: 5,
                side: "new".to_string(),
                snippet: "+let x = 1;".to_string(),
                body: "Add docs".to_string(),
                head_oid: old_head.clone(),
            },
        )
        .unwrap();

        let snap = reconcile_session_with_remote(
            &conn,
            "acme/gitpulse",
            7,
            sample_remote(&new_head, None, None),
        )
        .unwrap();
        assert_eq!(snap.sync_state, "outdated");
        assert!(snap
            .conflict_reason
            .as_deref()
            .unwrap_or_default()
            .contains("New commits were pushed"));
        assert_eq!(snap.draft_comments.len(), 1);
        assert_eq!(snap.draft_comments[0].sync_status, "outdated");
    }

    #[test]
    fn reconcile_detects_external_pending_review_edit_conflict() {
        let conn = Connection::open_in_memory().unwrap();
        let head = "a".repeat(40);

        reconcile_session_with_remote(
            &conn,
            "acme/gitpulse",
            7,
            sample_remote(&head, Some("PRR_1"), Some("2026-04-01T10:00:00Z")),
        )
        .unwrap();

        let conflict = reconcile_session_with_remote(
            &conn,
            "acme/gitpulse",
            7,
            sample_remote(&head, Some("PRR_1"), Some("2026-04-01T11:30:00Z")),
        )
        .unwrap();
        assert_eq!(conflict.sync_state, "conflict");
        assert!(conflict
            .conflict_reason
            .as_deref()
            .unwrap_or_default()
            .contains("edited externally"));
    }

    #[test]
    fn parses_graphql_session_payload_and_surfaces_graphql_errors() {
        let ok_json = r#"{
            "data": {
                "viewer": { "login": "ada" },
                "repository": {
                    "pullRequest": {
                        "id": "PR_42",
                        "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "baseRefOid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                        "reviews": {
                            "nodes": [
                                {
                                    "id": "PRR_pending",
                                    "state": "PENDING",
                                    "body": "WIP",
                                    "submittedAt": null,
                                    "updatedAt": "2026-04-02T12:00:00Z",
                                    "author": { "login": "ada" },
                                    "commit": { "oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
                                }
                            ]
                        },
                        "reviewThreads": { "nodes": [] }
                    }
                }
            }
        }"#;
        let parsed = parse_remote_pr_review_state(ok_json).unwrap();
        assert_eq!(parsed.pr_node_id, "PR_42");
        assert_eq!(parsed.pending_review_id.as_deref(), Some("PRR_pending"));
        assert_eq!(parsed.reviews.len(), 0);

        let err_json = r#"{"errors":[{"message":"Resource not accessible by integration"}]}"#;
        let err = parse_remote_pr_review_state(err_json).unwrap_err();
        assert!(err.contains("Resource not accessible"));
    }
}
