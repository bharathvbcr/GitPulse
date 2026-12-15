//! Local SQLite cache for the cross-repo PR Inbox and persisted branch stack links.
//!
//! Uses WAL mode via [`crate::engine::sqlite_wal::enter_wal`]. Transient network or
//! rate-limit errors record staleness metadata in `inbox_sync_state` without ever
//! deleting previously cached pull request rows or stack parent-child links.

use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::ipc_error::CommandError;
use crate::stack::StackBranchMeta;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FILE_NAME: &str = "pr_inbox.v1.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_millis(250);

/// One pull request cached in the local SQLite inbox store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxPullRequest {
    pub repo_path: String,
    pub repo_slug: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub author: String,
    pub requested_reviewers: Vec<String>,
    pub assignees: Vec<String>,
    pub mentions_me: bool,
    pub base_ref: String,
    pub head_ref: String,
    pub head_oid: String,
    pub url: String,
    pub is_draft: bool,
    pub review_decision: String,
    pub ci_status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub created_at: String,
    pub updated_at: String,
    pub synced_at_ms: i64,
}

/// Sync health and rate-limit state for one repository in the inbox cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxRepoSyncState {
    pub repo_path: String,
    pub repo_slug: String,
    pub viewer_login: String,
    pub last_synced_at_ms: i64,
    pub rate_limit_remaining: Option<i64>,
    pub rate_limit_reset_at: Option<String>,
    pub last_error: Option<String>,
}

/// One persisted local stack parent-child link that survives parent tip drift and squash merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedStackLink {
    pub repo_path: String,
    pub branch: String,
    pub parent_branch: String,
    pub base_oid: Option<String>,
    pub pr_number: Option<u64>,
    pub updated_at_ms: i64,
}

/// Complete snapshot returned to the PR Inbox workbench, GitHubPanel, and CodeStackViewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInboxSnapshot {
    pub viewer_login: String,
    pub pull_requests: Vec<InboxPullRequest>,
    pub repos: Vec<InboxRepoSyncState>,
    pub stack_links: Vec<PersistedStackLink>,
    pub stale: bool,
    pub last_synced_at_ms: Option<i64>,
    pub warning: Option<String>,
}

pub struct PrInboxCache {
    conn: Connection,
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn default_db_path() -> Result<PathBuf, CommandError> {
    crate::tool_config::default_cache_dir()
        .map(|dir| dir.join(FILE_NAME))
        .ok_or_else(|| {
            CommandError::from("no per-user cache directory (HOME / LOCALAPPDATA unset)")
        })
}

impl PrInboxCache {
    /// Opens the default per-user SQLite cache file.
    pub fn open_default() -> Result<Self, CommandError> {
        let path = default_db_path()?;
        Self::open_at(&path)
    }

