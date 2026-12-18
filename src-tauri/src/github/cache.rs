//! Local WAL SQLite cache for GitHub pull requests, check rollups, and Actions
//! workflow runs with cursor-paginated backfill, `updated:>timestamp` delta
//! polling, two-tier active-lane prioritization, full-key reconciliation, and
//! bounded retention pruning.
//!
//! # Why this exists
//!
//! Supervising 100+ concurrent agent branches exposes two failure modes in
//! uncached `gh` polling:
//! 1. `gh pr list --limit 51` and `gh run list --limit 21` silently drop open
//!    PRs and active CI runs past their display caps.
//! 2. Re-fetching the full open PR window from index 0 every few seconds wastes
//!    GitHub API quota across sessions and stalls cold starts.
//!
//! Persisting per-repository PRs, check rollups, workflow runs, and sync
//! watermarks in a local WAL SQLite database (using Waylode's bundled
//! `rusqlite`) eliminates row caps, makes restarts instant, and turns
//! steady-state polling into small incremental delta fetches while surfacing
//! staleness and sync errors explicitly.

use super::{
    api_host_flags, capture_gh_args, outcome, sanitize_gh_title, summarize_checks, GitHubRepoRef,
    PullRequestInfo, WorkflowRunInfo,
};
use crate::engine::git_cli::git_text;
use crate::ipc_error::CommandError;
use crate::ledger::canonical_repo;
use crate::ledger::ids::{iso8601_utc, now_millis, parse_event_time};
use outcome::RunOutcome;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default retention window for closed/merged PRs before automatic pruning (7 days).
pub const DEFAULT_CLOSED_PR_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;
/// Default retention window for completed workflow runs before automatic pruning (14 days).
pub const DEFAULT_COMPLETED_RUN_RETENTION_SECS: i64 = 14 * 24 * 60 * 60;
/// Maximum completed workflow runs kept per repository after retention pruning.
pub const DEFAULT_MAX_COMPLETED_RUNS_PER_REPO: usize = 500;
/// Fast-tier refresh interval for active worktree lanes and in-flight CI runs.
pub const DEFAULT_ACTIVE_LANE_INTERVAL_SECS: i64 = 6;
/// Background sweep interval for idle/dormant open pull requests.
pub const DEFAULT_IDLE_SWEEP_INTERVAL_SECS: i64 = 60;
/// Periodic full-key reconciliation interval to prune closed/merged/deleted items.
pub const DEFAULT_RECONCILE_INTERVAL_SECS: i64 = 300;
/// GraphQL page size for PR backfill, delta search, and reconciliation.
pub const PR_PAGE_SIZE: usize = 100;
/// REST page size for workflow-run backfill and delta sync.
pub const RUN_PAGE_SIZE: usize = 100;
/// Upper bound on PR backfill pages per sync (2,500 open PRs).
pub const MAX_PR_BACKFILL_PAGES: usize = 25;
/// Upper bound on workflow-run backfill pages per sync (500 runs).
pub const MAX_RUN_BACKFILL_PAGES: usize = 5;
/// Timeout for a single `gh api` page fetch.
const GH_API_PAGE_TIMEOUT: Duration = Duration::from_secs(45);

const CACHE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS pull_requests (
    repo_key            TEXT NOT NULL,
    number              INTEGER NOT NULL,
    title               TEXT NOT NULL,
    state               TEXT NOT NULL,
    head_ref            TEXT NOT NULL,
    base_ref            TEXT NOT NULL,
    url                 TEXT NOT NULL,
    is_draft            INTEGER NOT NULL DEFAULT 0,
    ci_status           TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    review_decision     TEXT NOT NULL,
    first_review_at     TEXT NOT NULL,
    is_cross_repository INTEGER NOT NULL DEFAULT 0,
    head_owner          TEXT NOT NULL DEFAULT '',
    closed_at           TEXT,
    cached_at_secs      INTEGER NOT NULL,
    PRIMARY KEY (repo_key, number)
);
CREATE INDEX IF NOT EXISTS idx_pr_repo_state_updated
    ON pull_requests(repo_key, state, updated_at DESC, number DESC);
CREATE INDEX IF NOT EXISTS idx_pr_repo_head
    ON pull_requests(repo_key, head_ref);

CREATE TABLE IF NOT EXISTS pr_check_rollups (
    repo_key    TEXT NOT NULL,
    pr_number   INTEGER NOT NULL,
    rollup_json TEXT NOT NULL,
    summary     TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (repo_key, pr_number)
);

CREATE TABLE IF NOT EXISTS workflow_runs (
    repo_key        TEXT NOT NULL,
    id              INTEGER NOT NULL,
    name            TEXT NOT NULL,
    title           TEXT NOT NULL,
    status          TEXT NOT NULL,
    conclusion      TEXT NOT NULL,
    outcome         TEXT NOT NULL,
    head_branch     TEXT NOT NULL,
    url             TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    started_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    head_sha        TEXT NOT NULL,
    event           TEXT NOT NULL,
    cached_at_secs  INTEGER NOT NULL,
    PRIMARY KEY (repo_key, id)
);
CREATE INDEX IF NOT EXISTS idx_runs_repo_updated
    ON workflow_runs(repo_key, updated_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_runs_repo_branch
    ON workflow_runs(repo_key, head_branch);
CREATE INDEX IF NOT EXISTS idx_runs_repo_outcome
    ON workflow_runs(repo_key, outcome);

CREATE TABLE IF NOT EXISTS sync_watermarks (
    repo_key                    TEXT PRIMARY KEY,
    pr_backfill_done            INTEGER NOT NULL DEFAULT 0,
    pr_cursor                   TEXT,
    pr_last_updated_at          TEXT,
    pr_last_sync_at             TEXT,
    pr_last_sync_secs           INTEGER NOT NULL DEFAULT 0,
    pr_last_reconcile_secs      INTEGER NOT NULL DEFAULT 0,
    pr_last_error               TEXT,
    pr_dirty                    INTEGER NOT NULL DEFAULT 0,
    runs_backfill_done          INTEGER NOT NULL DEFAULT 0,
    runs_last_updated_at        TEXT,
    runs_last_sync_at           TEXT,
    runs_last_sync_secs         INTEGER NOT NULL DEFAULT 0,
    runs_last_reconcile_secs    INTEGER NOT NULL DEFAULT 0,
    runs_last_error             TEXT,
    runs_dirty                  INTEGER NOT NULL DEFAULT 0
);
"#;

/// Scheduling and retention bounds for [`GitHubCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachePolicy {
    pub active_lane_interval_secs: i64,
    pub idle_sweep_interval_secs: i64,
    pub reconcile_interval_secs: i64,
    pub closed_pr_retention_secs: i64,
    pub completed_run_retention_secs: i64,
    pub max_completed_runs_per_repo: usize,
    pub pr_page_size: usize,
    pub run_page_size: usize,
    pub max_pr_backfill_pages: usize,
    pub max_run_backfill_pages: usize,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            active_lane_interval_secs: DEFAULT_ACTIVE_LANE_INTERVAL_SECS,
            idle_sweep_interval_secs: DEFAULT_IDLE_SWEEP_INTERVAL_SECS,
            reconcile_interval_secs: DEFAULT_RECONCILE_INTERVAL_SECS,
            closed_pr_retention_secs: DEFAULT_CLOSED_PR_RETENTION_SECS,
            completed_run_retention_secs: DEFAULT_COMPLETED_RUN_RETENTION_SECS,
            max_completed_runs_per_repo: DEFAULT_MAX_COMPLETED_RUNS_PER_REPO,
            pr_page_size: PR_PAGE_SIZE,
            run_page_size: RUN_PAGE_SIZE,
            max_pr_backfill_pages: MAX_PR_BACKFILL_PAGES,
            max_run_backfill_pages: MAX_RUN_BACKFILL_PAGES,
        }
    }
}

/// Which priority tier a sync decision targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTier {
    /// Fast tier: active local worktree branches and in-flight CI runs.
    ActiveLane,
    /// Slower background sweep for dormant open PRs and settled runs.
    IdleSweep,
    /// Periodic full-key reconciliation to prune closed/merged/deleted rows.
    Reconcile,
}

/// Persisted sync watermarks and error state for one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncWatermark {
    pub pr_backfill_done: bool,
    pub pr_cursor: Option<String>,
    pub pr_last_updated_at: Option<String>,
    pub pr_last_sync_at: Option<String>,
    pub pr_last_sync_secs: i64,
    pub pr_last_reconcile_secs: i64,
    pub pr_last_error: Option<String>,
    pub pr_dirty: bool,
    pub runs_backfill_done: bool,
    pub runs_last_updated_at: Option<String>,
    pub runs_last_sync_at: Option<String>,
    pub runs_last_sync_secs: i64,
    pub runs_last_reconcile_secs: i64,
    pub runs_last_error: Option<String>,
    pub runs_dirty: bool,
}

/// A pull request row plus its optional raw check rollup JSON and closed timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestRecord {
    pub pr: PullRequestInfo,
    pub check_rollup_json: Option<String>,
    pub closed_at: Option<String>,
}

/// One cursor-paginated page of pull requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestPage {
    pub items: Vec<PullRequestRecord>,
    pub end_cursor: Option<String>,
    pub has_next_page: bool,
}

/// One cursor-paginated page of open pull request numbers for full-key reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenPrKeysPage {
    pub numbers: Vec<u64>,
    pub end_cursor: Option<String>,
    pub has_next_page: bool,
}

/// One page of workflow runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowRunPage {
    pub items: Vec<WorkflowRunInfo>,
    pub has_next_page: bool,
}

/// Outcome of syncing pull requests for a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrSyncOutcome {
    pub pull_requests: Vec<PullRequestInfo>,
    pub synced_at: Option<String>,
    pub error: Option<String>,
    pub fetched_rows: usize,
    pub reconciled_closed: usize,
    pub pruned_rows: usize,
    pub used_delta: bool,
}

