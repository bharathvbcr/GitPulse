//! Local SQLite PR backlog cache keyed by `(forge_kind, host, repo_full_path)`.
//!
//! Stores normalized open pull/merge request metadata, pagination cursors, ETags,
//! remote `total_count`, quota snapshots, and last-synced timestamps strictly on
//! the local filesystem (WAL mode, zero cloud or relay dependencies).

use super::{ForgeKind, ForgePullRequest, ForgeRepoRef};
use crate::github::PullRequestInfo;
use crate::ipc_error::CommandError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Current SQLite schema version (`PRAGMA user_version`).
pub const BACKLOG_SCHEMA_VERSION: i32 = 1;

/// Default collapsed preview page size returned when `query.limit == 0`.
pub const DEFAULT_BACKLOG_QUERY_LIMIT: usize = 50;

/// Hard upper bound on a single query page to avoid accidental unbounded memory spikes.
pub const MAX_BACKLOG_QUERY_LIMIT: usize = 2_000;

/// Normalized PR row stored in the local backlog cache.
///
/// Extends [`ForgePullRequest`] with GitHub-specific review/fork metadata so both
/// GitHub and GitLab/Bitbucket PRs round-trip cleanly into [`PullRequestInfo`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPullRequest {
    pub pr: ForgePullRequest,
    #[serde(default)]
    pub review_decision: String,
    #[serde(default)]
    pub first_review_at: String,
    #[serde(default)]
    pub is_cross_repository: bool,
    #[serde(default)]
    pub head_owner: String,
}

impl From<ForgePullRequest> for CachedPullRequest {
    fn from(pr: ForgePullRequest) -> Self {
        let head_owner = pr.author.clone();
        Self {
            pr,
            review_decision: String::new(),
            first_review_at: String::new(),
            is_cross_repository: false,
            head_owner,
        }
    }
}

impl From<PullRequestInfo> for CachedPullRequest {
    fn from(info: PullRequestInfo) -> Self {
        Self {
            pr: ForgePullRequest {
                number: info.number,
                title: info.title,
                state: info.state,
                head_ref: info.head_ref,
                base_ref: info.base_ref,
                url: info.url,
                is_draft: info.is_draft,
                ci_status: info.ci_status,
                created_at: info.created_at,
                updated_at: info.updated_at,
                author: info.head_owner.clone(),
            },
            review_decision: info.review_decision,
            first_review_at: info.first_review_at,
            is_cross_repository: info.is_cross_repository,
            head_owner: info.head_owner,
        }
    }
}

impl From<CachedPullRequest> for PullRequestInfo {
    fn from(cached: CachedPullRequest) -> Self {
        let head_owner = if cached.head_owner.is_empty() {
            cached.pr.author
        } else {
            cached.head_owner
        };
        Self {
            number: cached.pr.number,
            title: cached.pr.title,
            state: cached.pr.state,
            head_ref: cached.pr.head_ref,
            base_ref: cached.pr.base_ref,
            url: cached.pr.url,
            is_draft: cached.pr.is_draft,
            ci_status: cached.pr.ci_status,
            created_at: cached.pr.created_at,
            updated_at: cached.pr.updated_at,
            review_decision: cached.review_decision,
            first_review_at: cached.first_review_at,
            is_cross_repository: cached.is_cross_repository,
            head_owner,
        }
    }
}

/// Filter and pagination options for querying the local PR backlog cache.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBacklogQuery {
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: usize,
    /// `"all"` | `"awaitingReview"` | `"awaiting_review"` | `"failing"` | `"drafts"` | `"ready"`
    #[serde(default)]
    pub facet: String,
    #[serde(default)]
    pub search: String,
}

/// Full-backlog facet counts computed across all cached open PRs for a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBacklogFacetCounts {
    pub all: u64,
    pub awaiting_review: u64,
    pub failing: u64,
    pub ready: u64,
    pub drafts: u64,
}

/// Public sync state snapshot surfaced to the UI and IPC callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBacklogSyncStatus {
    pub forge_kind: ForgeKind,
    pub host: String,
    pub full_path: String,
    /// `"idle"` | `"syncing"` | `"paused_quota"` | `"error"`
    pub status: String,
    pub synced_count: u64,
    pub total_count: Option<u64>,
    pub complete: bool,
    pub last_synced_at: Option<String>,
    pub resume_at_epoch: Option<u64>,
    pub quota_remaining: Option<u64>,
    pub quota_limit: Option<u64>,
    pub last_error: Option<String>,
}

/// Internal persisted sync cursor/watermark metadata used by the sync coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCheckpoint {
    pub status: PrBacklogSyncStatus,
    pub cursor: Option<String>,
    pub etag: Option<String>,
    pub sync_generation: u64,
    pub last_updated_watermark: Option<String>,
}