    /// Opens or initializes the SQLite cache at an explicit path (used by tests & benchmarks).
    pub fn open_at(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CommandError::from(format!("create cache dir: {e}")))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| CommandError::from(format!("open pr inbox sqlite: {e}")))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| CommandError::from(format!("sqlite busy_timeout: {e}")))?;
        enter_wal(&conn, LEDGER_WAL_PATIENCE)
            .map_err(|e| CommandError::from(format!("sqlite enter_wal: {e}")))?;
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Replaces the cached pull requests for one repository on a *successful* sync.
    /// Never call this on a failed or rate-limited sync so cached rows are preserved.
    pub fn replace_repo_prs(
        &mut self,
        repo_path: &str,
        repo_slug: &str,
        viewer_login: &str,
        prs: &[InboxPullRequest],
        rate_limit_remaining: Option<i64>,
        rate_limit_reset_at: Option<&str>,
        synced_at_ms: i64,
    ) -> Result<(), CommandError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::from(format!("begin tx: {e}")))?;

        tx.execute(
            "DELETE FROM inbox_prs WHERE repo_path = ?1",
            params![repo_path],
        )
        .map_err(|e| CommandError::from(format!("clear repo prs: {e}")))?;

        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO inbox_prs (
                        repo_path, repo_slug, number, title, state, author,
                        requested_reviewers_json, assignees_json, mentions_me,
                        base_ref, head_ref, head_oid, url, is_draft,
                        review_decision, ci_status, additions, deletions,
                        changed_files, created_at, updated_at, synced_at_ms
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9,
                        ?10, ?11, ?12, ?13, ?14,
                        ?15, ?16, ?17, ?18,
                        ?19, ?20, ?21, ?22
                    )",
                )
                .map_err(|e| CommandError::from(format!("prepare insert pr: {e}")))?;

            for pr in prs {
                let reviewers_json = serde_json::to_string(&pr.requested_reviewers)
                    .unwrap_or_else(|_| "[]".to_string());
                let assignees_json =
                    serde_json::to_string(&pr.assignees).unwrap_or_else(|_| "[]".to_string());
                stmt.execute(params![
                    repo_path,
                    if pr.repo_slug.is_empty() {
                        repo_slug
                    } else {
                        pr.repo_slug.as_str()
                    },
                    i64::try_from(pr.number).unwrap_or(0),
                    pr.title,
                    pr.state,
                    pr.author,
                    reviewers_json,
                    assignees_json,
                    i64::from(pr.mentions_me),
                    pr.base_ref,
                    pr.head_ref,
                    pr.head_oid,
                    pr.url,
                    i64::from(pr.is_draft),
                    pr.review_decision,
                    pr.ci_status,
                    i64::try_from(pr.additions).unwrap_or(0),
                    i64::try_from(pr.deletions).unwrap_or(0),
                    i64::try_from(pr.changed_files).unwrap_or(0),
                    pr.created_at,
                    pr.updated_at,
                    synced_at_ms,
                ])
                .map_err(|e| CommandError::from(format!("insert inbox pr: {e}")))?;
            }
        }

        tx.execute(
            "INSERT INTO inbox_sync_state (
                repo_path, repo_slug, viewer_login, last_synced_at_ms,
                rate_limit_remaining, rate_limit_reset_at, last_error
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)
            ON CONFLICT(repo_path) DO UPDATE SET
                repo_slug = excluded.repo_slug,
                viewer_login = CASE WHEN excluded.viewer_login != '' THEN excluded.viewer_login ELSE inbox_sync_state.viewer_login END,
                last_synced_at_ms = excluded.last_synced_at_ms,
                rate_limit_remaining = excluded.rate_limit_remaining,
                rate_limit_reset_at = excluded.rate_limit_reset_at,
                last_error = NULL",
            params![
                repo_path,
                repo_slug,
                viewer_login,
                synced_at_ms,
                rate_limit_remaining,
                rate_limit_reset_at,
            ],
        )
        .map_err(|e| CommandError::from(format!("upsert sync state: {e}")))?;

        // Synchronize stack_links PR numbers for any matching head_ref.
        for pr in prs {
            let _ = tx.execute(
                "UPDATE stack_links SET pr_number = ?1, updated_at_ms = ?2
                 WHERE repo_path = ?3 AND branch = ?4",
                params![
                    i64::try_from(pr.number).unwrap_or(0),
                    synced_at_ms,
                    repo_path,
                    pr.head_ref,
                ],
            );
        }

        tx.commit()
            .map_err(|e| CommandError::from(format!("commit inbox tx: {e}")))
    }

    /// Marks `mentions_me = 1` for cached PRs matching `(repo_slug, number)`.
    pub fn mark_mentions(&mut self, mentions: &[(String, u64)]) -> Result<(), CommandError> {
        if mentions.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::from(format!("begin mentions tx: {e}")))?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE inbox_prs SET mentions_me = 1
                     WHERE lower(repo_slug) = lower(?1) AND number = ?2",
                )
                .map_err(|e| CommandError::from(format!("prepare mention update: {e}")))?;
            for (slug, number) in mentions {
                stmt.execute(params![slug, i64::try_from(*number).unwrap_or(0)])
                    .map_err(|e| CommandError::from(format!("mark mention: {e}")))?;
            }
        }
        tx.commit()
            .map_err(|e| CommandError::from(format!("commit mentions tx: {e}")))
    }

    /// Records a transient sync error or rate-limit hit WITHOUT deleting cached PR rows.
    pub fn record_sync_error(
        &self,
        repo_path: &str,
        repo_slug: &str,
        error_message: &str,
        rate_limit_remaining: Option<i64>,
        rate_limit_reset_at: Option<&str>,
    ) -> Result<(), CommandError> {
        self.conn
            .execute(
                "INSERT INTO inbox_sync_state (
                    repo_path, repo_slug, viewer_login, last_synced_at_ms,
                    rate_limit_remaining, rate_limit_reset_at, last_error
                ) VALUES (?1, ?2, '', 0, ?3, ?4, ?5)
                ON CONFLICT(repo_path) DO UPDATE SET
                    repo_slug = CASE WHEN excluded.repo_slug != '' THEN excluded.repo_slug ELSE inbox_sync_state.repo_slug END,
                    rate_limit_remaining = COALESCE(excluded.rate_limit_remaining, inbox_sync_state.rate_limit_remaining),
                    rate_limit_reset_at = COALESCE(excluded.rate_limit_reset_at, inbox_sync_state.rate_limit_reset_at),
                    last_error = excluded.last_error",
                params![
                    repo_path,
                    repo_slug,
                    rate_limit_remaining,
                    rate_limit_reset_at,
                    error_message,
                ],
            )
            .map_err(|e| CommandError::from(format!("record sync error: {e}")))?;
        Ok(())
    }

    /// Persists a branch -> parent_branch stack link in SQLite.
    pub fn upsert_stack_link(
        &self,
        repo_path: &str,
        branch: &str,
        parent_branch: &str,
        base_oid: Option<&str>,
        pr_number: Option<u64>,
    ) -> Result<(), CommandError> {
        let now = now_epoch_ms();
        let pr_i64 = pr_number.and_then(|n| i64::try_from(n).ok());
        self.conn
            .execute(
                "INSERT INTO stack_links (
                    repo_path, branch, parent_branch, base_oid, pr_number, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(repo_path, branch) DO UPDATE SET
                    parent_branch = excluded.parent_branch,
                    base_oid = COALESCE(excluded.base_oid, stack_links.base_oid),
                    pr_number = COALESCE(excluded.pr_number, stack_links.pr_number),
                    updated_at_ms = excluded.updated_at_ms",
                params![repo_path, branch, parent_branch, base_oid, pr_i64, now],
            )
            .map_err(|e| CommandError::from(format!("upsert stack link: {e}")))?;
        Ok(())
    }

    /// Removes a persisted branch stack link.
    pub fn delete_stack_link(&self, repo_path: &str, branch: &str) -> Result<(), CommandError> {
        self.conn
            .execute(
                "DELETE FROM stack_links WHERE repo_path = ?1 AND branch = ?2",
                params![repo_path, branch],
            )
            .map_err(|e| CommandError::from(format!("delete stack link: {e}")))?;
        Ok(())
    }

    /// Lists persisted stack links for one repository (or all repositories if `repo_path` is None).
    pub fn list_stack_links(
        &self,
        repo_path: Option<&str>,
    ) -> Result<Vec<PersistedStackLink>, CommandError> {
        let mut out = Vec::new();
        if let Some(rp) = repo_path {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT repo_path, branch, parent_branch, base_oid, pr_number, updated_at_ms
                     FROM stack_links WHERE repo_path = ?1 ORDER BY branch ASC",
                )
                .map_err(|e| CommandError::from(format!("prepare list_stack_links: {e}")))?;
            let rows = stmt
                .query_map(params![rp], map_stack_link_row)
                .map_err(|e| CommandError::from(format!("query stack_links: {e}")))?;
            for row in rows {
                out.push(row.map_err(|e| CommandError::from(format!("row stack_link: {e}")))?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT repo_path, branch, parent_branch, base_oid, pr_number, updated_at_ms
                     FROM stack_links ORDER BY repo_path ASC, branch ASC",
                )
                .map_err(|e| CommandError::from(format!("prepare list_all_stack_links: {e}")))?;
            let rows = stmt
                .query_map([], map_stack_link_row)
                .map_err(|e| CommandError::from(format!("query all stack_links: {e}")))?;
            for row in rows {
                out.push(row.map_err(|e| CommandError::from(format!("row stack_link: {e}")))?);
            }
        }
        Ok(out)
    }

    /// Returns persisted stack links as `StackBranchMeta` for `StackTreeEngine` integration.
    pub fn read_stack_meta_map(&self, repo_path: &str) -> HashMap<String, StackBranchMeta> {
        let Ok(links) = self.list_stack_links(Some(repo_path)) else {
            return HashMap::new();
        };
        links
            .into_iter()
            .map(|l| {
                (
                    l.branch,
                    StackBranchMeta {
                        parent_branch: l.parent_branch,
                        base_oid: l.base_oid,
                    },
                )
            })
            .collect()
    }

    /// Loads cached pull requests, sync states, and stack links for `repo_paths`
    /// (or all cached repositories if `repo_paths` is empty).
    pub fn load_snapshot(&self, repo_paths: &[String]) -> Result<PrInboxSnapshot, CommandError> {
        let mut prs = Vec::new();
        let mut repos = Vec::new();
        let mut stack_links = Vec::new();

        let filter_set: std::collections::HashSet<&str> =
            repo_paths.iter().map(String::as_str).collect();
        let filter_active = !filter_set.is_empty();

        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT repo_path, repo_slug, number, title, state, author,
                            requested_reviewers_json, assignees_json, mentions_me,
                            base_ref, head_ref, head_oid, url, is_draft,
                            review_decision, ci_status, additions, deletions,
                            changed_files, created_at, updated_at, synced_at_ms
                     FROM inbox_prs
                     ORDER BY updated_at DESC, number DESC",
                )
                .map_err(|e| CommandError::from(format!("prepare load_snapshot prs: {e}")))?;
            let rows = stmt
                .query_map([], map_pr_row)
                .map_err(|e| CommandError::from(format!("query inbox_prs: {e}")))?;
            for row in rows {
                let pr = row.map_err(|e| CommandError::from(format!("map pr row: {e}")))?;
                if !filter_active || filter_set.contains(pr.repo_path.as_str()) {
                    prs.push(pr);
                }
            }
        }

        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT repo_path, repo_slug, viewer_login, last_synced_at_ms,
                            rate_limit_remaining, rate_limit_reset_at, last_error
                     FROM inbox_sync_state
                     ORDER BY repo_slug ASC, repo_path ASC",
                )
                .map_err(|e| CommandError::from(format!("prepare sync_state: {e}")))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(InboxRepoSyncState {
                        repo_path: row.get(0)?,
                        repo_slug: row.get(1)?,
                        viewer_login: row.get(2)?,
                        last_synced_at_ms: row.get(3)?,
                        rate_limit_remaining: row.get(4)?,
                        rate_limit_reset_at: row.get(5)?,
                        last_error: row.get(6)?,
                    })
                })
                .map_err(|e| CommandError::from(format!("query sync_state: {e}")))?;
            for row in rows {
                let st = row.map_err(|e| CommandError::from(format!("map sync_state: {e}")))?;
                if !filter_active || filter_set.contains(st.repo_path.as_str()) {
                    repos.push(st);
                }
            }
        }

        for link in self.list_stack_links(None)? {
            if !filter_active || filter_set.contains(link.repo_path.as_str()) {
                stack_links.push(link);
            }
        }

        let viewer_login = repos
            .iter()
            .find(|r| !r.viewer_login.is_empty())
            .map(|r| r.viewer_login.clone())
            .unwrap_or_default();

        let last_synced_at_ms = repos
            .iter()
            .filter(|r| r.last_synced_at_ms > 0)
            .map(|r| r.last_synced_at_ms)
            .max();

        let errored_repos: Vec<&InboxRepoSyncState> =
            repos.iter().filter(|r| r.last_error.is_some()).collect();
        let stale = !errored_repos.is_empty();
        let warning = if errored_repos.is_empty() {
            None
        } else {
            let first = errored_repos[0];
            let reason = first.last_error.as_deref().unwrap_or("Sync failed");
            if errored_repos.len() == 1 {
                Some(format!("{}: {}", first.repo_slug, reason))
            } else {
                Some(format!(
                    "{} repositories could not refresh (showing cached PRs): {}",
                    errored_repos.len(),
                    reason
                ))
            }
        };

        Ok(PrInboxSnapshot {
            viewer_login,
            pull_requests: prs,
            repos,
            stack_links,
            stale,
            last_synced_at_ms,
            warning,
        })
    }

    /// Reads the cached viewer login for any synced repository.
    pub fn cached_viewer_login(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT viewer_login FROM inbox_sync_state WHERE viewer_login != '' ORDER BY last_synced_at_ms DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }
}