/// Outcome of syncing workflow runs for a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunsSyncOutcome {
    pub runs: Vec<WorkflowRunInfo>,
    /// True only when the sync succeeded (or served fresh un-errored cache within
    /// the tier cadence). False whenever remote sync failed so callers never
    /// mistake stale cached rows for a fresh check.
    pub checked: bool,
    pub synced_at: Option<String>,
    pub error: Option<String>,
    pub fetched_rows: usize,
    pub reconciled_removed: usize,
    pub pruned_rows: usize,
    pub used_delta: bool,
}

/// Network transport seam for GitHub PR and workflow-run synchronization.
///
/// Production code uses [`GhCliTransport`]; unit tests inject deterministic
/// mock transports to verify backfill pagination, delta transfer counts,
/// reconciliation, retention pruning, and fail-closed error handling without
/// spawning `gh`.
pub trait GitHubSyncTransport {
    fn fetch_open_prs_page(
        &self,
        remote: &GitHubRepoRef,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<PullRequestPage, CommandError>;

    fn fetch_prs_updated_since(
        &self,
        remote: &GitHubRepoRef,
        since_iso: &str,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<PullRequestPage, CommandError>;

    fn fetch_open_pr_numbers_page(
        &self,
        remote: &GitHubRepoRef,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<OpenPrKeysPage, CommandError>;

    fn fetch_workflow_runs_page(
        &self,
        remote: &GitHubRepoRef,
        page: usize,
        per_page: usize,
        created_since: Option<&str>,
        branch: Option<&str>,
        status: Option<&str>,
    ) -> Result<WorkflowRunPage, CommandError>;
}

/// Local WAL SQLite cache store for GitHub pull requests and workflow runs.
pub struct GitHubCache {
    conn: Connection,
}

impl GitHubCache {
    /// Canonical path of a repository's local GitHub cache database inside
    /// Waylode's `.devcouncil/` state footprint.
    pub fn cache_path(repo_path: &str) -> PathBuf {
        Path::new(&canonical_repo(repo_path))
            .join(".devcouncil")
            .join("github_cache.sqlite")
    }

    /// Stable, case-normalized repository key (`host/owner/name`).
    pub fn repo_key(remote: &GitHubRepoRef) -> String {
        format!(
            "{}/{}/{}",
            remote.host.trim().to_ascii_lowercase(),
            remote.owner.trim().to_ascii_lowercase(),
            remote.name.trim().to_ascii_lowercase()
        )
    }

    /// Opens (or creates) the WAL SQLite cache at `path`.
    pub fn open(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            ensure_safe_state_dir(parent)?;
        }
        let conn = Connection::open(path).map_err(|error| {
            CommandError::plain(format!(
                "Could not open GitHub SQLite cache at {}: {error}",
                path.display()
            ))
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|error| {
            CommandError::plain(format!("Could not configure GitHub cache pragmas: {error}"))
        })?;
        conn.execute_batch(CACHE_SCHEMA).map_err(|error| {
            CommandError::plain(format!("Could not initialize GitHub cache schema: {error}"))
        })?;
        Ok(Self { conn })
    }

    /// Opens (or creates) the cache for `repo_path`.
    pub fn open_for_repo(repo_path: &str) -> Result<Self, CommandError> {
        let path = Self::cache_path(repo_path);
        Self::open(&path)
    }

    /// Reads the sync watermark row for `remote`, or returns defaults if never synced.
    pub fn read_watermark(&self, remote: &GitHubRepoRef) -> Result<SyncWatermark, CommandError> {
        let key = Self::repo_key(remote);
        let row = self
            .conn
            .query_row(
                "SELECT pr_backfill_done, pr_cursor, pr_last_updated_at, pr_last_sync_at,
                        pr_last_sync_secs, pr_last_reconcile_secs, pr_last_error, pr_dirty,
                        runs_backfill_done, runs_last_updated_at, runs_last_sync_at,
                        runs_last_sync_secs, runs_last_reconcile_secs, runs_last_error, runs_dirty
                 FROM sync_watermarks
                 WHERE repo_key = ?1",
                params![key],
                |row| {
                    Ok(SyncWatermark {
                        pr_backfill_done: row.get::<_, i64>(0)? != 0,
                        pr_cursor: row.get(1)?,
                        pr_last_updated_at: row.get(2)?,
                        pr_last_sync_at: row.get(3)?,
                        pr_last_sync_secs: row.get(4)?,
                        pr_last_reconcile_secs: row.get(5)?,
                        pr_last_error: row.get(6)?,
                        pr_dirty: row.get::<_, i64>(7)? != 0,
                        runs_backfill_done: row.get::<_, i64>(8)? != 0,
                        runs_last_updated_at: row.get(9)?,
                        runs_last_sync_at: row.get(10)?,
                        runs_last_sync_secs: row.get(11)?,
                        runs_last_reconcile_secs: row.get(12)?,
                        runs_last_error: row.get(13)?,
                        runs_dirty: row.get::<_, i64>(14)? != 0,
                    })
                },
            )
            .optional()
            .map_err(|error| {
                CommandError::plain(format!("Could not read GitHub cache watermark: {error}"))
            })?;
        Ok(row.unwrap_or_default())
    }

    fn write_watermark(
        &self,
        remote: &GitHubRepoRef,
        wm: &SyncWatermark,
    ) -> Result<(), CommandError> {
        let key = Self::repo_key(remote);
        self.conn
            .execute(
                "INSERT INTO sync_watermarks (
                    repo_key,
                    pr_backfill_done, pr_cursor, pr_last_updated_at, pr_last_sync_at,
                    pr_last_sync_secs, pr_last_reconcile_secs, pr_last_error, pr_dirty,
                    runs_backfill_done, runs_last_updated_at, runs_last_sync_at,
                    runs_last_sync_secs, runs_last_reconcile_secs, runs_last_error, runs_dirty
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(repo_key) DO UPDATE SET
                    pr_backfill_done = excluded.pr_backfill_done,
                    pr_cursor = excluded.pr_cursor,
                    pr_last_updated_at = excluded.pr_last_updated_at,
                    pr_last_sync_at = excluded.pr_last_sync_at,
                    pr_last_sync_secs = excluded.pr_last_sync_secs,
                    pr_last_reconcile_secs = excluded.pr_last_reconcile_secs,
                    pr_last_error = excluded.pr_last_error,
                    pr_dirty = excluded.pr_dirty,
                    runs_backfill_done = excluded.runs_backfill_done,
                    runs_last_updated_at = excluded.runs_last_updated_at,
                    runs_last_sync_at = excluded.runs_last_sync_at,
                    runs_last_sync_secs = excluded.runs_last_sync_secs,
                    runs_last_reconcile_secs = excluded.runs_last_reconcile_secs,
                    runs_last_error = excluded.runs_last_error,
                    runs_dirty = excluded.runs_dirty",
                params![
                    key,
                    i64::from(wm.pr_backfill_done),
                    wm.pr_cursor,
                    wm.pr_last_updated_at,
                    wm.pr_last_sync_at,
                    wm.pr_last_sync_secs,
                    wm.pr_last_reconcile_secs,
                    wm.pr_last_error,
                    i64::from(wm.pr_dirty),
                    i64::from(wm.runs_backfill_done),
                    wm.runs_last_updated_at,
                    wm.runs_last_sync_at,
                    wm.runs_last_sync_secs,
                    wm.runs_last_reconcile_secs,
                    wm.runs_last_error,
                    i64::from(wm.runs_dirty),
                ],
            )
            .map_err(|error| {
                CommandError::plain(format!("Could not write GitHub cache watermark: {error}"))
            })?;
        Ok(())
    }

    /// Marks the PR cache dirty immediately after a direct GitHub PR mutation
    /// (create, review, merge) so the next read forces an immediate refresh.
    pub fn invalidate_pull_requests(&self, remote: &GitHubRepoRef) -> Result<(), CommandError> {
        let mut wm = self.read_watermark(remote)?;
        wm.pr_dirty = true;
        wm.pr_last_reconcile_secs = 0;
        self.write_watermark(remote, &wm)
    }

    /// Marks the workflow-run cache dirty immediately after a direct GitHub
    /// Actions mutation (dispatch, rerun, cancel).
    pub fn invalidate_workflow_runs(&self, remote: &GitHubRepoRef) -> Result<(), CommandError> {
        let mut wm = self.read_watermark(remote)?;
        wm.runs_dirty = true;
        self.write_watermark(remote, &wm)
    }

    /// Upserts pull requests and their check rollups in a single SQLite transaction.
    pub fn upsert_pull_requests(
        &self,
        remote: &GitHubRepoRef,
        records: &[PullRequestRecord],
        now_secs: i64,
    ) -> Result<(), CommandError> {
        if records.is_empty() {
            return Ok(());
        }
        let key = Self::repo_key(remote);
        let tx = self.conn.unchecked_transaction().map_err(|error| {
            CommandError::plain(format!("Could not start PR upsert transaction: {error}"))
        })?;
        {
            let mut pr_stmt = tx
                .prepare_cached(
                    "INSERT INTO pull_requests (
                        repo_key, number, title, state, head_ref, base_ref, url, is_draft,
                        ci_status, created_at, updated_at, review_decision, first_review_at,
                        is_cross_repository, head_owner, closed_at, cached_at_secs
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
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
                        closed_at = excluded.closed_at,
                        cached_at_secs = excluded.cached_at_secs",
                )
                .map_err(|error| {
                    CommandError::plain(format!("Could not prepare PR upsert statement: {error}"))
                })?;

            let mut rollup_stmt = tx
                .prepare_cached(
                    "INSERT INTO pr_check_rollups (
                        repo_key, pr_number, rollup_json, summary, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(repo_key, pr_number) DO UPDATE SET
                        rollup_json = excluded.rollup_json,
                        summary = excluded.summary,
                        updated_at = excluded.updated_at",
                )
                .map_err(|error| {
                    CommandError::plain(format!(
                        "Could not prepare PR check rollup upsert statement: {error}"
                    ))
                })?;

            for rec in records {
                let pr = &rec.pr;
                let state = normalize_pr_state(&pr.state);
                let closed_at = if state == "OPEN" {
                    None
                } else {
                    rec.closed_at.clone().filter(|s| !s.is_empty()).or_else(|| {
                        if !pr.updated_at.is_empty() {
                            Some(pr.updated_at.clone())
                        } else {
                            Some(iso8601_utc(
                                u64::try_from(now_secs.max(0)).unwrap_or(0) * 1000,
                            ))
                        }
                    })
                };
                pr_stmt
                    .execute(params![
                        key,
                        i64::try_from(pr.number).unwrap_or(i64::MAX),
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
                        closed_at,
                        now_secs,
                    ])
                    .map_err(|error| {
                        CommandError::plain(format!("Could not upsert PR #{}: {error}", pr.number))
                    })?;

                if let Some(rollup_json) = &rec.check_rollup_json {
                    rollup_stmt
                        .execute(params![
                            key,
                            i64::try_from(pr.number).unwrap_or(i64::MAX),
                            rollup_json,
                            pr.ci_status,
                            pr.updated_at,
                        ])
                        .map_err(|error| {
                            CommandError::plain(format!(
                                "Could not upsert check rollup for PR #{}: {error}",
                                pr.number
                            ))
                        })?;
                }
            }
        }
        tx.commit().map_err(|error| {
            CommandError::plain(format!("Could not commit PR upsert transaction: {error}"))
        })?;
        Ok(())
    }

    /// Upserts workflow runs in a single SQLite transaction.
    pub fn upsert_workflow_runs(
        &self,
        remote: &GitHubRepoRef,
        runs: &[WorkflowRunInfo],
        now_secs: i64,
    ) -> Result<(), CommandError> {
        if runs.is_empty() {
            return Ok(());
        }
        let key = Self::repo_key(remote);
        let tx = self.conn.unchecked_transaction().map_err(|error| {
            CommandError::plain(format!(
                "Could not start workflow-run upsert transaction: {error}"
            ))
        })?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO workflow_runs (
                        repo_key, id, name, title, status, conclusion, outcome, head_branch,
                        url, created_at, started_at, updated_at, head_sha, event, cached_at_secs
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                     ON CONFLICT(repo_key, id) DO UPDATE SET
                        name = excluded.name,
                        title = excluded.title,
                        status = excluded.status,
                        conclusion = excluded.conclusion,
                        outcome = excluded.outcome,
                        head_branch = excluded.head_branch,
                        url = excluded.url,
                        created_at = excluded.created_at,
                        started_at = excluded.started_at,
                        updated_at = excluded.updated_at,
                        head_sha = excluded.head_sha,
                        event = excluded.event,
                        cached_at_secs = excluded.cached_at_secs",
                )
                .map_err(|error| {
                    CommandError::plain(format!(
                        "Could not prepare workflow-run upsert statement: {error}"
                    ))
                })?;

            for run in runs {
                stmt.execute(params![
                    key,
                    i64::try_from(run.id).unwrap_or(i64::MAX),
                    run.name,
                    run.title,
                    run.status,
                    run.conclusion,
                    outcome_to_str(run.outcome),
                    run.head_branch,
                    run.url,
                    run.created_at,
                    run.started_at,
                    run.updated_at,
                    run.head_sha,
                    run.event,
                    now_secs,
                ])
                .map_err(|error| {
                    CommandError::plain(format!(
                        "Could not upsert workflow run #{}: {error}",
                        run.id
                    ))
                })?;
            }
        }
        tx.commit().map_err(|error| {
            CommandError::plain(format!(
                "Could not commit workflow-run upsert transaction: {error}"
            ))
        })?;
        Ok(())
    }

    /// Reads ALL cached open pull requests for `remote`, newest updated first,
    /// with zero row cap.
    pub fn read_open_pull_requests(
        &self,
        remote: &GitHubRepoRef,
    ) -> Result<Vec<PullRequestInfo>, CommandError> {
        let key = Self::repo_key(remote);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT number, title, state, head_ref, base_ref, url, is_draft, ci_status,
                        created_at, updated_at, review_decision, first_review_at,
                        is_cross_repository, head_owner
                 FROM pull_requests
                 WHERE repo_key = ?1 AND state = 'OPEN'
                 ORDER BY updated_at DESC, number DESC",
            )
            .map_err(|error| {
                CommandError::plain(format!("Could not query cached open PRs: {error}"))
            })?;
        let rows = stmt
            .query_map(params![key], |row| {
                Ok(PullRequestInfo {
                    number: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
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
            })
            .map_err(|error| {
                CommandError::plain(format!("Could not read cached open PRs: {error}"))
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|error| {
                CommandError::plain(format!("Could not decode cached PR row: {error}"))
            })?);
        }
        Ok(out)
    }

    /// Reads the persisted check rollup JSON for one pull request, if cached.
    pub fn read_check_rollup(
        &self,
        remote: &GitHubRepoRef,
        pr_number: u64,
    ) -> Result<Option<String>, CommandError> {
        let key = Self::repo_key(remote);
        self.conn
            .query_row(
                "SELECT rollup_json FROM pr_check_rollups WHERE repo_key = ?1 AND pr_number = ?2",
                params![key, i64::try_from(pr_number).unwrap_or(i64::MAX)],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| {
                CommandError::plain(format!("Could not read cached check rollup: {error}"))
            })
    }

    /// Reads ALL cached workflow runs for `remote`, newest first, with zero
    /// 20-row truncation.
    pub fn read_workflow_runs(
        &self,
        remote: &GitHubRepoRef,
    ) -> Result<Vec<WorkflowRunInfo>, CommandError> {
        let key = Self::repo_key(remote);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, title, status, conclusion, outcome, head_branch, url,
                        created_at, started_at, updated_at, head_sha, event
                 FROM workflow_runs
                 WHERE repo_key = ?1
                 ORDER BY updated_at DESC, id DESC",
            )
            .map_err(|error| {
                CommandError::plain(format!("Could not query cached workflow runs: {error}"))
            })?;
        let rows = stmt
            .query_map(params![key], |row| {
                let status: String = row.get(3)?;
                let conclusion: String = row.get(4)?;
                let outcome_str: String = row.get(5)?;
                Ok(WorkflowRunInfo {
                    id: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                    name: row.get(1)?,
                    title: row.get(2)?,
                    outcome: outcome_from_str(&outcome_str)
                        .unwrap_or_else(|| outcome::classify(&status, &conclusion)),
                    status,
                    conclusion,
                    head_branch: row.get(6)?,
                    url: row.get(7)?,
                    created_at: row.get(8)?,
                    started_at: row.get(9)?,
                    updated_at: row.get(10)?,
                    head_sha: row.get(11)?,
                    event: row.get(12)?,
                })
            })
            .map_err(|error| {
                CommandError::plain(format!("Could not read cached workflow runs: {error}"))
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|error| {
                CommandError::plain(format!("Could not decode cached workflow-run row: {error}"))
            })?);
        }
        Ok(out)
    }