/// Paginated local query result returned to `GitHubPanel` and `ForgeImportModal`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrBacklogPage {
    pub items: Vec<PullRequestInfo>,
    pub total_cached: u64,
    pub total_remote: Option<u64>,
    pub matching_count: u64,
    pub offset: usize,
    pub limit: usize,
    pub facet_counts: PrBacklogFacetCounts,
    pub sync: PrBacklogSyncStatus,
}

/// Local SQLite store for normalized open PR backlogs.
pub struct PrBacklogStore {
    conn: Connection,
}

impl PrBacklogStore {
    /// Resolves the default local SQLite path under Waylode's profile directory.
    pub fn default_db_path() -> Result<PathBuf, CommandError> {
        let base = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::from("Waylode profile directory is unavailable"))?;
        Ok(base.join("pr_backlog_cache.sqlite"))
    }

    /// Opens the default local backlog cache database, creating parent directories
    /// and running schema migrations if needed.
    pub fn open_default() -> Result<Self, CommandError> {
        let path = Self::default_db_path()?;
        Self::open_at(&path)
    }

    /// Opens (or creates) a backlog cache database at `path` and runs pending migrations.
    pub fn open_at(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CommandError::from(format!("Failed to create PR cache directory: {e}"))
                })?;
            }
        }
        let conn = Connection::open(path).map_err(|e| {
            CommandError::from(format!("Failed to open PR backlog cache SQLite DB: {e}"))
        })?;
        Self::configure_and_migrate(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, CommandError> {
        let conn = Connection::open_in_memory().map_err(|e| {
            CommandError::from(format!("Failed to open in-memory PR backlog DB: {e}"))
        })?;
        Self::configure_and_migrate(conn)
    }

    fn configure_and_migrate(mut conn: Connection) -> Result<Self, CommandError> {
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| CommandError::from(format!("SQLite busy_timeout failed: {e}")))?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        let _ = conn.pragma_update(None, "foreign_keys", "ON");
        migrate_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Reads the current persisted checkpoint for `repo`.
    pub fn load_checkpoint(&self, repo: &ForgeRepoRef) -> Result<SyncCheckpoint, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let row = self
            .conn
            .query_row(
                "SELECT cursor, etag, total_count, synced_count, sync_generation,
                        last_synced_at, last_updated_watermark, complete, status,
                        resume_at_epoch, quota_remaining, quota_limit, last_error
                 FROM pr_backlog_sync_state
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3",
                params![kind_key, repo.host, repo.full_path],
                |r| {
                    Ok(SyncCheckpoint {
                        cursor: r.get(0)?,
                        etag: r.get(1)?,
                        sync_generation: r.get::<_, i64>(4)?.max(0) as u64,
                        last_updated_watermark: r.get(6)?,
                        status: PrBacklogSyncStatus {
                            forge_kind: repo.kind,
                            host: repo.host.clone(),
                            full_path: repo.full_path.clone(),
                            total_count: r.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64),
                            synced_count: r.get::<_, i64>(3)?.max(0) as u64,
                            last_synced_at: r.get(5)?,
                            complete: r.get::<_, i64>(7)? != 0,
                            status: r.get(8)?,
                            resume_at_epoch: r.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
                            quota_remaining: r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
                            quota_limit: r.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u64),
                            last_error: r.get(12)?,
                        },
                    })
                },
            )
            .optional()
            .map_err(|e| CommandError::from(format!("Failed reading PR sync state: {e}")))?;

        Ok(row.unwrap_or_else(|| SyncCheckpoint {
            cursor: None,
            etag: None,
            sync_generation: 0,
            last_updated_watermark: None,
            status: PrBacklogSyncStatus {
                forge_kind: repo.kind,
                host: repo.host.clone(),
                full_path: repo.full_path.clone(),
                status: "idle".to_string(),
                synced_count: 0,
                total_count: None,
                complete: false,
                last_synced_at: None,
                resume_at_epoch: None,
                quota_remaining: None,
                quota_limit: None,
                last_error: None,
            },
        }))
    }

    /// Marks the repository's sync state (e.g. `syncing`, `paused_quota`, `error`, `idle`).
    #[allow(clippy::too_many_arguments)]
    pub fn update_sync_status(
        &mut self,
        repo: &ForgeRepoRef,
        status: &str,
        resume_at_epoch: Option<u64>,
        quota_remaining: Option<u64>,
        quota_limit: Option<u64>,
        last_error: Option<&str>,
    ) -> Result<PrBacklogSyncStatus, CommandError> {
        let current = self.load_checkpoint(repo)?;
        let kind_key = forge_kind_key(repo.kind);
        let synced_count = self.count_entries(repo)?;
        self.conn
            .execute(
                "INSERT INTO pr_backlog_sync_state (
                    forge_kind, host, repo_full_path, cursor, etag, total_count,
                    synced_count, sync_generation, last_synced_at, last_updated_watermark,
                    complete, status, resume_at_epoch, quota_remaining, quota_limit, last_error
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(forge_kind, host, repo_full_path) DO UPDATE SET
                    synced_count = excluded.synced_count,
                    status = excluded.status,
                    resume_at_epoch = excluded.resume_at_epoch,
                    quota_remaining = COALESCE(excluded.quota_remaining, pr_backlog_sync_state.quota_remaining),
                    quota_limit = COALESCE(excluded.quota_limit, pr_backlog_sync_state.quota_limit),
                    last_error = excluded.last_error",
                params![
                    kind_key,
                    repo.host,
                    repo.full_path,
                    current.cursor,
                    current.etag,
                    current.status.total_count.map(|v| v as i64),
                    synced_count as i64,
                    current.sync_generation as i64,
                    current.status.last_synced_at,
                    current.last_updated_watermark,
                    if current.status.complete { 1i64 } else { 0i64 },
                    status,
                    resume_at_epoch.map(|v| v as i64),
                    quota_remaining.or(current.status.quota_remaining).map(|v| v as i64),
                    quota_limit.or(current.status.quota_limit).map(|v| v as i64),
                    last_error,
                ],
            )
            .map_err(|e| CommandError::from(format!("Failed updating PR sync status: {e}")))?;
        Ok(self.load_checkpoint(repo)?.status)
    }

    /// Transactionally upserts one page of open PRs and updates cursor/ETag/total/quota metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_page(
        &mut self,
        repo: &ForgeRepoRef,
        items: &[CachedPullRequest],
        sync_generation: u64,
        next_cursor: Option<&str>,
        etag: Option<&str>,
        total_count: Option<u64>,
        quota_remaining: Option<u64>,
        quota_limit: Option<u64>,
    ) -> Result<u64, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let current = self.load_checkpoint(repo)?;
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::from(format!("SQLite transaction start failed: {e}")))?;

        let mut max_updated = current.last_updated_watermark.clone().unwrap_or_default();
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO pr_backlog_entries (
                        forge_kind, host, repo_full_path, number, title, state,
                        head_ref, base_ref, url, is_draft, ci_status, created_at,
                        updated_at, author, review_decision, first_review_at,
                        is_cross_repository, head_owner, sync_generation
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                        ?14, ?15, ?16, ?17, ?18, ?19
                     )
                     ON CONFLICT(forge_kind, host, repo_full_path, number) DO UPDATE SET
                        title = excluded.title,
                        state = excluded.state,
                        head_ref = excluded.head_ref,
                        base_ref = excluded.base_ref,
                        url = excluded.url,
                        is_draft = excluded.is_draft,
                        ci_status = excluded.ci_status,
                        created_at = excluded.created_at,
                        updated_at = excluded.updated_at,
                        author = excluded.author,
                        review_decision = excluded.review_decision,
                        first_review_at = excluded.first_review_at,
                        is_cross_repository = excluded.is_cross_repository,
                        head_owner = excluded.head_owner,
                        sync_generation = excluded.sync_generation",
                )
                .map_err(|e| CommandError::from(format!("SQLite prepare upsert failed: {e}")))?;

            for item in items {
                if item.pr.updated_at > max_updated {
                    max_updated = item.pr.updated_at.clone();
                }
                stmt.execute(params![
                    kind_key,
                    repo.host,
                    repo.full_path,
                    item.pr.number as i64,
                    item.pr.title,
                    item.pr.state,
                    item.pr.head_ref,
                    item.pr.base_ref,
                    item.pr.url,
                    if item.pr.is_draft { 1i64 } else { 0i64 },
                    item.pr.ci_status,
                    item.pr.created_at,
                    item.pr.updated_at,
                    item.pr.author,
                    item.review_decision,
                    item.first_review_at,
                    if item.is_cross_repository { 1i64 } else { 0i64 },
                    item.head_owner,
                    sync_generation as i64,
                ])
                .map_err(|e| CommandError::from(format!("SQLite upsert PR failed: {e}")))?;
            }
        }

        let synced_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3",
                params![kind_key, repo.host, repo.full_path],
                |r| r.get(0),
            )
            .map_err(|e| CommandError::from(format!("SQLite count PRs failed: {e}")))?;

        let watermark = if max_updated.is_empty() {
            None
        } else {
            Some(max_updated)
        };
        let effective_etag = etag.map(str::to_owned).or(current.etag);
        let effective_total = total_count.or(current.status.total_count);

        tx.execute(
            "INSERT INTO pr_backlog_sync_state (
                forge_kind, host, repo_full_path, cursor, etag, total_count,
                synced_count, sync_generation, last_synced_at, last_updated_watermark,
                complete, status, resume_at_epoch, quota_remaining, quota_limit, last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'syncing', NULL, ?12, ?13, NULL)
             ON CONFLICT(forge_kind, host, repo_full_path) DO UPDATE SET
                cursor = excluded.cursor,
                etag = excluded.etag,
                total_count = excluded.total_count,
                synced_count = excluded.synced_count,
                sync_generation = excluded.sync_generation,
                last_updated_watermark = excluded.last_updated_watermark,
                status = 'syncing',
                resume_at_epoch = NULL,
                quota_remaining = COALESCE(excluded.quota_remaining, pr_backlog_sync_state.quota_remaining),
                quota_limit = COALESCE(excluded.quota_limit, pr_backlog_sync_state.quota_limit),
                last_error = NULL",
            params![
                kind_key,
                repo.host,
                repo.full_path,
                next_cursor,
                effective_etag,
                effective_total.map(|v| v as i64),
                synced_count,
                sync_generation as i64,
                current.status.last_synced_at,
                watermark,
                if current.status.complete { 1i64 } else { 0i64 },
                quota_remaining.or(current.status.quota_remaining).map(|v| v as i64),
                quota_limit.or(current.status.quota_limit).map(|v| v as i64),
            ],
        )
        .map_err(|e| CommandError::from(format!("SQLite upsert sync state failed: {e}")))?;

        tx.commit()
            .map_err(|e| CommandError::from(format!("SQLite commit failed: {e}")))?;
        Ok(synced_count.max(0) as u64)
    }

    /// Finishes a full reconciliation pass: evicts any PR rows whose `sync_generation`
    /// is older than `sync_generation` (closed or merged remotely) and marks the cache complete.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_full_reconciliation(
        &mut self,
        repo: &ForgeRepoRef,
        sync_generation: u64,
        total_count: Option<u64>,
        etag: Option<&str>,
        now_rfc3339: &str,
        quota_remaining: Option<u64>,
        quota_limit: Option<u64>,
    ) -> Result<PrBacklogSyncStatus, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let current = self.load_checkpoint(repo)?;
        let tx = self
            .conn
            .transaction()
            .map_err(|e| CommandError::from(format!("SQLite transaction start failed: {e}")))?;

        tx.execute(
            "DELETE FROM pr_backlog_entries
             WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3
               AND sync_generation < ?4",
            params![kind_key, repo.host, repo.full_path, sync_generation as i64],
        )
        .map_err(|e| CommandError::from(format!("SQLite eviction failed: {e}")))?;

        let synced_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3",
                params![kind_key, repo.host, repo.full_path],
                |r| r.get(0),
            )
            .map_err(|e| CommandError::from(format!("SQLite count after eviction failed: {e}")))?;

        let effective_total = total_count.unwrap_or(synced_count.max(0) as u64);
        let effective_etag = etag.map(str::to_owned).or(current.etag);

        tx.execute(
            "INSERT INTO pr_backlog_sync_state (
                forge_kind, host, repo_full_path, cursor, etag, total_count,
                synced_count, sync_generation, last_synced_at, last_updated_watermark,
                complete, status, resume_at_epoch, quota_remaining, quota_limit, last_error
             ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, 1, 'idle', NULL, ?10, ?11, NULL)
             ON CONFLICT(forge_kind, host, repo_full_path) DO UPDATE SET
                cursor = NULL,
                etag = excluded.etag,
                total_count = excluded.total_count,
                synced_count = excluded.synced_count,
                sync_generation = excluded.sync_generation,
                last_synced_at = excluded.last_synced_at,
                complete = 1,
                status = 'idle',
                resume_at_epoch = NULL,
                quota_remaining = COALESCE(excluded.quota_remaining, pr_backlog_sync_state.quota_remaining),
                quota_limit = COALESCE(excluded.quota_limit, pr_backlog_sync_state.quota_limit),
                last_error = NULL",
            params![
                kind_key,
                repo.host,
                repo.full_path,
                effective_etag,
                effective_total as i64,
                synced_count,
                sync_generation as i64,
                now_rfc3339,
                current.last_updated_watermark,
                quota_remaining.or(current.status.quota_remaining).map(|v| v as i64),
                quota_limit.or(current.status.quota_limit).map(|v| v as i64),
            ],
        )
        .map_err(|e| CommandError::from(format!("SQLite finalize sync state failed: {e}")))?;

        tx.commit()
            .map_err(|e| CommandError::from(format!("SQLite commit failed: {e}")))?;
        Ok(self.load_checkpoint(repo)?.status)
    }

    /// Finishes an incremental delta or HTTP 304 conditional check without evicting
    /// untouched open rows, updating `last_synced_at` and quota metadata.
    pub fn finish_delta_refresh(
        &mut self,
        repo: &ForgeRepoRef,
        etag: Option<&str>,
        total_count: Option<u64>,
        now_rfc3339: &str,
        quota_remaining: Option<u64>,
        quota_limit: Option<u64>,
    ) -> Result<PrBacklogSyncStatus, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let current = self.load_checkpoint(repo)?;
        let synced_count = self.count_entries(repo)?;
        let effective_etag = etag.map(str::to_owned).or(current.etag);
        let effective_total = total_count
            .or(current.status.total_count)
            .or(Some(synced_count));

        self.conn
            .execute(
                "INSERT INTO pr_backlog_sync_state (
                    forge_kind, host, repo_full_path, cursor, etag, total_count,
                    synced_count, sync_generation, last_synced_at, last_updated_watermark,
                    complete, status, resume_at_epoch, quota_remaining, quota_limit, last_error
                 ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'idle', NULL, ?11, ?12, NULL)
                 ON CONFLICT(forge_kind, host, repo_full_path) DO UPDATE SET
                    cursor = NULL,
                    etag = excluded.etag,
                    total_count = excluded.total_count,
                    synced_count = excluded.synced_count,
                    last_synced_at = excluded.last_synced_at,
                    status = 'idle',
                    resume_at_epoch = NULL,
                    quota_remaining = COALESCE(excluded.quota_remaining, pr_backlog_sync_state.quota_remaining),
                    quota_limit = COALESCE(excluded.quota_limit, pr_backlog_sync_state.quota_limit),
                    last_error = NULL",
                params![
                    kind_key,
                    repo.host,
                    repo.full_path,
                    effective_etag,
                    effective_total.map(|v| v as i64),
                    synced_count as i64,
                    current.sync_generation as i64,
                    now_rfc3339,
                    current.last_updated_watermark,
                    if current.status.complete { 1i64 } else { 0i64 },
                    quota_remaining.or(current.status.quota_remaining).map(|v| v as i64),
                    quota_limit.or(current.status.quota_limit).map(|v| v as i64),
                ],
            )
            .map_err(|e| CommandError::from(format!("SQLite delta finalize failed: {e}")))?;

        Ok(self.load_checkpoint(repo)?.status)
    }

    /// Queries the local SQLite backlog index with offset, limit, facet, and text search,
    /// returning full-backlog facet counts and sync metadata in under a few milliseconds.
    pub fn query_prs(
        &self,
        repo: &ForgeRepoRef,
        query: &PrBacklogQuery,
    ) -> Result<PrBacklogPage, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let checkpoint = self.load_checkpoint(repo)?;
        let limit = if query.limit == 0 {
            DEFAULT_BACKLOG_QUERY_LIMIT
        } else {
            query.limit.min(MAX_BACKLOG_QUERY_LIMIT)
        };
        let offset = query.offset;

        let facet_counts = self.compute_facet_counts(repo)?;
        let total_cached = facet_counts.all;

        let facet_clause = facet_sql_clause(&query.facet);
        let needle = query.search.trim().to_ascii_lowercase();
        let has_search = !needle.is_empty();
        let like_pattern = format!("%{}%", escape_like(&needle));

        let count_sql = if has_search {
            format!(
                "SELECT COUNT(*) FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3
                   AND ({facet_clause})
                   AND (
                     LOWER('#' || number) LIKE ?4 ESCAPE '\\'
                     OR LOWER(title) LIKE ?4 ESCAPE '\\'
                     OR LOWER(head_ref) LIKE ?4 ESCAPE '\\'
                     OR LOWER(base_ref) LIKE ?4 ESCAPE '\\'
                     OR LOWER(author) LIKE ?4 ESCAPE '\\'
                   )"
            )
        } else {
            format!(
                "SELECT COUNT(*) FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3
                   AND ({facet_clause})"
            )
        };

        let matching_count: i64 = if has_search {
            self.conn.query_row(
                &count_sql,
                params![kind_key, repo.host, repo.full_path, like_pattern],
                |r| r.get(0),
            )
        } else {
            self.conn.query_row(
                &count_sql,
                params![kind_key, repo.host, repo.full_path],
                |r| r.get(0),
            )
        }
        .map_err(|e| CommandError::from(format!("Failed counting matching cached PRs: {e}")))?;

        let select_sql = if has_search {
            format!(
                "SELECT number, title, state, head_ref, base_ref, url, is_draft,
                        ci_status, created_at, updated_at, author, review_decision,
                        first_review_at, is_cross_repository, head_owner
                 FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3
                   AND ({facet_clause})
                   AND (
                     LOWER('#' || number) LIKE ?4 ESCAPE '\\'
                     OR LOWER(title) LIKE ?4 ESCAPE '\\'
                     OR LOWER(head_ref) LIKE ?4 ESCAPE '\\'
                     OR LOWER(base_ref) LIKE ?4 ESCAPE '\\'
                     OR LOWER(author) LIKE ?4 ESCAPE '\\'
                   )
                 ORDER BY updated_at DESC, number DESC
                 LIMIT ?5 OFFSET ?6"
            )
        } else {
            format!(
                "SELECT number, title, state, head_ref, base_ref, url, is_draft,
                        ci_status, created_at, updated_at, author, review_decision,
                        first_review_at, is_cross_repository, head_owner
                 FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3
                   AND ({facet_clause})
                 ORDER BY updated_at DESC, number DESC
                 LIMIT ?4 OFFSET ?5"
            )
        };

        let mut stmt = self
            .conn
            .prepare(&select_sql)
            .map_err(|e| CommandError::from(format!("Failed preparing cached PR query: {e}")))?;

        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PullRequestInfo> {
            let author: String = r.get(10)?;
            let head_owner: String = r.get(14)?;
            Ok(PullRequestInfo {
                number: r.get::<_, i64>(0)?.max(0) as u64,
                title: r.get(1)?,
                state: r.get(2)?,
                head_ref: r.get(3)?,
                base_ref: r.get(4)?,
                url: r.get(5)?,
                is_draft: r.get::<_, i64>(6)? != 0,
                ci_status: r.get(7)?,
                created_at: r.get(8)?,
                updated_at: r.get(9)?,
                review_decision: r.get(11)?,
                first_review_at: r.get(12)?,
                is_cross_repository: r.get::<_, i64>(13)? != 0,
                head_owner: if head_owner.is_empty() {
                    author
                } else {
                    head_owner
                },
            })
        };

        let rows = if has_search {
            stmt.query_map(
                params![
                    kind_key,
                    repo.host,
                    repo.full_path,
                    like_pattern,
                    limit as i64,
                    offset as i64
                ],
                map_row,
            )
        } else {
            stmt.query_map(
                params![
                    kind_key,
                    repo.host,
                    repo.full_path,
                    limit as i64,
                    offset as i64
                ],
                map_row,
            )
        }
        .map_err(|e| CommandError::from(format!("Failed querying cached PR rows: {e}")))?;

        let mut items = Vec::new();
        for row in rows {
            items.push(
                row.map_err(|e| CommandError::from(format!("Failed decoding cached PR row: {e}")))?,
            );
        }

        let total_remote = checkpoint.status.total_count;
        Ok(PrBacklogPage {
            items,
            total_cached,
            total_remote,
            matching_count: matching_count.max(0) as u64,
            offset,
            limit,
            facet_counts,
            sync: checkpoint.status,
        })
    }

    fn count_entries(&self, repo: &ForgeRepoRef) -> Result<u64, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3",
                params![kind_key, repo.host, repo.full_path],
                |r| r.get(0),
            )
            .map_err(|e| CommandError::from(format!("Failed counting cached PRs: {e}")))?;
        Ok(count.max(0) as u64)
    }

    fn compute_facet_counts(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<PrBacklogFacetCounts, CommandError> {
        let kind_key = forge_kind_key(repo.kind);
        self.conn
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN is_draft = 0 AND TRIM(first_review_at) = '' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN LOWER(TRIM(ci_status)) IN ('failure', 'failing', 'error', 'timed_out') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN is_draft = 0 AND LOWER(TRIM(ci_status)) NOT IN ('failure', 'failing', 'error', 'timed_out') AND (TRIM(first_review_at) != '' OR UPPER(TRIM(review_decision)) = 'APPROVED') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN is_draft != 0 THEN 1 ELSE 0 END), 0)
                 FROM pr_backlog_entries
                 WHERE forge_kind = ?1 AND host = ?2 AND repo_full_path = ?3",
                params![kind_key, repo.host, repo.full_path],
                |r| {
                    Ok(PrBacklogFacetCounts {
                        all: r.get::<_, i64>(0)?.max(0) as u64,
                        awaiting_review: r.get::<_, i64>(1)?.max(0) as u64,
                        failing: r.get::<_, i64>(2)?.max(0) as u64,
                        ready: r.get::<_, i64>(3)?.max(0) as u64,
                        drafts: r.get::<_, i64>(4)?.max(0) as u64,
                    })
                },
            )
            .map_err(|e| CommandError::from(format!("Failed computing PR facet counts: {e}")))
    }

    #[cfg(test)]
    pub fn schema_version(&self) -> i32 {
        self.conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap_or(0)
    }
}