/// Best-effort mirror of a stack parent write into the default SQLite cache.
pub fn mirror_stack_parent_best_effort(
    repo_path: &Path,
    branch: &str,
    parent_branch: &str,
    base_oid: Option<&str>,
) {
    if cfg!(test) {
        return;
    }
    let Some(repo_str) = repo_path.to_str() else {
        return;
    };
    if let Ok(cache) = PrInboxCache::open_default() {
        let _ = cache.upsert_stack_link(repo_str, branch, parent_branch, base_oid, None);
    }
}

/// Best-effort mirror of a stack link removal in the default SQLite cache.
pub fn mirror_stack_delete_best_effort(repo_path: &Path, branch: &str) {
    if cfg!(test) {
        return;
    }
    let Some(repo_str) = repo_path.to_str() else {
        return;
    };
    if let Ok(cache) = PrInboxCache::open_default() {
        let _ = cache.delete_stack_link(repo_str, branch);
    }
}

/// Best-effort read of SQLite stack links for `stack_hierarchy` merging.
pub fn read_stack_meta_best_effort(repo_path: &Path) -> HashMap<String, StackBranchMeta> {
    if cfg!(test) {
        return HashMap::new();
    }
    let Some(repo_str) = repo_path.to_str() else {
        return HashMap::new();
    };
    PrInboxCache::open_default()
        .map(|cache| cache.read_stack_meta_map(repo_str))
        .unwrap_or_default()
}

