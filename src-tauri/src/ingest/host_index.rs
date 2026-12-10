//! Host-level transcript index shared across `wayloded` and the desktop app.
//!
//! Stores global transcript file metadata, `byte_offset`, `fingerprint`,
//! serialized non-secret Codex parser state (`thread`, `cwd`, `version`,
//! `lost`), observed repository/directory root mappings, and per-repository
//! delivery watermarks in a profile-scoped SQLite database under
//! [`crate::tool_config::default_config_dir()`].
//!
//! # Privacy and durability guardrails
//!
//! * Only file paths, offsets, lengths, mtimes, fingerprints, normalized
//!   directory roots, delivery watermarks, and non-secret parser metadata are
//!   stored — never raw prompts, commands, or tool outputs.
//! * Opened in SQLite WAL mode with a bounded `busy_timeout` and `IMMEDIATE`
//!   write transactions so concurrent daemon and desktop processes never
//!   deadlock or corrupt state.
//! * Deleting or recreating the database triggers a safe, idempotent rebuild
//!   from global transcripts; per-repository `.devcouncil/ledger.sqlite`
//!   remains the sole authoritative store for events and refuses duplicate
//!   rows via row identity checks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::transcript;
use crate::ledger;

const INDEX_FILE_NAME: &str = "transcript_index.sqlite";
const SCHEMA_VERSION: &str = "1";
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_RETRY_ATTEMPTS: usize = 5;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS host_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS transcript_files (
    file_key          TEXT PRIMARY KEY,
    source_actor      TEXT NOT NULL,
    file_path         TEXT NOT NULL,
    canonical_key     TEXT NOT NULL,
    byte_offset       INTEGER NOT NULL,
    file_len          INTEGER NOT NULL,
    modified_ms       INTEGER,
    fingerprint       TEXT,
    parser_state_json TEXT,
    updated_ms        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS transcript_file_roots (
    file_key  TEXT NOT NULL,
    root_path TEXT NOT NULL,
    PRIMARY KEY (file_key, root_path),
    FOREIGN KEY (file_key) REFERENCES transcript_files(file_key) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_tfr_root ON transcript_file_roots(root_path);

CREATE TABLE IF NOT EXISTS repo_delivery_watermarks (
    repo_key              TEXT NOT NULL,
    worktree_key          TEXT NOT NULL,
    file_key              TEXT NOT NULL,
    delivered_offset      INTEGER NOT NULL,
    delivered_fingerprint TEXT,
    PRIMARY KEY (repo_key, worktree_key, file_key),
    FOREIGN KEY (file_key) REFERENCES transcript_files(file_key) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_rdw_repo ON repo_delivery_watermarks(repo_key);
CREATE INDEX IF NOT EXISTS idx_rdw_repo_wt ON repo_delivery_watermarks(repo_key, worktree_key);
";

/// Test-only override for the host transcript index SQLite path so tests can
/// isolate index state and test deletion/rebuild without touching the user's
/// real profile directory.
#[cfg(test)]
pub(crate) mod test_index_path {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(crate) struct Guard(Option<PathBuf>);

    pub(crate) fn set(path: PathBuf) -> Guard {
        let prev = PATH.with(|slot| slot.borrow_mut().replace(path));
        Guard(prev)
    }

    pub(crate) fn get() -> Option<PathBuf> {
        PATH.with(|slot| slot.borrow().clone())
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            PATH.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
}

/// Profile-scoped path of the host transcript index database.
pub(crate) fn default_db_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = test_index_path::get() {
        return Some(path);
    }
    crate::tool_config::default_config_dir().map(|dir| dir.join(INDEX_FILE_NAME))
}

/// Metadata stored for one transcript file in the host index.
#[derive(Debug, Clone)]
pub(super) struct IndexedFile {
    pub file_key: String,
    pub source_actor: String,
    pub file_path: PathBuf,
    pub canonical_key: String,
    pub byte_offset: u64,
    pub file_len: u64,
    pub modified_ms: Option<u64>,
    pub fingerprint: Option<String>,
    pub parser_state_json: Option<String>,
}

/// An atomic update for one transcript file discovered/parsed during a host scan.
#[derive(Debug, Clone)]
pub(super) struct FileIndexUpdate {
    pub file_key: String,
    pub source_actor: String,
    pub file_path: String,
    pub canonical_key: String,
    pub byte_offset: u64,
    pub file_len: u64,
    pub modified_ms: Option<u64>,
    pub fingerprint: Option<String>,
    pub parser_state_json: Option<String>,
    pub observed_roots: Vec<String>,
    pub rotated: bool,
}

/// Per-repository delivery watermark for one transcript file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeliveryWatermark {
    pub delivered_offset: u64,
    pub delivered_fingerprint: Option<String>,
}

/// Handle to the profile-scoped host transcript index SQLite database.
pub(super) struct HostIndex {
    conn: Connection,
    path: PathBuf,
}

impl HostIndex {
    /// Opens (creating if absent) the default profile-scoped host index.
    /// Returns `Ok(None)` if the profile config directory is unavailable.
    pub(super) fn open_default() -> Result<Option<Self>, String> {
        let Some(path) = default_db_path() else {
            return Ok(None);
        };
        Self::open_at(path).map(Some)
    }

    /// Opens (creating if absent) the host index at `path`.
    pub(super) fn open_at(path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "could not create host transcript index directory {}: {e}",
                    parent.display()
                )
            })?;
        }
        let mut conn = Connection::open(&path).map_err(|e| {
            format!(
                "could not open host transcript index {}: {e}",
                path.display()
            )
        })?;
        configure_connection(&conn)?;
        init_schema(&mut conn)?;
        Ok(Self { conn, path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Loads all indexed transcript files keyed by `file_key`.
    pub(super) fn load_files(&self) -> Result<HashMap<String, IndexedFile>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT file_key, source_actor, file_path, canonical_key,
                        byte_offset, file_len, modified_ms, fingerprint, parser_state_json
                 FROM transcript_files",
            )
            .map_err(|e| format!("host index query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(IndexedFile {
                    file_key: row.get(0)?,
                    source_actor: row.get(1)?,
                    file_path: PathBuf::from(row.get::<_, String>(2)?),
                    canonical_key: row.get(3)?,
                    byte_offset: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                    file_len: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
                    modified_ms: row
                        .get::<_, Option<i64>>(6)?
                        .and_then(|v| u64::try_from(v).ok()),
                    fingerprint: row.get(7)?,
                    parser_state_json: row.get(8)?,
                })
            })
            .map_err(|e| format!("host index query failed: {e}"))?;
        let mut out = HashMap::new();
        for row in rows {
            let item = row.map_err(|e| format!("host index row decode failed: {e}"))?;
            out.insert(item.file_key.clone(), item);
        }
        Ok(out)
    }

    /// Reads an optional source root marker from `host_meta`.
    pub(super) fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT value FROM host_meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| format!("host index meta read failed: {e}"))
    }

    /// Atomically persists file index updates, observed root mappings, and
    /// optional-source markers in a single `BEGIN IMMEDIATE` transaction.
    pub(super) fn commit_scan_updates(
        &mut self,
        updates: &[FileIndexUpdate],
        meta_updates: &[(String, String)],
        now_ms: u64,
    ) -> Result<(), String> {
        if updates.is_empty() && meta_updates.is_empty() {
            return Ok(());
        }
        with_write_retry(&mut self.conn, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
            for update in updates {
                let byte_offset = i64::try_from(update.byte_offset).unwrap_or(i64::MAX);
                let file_len = i64::try_from(update.file_len).unwrap_or(i64::MAX);
                let modified_ms = update
                    .modified_ms
                    .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
                if update.rotated {
                    tx.execute(
                        "DELETE FROM transcript_file_roots WHERE file_key = ?1",
                        params![update.file_key],
                    )?;
                    tx.execute(
                        "DELETE FROM repo_delivery_watermarks WHERE file_key = ?1",
                        params![update.file_key],
                    )?;
                }
                tx.execute(
                    "INSERT INTO transcript_files (
                        file_key, source_actor, file_path, canonical_key,
                        byte_offset, file_len, modified_ms, fingerprint,
                        parser_state_json, updated_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(file_key) DO UPDATE SET
                        source_actor = excluded.source_actor,
                        file_path = excluded.file_path,
                        canonical_key = excluded.canonical_key,
                        byte_offset = excluded.byte_offset,
                        file_len = excluded.file_len,
                        modified_ms = excluded.modified_ms,
                        fingerprint = excluded.fingerprint,
                        parser_state_json = excluded.parser_state_json,
                        updated_ms = excluded.updated_ms",
                    params![
                        update.file_key,
                        update.source_actor,
                        update.file_path,
                        update.canonical_key,
                        byte_offset,
                        file_len,
                        modified_ms,
                        update.fingerprint,
                        update.parser_state_json,
                        now_i64,
                    ],
                )?;
                for root in &update.observed_roots {
                    tx.execute(
                        "INSERT OR IGNORE INTO transcript_file_roots (file_key, root_path)
                         VALUES (?1, ?2)",
                        params![update.file_key, root],
                    )?;
                }
            }
            for (key, value) in meta_updates {
                tx.execute(
                    "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )?;
            }
            tx.execute(
                "INSERT INTO host_meta (key, value) VALUES ('last_scan_ms', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![now_ms.to_string()],
            )?;
            tx.commit()
        })
    }

    /// Removes entries for transcript files that no longer exist on disk.
    /// Cascades to `transcript_file_roots` and `repo_delivery_watermarks`.
    pub(super) fn prune_vanished(&mut self, listed: &HashSet<String>) -> Result<usize, String> {
        let existing: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT file_key FROM transcript_files")
                .map_err(|e| format!("host index prune query failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("host index prune query failed: {e}"))?;
            let mut keys = Vec::new();
            for row in rows {
                let key = row.map_err(|e| format!("host index prune decode failed: {e}"))?;
                if !listed.contains(&key) {
                    keys.push(key);
                }
            }
            keys
        };
        if existing.is_empty() {
            return Ok(0);
        }
        with_write_retry(&mut self.conn, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for key in &existing {
                tx.execute(
                    "DELETE FROM transcript_files WHERE file_key = ?1",
                    params![key],
                )?;
            }
            tx.commit()
        })?;
        Ok(existing.len())
    }

    /// Returns all indexed transcript files whose observed directory roots
    /// intersect with `roots` (using the same canonical/normalized containment
    /// rules as [`transcript::RootSet`]).
    pub(super) fn matching_files_for_roots(
        &self,
        roots: &[&str],
    ) -> Result<Vec<IndexedFile>, String> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let root_set = transcript::RootSet::new(roots);
        let mut matched_keys: HashSet<String> = HashSet::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT file_key, root_path FROM transcript_file_roots")
                .map_err(|e| format!("host index root query failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| format!("host index root query failed: {e}"))?;
            for row in rows {
                let (file_key, observed_root) =
                    row.map_err(|e| format!("host index root decode failed: {e}"))?;
                if matched_keys.contains(&file_key) {
                    continue;
                }
                if transcript::deepest_root(&observed_root, &root_set).is_some() {
                    matched_keys.insert(file_key);
                }
            }
        }
        if matched_keys.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.load_files()?;
        let mut matched: Vec<IndexedFile> = matched_keys
            .into_iter()
            .filter_map(|key| all.get(&key).cloned())
            .collect();
        matched.sort_by(|a, b| a.file_key.cmp(&b.file_key));
        Ok(matched)
    }

    /// Loads effective delivery watermarks across `worktrees` for `repo_root`.
    ///
    /// A file has an effective watermark only when *every* worktree in
    /// `worktrees` has a recorded watermark for it; in that case the effective
    /// watermark is the minimum `delivered_offset` among them (and carries a
    /// fingerprint only if all worktrees agree on the same fingerprint). If any
    /// worktree (e.g. a newly added worktree) has no watermark yet, the file is
    /// omitted so it is delivered from offset 0 for that worktree.
    pub(super) fn delivery_watermarks(
        &self,
        repo_root: &str,
        worktrees: &[&str],
    ) -> Result<HashMap<String, DeliveryWatermark>, String> {
        if worktrees.is_empty() {
            return Ok(HashMap::new());
        }
        let repo_key = ledger::transcript_key(Path::new(repo_root));
        let wt_keys: Vec<String> = worktrees
            .iter()
            .map(|wt| ledger::transcript_key(Path::new(wt)))
            .collect();
        let wanted: HashSet<&str> = wt_keys.iter().map(String::as_str).collect();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT worktree_key, file_key, delivered_offset, delivered_fingerprint
                 FROM repo_delivery_watermarks
                 WHERE repo_key = ?1",
            )
            .map_err(|e| format!("host index watermark query failed: {e}"))?;
        let rows = stmt
            .query_map(params![repo_key], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    DeliveryWatermark {
                        delivered_offset: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                        delivered_fingerprint: row.get(3)?,
                    },
                ))
            })
            .map_err(|e| format!("host index watermark query failed: {e}"))?;
        let mut by_file: HashMap<String, Vec<DeliveryWatermark>> = HashMap::new();
        for row in rows {
            let (wt_key, file_key, wm) =
                row.map_err(|e| format!("host index watermark decode failed: {e}"))?;
            if wanted.contains(wt_key.as_str()) {
                by_file.entry(file_key).or_default().push(wm);
            }
        }
        let needed = wanted.len();
        let mut out = HashMap::new();
        for (file_key, entries) in by_file {
            if entries.len() < needed {
                continue;
            }
            let min_offset = entries
                .iter()
                .map(|e| e.delivered_offset)
                .min()
                .unwrap_or(0);
            let first_fp = entries[0].delivered_fingerprint.clone();
            let same_fp = entries.iter().all(|e| e.delivered_fingerprint == first_fp);
            out.insert(
                file_key,
                DeliveryWatermark {
                    delivered_offset: min_offset,
                    delivered_fingerprint: if same_fp { first_fp } else { None },
                },
            );
        }
        Ok(out)
    }

    /// Advances delivery watermarks for `repo_root` and all `worktrees` after
    /// target ledger commits succeed.
    pub(super) fn advance_delivery_watermarks(
        &mut self,
        repo_root: &str,
        worktrees: &[&str],
        updates: &[(String, u64, Option<String>)],
    ) -> Result<(), String> {
        if updates.is_empty() || worktrees.is_empty() {
            return Ok(());
        }
        let repo_key = ledger::transcript_key(Path::new(repo_root));
        let wt_keys: Vec<String> = worktrees
            .iter()
            .map(|wt| ledger::transcript_key(Path::new(wt)))
            .collect();
        with_write_retry(&mut self.conn, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (file_key, offset, fingerprint) in updates {
                // Only write if the file still exists in transcript_files (guards
                // against a concurrent prune of a vanished file).
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM transcript_files WHERE file_key = ?1",
                        params![file_key],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if !exists {
                    continue;
                }
                let offset_i64 = i64::try_from(*offset).unwrap_or(i64::MAX);
                for wt_key in &wt_keys {
                    tx.execute(
                        "INSERT INTO repo_delivery_watermarks (
                            repo_key, worktree_key, file_key, delivered_offset, delivered_fingerprint
                         ) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(repo_key, worktree_key, file_key) DO UPDATE SET
                            delivered_offset = excluded.delivered_offset,
                            delivered_fingerprint = excluded.delivered_fingerprint",
                        params![repo_key, wt_key, file_key, offset_i64, fingerprint],
                    )?;
                }
            }
            tx.commit()
        })
    }

    /// Re-anchors delivery watermarks when a repository is moved or renamed
    /// (honoring [`crate::ledger::settle_identity`]).
    pub(super) fn reanchor_repo(
        &mut self,
        old_roots: &[String],
        new_repo_root: &str,
    ) -> Result<usize, String> {
        if old_roots.is_empty() {
            return Ok(0);
        }
        let new_key = ledger::transcript_key(Path::new(new_repo_root));
        let old_keys: Vec<String> = old_roots
            .iter()
            .map(|r| ledger::transcript_key(Path::new(r)))
            .filter(|k| k != &new_key)
            .collect();
        if old_keys.is_empty() {
            return Ok(0);
        }
        let mut moved = 0usize;
        with_write_retry(&mut self.conn, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for old_key in &old_keys {
                let rows: Vec<(String, String, i64, Option<String>)> = {
                    let mut stmt = tx.prepare(
                        "SELECT worktree_key, file_key, delivered_offset, delivered_fingerprint
                         FROM repo_delivery_watermarks
                         WHERE repo_key = ?1",
                    )?;
                    let mapped = stmt.query_map(params![old_key], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    })?;
                    let mut collected = Vec::new();
                    for r in mapped {
                        collected.push(r?);
                    }
                    collected
                };
                let old_prefix = format!("{old_key}/");
                for (wt_key, file_key, offset, fp) in rows {
                    let new_wt_key = if wt_key == *old_key {
                        new_key.clone()
                    } else if let Some(rest) = wt_key.strip_prefix(&old_prefix) {
                        format!("{new_key}/{rest}")
                    } else {
                        wt_key
                    };
                    tx.execute(
                        "INSERT INTO repo_delivery_watermarks (
                            repo_key, worktree_key, file_key, delivered_offset, delivered_fingerprint
                         ) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(repo_key, worktree_key, file_key) DO UPDATE SET
                            delivered_offset = MAX(repo_delivery_watermarks.delivered_offset, excluded.delivered_offset),
                            delivered_fingerprint = CASE
                                WHEN excluded.delivered_offset >= repo_delivery_watermarks.delivered_offset
                                THEN excluded.delivered_fingerprint
                                ELSE repo_delivery_watermarks.delivered_fingerprint
                            END",
                        params![new_key, new_wt_key, file_key, offset, fp],
                    )?;
                    moved += 1;
                }
                tx.execute(
                    "DELETE FROM repo_delivery_watermarks WHERE repo_key = ?1",
                    params![old_key],
                )?;
            }
            tx.commit()
        })?;
        Ok(moved)
    }

    /// Returns the number of indexed transcript files (for diagnostics/tests).
    #[cfg(test)]
    pub(super) fn file_count(&self) -> Result<i64, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM transcript_files", [], |r| r.get(0))
            .map_err(|e| format!("host index count failed: {e}"))
    }
}

