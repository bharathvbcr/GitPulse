//! Local SQLite pull-request index with explicit manual full-queue sync.
//!
//! Waylode's default Remote listing caps at 50 open PRs on GitHub and 30 on
//! GitLab / Bitbucket so routine opens and background refreshes stay cheap.
//! Repositories with larger queues (e.g. 81+ open PRs) can explicitly invoke
//! `cmd_forge_sync_pr_index` to walk all remaining pages once (capped at 500
//! open PRs per repo) and persist `PullRequestInfo` rows locally in WAL SQLite.
//! Subsequent panel opens and filter keystrokes read locally from SQLite with
//! zero network calls.

use crate::engine::sqlite_wal::enter_wal;
use crate::github::forge::{
    bitbucket::BitbucketProvider, discover_forge_remote, gitlab::GitLabProvider, ForgeKind,
    ForgeRepoRef,
};
use crate::github::{fetch_open_prs_graphql_paginated, GitHubRepoRef, PullRequestInfo};
use crate::ipc_error::CommandError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Hard cap on open pull requests indexed per repository during manual sync.
pub const MAX_SYNC_OPEN_PRS: usize = 500;

const DB_FILE_NAME: &str = "forge_pr_index.v1.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const WAL_PATIENCE: Duration = Duration::from_secs(2);

/// Per-repository sync metadata returned alongside indexed pull request queries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrIndexMeta {
    pub repo_key: String,
    pub indexed_count: usize,
    pub total_open_count: Option<u64>,
    pub last_sync_at: Option<String>,
    pub etag: Option<String>,
    pub truncated: bool,
}

/// Result of an explicit manual full-queue sync (`cmd_forge_sync_pr_index`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrIndexSyncResult {
    pub pull_requests: Vec<PullRequestInfo>,
    pub meta: PrIndexMeta,
    pub pruned_count: usize,
    pub incremental_hit: bool,
}

/// Result of a local SQLite PR index query (`cmd_forge_query_pr_index`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrIndexQueryResult {
    pub pull_requests: Vec<PullRequestInfo>,
    pub meta: PrIndexMeta,
}

/// Canonical repository key used as the partition key in `forge_pull_requests`.
pub fn canonical_repo_key(host: &str, full_path: &str) -> String {
    format!(
        "{}:{}",
        host.trim().to_ascii_lowercase(),
        full_path.trim().trim_matches('/').to_ascii_lowercase()
    )
}

/// Current UTC timestamp formatted as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_secs_to_rfc3339(secs)
}

fn unix_secs_to_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn default_db_path() -> Result<PathBuf, CommandError> {
    crate::tool_config::default_cache_dir()
        .map(|dir| dir.join(DB_FILE_NAME))
        .ok_or_else(|| {
            CommandError::from("No per-user cache directory available for local PR index")
        })
}

/// WAL-mode SQLite store backing `forge_pull_requests` and `forge_pr_sync_meta`.
pub struct PrIndexStore {
    conn: Connection,
}

impl PrIndexStore {
    /// Opens the default per-user PR index SQLite database.
    pub fn open_default() -> Result<Self, CommandError> {
        let path = default_db_path()?;
        Self::open(&path)
    }