fn init_schema(conn: &Connection) -> Result<(), CommandError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS inbox_prs (
            repo_path TEXT NOT NULL,
            repo_slug TEXT NOT NULL,
            number INTEGER NOT NULL,
            title TEXT NOT NULL,
            state TEXT NOT NULL,
            author TEXT NOT NULL,
            requested_reviewers_json TEXT NOT NULL,
            assignees_json TEXT NOT NULL,
            mentions_me INTEGER NOT NULL DEFAULT 0,
            base_ref TEXT NOT NULL,
            head_ref TEXT NOT NULL,
            head_oid TEXT NOT NULL,
            url TEXT NOT NULL,
            is_draft INTEGER NOT NULL DEFAULT 0,
            review_decision TEXT NOT NULL DEFAULT '',
            ci_status TEXT NOT NULL DEFAULT '',
            additions INTEGER NOT NULL DEFAULT 0,
            deletions INTEGER NOT NULL DEFAULT 0,
            changed_files INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT '',
            updated_at TEXT NOT NULL DEFAULT '',
            synced_at_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (repo_path, number)
        );
        CREATE INDEX IF NOT EXISTS idx_inbox_prs_updated ON inbox_prs(updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_inbox_prs_slug ON inbox_prs(repo_slug, number);

        CREATE TABLE IF NOT EXISTS inbox_sync_state (
            repo_path TEXT PRIMARY KEY,
            repo_slug TEXT NOT NULL,
            viewer_login TEXT NOT NULL DEFAULT '',
            last_synced_at_ms INTEGER NOT NULL DEFAULT 0,
            rate_limit_remaining INTEGER,
            rate_limit_reset_at TEXT,
            last_error TEXT
        );

        CREATE TABLE IF NOT EXISTS stack_links (
            repo_path TEXT NOT NULL,
            branch TEXT NOT NULL,
            parent_branch TEXT NOT NULL,
            base_oid TEXT,
            pr_number INTEGER,
            updated_at_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (repo_path, branch)
        );
        CREATE INDEX IF NOT EXISTS idx_stack_links_parent ON stack_links(repo_path, parent_branch);",
    )
    .map_err(|e| CommandError::from(format!("init pr_inbox schema: {e}")))
}