fn configure_connection(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("host index busy_timeout failed: {e}"))?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| format!("host index journal_mode=WAL failed: {e}"))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("host index synchronous=NORMAL failed: {e}"))?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| format!("host index foreign_keys=ON failed: {e}"))?;
    Ok(())
}

fn init_schema(conn: &mut Connection) -> Result<(), String> {
    let mut attempt = 0usize;
    loop {
        match conn.execute_batch(SCHEMA_SQL) {
            Ok(()) => break,
            Err(e) if is_busy_error(&e) && attempt < WRITE_RETRY_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt as u64));
            }
            Err(e) => return Err(format!("host index schema init failed: {e}")),
        }
    }
    with_write_retry(conn, |conn| {
        conn.execute(
            "INSERT OR IGNORE INTO host_meta (key, value) VALUES ('schema_version', ?1)",
            params![SCHEMA_VERSION],
        )?;
        Ok(())
    })
}

fn is_busy_error(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

fn with_write_retry<F>(conn: &mut Connection, mut f: F) -> Result<(), String>
where
    F: FnMut(&mut Connection) -> rusqlite::Result<()>,
{
    let mut attempt = 0usize;
    loop {
        match f(conn) {
            Ok(()) => return Ok(()),
            Err(e) if is_busy_error(&e) && attempt < WRITE_RETRY_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt as u64));
            }
            Err(e) => return Err(format!("host index write failed: {e}")),
        }
    }
}

/// Extracts normalized directory roots observed in a parsed [`transcript::ToolCall`]
/// for host-level file-to-repository indexing. Never stores commands or prose.
pub(super) fn collect_observed_roots(call: &transcript::ToolCall, out: &mut HashSet<String>) {
    record_observed_dir(&call.cwd, out);
    if let Some(file_path) = &call.file_path {
        if let Some(parent) = Path::new(file_path).parent() {
            if let Some(parent_str) = parent.to_str() {
                record_observed_dir(parent_str, out);
            }
        }
    }
}

/// Records a normalized directory path (and its canonical path if it exists on
/// disk and differs) into `out`.
pub(super) fn record_observed_dir(dir: &str, out: &mut HashSet<String>) {
    let trimmed = dir.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return;
    }
    if out.insert(trimmed.to_string()) {
        if let Ok(canon) = std::fs::canonicalize(trimmed) {
            if let Some(canon_str) = canon.to_str() {
                out.insert(canon_str.to_string());
            }
        }
    }
}