    /// Opens (and initializes if needed) a PR index SQLite database at `path`.
    pub fn open(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                CommandError::from(format!(
                    "Failed to create PR index directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let conn = Connection::open(path).map_err(|e| {
            CommandError::from(format!(
                "Failed to open PR index database {}: {e}",
                path.display()
            ))
        })?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| CommandError::from(format!("Failed to set SQLite busy_timeout: {e}")))?;
        enter_wal(&conn, WAL_PATIENCE)
            .map_err(|e| CommandError::from(format!("Failed to enter SQLite WAL mode: {e}")))?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), CommandError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS forge_pull_requests (
                    repo_key TEXT NOT NULL,
                    number INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    state TEXT NOT NULL,
                    head_ref TEXT NOT NULL,
                    base_ref TEXT NOT NULL,
                    url TEXT NOT NULL,
                    is_draft INTEGER NOT NULL DEFAULT 0,
                    ci_status TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL DEFAULT '',
                    updated_at TEXT NOT NULL DEFAULT '',
                    review_decision TEXT NOT NULL DEFAULT '',
                    first_review_at TEXT NOT NULL DEFAULT '',
                    is_cross_repository INTEGER NOT NULL DEFAULT 0,
                    head_owner TEXT NOT NULL DEFAULT '',
                    synced_at TEXT NOT NULL,
                    PRIMARY KEY (repo_key, number)
                );
                CREATE INDEX IF NOT EXISTS idx_forge_pr_repo_state
                    ON forge_pull_requests (repo_key, state, number DESC);

                CREATE TABLE IF NOT EXISTS forge_pr_sync_meta (
                    repo_key TEXT PRIMARY KEY,
                    total_open_count INTEGER,
                    last_sync_at TEXT,
                    etag TEXT,
                    truncated INTEGER NOT NULL DEFAULT 0
                );
                ",
            )
            .map_err(|e| CommandError::from(format!("Failed to initialize PR index schema: {e}")))
    }

    /// Replaces the open PR snapshot for `repo_key` transactionally, upserting every
    /// fetched PR and pruning any previously cached open PRs that disappeared.
    pub fn replace_open_prs(
        &mut self,
        repo_key: &str,
        prs: &[PullRequestInfo],
        total_open_count: Option<u64>,
        etag: Option<&str>,
        truncated: bool,
        synced_at: &str,
    ) -> Result<usize, CommandError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::from(format!("Failed to begin PR index tx: {e}")))?;

        {
            let mut stmt = tx
                .prepare(
                    "
                    INSERT INTO forge_pull_requests (
                        repo_key, number, title, state, head_ref, base_ref, url,
                        is_draft, ci_status, created_at, updated_at, review_decision,
                        first_review_at, is_cross_repository, head_owner, synced_at
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                        ?8, ?9, ?10, ?11, ?12,
                        ?13, ?14, ?15, ?16
                    )
                    ON CONFLICT(repo_key, number) DO UPDATE SET
                        title = excluded.title,
                        state = excluded.state,
                        head_ref = excluded.head_ref,
                        base_ref = excluded.base_ref,
                        url = excluded.url,
                        is_draft = excluded.is_draft,
                        ci_status = excluded.ci_status,
                        created_at = excluded.created_at,
                        updated_at = excluded.updated_at,
                        review_decision = excluded.review_decision,
                        first_review_at = excluded.first_review_at,
                        is_cross_repository = excluded.is_cross_repository,
                        head_owner = excluded.head_owner,
                        synced_at = excluded.synced_at
                    ",
                )
                .map_err(|e| CommandError::from(format!("Failed to prepare PR upsert: {e}")))?;

            for pr in prs {
                let state = if pr.state.trim().is_empty() {
                    "OPEN"
                } else {
                    pr.state.as_str()
                };
                stmt.execute(params![
                    repo_key,
                    pr.number as i64,
                    pr.title,
                    state,
                    pr.head_ref,
                    pr.base_ref,
                    pr.url,
                    i64::from(pr.is_draft),
                    pr.ci_status,
                    pr.created_at,
                    pr.updated_at,
                    pr.review_decision,
                    pr.first_review_at,
                    i64::from(pr.is_cross_repository),
                    pr.head_owner,
                    synced_at,
                ])
                .map_err(|e| {
                    CommandError::from(format!("Failed to upsert PR #{}: {e}", pr.number))
                })?;
            }
        }

        // Prune any cached open PRs that were absent from this completed sync.
        let pruned = tx
            .execute(
                "DELETE FROM forge_pull_requests
                 WHERE repo_key = ?1 AND UPPER(state) = 'OPEN' AND synced_at != ?2",
                params![repo_key, synced_at],
            )
            .map_err(|e| CommandError::from(format!("Failed to prune stale PRs: {e}")))?;

        let effective_total = total_open_count.map(|v| v as i64);
        tx.execute(
            "
            INSERT INTO forge_pr_sync_meta (repo_key, total_open_count, last_sync_at, etag, truncated)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(repo_key) DO UPDATE SET
                total_open_count = excluded.total_open_count,
                last_sync_at = excluded.last_sync_at,
                etag = excluded.etag,
                truncated = excluded.truncated
            ",
            params![
                repo_key,
                effective_total,
                synced_at,
                etag,
                i64::from(truncated),
            ],
        )
        .map_err(|e| CommandError::from(format!("Failed to update PR sync metadata: {e}")))?;

        tx.commit()
            .map_err(|e| CommandError::from(format!("Failed to commit PR index tx: {e}")))?;
        Ok(pruned)
    }

    /// Updates `last_sync_at` (and optionally `etag`/`total_open_count`) when an
    /// incremental check confirmed the remote queue has not changed.
    pub fn touch_sync_meta(
        &self,
        repo_key: &str,
        total_open_count: Option<u64>,
        etag: Option<&str>,
        truncated: bool,
        synced_at: &str,
    ) -> Result<(), CommandError> {
        let existing = self.get_meta(repo_key)?;
        let merged_total = total_open_count
            .or(existing.total_open_count)
            .map(|v| v as i64);
        let merged_etag = etag.map(str::to_string).or(existing.etag);
        self.conn
            .execute(
                "
                INSERT INTO forge_pr_sync_meta (repo_key, total_open_count, last_sync_at, etag, truncated)
                VALUES (?1, ?2, ?3, ?4, ?5)
                ON CONFLICT(repo_key) DO UPDATE SET
                    total_open_count = excluded.total_open_count,
                    last_sync_at = excluded.last_sync_at,
                    etag = excluded.etag,
                    truncated = excluded.truncated
                ",
                params![
                    repo_key,
                    merged_total,
                    synced_at,
                    merged_etag,
                    i64::from(truncated),
                ],
            )
            .map_err(|e| CommandError::from(format!("Failed to touch PR sync metadata: {e}")))?;
        Ok(())
    }

    /// Reads the newest `updated_at` timestamp among cached open PRs for `repo_key`.
    pub fn max_open_updated_at(&self, repo_key: &str) -> Result<Option<String>, CommandError> {
        self.conn
            .query_row(
                "SELECT MAX(updated_at) FROM forge_pull_requests
                 WHERE repo_key = ?1 AND UPPER(state) = 'OPEN' AND updated_at != ''",
                params![repo_key],
                |row| row.get::<_, Option<String>>(0),
            )
            .map_err(|e| CommandError::from(format!("Failed to read max updated_at: {e}")))
    }

    /// Reads per-repository sync metadata and indexed open PR count.
    pub fn get_meta(&self, repo_key: &str) -> Result<PrIndexMeta, CommandError> {
        let indexed_count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM forge_pull_requests
                 WHERE repo_key = ?1 AND UPPER(state) = 'OPEN'",
                params![repo_key],
                |row| row.get(0),
            )
            .map_err(|e| CommandError::from(format!("Failed to count indexed PRs: {e}")))?;

        struct SyncMetaRow {
            total_open_count: Option<i64>,
            last_sync_at: Option<String>,
            etag: Option<String>,
            truncated: i64,
        }

        let meta_row: Option<SyncMetaRow> = self
            .conn
            .query_row(
                "SELECT total_open_count, last_sync_at, etag, truncated
                 FROM forge_pr_sync_meta
                 WHERE repo_key = ?1",
                params![repo_key],
                |row| {
                    Ok(SyncMetaRow {
                        total_open_count: row.get(0)?,
                        last_sync_at: row.get(1)?,
                        etag: row.get(2)?,
                        truncated: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CommandError::from(format!("Failed to read PR sync meta: {e}")))?;

        let (total_open_count, last_sync_at, etag, truncated) = match meta_row {
            Some(row) => (
                row.total_open_count.and_then(|v| u64::try_from(v).ok()),
                row.last_sync_at,
                row.etag,
                row.truncated != 0,
            ),
            None => (None, None, None, false),
        };

        Ok(PrIndexMeta {
            repo_key: repo_key.to_string(),
            indexed_count: usize::try_from(indexed_count).unwrap_or(0),
            total_open_count,
            last_sync_at,
            etag,
            truncated,
        })
    }

    /// Queries locally indexed pull requests by optional `state` (defaults to `"OPEN"`),
    /// `facet` (`"all"`, `"awaitingReview"`, `"failing"`, `"drafts"`), and `query`
    /// substring matching `#number`, `title`, `head_ref`, or `base_ref`.
    pub fn query_prs(
        &self,
        repo_key: &str,
        state: Option<&str>,
        facet: Option<&str>,
        query: Option<&str>,
    ) -> Result<PrIndexQueryResult, CommandError> {
        let state_filter = state
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "OPEN".to_string());

        let mut stmt = if state_filter == "ALL" {
            self.conn
                .prepare(
                    "SELECT number, title, state, head_ref, base_ref, url, is_draft,
                            ci_status, created_at, updated_at, review_decision,
                            first_review_at, is_cross_repository, head_owner
                     FROM forge_pull_requests
                     WHERE repo_key = ?1
                     ORDER BY number DESC",
                )
                .map_err(|e| CommandError::from(format!("Failed to prepare PR query: {e}")))?
        } else {
            self.conn
                .prepare(
                    "SELECT number, title, state, head_ref, base_ref, url, is_draft,
                            ci_status, created_at, updated_at, review_decision,
                            first_review_at, is_cross_repository, head_owner
                     FROM forge_pull_requests
                     WHERE repo_key = ?1 AND UPPER(state) = ?2
                     ORDER BY number DESC",
                )
                .map_err(|e| CommandError::from(format!("Failed to prepare PR query: {e}")))?
        };

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PullRequestInfo> {
            Ok(PullRequestInfo {
                number: row.get::<_, i64>(0)?.max(0) as u64,
                title: row.get(1)?,
                state: row.get(2)?,
                head_ref: row.get(3)?,
                base_ref: row.get(4)?,
                url: row.get(5)?,
                is_draft: row.get::<_, i64>(6)? != 0,
                ci_status: row.get(7)?,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
                review_decision: row.get(10)?,
                first_review_at: row.get(11)?,
                is_cross_repository: row.get::<_, i64>(12)? != 0,
                head_owner: row.get(13)?,
            })
        };

        let rows: Vec<PullRequestInfo> = if state_filter == "ALL" {
            stmt.query_map(params![repo_key], map_row)
                .map_err(|e| CommandError::from(format!("Failed to execute PR query: {e}")))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CommandError::from(format!("Failed to decode PR row: {e}")))?
        } else {
            stmt.query_map(params![repo_key, state_filter], map_row)
                .map_err(|e| CommandError::from(format!("Failed to execute PR query: {e}")))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CommandError::from(format!("Failed to decode PR row: {e}")))?
        };

        let facet_norm = facet.unwrap_or("all").trim();
        let needle = query.unwrap_or("").trim().to_ascii_lowercase();

        let filtered = rows
            .into_iter()
            .filter(|pr| matches_facet(pr, facet_norm))
            .filter(|pr| {
                if needle.is_empty() {
                    return true;
                }
                let haystack = format!(
                    "#{} {} {} {}",
                    pr.number, pr.title, pr.head_ref, pr.base_ref
                )
                .to_ascii_lowercase();
                haystack.contains(&needle)
            })
            .collect();

        let meta = self.get_meta(repo_key)?;
        Ok(PrIndexQueryResult {
            pull_requests: filtered,
            meta,
        })
    }
}

