//! Persistent WAL SQLite cache for GitHub repository contexts, pull request
//! details, `head_oid`-keyed diffs, and HTTP conditional validators (`ETag` /
//! `Last-Modified`).
//!
//! Uses the existing bundled `rusqlite` dependency so cold starts serve the
//! last persisted snapshot immediately before any network call finishes, and
//! background refreshes can send `If-None-Match` headers.

use crate::github::{GitHubContext, GitHubRepoRef, PullRequestDetail, PullRequestDiff};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default retention window for cached GitHub entries (14 days).
pub const DEFAULT_MAX_AGE_MS: u64 = 14 * 24 * 60 * 60 * 1000;

/// Default total stored diff byte cap across all repositories (32 MiB).
pub const DEFAULT_MAX_DIFF_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// HTTP conditional validator pair persisted per GitHub REST endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpValidator {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub updated_at_ms: u64,
}

/// Cached repository context snapshot retrieved from SQLite.
#[derive(Debug, Clone)]
pub struct CachedRepoContext {
    pub context: GitHubContext,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub fetched_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Cached pull request detail snapshot retrieved from SQLite.
#[derive(Debug, Clone)]
pub struct CachedPrDetail {
    pub detail: PullRequestDetail,
    pub head_oid: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub fetched_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Cached pull request diff snapshot retrieved from SQLite.
#[derive(Debug, Clone)]
pub struct CachedPrDiff {
    pub diff: PullRequestDiff,
    pub head_oid: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub fetched_at_ms: u64,
    pub last_accessed_ms: u64,
}

/// Summary of rows and bytes removed by a pruning pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub expired_contexts: usize,
    pub expired_pr_details: usize,
    pub expired_pr_diffs: usize,
    pub expired_validators: usize,
    pub evicted_diffs_for_size: usize,
    pub remaining_diff_bytes: u64,
}

/// Canonical repository cache key (`host/owner/name`, lowercased).
pub fn repo_cache_key(remote: &GitHubRepoRef) -> String {
    format!(
        "{}/{}/{}",
        remote.host.trim().to_ascii_lowercase(),
        remote.owner.trim().to_ascii_lowercase(),
        remote.name.trim().to_ascii_lowercase()
    )
}

/// Current wall-clock timestamp in Unix milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Default on-disk path for the persistent GitHub sync cache database.
pub fn default_cache_path() -> Option<PathBuf> {
    crate::workbench::conversation::waylode_config_dir()
        .map(|dir| dir.join("github-sync-cache.sqlite"))
}

/// Persistent WAL SQLite store for GitHub read caches and conditional validators.
pub struct GitHubSyncCache {
    conn: Connection,
}

impl GitHubSyncCache {
    /// Opens the default per-user GitHub sync cache database, creating parent
    /// directories and initializing WAL mode + schema if needed.
    pub fn open_default() -> Result<Self, String> {
        let path = default_cache_path()
            .ok_or_else(|| "Could not determine Waylode config directory".to_string())?;
        Self::open_at(&path)
    }

    /// Opens a persistent WAL SQLite cache database at `path`.
    pub fn open_at(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating GitHub cache directory: {e}"))?;
        }
        let conn =
            Connection::open(path).map_err(|e| format!("Failed opening GitHub sync cache: {e}"))?;
        let store = Self { conn };
        store.configure_and_migrate(true)?;
        Ok(store)
    }