    /// Returns true if any cached workflow run for `remote` is currently in flight.
    pub fn has_in_flight_runs(&self, remote: &GitHubRepoRef) -> Result<bool, CommandError> {
        let key = Self::repo_key(remote);
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(1) FROM workflow_runs WHERE repo_key = ?1 AND outcome = 'in_flight'",
                params![key],
                |row| row.get(0),
            )
            .map_err(|error| {
                CommandError::plain(format!("Could not count in-flight runs: {error}"))
            })?;
        Ok(count > 0)
    }

    /// Decides which sync tier is due for `remote` given active local worktree
    /// branches and current cached in-flight runs.
    pub fn next_sync_tier(
        &self,
        remote: &GitHubRepoRef,
        policy: &CachePolicy,
        active_branches: &[String],
        now_secs: i64,
    ) -> Result<Option<SyncTier>, CommandError> {
        let wm = self.read_watermark(remote)?;
        let has_active = !active_branches.is_empty() || self.has_in_flight_runs(remote)?;
        if wm.pr_dirty
            || wm.runs_dirty
            || !wm.pr_backfill_done
            || !wm.runs_backfill_done
            || (wm.pr_backfill_done
                && now_secs.saturating_sub(wm.pr_last_reconcile_secs)
                    >= policy.reconcile_interval_secs)
        {
            return Ok(Some(SyncTier::Reconcile));
        }
        if has_active
            && now_secs.saturating_sub(wm.runs_last_sync_secs) >= policy.active_lane_interval_secs
        {
            return Ok(Some(SyncTier::ActiveLane));
        }
        if now_secs.saturating_sub(wm.pr_last_sync_secs) >= policy.idle_sweep_interval_secs {
            return Ok(Some(SyncTier::IdleSweep));
        }
        Ok(None)
    }

    /// Synchronizes pull requests for `remote`:
    /// - Runs a one-time cursor-paginated backfill until all open PRs are cached.
    /// - In steady state, runs incremental `updated:>{watermark}` delta queries.
    /// - Periodically runs full-key reconciliation to mark closed/merged PRs
    ///   missing from the remote open set.
    /// - Automatically prunes closed/merged PRs older than the retention window.
    ///
    /// Never presents stale cached state as fresh when sync fails: returns
    /// `error: Some(...)` alongside `synced_at` (the last successful sync
    /// timestamp) and whatever cached rows exist.
    pub fn sync_pull_requests(
        &self,
        remote: &GitHubRepoRef,
        transport: &dyn GitHubSyncTransport,
        policy: &CachePolicy,
        now_secs: i64,
        force_sync: bool,
    ) -> PrSyncOutcome {
        let mut wm = match self.read_watermark(remote) {
            Ok(wm) => wm,
            Err(error) => {
                return PrSyncOutcome {
                    pull_requests: Vec::new(),
                    synced_at: None,
                    error: Some(error.into_message()),
                    fetched_rows: 0,
                    reconciled_closed: 0,
                    pruned_rows: 0,
                    used_delta: false,
                };
            }
        };

        let needs_backfill = !wm.pr_backfill_done;
        let needs_reconcile = wm.pr_backfill_done
            && (wm.pr_dirty
                || now_secs.saturating_sub(wm.pr_last_reconcile_secs)
                    >= policy.reconcile_interval_secs);
        let due_for_sweep = force_sync
            || needs_backfill
            || wm.pr_dirty
            || wm.pr_last_error.is_some()
            || now_secs.saturating_sub(wm.pr_last_sync_secs) >= policy.idle_sweep_interval_secs;

        if !due_for_sweep {
            let cached = self.read_open_pull_requests(remote).unwrap_or_default();
            return PrSyncOutcome {
                pull_requests: cached,
                synced_at: wm.pr_last_sync_at,
                error: wm.pr_last_error,
                fetched_rows: 0,
                reconciled_closed: 0,
                pruned_rows: 0,
                used_delta: true,
            };
        }

        let now_iso = iso8601_utc(u64::try_from(now_secs.max(0)).unwrap_or(0) * 1000);
        let mut fetched_rows = 0usize;
        let mut max_updated_at = wm.pr_last_updated_at.clone();
        let used_delta = !needs_backfill;

        let sync_result: Result<(), CommandError> = if needs_backfill {
            let mut cursor = wm.pr_cursor.clone();
            let mut completed = false;
            let mut err_out = None;
            for _ in 0..policy.max_pr_backfill_pages {
                match transport.fetch_open_prs_page(remote, cursor.as_deref(), policy.pr_page_size)
                {
                    Ok(page) => {
                        fetched_rows += page.items.len();
                        for rec in &page.items {
                            update_max_iso(&mut max_updated_at, &rec.pr.updated_at);
                        }
                        if let Err(err) = self.upsert_pull_requests(remote, &page.items, now_secs) {
                            err_out = Some(err);
                            break;
                        }
                        cursor = page.end_cursor;
                        wm.pr_cursor = cursor.clone();
                        let _ = self.write_watermark(remote, &wm);
                        if !page.has_next_page || cursor.is_none() {
                            completed = true;
                            break;
                        }
                    }
                    Err(err) => {
                        err_out = Some(err);
                        break;
                    }
                }
            }
            if let Some(err) = err_out {
                Err(err)
            } else {
                if completed {
                    wm.pr_backfill_done = true;
                    wm.pr_cursor = None;
                    wm.pr_last_reconcile_secs = now_secs;
                }
                Ok(())
            }
        } else {
            let since = wm
                .pr_last_updated_at
                .clone()
                .or_else(|| wm.pr_last_sync_at.clone())
                .unwrap_or_else(|| now_iso.clone());
            let mut cursor: Option<String> = None;
            let mut err_out = None;
            for _ in 0..policy.max_pr_backfill_pages {
                match transport.fetch_prs_updated_since(
                    remote,
                    &since,
                    cursor.as_deref(),
                    policy.pr_page_size,
                ) {
                    Ok(page) => {
                        fetched_rows += page.items.len();
                        for rec in &page.items {
                            update_max_iso(&mut max_updated_at, &rec.pr.updated_at);
                        }
                        if let Err(err) = self.upsert_pull_requests(remote, &page.items, now_secs) {
                            err_out = Some(err);
                            break;
                        }
                        cursor = page.end_cursor;
                        if !page.has_next_page || cursor.is_none() {
                            break;
                        }
                    }
                    Err(err) => {
                        err_out = Some(err);
                        break;
                    }
                }
            }
            match err_out {
                Some(err) => Err(err),
                None => Ok(()),
            }
        };

        if let Err(err) = sync_result {
            let message = err.into_message();
            wm.pr_last_error = Some(message.clone());
            let _ = self.write_watermark(remote, &wm);
            let cached = self.read_open_pull_requests(remote).unwrap_or_default();
            return PrSyncOutcome {
                pull_requests: cached,
                synced_at: wm.pr_last_sync_at,
                error: Some(message),
                fetched_rows,
                reconciled_closed: 0,
                pruned_rows: 0,
                used_delta,
            };
        }

        let mut reconciled_closed = 0usize;
        if needs_reconcile {
            match self.reconcile_open_pull_requests(remote, transport, policy, now_secs) {
                Ok(closed) => {
                    reconciled_closed = closed;
                    wm.pr_last_reconcile_secs = now_secs;
                }
                Err(err) => {
                    let message = err.into_message();
                    wm.pr_last_error = Some(message.clone());
                    let _ = self.write_watermark(remote, &wm);
                    let cached = self.read_open_pull_requests(remote).unwrap_or_default();
                    return PrSyncOutcome {
                        pull_requests: cached,
                        synced_at: wm.pr_last_sync_at,
                        error: Some(message),
                        fetched_rows,
                        reconciled_closed: 0,
                        pruned_rows: 0,
                        used_delta,
                    };
                }
            }
        }

        wm.pr_last_updated_at = max_updated_at.or_else(|| Some(now_iso.clone()));
        wm.pr_last_sync_at = Some(now_iso);
        wm.pr_last_sync_secs = now_secs;
        wm.pr_last_error = None;
        wm.pr_dirty = false;
        let _ = self.write_watermark(remote, &wm);

        let pruned_rows = self.prune_retention(remote, policy, now_secs).unwrap_or(0);
        let pull_requests = self.read_open_pull_requests(remote).unwrap_or_default();

        PrSyncOutcome {
            pull_requests,
            synced_at: wm.pr_last_sync_at,
            error: None,
            fetched_rows,
            reconciled_closed,
            pruned_rows,
            used_delta,
        }
    }

    /// Runs full-key reconciliation for open pull requests: fetches all currently
    /// open PR numbers from GitHub and marks any cached `OPEN` PR absent from
    /// that set as `CLOSED`.
    pub fn reconcile_open_pull_requests(
        &self,
        remote: &GitHubRepoRef,
        transport: &dyn GitHubSyncTransport,
        policy: &CachePolicy,
        now_secs: i64,
    ) -> Result<usize, CommandError> {
        let mut remote_open: HashSet<u64> = HashSet::new();
        let mut cursor: Option<String> = None;
        let mut reached_end = false;
        for _ in 0..policy.max_pr_backfill_pages {
            let page = transport.fetch_open_pr_numbers_page(
                remote,
                cursor.as_deref(),
                policy.pr_page_size,
            )?;
            remote_open.extend(page.numbers);
            cursor = page.end_cursor;
            if !page.has_next_page || cursor.is_none() {
                reached_end = true;
                break;
            }
        }
        // Only prune if we saw the complete open key set; a truncated scan must
        // never mark real open PRs as closed.
        if !reached_end {
            return Ok(0);
        }

        let cached_open = self.read_open_pull_requests(remote)?;
        let stale_numbers: Vec<u64> = cached_open
            .iter()
            .map(|pr| pr.number)
            .filter(|num| !remote_open.contains(num))
            .collect();
        if stale_numbers.is_empty() {
            return Ok(0);
        }

        let key = Self::repo_key(remote);
        let closed_at = iso8601_utc(u64::try_from(now_secs.max(0)).unwrap_or(0) * 1000);
        let tx = self.conn.unchecked_transaction().map_err(|error| {
            CommandError::plain(format!("Could not start PR reconcile transaction: {error}"))
        })?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE pull_requests
                     SET state = 'CLOSED', closed_at = COALESCE(closed_at, ?3), cached_at_secs = ?4
                     WHERE repo_key = ?1 AND number = ?2 AND state = 'OPEN'",
                )
                .map_err(|error| {
                    CommandError::plain(format!("Could not prepare PR reconcile update: {error}"))
                })?;
            for number in &stale_numbers {
                stmt.execute(params![
                    key,
                    i64::try_from(*number).unwrap_or(i64::MAX),
                    closed_at,
                    now_secs,
                ])
                .map_err(|error| {
                    CommandError::plain(format!(
                        "Could not mark reconciled PR #{number} closed: {error}"
                    ))
                })?;
            }
        }
        tx.commit().map_err(|error| {
            CommandError::plain(format!(
                "Could not commit PR reconcile transaction: {error}"
            ))
        })?;
        Ok(stale_numbers.len())
    }

    /// Synchronizes workflow runs for `remote` with two-tier lane prioritization:
    /// - Performs a paginated backfill on first sync so 100+ concurrent workflow
    ///   runs are persisted with zero 20-row truncation.
    /// - In steady state, prioritizes `active_branches` (active worktree lanes)
    ///   plus in-flight status runs first, then fetches timestamp-filtered delta
    ///   updates since `runs_last_updated_at`.
    /// - Prunes completed workflow runs older than the retention window.
    pub fn sync_workflow_runs(
        &self,
        remote: &GitHubRepoRef,
        transport: &dyn GitHubSyncTransport,
        policy: &CachePolicy,
        active_branches: &[String],
        now_secs: i64,
        force_sync: bool,
    ) -> RunsSyncOutcome {
        let mut wm = match self.read_watermark(remote) {
            Ok(wm) => wm,
            Err(error) => {
                return RunsSyncOutcome {
                    runs: Vec::new(),
                    checked: false,
                    synced_at: None,
                    error: Some(error.into_message()),
                    fetched_rows: 0,
                    reconciled_removed: 0,
                    pruned_rows: 0,
                    used_delta: false,
                };
            }
        };

        let needs_backfill = !wm.runs_backfill_done;
        let has_active =
            !active_branches.is_empty() || self.has_in_flight_runs(remote).unwrap_or(false);
        let interval = if has_active {
            policy.active_lane_interval_secs
        } else {
            policy.idle_sweep_interval_secs
        };
        let due = force_sync
            || needs_backfill
            || wm.runs_dirty
            || wm.runs_last_error.is_some()
            || now_secs.saturating_sub(wm.runs_last_sync_secs) >= interval;

        if !due {
            let cached = self.read_workflow_runs(remote).unwrap_or_default();
            return RunsSyncOutcome {
                runs: cached,
                checked: wm.runs_last_error.is_none(),
                synced_at: wm.runs_last_sync_at,
                error: wm.runs_last_error,
                fetched_rows: 0,
                reconciled_removed: 0,
                pruned_rows: 0,
                used_delta: true,
            };
        }

        let now_iso = iso8601_utc(u64::try_from(now_secs.max(0)).unwrap_or(0) * 1000);
        let mut fetched_rows = 0usize;
        let mut max_updated_at = wm.runs_last_updated_at.clone();
        let used_delta = !needs_backfill;

        let sync_result: Result<(), CommandError> = if needs_backfill {
            let mut err_out = None;
            for page_idx in 1..=policy.max_run_backfill_pages {
                match transport.fetch_workflow_runs_page(
                    remote,
                    page_idx,
                    policy.run_page_size,
                    None,
                    None,
                    None,
                ) {
                    Ok(page) => {
                        fetched_rows += page.items.len();
                        for run in &page.items {
                            update_max_iso(&mut max_updated_at, &run.updated_at);
                        }
                        if let Err(err) = self.upsert_workflow_runs(remote, &page.items, now_secs) {
                            err_out = Some(err);
                            break;
                        }
                        if !page.has_next_page || page.items.is_empty() {
                            break;
                        }
                    }
                    Err(err) => {
                        err_out = Some(err);
                        break;
                    }
                }
            }
            match err_out {
                Some(err) => Err(err),
                None => {
                    wm.runs_backfill_done = true;
                    wm.runs_last_reconcile_secs = now_secs;
                    Ok(())
                }
            }
        } else {
            let since = wm
                .runs_last_updated_at
                .clone()
                .or_else(|| wm.runs_last_sync_at.clone());
            let mut err_out = None;

            // Fast-tier prioritization: refresh active local worktree branches first
            // so active agent lanes never wait behind idle branches.
            let unique_branches: BTreeSet<&str> = active_branches
                .iter()
                .map(String::as_str)
                .filter(|b| !b.is_empty())
                .collect();
            for branch in unique_branches {
                match transport.fetch_workflow_runs_page(
                    remote,
                    1,
                    policy.run_page_size,
                    since.as_deref(),
                    Some(branch),
                    None,
                ) {
                    Ok(page) => {
                        fetched_rows += page.items.len();
                        for run in &page.items {
                            update_max_iso(&mut max_updated_at, &run.updated_at);
                        }
                        if let Err(err) = self.upsert_workflow_runs(remote, &page.items, now_secs) {
                            err_out = Some(err);
                            break;
                        }
                    }
                    Err(err) => {
                        err_out = Some(err);
                        break;
                    }
                }
            }

            // Timestamp-filtered delta sweep across the repository so newly started
            // or settled runs on any branch are captured.
            if err_out.is_none() {
                for page_idx in 1..=policy.max_run_backfill_pages {
                    match transport.fetch_workflow_runs_page(
                        remote,
                        page_idx,
                        policy.run_page_size,
                        since.as_deref(),
                        None,
                        None,
                    ) {
                        Ok(page) => {
                            fetched_rows += page.items.len();
                            let mut all_older = !page.items.is_empty() && since.is_some();
                            for run in &page.items {
                                update_max_iso(&mut max_updated_at, &run.updated_at);
                                if let Some(ref watermark) = since {
                                    if run.updated_at.as_str() >= watermark.as_str() {
                                        all_older = false;
                                    }
                                }
                            }
                            if let Err(err) =
                                self.upsert_workflow_runs(remote, &page.items, now_secs)
                            {
                                err_out = Some(err);
                                break;
                            }
                            if !page.has_next_page || page.items.is_empty() || all_older {
                                break;
                            }
                        }
                        Err(err) => {
                            err_out = Some(err);
                            break;
                        }
                    }
                }
            }

            match err_out {
                Some(err) => Err(err),
                None => Ok(()),
            }
        };

        if let Err(err) = sync_result {
            let message = err.into_message();
            wm.runs_last_error = Some(message.clone());
            let _ = self.write_watermark(remote, &wm);
            let cached = self.read_workflow_runs(remote).unwrap_or_default();
            return RunsSyncOutcome {
                runs: cached,
                checked: false,
                synced_at: wm.runs_last_sync_at,
                error: Some(message),
                fetched_rows,
                reconciled_removed: 0,
                pruned_rows: 0,
                used_delta,
            };
        }

        wm.runs_last_updated_at = max_updated_at.or_else(|| Some(now_iso.clone()));
        wm.runs_last_sync_at = Some(now_iso);
        wm.runs_last_sync_secs = now_secs;
        wm.runs_last_error = None;
        wm.runs_dirty = false;
        let _ = self.write_watermark(remote, &wm);

        let pruned_rows = self.prune_retention(remote, policy, now_secs).unwrap_or(0);
        let runs = self.read_workflow_runs(remote).unwrap_or_default();

        RunsSyncOutcome {
            runs,
            checked: true,
            synced_at: wm.runs_last_sync_at,
            error: None,
            fetched_rows,
            reconciled_removed: 0,
            pruned_rows,
            used_delta,
        }
    }

    /// Prunes closed/merged PRs and completed workflow runs older than the
    /// configured retention windows, and enforces the per-repo completed-run
    /// row cap so local SQLite storage remains strictly bounded.
    pub fn prune_retention(
        &self,
        remote: &GitHubRepoRef,
        policy: &CachePolicy,
        now_secs: i64,
    ) -> Result<usize, CommandError> {
        let key = Self::repo_key(remote);
        let pr_cutoff_secs = now_secs.saturating_sub(policy.closed_pr_retention_secs);
        let pr_cutoff_iso = iso8601_utc(u64::try_from(pr_cutoff_secs.max(0)).unwrap_or(0) * 1000);
        let run_cutoff_secs = now_secs.saturating_sub(policy.completed_run_retention_secs);
        let run_cutoff_iso = iso8601_utc(u64::try_from(run_cutoff_secs.max(0)).unwrap_or(0) * 1000);

        let tx = self.conn.unchecked_transaction().map_err(|error| {
            CommandError::plain(format!(
                "Could not start retention prune transaction: {error}"
            ))
        })?;

        let pruned_prs = tx
            .execute(
                "DELETE FROM pull_requests
                 WHERE repo_key = ?1
                   AND state != 'OPEN'
                   AND (
                       (closed_at IS NOT NULL AND closed_at != '' AND closed_at < ?2)
                       OR ((closed_at IS NULL OR closed_at = '') AND cached_at_secs < ?3)
                   )",
                params![key, pr_cutoff_iso, pr_cutoff_secs],
            )
            .map_err(|error| {
                CommandError::plain(format!("Could not prune expired closed PRs: {error}"))
            })?;

        // Remove orphaned check rollups for pruned PRs.
        tx.execute(
            "DELETE FROM pr_check_rollups
             WHERE repo_key = ?1
               AND pr_number NOT IN (
                   SELECT number FROM pull_requests WHERE repo_key = ?1
               )",
            params![key],
        )
        .map_err(|error| {
            CommandError::plain(format!("Could not prune orphaned check rollups: {error}"))
        })?;

        let pruned_old_runs = tx
            .execute(
                "DELETE FROM workflow_runs
                 WHERE repo_key = ?1
                   AND outcome != 'in_flight'
                   AND (
                       (updated_at != '' AND updated_at < ?2)
                       OR (updated_at = '' AND cached_at_secs < ?3)
                   )",
                params![key, run_cutoff_iso, run_cutoff_secs],
            )
            .map_err(|error| {
                CommandError::plain(format!(
                    "Could not prune expired completed workflow runs: {error}"
                ))
            })?;

        let pruned_cap_runs = tx
            .execute(
                "DELETE FROM workflow_runs
                 WHERE repo_key = ?1
                   AND outcome != 'in_flight'
                   AND id NOT IN (
                       SELECT id FROM workflow_runs
                       WHERE repo_key = ?1 AND outcome != 'in_flight'
                       ORDER BY updated_at DESC, id DESC
                       LIMIT ?2
                   )",
                params![
                    key,
                    i64::try_from(policy.max_completed_runs_per_repo).unwrap_or(500)
                ],
            )
            .map_err(|error| {
                CommandError::plain(format!(
                    "Could not enforce completed workflow-run row cap: {error}"
                ))
            })?;

        tx.commit().map_err(|error| {
            CommandError::plain(format!(
                "Could not commit retention prune transaction: {error}"
            ))
        })?;

        Ok(pruned_prs + pruned_old_runs + pruned_cap_runs)
    }
}