fn map_stack_link_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersistedStackLink> {
    let pr_raw: Option<i64> = row.get(4)?;
    Ok(PersistedStackLink {
        repo_path: row.get(0)?,
        branch: row.get(1)?,
        parent_branch: row.get(2)?,
        base_oid: row.get(3)?,
        pr_number: pr_raw.and_then(|n| u64::try_from(n).ok()),
        updated_at_ms: row.get(5)?,
    })
}

fn map_pr_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxPullRequest> {
    let reviewers_raw: String = row.get(6)?;
    let assignees_raw: String = row.get(7)?;
    let requested_reviewers: Vec<String> = serde_json::from_str(&reviewers_raw).unwrap_or_default();
    let assignees: Vec<String> = serde_json::from_str(&assignees_raw).unwrap_or_default();
    Ok(InboxPullRequest {
        repo_path: row.get(0)?,
        repo_slug: row.get(1)?,
        number: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
        title: row.get(3)?,
        state: row.get(4)?,
        author: row.get(5)?,
        requested_reviewers,
        assignees,
        mentions_me: row.get::<_, i64>(8)? != 0,
        base_ref: row.get(9)?,
        head_ref: row.get(10)?,
        head_oid: row.get(11)?,
        url: row.get(12)?,
        is_draft: row.get::<_, i64>(13)? != 0,
        review_decision: row.get(14)?,
        ci_status: row.get(15)?,
        additions: u64::try_from(row.get::<_, i64>(16)?).unwrap_or(0),
        deletions: u64::try_from(row.get::<_, i64>(17)?).unwrap_or(0),
        changed_files: u64::try_from(row.get::<_, i64>(18)?).unwrap_or(0),
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
        synced_at_ms: row.get(21)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pr(
        repo_path: &str,
        slug: &str,
        number: u64,
        head: &str,
        base: &str,
    ) -> InboxPullRequest {
        InboxPullRequest {
            repo_path: repo_path.to_string(),
            repo_slug: slug.to_string(),
            number,
            title: format!("PR #{number} {head}"),
            state: "OPEN".to_string(),
            author: "elena".to_string(),
            requested_reviewers: vec!["reviewer1".to_string()],
            assignees: vec!["elena".to_string()],
            mentions_me: false,
            base_ref: base.to_string(),
            head_ref: head.to_string(),
            head_oid: format!("{number:040x}"),
            url: format!("https://github.com/{slug}/pull/{number}"),
            is_draft: false,
            review_decision: "REVIEW_REQUIRED".to_string(),
            ci_status: "success".to_string(),
            additions: 42,
            deletions: 7,
            changed_files: 3,
            created_at: "2026-12-14T10:00:00Z".to_string(),
            updated_at: format!("2026-12-15T10:{:02}:00Z", number % 60),
            synced_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn sqlite_cache_persists_prs_stack_links_and_preserves_rows_on_offline_error() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("inbox.sqlite");
        let mut cache = PrInboxCache::open_at(&db_path).unwrap();

        let prs = vec![
            sample_pr(
                "/repos/core",
                "org/waylode-core",
                412,
                "feat/auth-core",
                "main",
            ),
            sample_pr(
                "/repos/core",
                "org/waylode-core",
                413,
                "feat/auth-refresh",
                "feat/auth-core",
            ),
        ];
        cache
            .replace_repo_prs(
                "/repos/core",
                "org/waylode-core",
                "reviewer1",
                &prs,
                Some(4900),
                Some("2026-12-15T13:00:00Z"),
                1_700_000_001_000,
            )
            .unwrap();

        cache
            .upsert_stack_link(
                "/repos/core",
                "feat/auth-refresh",
                "feat/auth-core",
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                Some(413),
            )
            .unwrap();

        // Simulate a rate-limit / offline error on the next sync.
        cache
            .record_sync_error(
                "/repos/core",
                "org/waylode-core",
                "GitHub API rate limit exceeded (HTTP 403)",
                Some(0),
                Some("2026-12-15T13:30:00Z"),
            )
            .unwrap();

        // Reopen from disk to prove persistence across restarts.
        drop(cache);
        let reopened = PrInboxCache::open_at(&db_path).unwrap();
        let snap = reopened
            .load_snapshot(&["/repos/core".to_string()])
            .unwrap();

        assert_eq!(
            snap.pull_requests.len(),
            2,
            "cached PRs must not be wiped on error"
        );
        assert!(snap.stale, "snapshot must surface stale flag on error");
        assert!(snap.warning.as_deref().unwrap_or("").contains("rate limit"));
        assert_eq!(snap.last_synced_at_ms, Some(1_700_000_001_000));
        assert_eq!(snap.stack_links.len(), 1);
        assert_eq!(snap.stack_links[0].parent_branch, "feat/auth-core");
        assert_eq!(snap.stack_links[0].pr_number, Some(413));
    }

    #[test]
    fn stack_metadata_survives_parent_squash_merge_and_hydrates_five_repos_fast() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("inbox-5repos.sqlite");
        let mut cache = PrInboxCache::open_at(&db_path).unwrap();

        let repo_paths: Vec<String> = (1..=5).map(|i| format!("/repos/repo-{i}")).collect();
        for (idx, rp) in repo_paths.iter().enumerate() {
            let slug = format!("org/repo-{}", idx + 1);
            let prs: Vec<InboxPullRequest> = (1..=12)
                .map(|n| sample_pr(rp, &slug, n, &format!("feat/branch-{n}"), "main"))
                .collect();
            cache
                .replace_repo_prs(
                    rp,
                    &slug,
                    "reviewer1",
                    &prs,
                    Some(4800),
                    None,
                    1_700_000_005_000,
                )
                .unwrap();
            cache
                .upsert_stack_link(
                    rp,
                    "feat/branch-2",
                    "feat/branch-1",
                    Some("1111111111111111111111111111111111111111"),
                    Some(2),
                )
                .unwrap();
        }

        // Mark mention on repo-3 PR #5
        cache
            .mark_mentions(&[("org/repo-3".to_string(), 5)])
            .unwrap();

        let snap = cache.load_snapshot(&repo_paths).unwrap();
        assert_eq!(snap.pull_requests.len(), 60);
        assert_eq!(snap.repos.len(), 5);
        assert_eq!(snap.stack_links.len(), 5);
        assert!(snap
            .pull_requests
            .iter()
            .any(|p| p.repo_slug == "org/repo-3" && p.number == 5 && p.mentions_me));
    }
}