fn matches_facet(pr: &PullRequestInfo, facet: &str) -> bool {
    match facet {
        "" | "all" => true,
        "awaitingReview" | "awaiting_review" => {
            !pr.is_draft && pr.first_review_at.trim().is_empty()
        }
        "failing" => {
            let status = pr.ci_status.trim().to_ascii_lowercase();
            matches!(
                status.as_str(),
                "failure" | "failing" | "error" | "timed_out"
            )
        }
        "drafts" | "draft" => pr.is_draft,
        _ => true,
    }
}

/// Explicitly walks open pull requests for the repository's configured forge
/// (GitHub, GitLab, or Bitbucket), persists them into the local SQLite index
/// (capped at [`MAX_SYNC_OPEN_PRS`]), prunes closed/merged PRs, and returns
/// the complete indexed open queue.
pub fn sync_pr_index_for_repo(repo_path: &str) -> Result<PrIndexSyncResult, CommandError> {
    let forge_repo = discover_forge_remote(repo_path)?
        .ok_or_else(|| CommandError::from("No supported forge remote configured"))?;
    let mut store = PrIndexStore::open_default()?;
    sync_pr_index_with_store(&forge_repo, &mut store)
}

fn sync_pr_index_with_store(
    forge_repo: &ForgeRepoRef,
    store: &mut PrIndexStore,
) -> Result<PrIndexSyncResult, CommandError> {
    let repo_key = canonical_repo_key(&forge_repo.host, &forge_repo.full_path);
    let existing_meta = store.get_meta(&repo_key)?;
    let cached_max_updated = store.max_open_updated_at(&repo_key)?;

    let batch = match forge_repo.kind {
        ForgeKind::GitHub => {
            let gh_ref = GitHubRepoRef {
                host: forge_repo.host.clone(),
                owner: forge_repo.owner.clone(),
                name: forge_repo.name.clone(),
            };
            fetch_open_prs_graphql_paginated(
                &gh_ref,
                MAX_SYNC_OPEN_PRS,
                existing_meta.indexed_count,
                cached_max_updated.as_deref(),
            )?
        }
        ForgeKind::GitLab => GitLabProvider::new().sync_open_pull_requests(
            forge_repo,
            MAX_SYNC_OPEN_PRS,
            existing_meta.etag.as_deref(),
        )?,
        ForgeKind::Bitbucket => BitbucketProvider::new().sync_open_pull_requests(
            forge_repo,
            MAX_SYNC_OPEN_PRS,
            existing_meta.etag.as_deref(),
        )?,
    };

    let synced_at = now_rfc3339();
    let (pruned_count, incremental_hit) = if batch.not_modified {
        store.touch_sync_meta(
            &repo_key,
            batch.total_open_count,
            batch.etag.as_deref(),
            existing_meta.truncated,
            &synced_at,
        )?;
        (0, true)
    } else {
        let pruned = store.replace_open_prs(
            &repo_key,
            &batch.pull_requests,
            batch.total_open_count,
            batch.etag.as_deref(),
            batch.truncated,
            &synced_at,
        )?;
        (pruned, false)
    };

    let result = store.query_prs(&repo_key, Some("OPEN"), None, None)?;
    Ok(PrIndexSyncResult {
        pull_requests: result.pull_requests,
        meta: result.meta,
        pruned_count,
        incremental_hit,
    })
}