pub fn forge_kind_key(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "git_hub",
        ForgeKind::GitLab => "git_lab",
        ForgeKind::Bitbucket => "bitbucket",
    }
}

fn facet_sql_clause(facet: &str) -> &'static str {
    match facet.trim() {
        "awaitingReview" | "awaiting_review" | "awaiting" => {
            "is_draft = 0 AND TRIM(first_review_at) = ''"
        }
        "failing" => "LOWER(TRIM(ci_status)) IN ('failure', 'failing', 'error', 'timed_out')",
        "drafts" | "draft" => "is_draft != 0",
        "ready" => {
            "is_draft = 0 AND LOWER(TRIM(ci_status)) NOT IN ('failure', 'failing', 'error', 'timed_out') AND (TRIM(first_review_at) != '' OR UPPER(TRIM(review_decision)) = 'APPROVED')"
        }
        _ => "1 = 1",
    }
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn migrate_schema(conn: &mut Connection) -> Result<(), CommandError> {
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| CommandError::from(format!("Failed reading PR cache schema version: {e}")))?;

    if version < 1 {
        let tx = conn
            .transaction()
            .map_err(|e| CommandError::from(format!("Schema migration transaction failed: {e}")))?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pr_backlog_entries (
                forge_kind          TEXT NOT NULL,
                host                TEXT NOT NULL,
                repo_full_path      TEXT NOT NULL,
                number              INTEGER NOT NULL,
                title               TEXT NOT NULL,
                state               TEXT NOT NULL,
                head_ref            TEXT NOT NULL,
                base_ref            TEXT NOT NULL,
                url                 TEXT NOT NULL,
                is_draft            INTEGER NOT NULL DEFAULT 0,
                ci_status           TEXT NOT NULL DEFAULT '',
                created_at          TEXT NOT NULL DEFAULT '',
                updated_at          TEXT NOT NULL DEFAULT '',
                author              TEXT NOT NULL DEFAULT '',
                review_decision     TEXT NOT NULL DEFAULT '',
                first_review_at     TEXT NOT NULL DEFAULT '',
                is_cross_repository INTEGER NOT NULL DEFAULT 0,
                head_owner          TEXT NOT NULL DEFAULT '',
                sync_generation     INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (forge_kind, host, repo_full_path, number)
            );
            CREATE INDEX IF NOT EXISTS idx_pr_backlog_updated
                ON pr_backlog_entries (forge_kind, host, repo_full_path, updated_at DESC, number DESC);
            CREATE INDEX IF NOT EXISTS idx_pr_backlog_facets
                ON pr_backlog_entries (forge_kind, host, repo_full_path, is_draft, ci_status);
            CREATE TABLE IF NOT EXISTS pr_backlog_sync_state (
                forge_kind             TEXT NOT NULL,
                host                   TEXT NOT NULL,
                repo_full_path         TEXT NOT NULL,
                cursor                 TEXT,
                etag                   TEXT,
                total_count            INTEGER,
                synced_count           INTEGER NOT NULL DEFAULT 0,
                sync_generation        INTEGER NOT NULL DEFAULT 0,
                last_synced_at         TEXT,
                last_updated_watermark TEXT,
                complete               INTEGER NOT NULL DEFAULT 0,
                status                 TEXT NOT NULL DEFAULT 'idle',
                resume_at_epoch        INTEGER,
                quota_remaining        INTEGER,
                quota_limit            INTEGER,
                last_error             TEXT,
                PRIMARY KEY (forge_kind, host, repo_full_path)
            );
            PRAGMA user_version = 1;",
        )
        .map_err(|e| CommandError::from(format!("PR backlog schema v1 migration failed: {e}")))?;
        tx.commit().map_err(|e| {
            CommandError::from(format!("PR backlog schema migration commit failed: {e}"))
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "core".to_string(),
            full_path: "acme/core".to_string(),
        }
    }

    fn make_cached_pr(number: u64, is_draft: bool, ci: &str, reviewed: bool) -> CachedPullRequest {
        CachedPullRequest {
            pr: ForgePullRequest {
                number,
                title: format!("Implement feature #{number}"),
                state: "OPEN".to_string(),
                head_ref: format!("feat/item-{number}"),
                base_ref: "main".to_string(),
                url: format!("https://github.com/acme/core/pull/{number}"),
                is_draft,
                ci_status: ci.to_string(),
                created_at: format!("2026-12-01T00:{:02}:00Z", number % 60),
                updated_at: format!(
                    "2026-12-10T{:02}:{:02}:00Z",
                    (number / 60) % 24,
                    number % 60
                ),
                author: "ada".to_string(),
            },
            review_decision: if reviewed { "APPROVED" } else { "" }.to_string(),
            first_review_at: if reviewed {
                "2026-12-02T00:00:00Z".to_string()
            } else {
                String::new()
            },
            is_cross_repository: false,
            head_owner: "ada".to_string(),
        }
    }

    #[test]
    fn migrates_schema_from_v0_to_v1_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("backlog.sqlite");
        let store = PrBacklogStore::open_at(&db).expect("initial open");
        assert_eq!(store.schema_version(), BACKLOG_SCHEMA_VERSION);
        drop(store);

        let reopened = PrBacklogStore::open_at(&db).expect("reopen idempotent");
        assert_eq!(reopened.schema_version(), BACKLOG_SCHEMA_VERSION);
    }

    #[test]
    fn queries_533_pr_backlog_with_50_row_default_facets_and_instant_search() {
        let mut store = PrBacklogStore::open_in_memory().unwrap();
        let repo = sample_repo();
        let mut all = Vec::with_capacity(533);
        for n in 1..=533u64 {
            let is_draft = n % 10 == 0;
            let ci = if n % 19 == 0 { "failure" } else { "success" };
            let reviewed = n % 3 == 0;
            all.push(make_cached_pr(n, is_draft, ci, reviewed));
        }

        store
            .upsert_page(
                &repo,
                &all,
                1,
                None,
                Some("\"etag-1\""),
                Some(533),
                Some(4910),
                Some(5000),
            )
            .unwrap();
        store
            .finish_full_reconciliation(
                &repo,
                1,
                Some(533),
                Some("\"etag-1\""),
                "2026-12-11T08:00:00Z",
                Some(4910),
                Some(5000),
            )
            .unwrap();

        // Default collapsed preview returns 50 rows with exact 533 total count.
        let page = store.query_prs(&repo, &PrBacklogQuery::default()).unwrap();
        assert_eq!(page.items.len(), 50);
        assert_eq!(page.total_cached, 533);
        assert_eq!(page.total_remote, Some(533));
        assert_eq!(page.matching_count, 533);
        assert_eq!(page.facet_counts.all, 533);
        assert!(page.sync.complete);

        // Searching for PR #533 finds it immediately from SQLite.
        let search_page = store
            .query_prs(
                &repo,
                &PrBacklogQuery {
                    offset: 0,
                    limit: 50,
                    facet: "all".to_string(),
                    search: "#533".to_string(),
                },
            )
            .unwrap();
        assert_eq!(search_page.matching_count, 1);
        assert_eq!(search_page.items[0].number, 533);

        // Expanding returns all 533 rows.
        let expanded = store
            .query_prs(
                &repo,
                &PrBacklogQuery {
                    offset: 0,
                    limit: 533,
                    facet: "all".to_string(),
                    search: String::new(),
                },
            )
            .unwrap();
        assert_eq!(expanded.items.len(), 533);
    }

    #[test]
    fn evicts_closed_or_merged_prs_during_full_reconciliation() {
        let mut store = PrBacklogStore::open_in_memory().unwrap();
        let repo = sample_repo();

        let gen1 = vec![
            make_cached_pr(1, false, "success", true),
            make_cached_pr(2, false, "success", false),
            make_cached_pr(3, true, "success", false),
        ];
        store
            .upsert_page(&repo, &gen1, 1, None, None, Some(3), None, None)
            .unwrap();
        store
            .finish_full_reconciliation(&repo, 1, Some(3), None, "2026-12-11T08:00:00Z", None, None)
            .unwrap();
        assert_eq!(
            store
                .query_prs(&repo, &PrBacklogQuery::default())
                .unwrap()
                .total_cached,
            3
        );

        // Generation 2 only sees PR #1 and #3 (PR #2 was merged).
        let gen2 = vec![
            make_cached_pr(1, false, "success", true),
            make_cached_pr(3, true, "success", false),
        ];
        store
            .upsert_page(&repo, &gen2, 2, None, None, Some(2), None, None)
            .unwrap();
        let status = store
            .finish_full_reconciliation(&repo, 2, Some(2), None, "2026-12-11T08:05:00Z", None, None)
            .unwrap();
        assert_eq!(status.synced_count, 2);
        assert_eq!(status.total_count, Some(2));
        let after = store.query_prs(&repo, &PrBacklogQuery::default()).unwrap();
        assert_eq!(
            after.items.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![3, 1]
        );
    }
}