/// Discovers active local worktree branch names for `repo_path` via
/// `git worktree list --porcelain` so active agent lanes are prioritized first.
pub fn active_worktree_branches(repo_path: &str) -> Vec<String> {
    let Ok(output) = git_text(Path::new(repo_path), &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut branches = BTreeSet::new();
    for line in output.lines() {
        if let Some(branch) = line.strip_prefix("branch refs/heads/") {
            let trimmed = branch.trim();
            if !trimmed.is_empty() {
                branches.insert(trimmed.to_string());
            }
        }
    }
    branches.into_iter().collect()
}

/// Current unix timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    i64::try_from(now_millis() / 1000).unwrap_or(0)
}

/// Production transport backed by the `gh` CLI (`gh api graphql` and `gh api`).
pub struct GhCliTransport;

const PR_BACKFILL_QUERY: &str = r#"
query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: OPEN, first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        title
        state
        headRefName
        baseRefName
        url
        isDraft
        createdAt
        updatedAt
        closedAt
        reviewDecision
        isCrossRepository
        headRepositoryOwner { login }
        reviews(first: 20) {
          nodes { submittedAt state }
        }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                contexts(first: 50) {
                  nodes {
                    __typename
                    ... on CheckRun { status conclusion }
                    ... on StatusContext { state }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

const PR_DELTA_SEARCH_QUERY: &str = r#"
query($searchQuery: String!, $first: Int!, $after: String) {
  search(query: $searchQuery, type: ISSUE, first: $first, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes {
      ... on PullRequest {
        number
        title
        state
        headRefName
        baseRefName
        url
        isDraft
        createdAt
        updatedAt
        closedAt
        reviewDecision
        isCrossRepository
        headRepositoryOwner { login }
        reviews(first: 20) {
          nodes { submittedAt state }
        }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                contexts(first: 50) {
                  nodes {
                    __typename
                    ... on CheckRun { status conclusion }
                    ... on StatusContext { state }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

const PR_OPEN_KEYS_QUERY: &str = r#"
query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: OPEN, first: $first, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { number }
    }
  }
}
"#;

impl GitHubSyncTransport for GhCliTransport {
    fn fetch_open_prs_page(
        &self,
        remote: &GitHubRepoRef,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<PullRequestPage, CommandError> {
        let mut args = vec!["api".to_string(), "graphql".to_string()];
        args.extend(api_host_flags(remote));
        args.extend([
            "-f".to_string(),
            format!("owner={}", remote.owner),
            "-f".to_string(),
            format!("name={}", remote.name),
            "-F".to_string(),
            format!("first={}", page_size.clamp(1, 100)),
            "-f".to_string(),
            format!("query={PR_BACKFILL_QUERY}"),
        ]);
        if let Some(cursor) = after_cursor {
            args.push("-f".to_string());
            args.push(format!("after={cursor}"));
        }
        let out = capture_gh_args(&args, GH_API_PAGE_TIMEOUT)?;
        if out.status_code != 0 {
            return Err(CommandError::plain(format!(
                "gh api graphql PR backfill failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_graphql_pr_page(&out.stdout, false)
    }

    fn fetch_prs_updated_since(
        &self,
        remote: &GitHubRepoRef,
        since_iso: &str,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<PullRequestPage, CommandError> {
        let search_query = format!(
            "repo:{}/{} is:pr updated:>={}",
            remote.owner, remote.name, since_iso
        );
        let mut args = vec!["api".to_string(), "graphql".to_string()];
        args.extend(api_host_flags(remote));
        args.extend([
            "-f".to_string(),
            format!("searchQuery={search_query}"),
            "-F".to_string(),
            format!("first={}", page_size.clamp(1, 100)),
            "-f".to_string(),
            format!("query={PR_DELTA_SEARCH_QUERY}"),
        ]);
        if let Some(cursor) = after_cursor {
            args.push("-f".to_string());
            args.push(format!("after={cursor}"));
        }
        let out = capture_gh_args(&args, GH_API_PAGE_TIMEOUT)?;
        if out.status_code != 0 {
            return Err(CommandError::plain(format!(
                "gh api graphql PR delta sync failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_graphql_pr_page(&out.stdout, true)
    }

    fn fetch_open_pr_numbers_page(
        &self,
        remote: &GitHubRepoRef,
        after_cursor: Option<&str>,
        page_size: usize,
    ) -> Result<OpenPrKeysPage, CommandError> {
        let mut args = vec!["api".to_string(), "graphql".to_string()];
        args.extend(api_host_flags(remote));
        args.extend([
            "-f".to_string(),
            format!("owner={}", remote.owner),
            "-f".to_string(),
            format!("name={}", remote.name),
            "-F".to_string(),
            format!("first={}", page_size.clamp(1, 100)),
            "-f".to_string(),
            format!("query={PR_OPEN_KEYS_QUERY}"),
        ]);
        if let Some(cursor) = after_cursor {
            args.push("-f".to_string());
            args.push(format!("after={cursor}"));
        }
        let out = capture_gh_args(&args, GH_API_PAGE_TIMEOUT)?;
        if out.status_code != 0 {
            return Err(CommandError::plain(format!(
                "gh api graphql open PR reconciliation failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_graphql_open_pr_keys_page(&out.stdout)
    }

    fn fetch_workflow_runs_page(
        &self,
        remote: &GitHubRepoRef,
        page: usize,
        per_page: usize,
        created_since: Option<&str>,
        branch: Option<&str>,
        status: Option<&str>,
    ) -> Result<WorkflowRunPage, CommandError> {
        let per_page = per_page.clamp(1, 100);
        let mut endpoint = format!(
            "repos/{}/{}/actions/runs?per_page={per_page}&page={page}",
            remote.owner, remote.name
        );
        if let Some(since) = created_since {
            if !since.trim().is_empty() {
                endpoint.push_str("&created=>=");
                endpoint.push_str(&percent_encode_query_value(since.trim()));
            }
        }
        if let Some(br) = branch {
            if !br.trim().is_empty() {
                endpoint.push_str("&branch=");
                endpoint.push_str(&percent_encode_query_value(br.trim()));
            }
        }
        if let Some(st) = status {
            if !st.trim().is_empty() {
                endpoint.push_str("&status=");
                endpoint.push_str(&percent_encode_query_value(st.trim()));
            }
        }
        let mut args = vec!["api".to_string(), endpoint];
        args.extend(api_host_flags(remote));
        let out = capture_gh_args(&args, GH_API_PAGE_TIMEOUT)?;
        if out.status_code != 0 {
            return Err(CommandError::plain(format!(
                "gh api workflow runs fetch failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_rest_workflow_runs_page(&out.stdout, per_page)
    }
}

pub(crate) fn parse_graphql_pr_page(
    stdout: &[u8],
    is_search: bool,
) -> Result<PullRequestPage, CommandError> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|error| CommandError::plain(format!("Invalid GraphQL PR JSON: {error}")))?;
    let container = if is_search {
        root.get("data").and_then(|d| d.get("search"))
    } else {
        root.get("data")
            .and_then(|d| d.get("repository"))
            .and_then(|r| r.get("pullRequests"))
    }
    .ok_or_else(|| CommandError::plain("Missing pullRequests/search payload in GraphQL JSON"))?;

    let page_info = container.get("pageInfo");
    let has_next_page = page_info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let end_cursor = page_info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let nodes = container
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| CommandError::plain("Missing nodes array in GraphQL PR payload"))?;

    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(number) = node.get("number").and_then(Value::as_u64) else {
            continue;
        };
        let title = sanitize_gh_title(
            node.get("title")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let state = normalize_pr_state(node.get("state").and_then(Value::as_str).unwrap_or("OPEN"));
        let head_ref = node
            .get("headRefName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let base_ref = node
            .get("baseRefName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let url = node
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let is_draft = node
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let created_at = node
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let updated_at = node
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let closed_at = node
            .get("closedAt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let review_decision = node
            .get("reviewDecision")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let is_cross_repository = node
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let head_owner = node
            .get("headRepositoryOwner")
            .and_then(|o| o.get("login"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let first_review_at = node
            .get("reviews")
            .and_then(|r| r.get("nodes"))
            .and_then(Value::as_array)
            .map(|reviews| {
                reviews
                    .iter()
                    .filter(|r| {
                        !r.get("state")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.eq_ignore_ascii_case("PENDING"))
                    })
                    .filter_map(|r| r.get("submittedAt").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .min()
                    .unwrap_or_default()
                    .to_string()
            })
            .unwrap_or_default();

        let rollup_nodes = node
            .get("commits")
            .and_then(|c| c.get("nodes"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|n| n.get("commit"))
            .and_then(|c| c.get("statusCheckRollup"))
            .and_then(|r| r.get("contexts"))
            .and_then(|c| c.get("nodes"))
            .cloned();

        let ci_status = summarize_checks(&rollup_nodes);
        let check_rollup_json = rollup_nodes
            .as_ref()
            .and_then(|val| serde_json::to_string(val).ok());

        items.push(PullRequestRecord {
            pr: PullRequestInfo {
                number,
                title,
                state,
                head_ref,
                base_ref,
                url,
                is_draft,
                ci_status,
                created_at,
                updated_at,
                review_decision,
                first_review_at,
                is_cross_repository,
                head_owner,
            },
            check_rollup_json,
            closed_at,
        });
    }

    Ok(PullRequestPage {
        items,
        end_cursor,
        has_next_page,
    })
}

pub(crate) fn parse_graphql_open_pr_keys_page(
    stdout: &[u8],
) -> Result<OpenPrKeysPage, CommandError> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|error| CommandError::plain(format!("Invalid GraphQL PR keys JSON: {error}")))?;
    let container = root
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get("pullRequests"))
        .ok_or_else(|| CommandError::plain("Missing pullRequests in GraphQL keys payload"))?;
    let page_info = container.get("pageInfo");
    let has_next_page = page_info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let end_cursor = page_info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let numbers = container
        .get("nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|n| n.get("number").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default();
    Ok(OpenPrKeysPage {
        numbers,
        end_cursor,
        has_next_page,
    })
}

pub(crate) fn parse_rest_workflow_runs_page(
    stdout: &[u8],
    per_page: usize,
) -> Result<WorkflowRunPage, CommandError> {
    let root: Value = serde_json::from_slice(stdout).map_err(|error| {
        CommandError::plain(format!("Invalid REST workflow runs JSON: {error}"))
    })?;
    let arr = root
        .get("workflow_runs")
        .and_then(Value::as_array)
        .ok_or_else(|| CommandError::plain("Missing workflow_runs array in REST payload"))?;
    let mut items = Vec::with_capacity(arr.len());
    for run in arr {
        let Some(id) = run.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let status = run
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let conclusion = run
            .get("conclusion")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let outcome = outcome::classify(&status, &conclusion);
        items.push(WorkflowRunInfo {
            id,
            name: run
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            title: run
                .get("display_title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            outcome,
            status,
            conclusion,
            head_branch: run
                .get("head_branch")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            url: run
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            created_at: run
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            started_at: run
                .get("run_started_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            updated_at: run
                .get("updated_at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            head_sha: run
                .get("head_sha")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            event: run
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });
    }
    let has_next_page = items.len() >= per_page;
    Ok(WorkflowRunPage {
        items,
        has_next_page,
    })
}

fn ensure_safe_state_dir(dir: &Path) -> Result<(), CommandError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CommandError::plain(format!(
                    "Refusing to open GitHub cache through symlinked directory {}",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(CommandError::plain(format!(
                    "GitHub cache parent path is not a directory: {}",
                    dir.display()
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true).mode(0o700);
                builder.create(dir).map_err(|e| {
                    CommandError::plain(format!(
                        "Could not create GitHub cache directory {}: {e}",
                        dir.display()
                    ))
                })
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(dir).map_err(|e| {
                    CommandError::plain(format!(
                        "Could not create GitHub cache directory {}: {e}",
                        dir.display()
                    ))
                })
            }
        }
        Err(error) => Err(CommandError::plain(format!(
            "Could not inspect GitHub cache directory {}: {error}",
            dir.display()
        ))),
    }
}

fn normalize_pr_state(state: &str) -> String {
    match state.trim().to_ascii_uppercase().as_str() {
        "OPEN" => "OPEN".to_string(),
        "MERGED" => "MERGED".to_string(),
        "CLOSED" => "CLOSED".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "OPEN".to_string(),
    }
}

fn outcome_to_str(outcome: RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::InFlight => "in_flight",
        RunOutcome::Passed => "passed",
        RunOutcome::Failed => "failed",
        RunOutcome::Cancelled => "cancelled",
        RunOutcome::NeedsPerson => "needs_person",
        RunOutcome::Unknown => "unknown",
    }
}

fn outcome_from_str(s: &str) -> Option<RunOutcome> {
    match s {
        "in_flight" => Some(RunOutcome::InFlight),
        "passed" => Some(RunOutcome::Passed),
        "failed" => Some(RunOutcome::Failed),
        "cancelled" => Some(RunOutcome::Cancelled),
        "needs_person" => Some(RunOutcome::NeedsPerson),
        "unknown" => Some(RunOutcome::Unknown),
        _ => None,
    }
}

fn update_max_iso(current: &mut Option<String>, candidate: &str) {
    if candidate.trim().is_empty() {
        return;
    }
    let replace = match current.as_deref() {
        None => true,
        Some(existing) => match (parse_event_time(candidate), parse_event_time(existing)) {
            (Some(a), Some(b)) => a > b,
            _ => candidate > existing,
        },
    };
    if replace {
        *current = Some(candidate.to_string());
    }
}

fn percent_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::ci_watch_playbook::{
        CiAutoFixPlaybook, CiFailureEvent, CiPlaybookEngine, PlaybookEvaluation,
    };
    use std::cell::RefCell;

    fn sample_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        }
    }

    fn make_pr(number: u64, state: &str, updated_at: &str) -> PullRequestRecord {
        PullRequestRecord {
            pr: PullRequestInfo {
                number,
                title: format!("PR #{number}"),
                state: state.into(),
                head_ref: format!("agent/branch-{number}"),
                base_ref: "main".into(),
                url: format!("https://github.com/acme/waylode/pull/{number}"),
                is_draft: false,
                ci_status: "success".into(),
                created_at: "2026-12-01T00:00:00Z".into(),
                updated_at: updated_at.into(),
                review_decision: String::new(),
                first_review_at: String::new(),
                is_cross_repository: false,
                head_owner: "acme".into(),
            },
            check_rollup_json: Some(r#"[{"status":"COMPLETED","conclusion":"SUCCESS"}]"#.into()),
            closed_at: if state == "OPEN" {
                None
            } else {
                Some(updated_at.into())
            },
        }
    }

    fn make_run(
        id: u64,
        branch: &str,
        status: &str,
        conclusion: &str,
        updated_at: &str,
    ) -> WorkflowRunInfo {
        WorkflowRunInfo {
            id,
            name: "CI".into(),
            title: format!("Run #{id}"),
            outcome: outcome::classify(status, conclusion),
            status: status.into(),
            conclusion: conclusion.into(),
            head_branch: branch.into(),
            url: format!("https://github.com/acme/waylode/actions/runs/{id}"),
            created_at: "2026-12-10T00:00:00Z".into(),
            started_at: "2026-12-10T00:00:05Z".into(),
            updated_at: updated_at.into(),
            head_sha: format!("{id:040x}"),
            event: "push".into(),
        }
    }

    struct MockTransport {
        open_prs: RefCell<Vec<PullRequestRecord>>,
        delta_prs: RefCell<Vec<PullRequestRecord>>,
        runs: RefCell<Vec<WorkflowRunInfo>>,
        fail_prs: RefCell<Option<String>>,
        fail_runs: RefCell<Option<String>>,
        backfill_calls: RefCell<usize>,
        delta_calls: RefCell<usize>,
        reconcile_calls: RefCell<usize>,
        run_branch_calls: RefCell<Vec<Option<String>>>,
    }

    impl MockTransport {
        fn new(open_prs: Vec<PullRequestRecord>, runs: Vec<WorkflowRunInfo>) -> Self {
            Self {
                open_prs: RefCell::new(open_prs),
                delta_prs: RefCell::new(Vec::new()),
                runs: RefCell::new(runs),
                fail_prs: RefCell::new(None),
                fail_runs: RefCell::new(None),
                backfill_calls: RefCell::new(0),
                delta_calls: RefCell::new(0),
                reconcile_calls: RefCell::new(0),
                run_branch_calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl GitHubSyncTransport for MockTransport {
        fn fetch_open_prs_page(
            &self,
            _remote: &GitHubRepoRef,
            after_cursor: Option<&str>,
            page_size: usize,
        ) -> Result<PullRequestPage, CommandError> {
            *self.backfill_calls.borrow_mut() += 1;
            if let Some(err) = self.fail_prs.borrow().as_ref() {
                return Err(CommandError::plain(err.clone()));
            }
            let prs = self.open_prs.borrow();
            let offset: usize = after_cursor
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (offset + page_size).min(prs.len());
            let items = prs[offset..end].to_vec();
            let has_next_page = end < prs.len();
            let end_cursor = has_next_page.then(|| end.to_string());
            Ok(PullRequestPage {
                items,
                end_cursor,
                has_next_page,
            })
        }

        fn fetch_prs_updated_since(
            &self,
            _remote: &GitHubRepoRef,
            _since_iso: &str,
            after_cursor: Option<&str>,
            page_size: usize,
        ) -> Result<PullRequestPage, CommandError> {
            *self.delta_calls.borrow_mut() += 1;
            if let Some(err) = self.fail_prs.borrow().as_ref() {
                return Err(CommandError::plain(err.clone()));
            }
            let prs = self.delta_prs.borrow();
            let offset: usize = after_cursor
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (offset + page_size).min(prs.len());
            let items = prs[offset..end].to_vec();
            let has_next_page = end < prs.len();
            let end_cursor = has_next_page.then(|| end.to_string());
            Ok(PullRequestPage {
                items,
                end_cursor,
                has_next_page,
            })
        }

        fn fetch_open_pr_numbers_page(
            &self,
            _remote: &GitHubRepoRef,
            after_cursor: Option<&str>,
            page_size: usize,
        ) -> Result<OpenPrKeysPage, CommandError> {
            *self.reconcile_calls.borrow_mut() += 1;
            if let Some(err) = self.fail_prs.borrow().as_ref() {
                return Err(CommandError::plain(err.clone()));
            }
            let prs = self.open_prs.borrow();
            let offset: usize = after_cursor
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (offset + page_size).min(prs.len());
            let numbers = prs[offset..end].iter().map(|r| r.pr.number).collect();
            let has_next_page = end < prs.len();
            let end_cursor = has_next_page.then(|| end.to_string());
            Ok(OpenPrKeysPage {
                numbers,
                end_cursor,
                has_next_page,
            })
        }

        fn fetch_workflow_runs_page(
            &self,
            _remote: &GitHubRepoRef,
            page: usize,
            per_page: usize,
            _created_since: Option<&str>,
            branch: Option<&str>,
            _status: Option<&str>,
        ) -> Result<WorkflowRunPage, CommandError> {
            self.run_branch_calls
                .borrow_mut()
                .push(branch.map(str::to_string));
            if let Some(err) = self.fail_runs.borrow().as_ref() {
                return Err(CommandError::plain(err.clone()));
            }
            let runs = self.runs.borrow();
            let filtered: Vec<WorkflowRunInfo> = runs
                .iter()
                .filter(|r| branch.is_none_or(|b| r.head_branch == b))
                .cloned()
                .collect();
            let offset = page.saturating_sub(1) * per_page;
            if offset >= filtered.len() {
                return Ok(WorkflowRunPage {
                    items: Vec::new(),
                    has_next_page: false,
                });
            }
            let end = (offset + per_page).min(filtered.len());
            let items = filtered[offset..end].to_vec();
            let has_next_page = end < filtered.len();
            Ok(WorkflowRunPage {
                items,
                has_next_page,
            })
        }
    }

    #[test]
    fn backfills_150_open_prs_without_truncation_and_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let prs: Vec<PullRequestRecord> = (1..=150)
            .map(|n| make_pr(n, "OPEN", "2026-12-10T10:00:00Z"))
            .collect();
        let transport = MockTransport::new(prs, Vec::new());
        let policy = CachePolicy::default();

        let cache = GitHubCache::open(&db_path).unwrap();
        let outcome = cache.sync_pull_requests(&remote, &transport, &policy, 1_765_000_000, true);
        assert!(outcome.error.is_none());
        assert!(!outcome.used_delta);
        assert_eq!(outcome.fetched_rows, 150);
        assert_eq!(outcome.pull_requests.len(), 150);
        assert_eq!(*transport.backfill_calls.borrow(), 2); // 100 + 50 pages
        assert!(cache.read_check_rollup(&remote, 150).unwrap().is_some());
        drop(cache);

        // Simulate app restart: reopen SQLite file and verify all 150 PRs survive.
        let reopened = GitHubCache::open(&db_path).unwrap();
        let persisted = reopened.read_open_pull_requests(&remote).unwrap();
        assert_eq!(persisted.len(), 150);
        assert!(reopened.read_watermark(&remote).unwrap().pr_backfill_done);
    }

    #[test]
    fn steady_state_delta_poll_transfers_only_5_updated_prs_out_of_150() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let prs: Vec<PullRequestRecord> = (1..=150)
            .map(|n| make_pr(n, "OPEN", "2026-12-10T10:00:00Z"))
            .collect();
        let transport = MockTransport::new(prs, Vec::new());
        let policy = CachePolicy::default();
        let cache = GitHubCache::open(&db_path).unwrap();

        let initial = cache.sync_pull_requests(&remote, &transport, &policy, 1_765_000_000, true);
        assert_eq!(initial.pull_requests.len(), 150);

        // Modify only 5 PRs for the next delta poll.
        let updated_five: Vec<PullRequestRecord> = (1..=5)
            .map(|n| {
                let mut rec = make_pr(n, "OPEN", "2026-12-10T10:02:00Z");
                rec.pr.title = format!("Updated PR #{n}");
                rec
            })
            .collect();
        *transport.delta_prs.borrow_mut() = updated_five;

        let delta = cache.sync_pull_requests(&remote, &transport, &policy, 1_765_000_070, false);
        assert!(delta.error.is_none());
        assert!(delta.used_delta);
        assert_eq!(
            delta.fetched_rows, 5,
            "steady-state poll must transfer only the 5 delta rows"
        );
        assert_eq!(delta.pull_requests.len(), 150);
        assert_eq!(*transport.delta_calls.borrow(), 1);
        assert_eq!(
            delta
                .pull_requests
                .iter()
                .find(|p| p.number == 3)
                .unwrap()
                .title,
            "Updated PR #3"
        );
    }

    #[test]
    fn persists_100_concurrent_workflow_runs_and_forwards_failures_to_observer_and_playbook() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let in_flight: Vec<WorkflowRunInfo> = (1..=100)
            .map(|id| {
                make_run(
                    id,
                    &format!("gitpulse/lane-{id}"),
                    "in_progress",
                    "",
                    "2026-12-10T10:00:00Z",
                )
            })
            .collect();
        let transport = MockTransport::new(Vec::new(), in_flight);
        let policy = CachePolicy::default();
        let cache = GitHubCache::open(&db_path).unwrap();

        let first =
            cache.sync_workflow_runs(&remote, &transport, &policy, &[], 1_765_000_000, true);
        assert!(first.checked);
        assert_eq!(first.runs.len(), 100);

        // Observe baseline via outcome::Observer with all 100 runs.
        let mut observer = outcome::Observer::default();
        let t0 = std::time::Instant::now();
        let repo_key = outcome::repository_key(&remote.owner, &remote.name);
        let baseline = observer.observe(&repo_key, &first.runs, false, t0).unwrap();
        assert!(baseline.finished.is_empty());

        // Now run #95 (well past the old 20-row limit) settles as failed.
        let mut updated = transport.runs.borrow().clone();
        updated[94] = make_run(
            95,
            "gitpulse/lane-95",
            "completed",
            "failure",
            "2026-12-10T10:01:00Z",
        );
        *transport.runs.borrow_mut() = updated;

        let second = cache.sync_workflow_runs(
            &remote,
            &transport,
            &policy,
            &["gitpulse/lane-95".into()],
            1_765_000_010,
            false,
        );
        assert!(second.checked);
        assert_eq!(second.runs.len(), 100);
        // Verify active lane branch was prioritized first.
        assert_eq!(
            transport
                .run_branch_calls
                .borrow()
                .iter()
                .find(|b| b.is_some()),
            Some(&Some("gitpulse/lane-95".to_string()))
        );

        let observed = observer
            .observe(&repo_key, &second.runs, false, t0 + Duration::from_secs(10))
            .unwrap();
        assert_eq!(observed.finished.len(), 1);
        assert_eq!(observed.finished[0].id, 95);

        // Forward settled failure to ci_watch_playbook.
        let playbook = CiAutoFixPlaybook {
            id: "pb-ci".into(),
            name: "Auto-fix CI".into(),
            enabled: true,
            workflow_pattern: "CI".into(),
            check_pattern: "*".into(),
            branch_prefix: "gitpulse/".into(),
            launcher: "claude".into(),
            instruction_template: "Fix failing test".into(),
            max_retries: 3,
            cooldown_secs: 60,
            labels: vec!["ci".into()],
        };
        let mut engine = CiPlaybookEngine::new(vec![playbook]);
        let finished = &observed.finished[0];
        let event = CiFailureEvent {
            repo_path: dir.path().to_string_lossy().into_owned(),
            run_id: finished.id,
            workflow_name: finished.name.clone(),
            check_name: finished.title.clone(),
            branch: finished.head_branch.clone(),
            head_sha: finished.head_sha.clone(),
            conclusion: finished.conclusion.clone(),
            outcome: finished.outcome,
            run_url: finished.url.clone(),
            raw_log: "test failed in module X".into(),
            observed_at_secs: 1_765_000_010,
        };
        let decision = engine.evaluate(&event);
        assert!(matches!(decision, PlaybookEvaluation::Trigger(_)));
    }

    #[test]
    fn reconciliation_removes_closed_or_merged_prs_within_one_sweep_and_retention_prunes_old_items()
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let prs: Vec<PullRequestRecord> = (1..=10)
            .map(|n| make_pr(n, "OPEN", "2026-12-10T10:00:00Z"))
            .collect();
        let transport = MockTransport::new(prs, Vec::new());
        let policy = CachePolicy {
            reconcile_interval_secs: 300,
            closed_pr_retention_secs: 3600,
            completed_run_retention_secs: 3600,
            ..CachePolicy::default()
        };
        let cache = GitHubCache::open(&db_path).unwrap();

        let t0 = 1_765_000_000i64;
        let first = cache.sync_pull_requests(&remote, &transport, &policy, t0, true);
        assert_eq!(first.pull_requests.len(), 10);

        // PRs 8, 9, 10 were closed remotely without appearing in delta search.
        transport.open_prs.borrow_mut().retain(|r| r.pr.number <= 7);

        // Advance past reconcile_interval_secs: one sweep reconciles them.
        let t1 = t0 + 301;
        let swept = cache.sync_pull_requests(&remote, &transport, &policy, t1, false);
        assert_eq!(swept.reconciled_closed, 3);
        assert_eq!(swept.pull_requests.len(), 7);
        assert!(!swept.pull_requests.iter().any(|p| p.number >= 8));

        // Insert an old completed workflow run and advance past retention window.
        let old_run = make_run(500, "main", "completed", "success", "2020-01-01T00:00:00Z");
        cache
            .upsert_workflow_runs(&remote, &[old_run], t0 - 10_000)
            .unwrap();

        let pruned = cache.prune_retention(&remote, &policy, t1 + 7200).unwrap();
        assert!(
            pruned >= 4,
            "expected 3 closed PRs + 1 old run pruned, got {pruned}"
        );
        assert!(cache.read_workflow_runs(&remote).unwrap().is_empty());
    }

    #[test]
    fn sync_failure_surfaces_error_and_last_synced_at_without_claiming_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let transport = MockTransport::new(
            vec![make_pr(1, "OPEN", "2026-12-10T10:00:00Z")],
            vec![make_run(
                10,
                "main",
                "in_progress",
                "",
                "2026-12-10T10:00:00Z",
            )],
        );
        let policy = CachePolicy::default();
        let cache = GitHubCache::open(&db_path).unwrap();

        let ok_pr = cache.sync_pull_requests(&remote, &transport, &policy, 1_765_000_000, true);
        assert!(ok_pr.error.is_none());
        assert!(ok_pr.synced_at.is_some());

        let ok_runs =
            cache.sync_workflow_runs(&remote, &transport, &policy, &[], 1_765_000_000, true);
        assert!(ok_runs.checked);

        // Now fail remote sync.
        *transport.fail_prs.borrow_mut() = Some("gh: rate limit exceeded".into());
        *transport.fail_runs.borrow_mut() = Some("gh: network down".into());

        let failed_pr = cache.sync_pull_requests(&remote, &transport, &policy, 1_765_000_120, true);
        assert_eq!(failed_pr.error.as_deref(), Some("gh: rate limit exceeded"));
        assert_eq!(failed_pr.synced_at, ok_pr.synced_at);
        assert_eq!(failed_pr.pull_requests.len(), 1);

        let failed_runs =
            cache.sync_workflow_runs(&remote, &transport, &policy, &[], 1_765_000_120, true);
        assert!(
            !failed_runs.checked,
            "failed run sync must never set checked=true"
        );
        assert_eq!(failed_runs.error.as_deref(), Some("gh: network down"));
        assert_eq!(failed_runs.synced_at, ok_runs.synced_at);
        assert_eq!(failed_runs.runs.len(), 1);
    }

    #[test]
    fn write_invalidation_forces_immediate_refresh_and_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("github_cache.sqlite");
        let remote = sample_remote();
        let transport =
            MockTransport::new(vec![make_pr(1, "OPEN", "2026-12-10T10:00:00Z")], Vec::new());
        let policy = CachePolicy::default();
        let cache = GitHubCache::open(&db_path).unwrap();

        let t0 = 1_765_000_000i64;
        cache.sync_pull_requests(&remote, &transport, &policy, t0, true);

        // Within idle sweep window, non-forced sync serves cache without hitting transport.
        let before_invalidation =
            cache.sync_pull_requests(&remote, &transport, &policy, t0 + 5, false);
        assert_eq!(before_invalidation.fetched_rows, 0);
        assert_eq!(*transport.delta_calls.borrow(), 0);

        // After direct GitHub write (e.g. merge), invalidate_pull_requests marks cache dirty.
        cache.invalidate_pull_requests(&remote).unwrap();
        transport.open_prs.borrow_mut().clear();

        let after_invalidation =
            cache.sync_pull_requests(&remote, &transport, &policy, t0 + 6, false);
        assert_eq!(*transport.delta_calls.borrow(), 1);
        assert_eq!(after_invalidation.reconciled_closed, 1);
        assert!(after_invalidation.pull_requests.is_empty());
    }
}