/// Queries the local SQLite pull request index for `repo_path` with zero network calls.
pub fn query_pr_index_for_repo(
    repo_path: &str,
    state: Option<&str>,
    facet: Option<&str>,
    query: Option<&str>,
) -> Result<PrIndexQueryResult, CommandError> {
    let Some(forge_repo) = discover_forge_remote(repo_path)? else {
        return Ok(PrIndexQueryResult {
            pull_requests: Vec::new(),
            meta: PrIndexMeta {
                repo_key: String::new(),
                indexed_count: 0,
                total_open_count: None,
                last_sync_at: None,
                etag: None,
                truncated: false,
            },
        });
    };
    let repo_key = canonical_repo_key(&forge_repo.host, &forge_repo.full_path);
    let store = PrIndexStore::open_default()?;
    store.query_prs(&repo_key, state, facet, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::parse_github_graphql_pr_page;
    use std::time::Instant;

    fn sample_pr(
        number: u64,
        title: &str,
        branch: &str,
        ci: &str,
        draft: bool,
        reviewed: bool,
    ) -> PullRequestInfo {
        PullRequestInfo {
            number,
            title: title.to_string(),
            state: "OPEN".to_string(),
            head_ref: branch.to_string(),
            base_ref: "main".to_string(),
            url: format!("https://github.com/bharathvbcr/GitPulse/pull/{number}"),
            is_draft: draft,
            ci_status: ci.to_string(),
            created_at: "2026-12-01T10:00:00Z".to_string(),
            updated_at: "2026-12-10T10:00:00Z".to_string(),
            review_decision: if reviewed {
                "APPROVED".to_string()
            } else {
                String::new()
            },
            first_review_at: if reviewed {
                "2026-12-02T10:00:00Z".to_string()
            } else {
                String::new()
            },
            is_cross_repository: false,
            head_owner: "bharathvbcr".to_string(),
        }
    }

    #[test]
    fn replace_open_prs_upserts_and_prunes_closed_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PrIndexStore::open(&dir.path().join("idx.sqlite")).unwrap();
        let key = canonical_repo_key("github.com", "bharathvbcr/GitPulse");

        let batch1 = vec![
            sample_pr(
                81,
                "Add SQLite PR index",
                "feat/pr-index",
                "success",
                false,
                true,
            ),
            sample_pr(
                74,
                "Add worktree cleanup guard",
                "feat/worktree-guard",
                "failure",
                false,
                false,
            ),
            sample_pr(
                52,
                "Support self-hosted GitLab subgroups",
                "feat/gitlab-subgroups",
                "success",
                true,
                false,
            ),
        ];
        let pruned1 = store
            .replace_open_prs(
                &key,
                &batch1,
                Some(81),
                Some("etag-1"),
                false,
                "2026-12-13T10:00:00Z",
            )
            .unwrap();
        assert_eq!(pruned1, 0);

        let all = store.query_prs(&key, Some("OPEN"), None, None).unwrap();
        assert_eq!(all.pull_requests.len(), 3);
        assert_eq!(all.meta.indexed_count, 3);
        assert_eq!(all.meta.total_open_count, Some(81));
        assert_eq!(
            all.meta.last_sync_at.as_deref(),
            Some("2026-12-13T10:00:00Z")
        );
        assert_eq!(all.meta.etag.as_deref(), Some("etag-1"));

        // Second sync drops PR #52 (merged/closed) and updates PR #74 title.
        let batch2 = vec![
            sample_pr(
                81,
                "Add SQLite PR index",
                "feat/pr-index",
                "success",
                false,
                true,
            ),
            sample_pr(
                74,
                "Add worktree cleanup guard v2",
                "feat/worktree-guard",
                "success",
                false,
                true,
            ),
        ];
        let pruned2 = store
            .replace_open_prs(
                &key,
                &batch2,
                Some(2),
                Some("etag-2"),
                false,
                "2026-12-13T11:00:00Z",
            )
            .unwrap();
        assert_eq!(pruned2, 1);

        let after = store.query_prs(&key, Some("OPEN"), None, None).unwrap();
        assert_eq!(after.pull_requests.len(), 2);
        assert_eq!(after.pull_requests[0].number, 81);
        assert_eq!(
            after.pull_requests[1].title,
            "Add worktree cleanup guard v2"
        );
        assert_eq!(after.meta.indexed_count, 2);
        assert_eq!(after.meta.total_open_count, Some(2));
    }

    #[test]
    fn query_prs_filters_by_facet_and_text_under_20ms_for_250_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PrIndexStore::open(&dir.path().join("perf.sqlite")).unwrap();
        let key = canonical_repo_key("github.com", "bharathvbcr/GitPulse");

        let prs: Vec<PullRequestInfo> = (1..=250)
            .map(|n| {
                let ci = if n % 5 == 0 { "failure" } else { "success" };
                let draft = n % 7 == 0;
                let reviewed = n % 3 == 0;
                sample_pr(
                    n,
                    &format!("Fix issue {n}"),
                    &format!("fix/branch-{n}"),
                    ci,
                    draft,
                    reviewed,
                )
            })
            .collect();
        store
            .replace_open_prs(&key, &prs, Some(250), None, false, "2026-12-13T12:00:00Z")
            .unwrap();

        let started = Instant::now();
        let res = store
            .query_prs(&key, Some("OPEN"), Some("failing"), Some("#75"))
            .unwrap();
        let elapsed = started.elapsed();

        assert_eq!(res.pull_requests.len(), 1);
        assert_eq!(res.pull_requests[0].number, 75);
        assert!(
            elapsed < Duration::from_millis(20),
            "local SQLite query across 250 PRs took {elapsed:?}"
        );

        let drafts = store
            .query_prs(&key, Some("OPEN"), Some("drafts"), None)
            .unwrap();
        assert_eq!(drafts.pull_requests.len(), 35);

        let awaiting = store
            .query_prs(&key, Some("OPEN"), Some("awaitingReview"), None)
            .unwrap();
        assert!(awaiting
            .pull_requests
            .iter()
            .all(|p| !p.is_draft && p.first_review_at.is_empty()));
    }

    #[test]
    fn parses_github_graphql_pr_page_with_rollup_and_reviews() {
        let raw = r#"{
          "data": {
            "repository": {
              "pullRequests": {
                "totalCount": 81,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjEwMA==" },
                "nodes": [
                  {
                    "number": 74,
                    "title": "Add worktree cleanup guard",
                    "state": "OPEN",
                    "headRefName": "feat/worktree-guard",
                    "baseRefName": "main",
                    "url": "https://github.com/bharathvbcr/GitPulse/pull/74",
                    "isDraft": false,
                    "createdAt": "2026-12-01T10:00:00Z",
                    "updatedAt": "2026-12-10T10:00:00Z",
                    "reviewDecision": "REVIEW_REQUIRED",
                    "isCrossRepository": false,
                    "headRepositoryOwner": { "login": "bharathvbcr" },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] },
                    "reviews": { "nodes": [{ "submittedAt": "2026-12-03T12:00:00Z" }, { "submittedAt": "2026-12-02T08:00:00Z" }] }
                  }
                ]
              }
            }
          }
        }"#;
        let page = parse_github_graphql_pr_page(raw).unwrap();
        assert_eq!(page.total_count, 81);
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("Y3Vyc29yOjEwMA=="));
        assert_eq!(page.pull_requests.len(), 1);
        let pr = &page.pull_requests[0];
        assert_eq!(pr.number, 74);
        assert_eq!(pr.ci_status, "failure");
        assert_eq!(pr.first_review_at, "2026-12-02T08:00:00Z");
        assert_eq!(pr.head_owner, "bharathvbcr");
    }

    #[test]
    fn formats_unix_epoch_to_rfc3339() {
        assert_eq!(unix_secs_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(1_765_660_800), "2025-12-13T21:20:00Z");
    }
}