    /// Opens an in-memory SQLite cache database (primarily for tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("Failed opening in-memory GitHub sync cache: {e}"))?;
        let store = Self { conn };
        store.configure_and_migrate(false)?;
        Ok(store)
    }

    fn configure_and_migrate(&self, enable_wal: bool) -> Result<(), String> {
        if enable_wal {
            self.conn
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(|e| format!("Failed enabling WAL journal mode: {e}"))?;
        }
        self.conn
            .pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("Failed setting SQLite synchronous pragma: {e}"))?;
        self.conn
            .pragma_update(None, "busy_timeout", 5000i64)
            .map_err(|e| format!("Failed setting SQLite busy_timeout: {e}"))?;
        self.conn
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| format!("Failed enabling SQLite foreign_keys: {e}"))?;

        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS repo_context_cache (
                    repo_key      TEXT PRIMARY KEY,
                    host          TEXT NOT NULL,
                    owner         TEXT NOT NULL,
                    repo          TEXT NOT NULL,
                    payload_json  TEXT NOT NULL,
                    etag          TEXT,
                    last_modified TEXT,
                    fetched_at_ms INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS pr_detail_cache (
                    repo_key      TEXT NOT NULL,
                    pr_number     INTEGER NOT NULL,
                    head_oid      TEXT NOT NULL,
                    payload_json  TEXT NOT NULL,
                    etag          TEXT,
                    last_modified TEXT,
                    fetched_at_ms INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL,
                    PRIMARY KEY (repo_key, pr_number)
                );

                CREATE TABLE IF NOT EXISTS pr_diff_cache (
                    repo_key         TEXT NOT NULL,
                    pr_number        INTEGER NOT NULL,
                    head_oid         TEXT NOT NULL,
                    patch            TEXT NOT NULL,
                    truncated        INTEGER NOT NULL,
                    total_bytes      INTEGER NOT NULL,
                    byte_size        INTEGER NOT NULL,
                    etag             TEXT,
                    last_modified    TEXT,
                    fetched_at_ms    INTEGER NOT NULL,
                    last_accessed_ms INTEGER NOT NULL,
                    PRIMARY KEY (repo_key, pr_number, head_oid)
                );

                CREATE INDEX IF NOT EXISTS idx_pr_diff_cache_lru
                    ON pr_diff_cache (last_accessed_ms ASC, fetched_at_ms ASC);

                CREATE INDEX IF NOT EXISTS idx_pr_diff_cache_lookup
                    ON pr_diff_cache (repo_key, pr_number, fetched_at_ms DESC);

                CREATE TABLE IF NOT EXISTS http_validators (
                    endpoint_key  TEXT PRIMARY KEY,
                    etag          TEXT,
                    last_modified TEXT,
                    updated_at_ms INTEGER NOT NULL
                );
                ",
            )
            .map_err(|e| format!("Failed creating GitHub sync cache schema: {e}"))?;
        Ok(())
    }

    /// Returns the active SQLite journal mode (for diagnostics and tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn journal_mode(&self) -> Result<String, String> {
        self.conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .map_err(|e| format!("Failed reading SQLite journal_mode: {e}"))
    }

    /// Reads the cached [`GitHubContext`] for `remote`, if present.
    pub fn get_repo_context(
        &self,
        remote: &GitHubRepoRef,
    ) -> Result<Option<CachedRepoContext>, String> {
        let key = repo_cache_key(remote);
        let row = self
            .conn
            .query_row(
                "SELECT payload_json, etag, last_modified, fetched_at_ms, updated_at_ms
                 FROM repo_context_cache
                 WHERE repo_key = ?1",
                params![key],
                |row| {
                    let payload_json: String = row.get(0)?;
                    let etag: Option<String> = row.get(1)?;
                    let last_modified: Option<String> = row.get(2)?;
                    let fetched_at_ms: i64 = row.get(3)?;
                    let updated_at_ms: i64 = row.get(4)?;
                    Ok((
                        payload_json,
                        etag,
                        last_modified,
                        u64::try_from(fetched_at_ms).unwrap_or(0),
                        u64::try_from(updated_at_ms).unwrap_or(0),
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("Failed reading cached repo context: {e}"))?;

        let Some((payload_json, etag, last_modified, fetched_at_ms, updated_at_ms)) = row else {
            return Ok(None);
        };
        let context: GitHubContext = serde_json::from_str(&payload_json)
            .map_err(|e| format!("Failed decoding cached repo context JSON: {e}"))?;
        Ok(Some(CachedRepoContext {
            context,
            etag,
            last_modified,
            fetched_at_ms,
            updated_at_ms,
        }))
    }

    /// Persists or updates the cached [`GitHubContext`] for `remote`.
    pub fn put_repo_context(
        &self,
        remote: &GitHubRepoRef,
        context: &GitHubContext,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        let key = repo_cache_key(remote);
        let payload_json = serde_json::to_string(context)
            .map_err(|e| format!("Failed encoding repo context JSON: {e}"))?;
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "INSERT INTO repo_context_cache
                    (repo_key, host, owner, repo, payload_json, etag, last_modified, fetched_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                 ON CONFLICT(repo_key) DO UPDATE SET
                    host = excluded.host,
                    owner = excluded.owner,
                    repo = excluded.repo,
                    payload_json = excluded.payload_json,
                    etag = COALESCE(excluded.etag, repo_context_cache.etag),
                    last_modified = COALESCE(excluded.last_modified, repo_context_cache.last_modified),
                    fetched_at_ms = excluded.fetched_at_ms,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    key,
                    remote.host,
                    remote.owner,
                    remote.name,
                    payload_json,
                    etag,
                    last_modified,
                    ts
                ],
            )
            .map_err(|e| format!("Failed writing cached repo context: {e}"))?;
        Ok(())
    }

    /// Refreshes `updated_at_ms` on an unchanged (HTTP 304) repository context.
    pub fn touch_repo_context(
        &self,
        remote: &GitHubRepoRef,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        let key = repo_cache_key(remote);
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "UPDATE repo_context_cache SET updated_at_ms = ?2 WHERE repo_key = ?1",
                params![key, ts],
            )
            .map_err(|e| format!("Failed touching cached repo context: {e}"))?;
        Ok(())
    }

    /// Reads the cached [`PullRequestDetail`] for `(remote, pr_number)`.
    pub fn get_pr_detail(
        &self,
        remote: &GitHubRepoRef,
        pr_number: u64,
    ) -> Result<Option<CachedPrDetail>, String> {
        let key = repo_cache_key(remote);
        let num = i64::try_from(pr_number).unwrap_or(i64::MAX);
        let row = self
            .conn
            .query_row(
                "SELECT head_oid, payload_json, etag, last_modified, fetched_at_ms, updated_at_ms
                 FROM pr_detail_cache
                 WHERE repo_key = ?1 AND pr_number = ?2",
                params![key, num],
                |row| {
                    let head_oid: String = row.get(0)?;
                    let payload_json: String = row.get(1)?;
                    let etag: Option<String> = row.get(2)?;
                    let last_modified: Option<String> = row.get(3)?;
                    let fetched_at_ms: i64 = row.get(4)?;
                    let updated_at_ms: i64 = row.get(5)?;
                    Ok((
                        head_oid,
                        payload_json,
                        etag,
                        last_modified,
                        u64::try_from(fetched_at_ms).unwrap_or(0),
                        u64::try_from(updated_at_ms).unwrap_or(0),
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("Failed reading cached PR detail: {e}"))?;

        let Some((head_oid, payload_json, etag, last_modified, fetched_at_ms, updated_at_ms)) = row
        else {
            return Ok(None);
        };
        let detail: PullRequestDetail = serde_json::from_str(&payload_json)
            .map_err(|e| format!("Failed decoding cached PR detail JSON: {e}"))?;
        Ok(Some(CachedPrDetail {
            detail,
            head_oid,
            etag,
            last_modified,
            fetched_at_ms,
            updated_at_ms,
        }))
    }

    /// Persists or updates the cached [`PullRequestDetail`].
    pub fn put_pr_detail(
        &self,
        remote: &GitHubRepoRef,
        detail: &PullRequestDetail,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        let key = repo_cache_key(remote);
        let num = i64::try_from(detail.number).unwrap_or(i64::MAX);
        let payload_json = serde_json::to_string(detail)
            .map_err(|e| format!("Failed encoding PR detail JSON: {e}"))?;
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "INSERT INTO pr_detail_cache
                    (repo_key, pr_number, head_oid, payload_json, etag, last_modified, fetched_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT(repo_key, pr_number) DO UPDATE SET
                    head_oid = excluded.head_oid,
                    payload_json = excluded.payload_json,
                    etag = COALESCE(excluded.etag, pr_detail_cache.etag),
                    last_modified = COALESCE(excluded.last_modified, pr_detail_cache.last_modified),
                    fetched_at_ms = excluded.fetched_at_ms,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    key,
                    num,
                    detail.head_oid,
                    payload_json,
                    etag,
                    last_modified,
                    ts
                ],
            )
            .map_err(|e| format!("Failed writing cached PR detail: {e}"))?;
        Ok(())
    }

    /// Refreshes `updated_at_ms` on an unchanged (HTTP 304) PR detail row.
    pub fn touch_pr_detail(
        &self,
        remote: &GitHubRepoRef,
        pr_number: u64,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        let key = repo_cache_key(remote);
        let num = i64::try_from(pr_number).unwrap_or(i64::MAX);
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "UPDATE pr_detail_cache SET updated_at_ms = ?3 WHERE repo_key = ?1 AND pr_number = ?2",
                params![key, num, ts],
            )
            .map_err(|e| format!("Failed touching cached PR detail: {e}"))?;
        Ok(())
    }

    /// Reads a cached [`PullRequestDiff`] for `(remote, pr_number)`, matching
    /// `head_oid` when supplied, or returning the most recently fetched diff
    /// for that PR when `head_oid` is `None`.
    pub fn get_pr_diff(
        &self,
        remote: &GitHubRepoRef,
        pr_number: u64,
        head_oid: Option<&str>,
        access_ts_ms: u64,
    ) -> Result<Option<CachedPrDiff>, String> {
        let key = repo_cache_key(remote);
        let num = i64::try_from(pr_number).unwrap_or(i64::MAX);

        let row = if let Some(oid) = head_oid.filter(|s| !s.is_empty()) {
            self.conn
                .query_row(
                    "SELECT head_oid, patch, truncated, total_bytes, etag, last_modified, fetched_at_ms, last_accessed_ms
                     FROM pr_diff_cache
                     WHERE repo_key = ?1 AND pr_number = ?2 AND head_oid = ?3",
                    params![key, num, oid],
                    Self::decode_diff_row,
                )
                .optional()
        } else {
            self.conn
                .query_row(
                    "SELECT head_oid, patch, truncated, total_bytes, etag, last_modified, fetched_at_ms, last_accessed_ms
                     FROM pr_diff_cache
                     WHERE repo_key = ?1 AND pr_number = ?2
                     ORDER BY fetched_at_ms DESC
                     LIMIT 1",
                    params![key, num],
                    Self::decode_diff_row,
                )
                .optional()
        }
        .map_err(|e| format!("Failed reading cached PR diff: {e}"))?;

        let Some((
            found_oid,
            patch,
            truncated,
            total_bytes,
            etag,
            last_modified,
            fetched_at_ms,
            _prev_accessed_ms,
        )) = row
        else {
            return Ok(None);
        };

        let ts = i64::try_from(access_ts_ms).unwrap_or(i64::MAX);
        let _ = self.conn.execute(
            "UPDATE pr_diff_cache
             SET last_accessed_ms = ?4
             WHERE repo_key = ?1 AND pr_number = ?2 AND head_oid = ?3",
            params![key, num, found_oid, ts],
        );

        Ok(Some(CachedPrDiff {
            diff: PullRequestDiff {
                number: pr_number,
                patch,
                truncated,
                total_bytes,
            },
            head_oid: found_oid,
            etag,
            last_modified,
            fetched_at_ms,
            last_accessed_ms: access_ts_ms,
        }))
    }

    #[allow(clippy::type_complexity)]
    fn decode_diff_row(
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<(
        String,
        String,
        bool,
        usize,
        Option<String>,
        Option<String>,
        u64,
        u64,
    )> {
        let head_oid: String = row.get(0)?;
        let patch: String = row.get(1)?;
        let truncated: i64 = row.get(2)?;
        let total_bytes: i64 = row.get(3)?;
        let etag: Option<String> = row.get(4)?;
        let last_modified: Option<String> = row.get(5)?;
        let fetched_at_ms: i64 = row.get(6)?;
        let last_accessed_ms: i64 = row.get(7)?;
        Ok((
            head_oid,
            patch,
            truncated != 0,
            usize::try_from(total_bytes).unwrap_or(0),
            etag,
            last_modified,
            u64::try_from(fetched_at_ms).unwrap_or(0),
            u64::try_from(last_accessed_ms).unwrap_or(0),
        ))
    }

    /// Persists a `head_oid`-keyed [`PullRequestDiff`] and enforces storage
    /// pruning against `DEFAULT_MAX_AGE_MS` and `DEFAULT_MAX_DIFF_TOTAL_BYTES`.
    pub fn put_pr_diff(
        &self,
        remote: &GitHubRepoRef,
        head_oid: &str,
        diff: &PullRequestDiff,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        let key = repo_cache_key(remote);
        let num = i64::try_from(diff.number).unwrap_or(i64::MAX);
        let oid = if head_oid.trim().is_empty() {
            "latest"
        } else {
            head_oid.trim()
        };
        let byte_size = i64::try_from(diff.patch.len()).unwrap_or(i64::MAX);
        let total_bytes = i64::try_from(diff.total_bytes).unwrap_or(i64::MAX);
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "INSERT INTO pr_diff_cache
                    (repo_key, pr_number, head_oid, patch, truncated, total_bytes, byte_size, etag, last_modified, fetched_at_ms, last_accessed_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
                 ON CONFLICT(repo_key, pr_number, head_oid) DO UPDATE SET
                    patch = excluded.patch,
                    truncated = excluded.truncated,
                    total_bytes = excluded.total_bytes,
                    byte_size = excluded.byte_size,
                    etag = COALESCE(excluded.etag, pr_diff_cache.etag),
                    last_modified = COALESCE(excluded.last_modified, pr_diff_cache.last_modified),
                    fetched_at_ms = excluded.fetched_at_ms,
                    last_accessed_ms = excluded.last_accessed_ms",
                params![
                    key,
                    num,
                    oid,
                    diff.patch,
                    i64::from(diff.truncated),
                    total_bytes,
                    byte_size,
                    etag,
                    last_modified,
                    ts
                ],
            )
            .map_err(|e| format!("Failed writing cached PR diff: {e}"))?;
        let _ = self.prune(
            timestamp_ms,
            DEFAULT_MAX_AGE_MS,
            DEFAULT_MAX_DIFF_TOTAL_BYTES,
        );
        Ok(())
    }

    /// Reads the stored HTTP conditional validator for `endpoint_key`.
    pub fn get_validator(&self, endpoint_key: &str) -> Result<Option<HttpValidator>, String> {
        self.conn
            .query_row(
                "SELECT etag, last_modified, updated_at_ms
                 FROM http_validators
                 WHERE endpoint_key = ?1",
                params![endpoint_key],
                |row| {
                    let etag: Option<String> = row.get(0)?;
                    let last_modified: Option<String> = row.get(1)?;
                    let updated_at_ms: i64 = row.get(2)?;
                    Ok(HttpValidator {
                        etag,
                        last_modified,
                        updated_at_ms: u64::try_from(updated_at_ms).unwrap_or(0),
                    })
                },
            )
            .optional()
            .map_err(|e| format!("Failed reading HTTP validator: {e}"))
    }

    /// Persists or updates an HTTP conditional validator (`ETag` / `Last-Modified`).
    pub fn put_validator(
        &self,
        endpoint_key: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        timestamp_ms: u64,
    ) -> Result<(), String> {
        if etag.is_none() && last_modified.is_none() {
            return Ok(());
        }
        let ts = i64::try_from(timestamp_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "INSERT INTO http_validators (endpoint_key, etag, last_modified, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(endpoint_key) DO UPDATE SET
                    etag = COALESCE(excluded.etag, http_validators.etag),
                    last_modified = COALESCE(excluded.last_modified, http_validators.last_modified),
                    updated_at_ms = excluded.updated_at_ms",
                params![endpoint_key, etag, last_modified, ts],
            )
            .map_err(|e| format!("Failed writing HTTP validator: {e}"))?;
        Ok(())
    }

    /// Returns total stored diff bytes across `pr_diff_cache`.
    pub fn total_diff_bytes(&self) -> Result<u64, String> {
        let total: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(byte_size), 0) FROM pr_diff_cache",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("Failed summing cached diff bytes: {e}"))?;
        Ok(u64::try_from(total).unwrap_or(0))
    }

    /// Enforces age-based expiration across all cache tables and LRU byte-size
    /// eviction on `pr_diff_cache` so diffs do not grow without bound on disk.
    pub fn prune(
        &self,
        current_ms: u64,
        max_age_ms: u64,
        max_diff_bytes: u64,
    ) -> Result<PruneStats, String> {
        let cutoff = i64::try_from(current_ms.saturating_sub(max_age_ms)).unwrap_or(0);

        let expired_contexts = self
            .conn
            .execute(
                "DELETE FROM repo_context_cache WHERE updated_at_ms < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("Failed pruning repo_context_cache: {e}"))?;

        let expired_pr_details = self
            .conn
            .execute(
                "DELETE FROM pr_detail_cache WHERE updated_at_ms < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("Failed pruning pr_detail_cache: {e}"))?;

        let expired_pr_diffs = self
            .conn
            .execute(
                "DELETE FROM pr_diff_cache WHERE last_accessed_ms < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("Failed pruning pr_diff_cache by age: {e}"))?;

        let expired_validators = self
            .conn
            .execute(
                "DELETE FROM http_validators WHERE updated_at_ms < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("Failed pruning http_validators: {e}"))?;

        let mut remaining_diff_bytes = self.total_diff_bytes()?;
        let mut evicted_diffs_for_size = 0usize;

        if remaining_diff_bytes > max_diff_bytes {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT repo_key, pr_number, head_oid, byte_size
                     FROM pr_diff_cache
                     ORDER BY last_accessed_ms ASC, fetched_at_ms ASC",
                )
                .map_err(|e| format!("Failed querying pr_diff_cache for LRU pruning: {e}"))?;

            let rows: Vec<(String, i64, String, u64)> = stmt
                .query_map([], |row| {
                    let repo_key: String = row.get(0)?;
                    let pr_number: i64 = row.get(1)?;
                    let head_oid: String = row.get(2)?;
                    let byte_size: i64 = row.get(3)?;
                    Ok((
                        repo_key,
                        pr_number,
                        head_oid,
                        u64::try_from(byte_size).unwrap_or(0),
                    ))
                })
                .map_err(|e| format!("Failed iterating pr_diff_cache for LRU pruning: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed reading pr_diff_cache row: {e}"))?;

            for (repo_key, pr_number, head_oid, byte_size) in rows {
                if remaining_diff_bytes <= max_diff_bytes {
                    break;
                }
                let deleted = self
                    .conn
                    .execute(
                        "DELETE FROM pr_diff_cache
                         WHERE repo_key = ?1 AND pr_number = ?2 AND head_oid = ?3",
                        params![repo_key, pr_number, head_oid],
                    )
                    .map_err(|e| format!("Failed deleting evicted PR diff: {e}"))?;
                if deleted > 0 {
                    evicted_diffs_for_size += deleted;
                    remaining_diff_bytes = remaining_diff_bytes.saturating_sub(byte_size);
                }
            }
        }

        Ok(PruneStats {
            expired_contexts,
            expired_pr_details,
            expired_pr_diffs,
            expired_validators,
            evicted_diffs_for_size,
            remaining_diff_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::PullRequestInfo;

    fn sample_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "octocat".to_string(),
            name: "hello-world".to_string(),
        }
    }

    fn sample_context(remote: &GitHubRepoRef) -> GitHubContext {
        GitHubContext {
            available: true,
            cli_present: true,
            host: remote.host.clone(),
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            html_url: remote.html_url(),
            pull_requests: vec![PullRequestInfo {
                number: 42,
                title: "Add persistent SQLite cache".to_string(),
                state: "OPEN".to_string(),
                head_ref: "feat/cache".to_string(),
                base_ref: "main".to_string(),
                url: "https://github.com/octocat/hello-world/pull/42".to_string(),
                is_draft: false,
                ci_status: "success".to_string(),
                created_at: "2026-12-01T00:00:00Z".to_string(),
                updated_at: "2026-12-02T00:00:00Z".to_string(),
                review_decision: "APPROVED".to_string(),
                first_review_at: "2026-12-01T01:00:00Z".to_string(),
                is_cross_repository: false,
                head_owner: "octocat".to_string(),
            }],
            prs_truncated: false,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: None,
            warnings: Vec::new(),
            stale: None,
            cached_at_ms: None,
            rate_limit_retry_after_ms: None,
        }
    }

    fn sample_detail(number: u64, head_oid: &str) -> PullRequestDetail {
        PullRequestDetail {
            number,
            title: format!("PR #{number}"),
            state: "OPEN".to_string(),
            url: format!("https://github.com/octocat/hello-world/pull/{number}"),
            is_draft: false,
            author: "octocat".to_string(),
            head_ref: "feat/cache".to_string(),
            base_ref: "main".to_string(),
            head_oid: head_oid.to_string(),
            body: "Detailed body".to_string(),
            body_truncated: false,
            additions: 12,
            deletions: 3,
            changed_files: 2,
            mergeable: "MERGEABLE".to_string(),
            merge_state: "CLEAN".to_string(),
            review_decision: "APPROVED".to_string(),
            ci_status: "success".to_string(),
        }
    }

    #[test]
    fn wal_schema_persists_context_detail_and_head_oid_diffs_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("github-sync-cache.sqlite");
        let remote = sample_remote();
        let ctx = sample_context(&remote);
        let detail = sample_detail(42, "abc1234567890");
        let diff = PullRequestDiff {
            number: 42,
            patch: "diff --git a/a.rs b/a.rs\n+hello\n".to_string(),
            truncated: false,
            total_bytes: 32,
        };

        {
            let cache = GitHubSyncCache::open_at(&db_path).expect("open cache");
            assert_eq!(cache.journal_mode().unwrap().to_ascii_lowercase(), "wal");
            cache
                .put_repo_context(&remote, &ctx, Some("W/\"etag-ctx\""), None, 1_000)
                .unwrap();
            cache
                .put_pr_detail(&remote, &detail, Some("\"etag-pr\""), None, 1_000)
                .unwrap();
            cache
                .put_pr_diff(
                    &remote,
                    &detail.head_oid,
                    &diff,
                    Some("\"etag-diff\""),
                    None,
                    1_000,
                )
                .unwrap();
            cache
                .put_validator(
                    "github.com/octocat/hello-world:prs",
                    Some("\"etag-prs\""),
                    Some("Wed, 01 Dec 2026 00:00:00 GMT"),
                    1_000,
                )
                .unwrap();
        }

        // Simulate cold restart by reopening the SQLite file.
        let reopened = GitHubSyncCache::open_at(&db_path).expect("reopen cache");
        let cached_ctx = reopened
            .get_repo_context(&remote)
            .unwrap()
            .expect("cached context");
        assert_eq!(cached_ctx.context.pull_requests.len(), 1);
        assert_eq!(cached_ctx.context.pull_requests[0].number, 42);
        assert_eq!(cached_ctx.etag.as_deref(), Some("W/\"etag-ctx\""));

        let cached_detail = reopened
            .get_pr_detail(&remote, 42)
            .unwrap()
            .expect("cached detail");
        assert_eq!(cached_detail.detail, detail);
        assert_eq!(cached_detail.etag.as_deref(), Some("\"etag-pr\""));

        let cached_diff = reopened
            .get_pr_diff(&remote, 42, Some("abc1234567890"), 2_000)
            .unwrap()
            .expect("cached diff");
        assert_eq!(cached_diff.diff, diff);
        assert_eq!(cached_diff.head_oid, "abc1234567890");
        assert_eq!(cached_diff.last_accessed_ms, 2_000);

        // Requesting a different head_oid misses the old diff.
        assert!(reopened
            .get_pr_diff(&remote, 42, Some("different-oid"), 2_000)
            .unwrap()
            .is_none());

        let validator = reopened
            .get_validator("github.com/octocat/hello-world:prs")
            .unwrap()
            .expect("validator");
        assert_eq!(validator.etag.as_deref(), Some("\"etag-prs\""));
        assert_eq!(
            validator.last_modified.as_deref(),
            Some("Wed, 01 Dec 2026 00:00:00 GMT")
        );
    }

    #[test]
    fn prune_enforces_age_and_total_diff_byte_size_lru() {
        let cache = GitHubSyncCache::open_in_memory().expect("in-memory cache");
        let remote = sample_remote();
        let ctx = sample_context(&remote);

        // Insert stale context + validator at t=100.
        cache
            .put_repo_context(&remote, &ctx, Some("\"old\""), None, 100)
            .unwrap();
        cache
            .put_validator("old:ep", Some("\"v\""), None, 100)
            .unwrap();

        // Insert three diffs at t=900, t=950, t=980 (each 100 bytes).
        for (pr_num, oid, ts) in [(1, "oid1", 900), (2, "oid2", 950), (3, "oid3", 980)] {
            let patch = "x".repeat(100);
            let diff = PullRequestDiff {
                number: pr_num,
                patch,
                truncated: false,
                total_bytes: 100,
            };
            cache
                .put_pr_diff(&remote, oid, &diff, None, None, ts)
                .unwrap();
        }

        // Touch PR #1 at t=990 so PR #2 becomes the oldest by LRU access time.
        let _ = cache.get_pr_diff(&remote, 1, Some("oid1"), 990).unwrap();

        // Prune with max_age = 500 (cutoff = 500 at now=1000) and max_diff_bytes = 200.
        let stats = cache.prune(1_000, 500, 200).unwrap();
        assert_eq!(stats.expired_contexts, 1);
        assert_eq!(stats.expired_validators, 1);
        assert_eq!(stats.evicted_diffs_for_size, 1);
        assert_eq!(stats.remaining_diff_bytes, 200);

        // PR #2 was evicted (oldest last_accessed_ms=950), while PR #1 and #3 remain.
        assert!(cache
            .get_pr_diff(&remote, 2, Some("oid2"), 1_001)
            .unwrap()
            .is_none());
        assert!(cache
            .get_pr_diff(&remote, 1, Some("oid1"), 1_001)
            .unwrap()
            .is_some());
        assert!(cache
            .get_pr_diff(&remote, 3, Some("oid3"), 1_001)
            .unwrap()
            .is_some());
    }
}
