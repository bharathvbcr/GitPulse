// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified portable SQLite store for per-repository campaign DAG supervisors and
//! post-land restack rollback records (`<state_dir>/repo-records.v1.sqlite`).
//!
//! Records are keyed by `(repo_id, record_id)` where `repo_id` is the repository's
//! portable identity anchored at `<common_git_dir>/waylode-repo-id`
//! (`crate::portable_repo_id`). Because the key does not depend on the repository's
//! host path, moving a checkout on disk or rebuilding a portable environment on
//! another host preserves all campaign and restack records without directory
//! re-keying.
//!
//! The database lives inside `<state_dir>` (outside the repository working tree
//! and `.git/`) so contained agents cannot read or tamper with it.
//!
//! On first open for a repository, any legacy loose JSON files under
//! `<state_dir>/campaigns/<sha256(common_git_dir)>` and
//! `<state_dir>/restacks/<sha256(common_git_dir)>` are imported idempotently into
//! the database without deleting the original files.

use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use crate::path_layout::{repo_records_dir, CAMPAIGN_RECORDS, RESTACK_RECORDS};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Filename of the unified campaign & restack SQLite database under `<state_dir>`.
pub const REPO_RECORDS_DB_FILE: &str = "repo-records.v1.sqlite";
/// SQLite WAL companion filename for [`REPO_RECORDS_DB_FILE`].
pub const REPO_RECORDS_DB_WAL_FILE: &str = "repo-records.v1.sqlite-wal";
/// SQLite SHM companion filename for [`REPO_RECORDS_DB_FILE`].
pub const REPO_RECORDS_DB_SHM_FILE: &str = "repo-records.v1.sqlite-shm";
/// Current SQLite `PRAGMA user_version` for [`REPO_RECORDS_DB_FILE`].
pub const REPO_RECORDS_SCHEMA_VERSION: i64 = 1;

/// Maximum byte size accepted when importing a legacy JSON record file.
const MAX_LEGACY_RECORD_BYTES: usize = 8 * 1024 * 1024;

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS campaigns (
    repo_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo_id, record_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS restacks (
    repo_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo_id, record_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS legacy_imports (
    repo_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    legacy_key TEXT NOT NULL,
    imported_at_ms INTEGER NOT NULL,
    PRIMARY KEY (repo_id, kind, legacy_key)
) WITHOUT ROWID;
";

/// Resolves `<state_dir>/repo-records.v1.sqlite`.
///
/// Fails closed when Waylode has no valid state directory so callers never fall
/// back to writing inside the repository's `.git/` folder.
pub fn db_path() -> Result<PathBuf, String> {
    crate::path_layout::resolve_state_entry(REPO_RECORDS_DB_FILE).ok_or_else(|| {
        "Waylode has no state directory for its records; set HOME or WAYLODE_STATE_DIR to a full path"
            .to_string()
    })
}

/// Resolves `repo-records.v1.sqlite` inside an explicit profile/state directory.
pub fn db_path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join(REPO_RECORDS_DB_FILE)
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create state directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot set permissions on {}: {e}", dir.display()))?;
    }
    Ok(())
}

fn restrict_sqlite_permissions(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::Permissions::from_mode(0o600);
        let _ = fs::set_permissions(db_path, mode.clone());
        for suffix in ["-wal", "-shm"] {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(suffix);
            let companion = PathBuf::from(os);
            if companion.exists() {
                let _ = fs::set_permissions(&companion, mode.clone());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = db_path;
}

/// Opens (and initializes if needed) the unified SQLite database at `db_path`.
pub fn open_db(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        ensure_private_dir(parent)?;
    }
    let conn = Connection::open(db_path)
        .map_err(|e| format!("cannot open repo records store {}: {e}", db_path.display()))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA trusted_schema = OFF;",
    )
    .map_err(|e| {
        format!(
            "cannot configure repo records store {}: {e}",
            db_path.display()
        )
    })?;

    let current_ver: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read user_version of {}: {e}", db_path.display()))?;
    if current_ver > REPO_RECORDS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported repo-records.v1.sqlite schema version {current_ver} (max supported {REPO_RECORDS_SCHEMA_VERSION})"
        ));
    }
    if current_ver == 0 {
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("cannot initialize schema in {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "user_version", REPO_RECORDS_SCHEMA_VERSION)
            .map_err(|e| format!("cannot set user_version in {}: {e}", db_path.display()))?;
    }
    restrict_sqlite_permissions(db_path);
    Ok(conn)
}

fn open_staged_rw(db_path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open staged {}: {e}", db_path.display()))?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(|e| format!("failed to enable SQLITE_DBCONFIG_DEFENSIVE: {e}"))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA trusted_schema = OFF;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|e| format!("cannot configure staged {}: {e}", db_path.display()))?;
    Ok(conn)
}

/// Validates a staged `repo-records.v1.sqlite` database using defensive mode,
/// `PRAGMA quick_check(1)`, schema version check, and table/column verification.
pub fn validate_sqlite_store(db_path: &Path) -> Result<i64, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open staged {}: {e}", db_path.display()))?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(|e| format!("failed to enable SQLITE_DBCONFIG_DEFENSIVE: {e}"))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cell_size_check = ON;")
        .map_err(|e| {
            format!(
                "failed to configure defensive pragmas on {}: {e}",
                db_path.display()
            )
        })?;
    let outcome: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|e| format!("PRAGMA quick_check(1) failed on {}: {e}", db_path.display()))?;
    if !outcome.eq_ignore_ascii_case("ok") {
        return Err(format!(
            "staged {} failed PRAGMA quick_check(1): {outcome}",
            db_path.display()
        ));
    }
    let user_version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read user_version of {}: {e}", db_path.display()))?;
    if user_version != REPO_RECORDS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported repo-records.v1.sqlite schema version {user_version} (expected {REPO_RECORDS_SCHEMA_VERSION})"
        ));
    }
    for (table, expected_cols) in [
        (
            "campaigns",
            &["repo_id", "record_id", "payload_json", "updated_at_ms"][..],
        ),
        (
            "restacks",
            &["repo_id", "record_id", "payload_json", "created_at_ms"][..],
        ),
    ] {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| format!("cannot inspect table {table} in {}: {e}", db_path.display()))?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| format!("cannot query table_info({table}): {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect table_info({table}): {e}"))?;
        if cols.is_empty() {
            return Err(format!(
                "staged {} is missing required table `{table}`",
                db_path.display()
            ));
        }
        for required in expected_cols {
            if !cols.iter().any(|c| c == required) {
                return Err(format!(
                    "staged {} table `{table}` is missing required column `{required}`",
                    db_path.display()
                ));
            }
        }
    }
    Ok(user_version)
}

/// Resolution result for a repository's portable identity when opening the store
/// for read operations.
pub enum ReadRepoIdentity {
    /// Portable repository ID is available (read or minted in `<common_git_dir>/waylode-repo-id`).
    Portable(String),
    /// Repository has no `waylode-repo-id` and `<common_git_dir>` is not writable;
    /// callers should fall back to read-only legacy directory lookup.
    ReadOnlyFallback,
}

/// Resolves the portable repository ID for read operations without spawning Git.
///
/// Prefers an existing `<common_git_dir>/waylode-repo-id`. If absent, attempts to
/// mint and persist one via `portable_repo_id::ensure_for_common_dir`. If the
/// repository metadata directory cannot be written (e.g. read-only mount), returns
/// [`ReadRepoIdentity::ReadOnlyFallback`] so callers can perform read-only legacy
/// lookup without failing.
pub fn resolve_repo_id_for_read(common_git_dir: &Path) -> ReadRepoIdentity {
    if let Some(id) = crate::portable_repo_id::read_for_common_dir(common_git_dir) {
        return ReadRepoIdentity::Portable(id);
    }
    match crate::portable_repo_id::ensure_for_common_dir(common_git_dir) {
        Ok(id) => ReadRepoIdentity::Portable(id),
        Err(err) => {
            log::debug!(
                target: "repo_records_store",
                "could not mint portable_repo_id for {}: {err}; using read-only legacy fallback",
                common_git_dir.display()
            );
            ReadRepoIdentity::ReadOnlyFallback
        }
    }
}

/// Resolves or mints the portable repository ID for write operations without
/// spawning Git.
pub fn resolve_repo_id_for_write(common_git_dir: &Path) -> Result<String, String> {
    crate::portable_repo_id::ensure_for_common_dir(common_git_dir)
}

/// Outcome of attempting one-time legacy JSON import for a repository.
#[derive(Debug, Default)]
pub struct LegacyImportOutcome {
    pub imported: usize,
    pub errors: Vec<(PathBuf, String)>,
}

fn collect_legacy_json_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn legacy_dir_and_key(kind: &str, common_git_dir: &Path) -> Result<(PathBuf, String), String> {
    let dir = repo_records_dir(kind, common_git_dir)?;
    let key = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid legacy records directory {}", dir.display()))?
        .to_owned();
    Ok((dir, key))
}

fn is_legacy_imported(
    conn: &Connection,
    repo_id: &str,
    kind: &str,
    legacy_key: &str,
) -> Result<bool, String> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM legacy_imports WHERE repo_id = ?1 AND kind = ?2 AND legacy_key = ?3",
            params![repo_id, kind, legacy_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("cannot query legacy_imports: {e}"))?;
    Ok(found.is_some())
}

/// Imports any legacy JSON files from `<state_dir>/campaigns/<repo-key>` into the
/// `campaigns` table under `repo_id`.
///
/// Idempotent: uses `INSERT OR IGNORE` so existing SQLite rows are never overwritten,
/// records completion in `legacy_imports` when every file imports cleanly, and never
/// deletes the original JSON files.
pub fn import_legacy_campaigns(
    conn: &mut Connection,
    repo_id: &str,
    common_git_dir: &Path,
) -> Result<LegacyImportOutcome, String> {
    let (legacy_dir, legacy_key) = legacy_dir_and_key(CAMPAIGN_RECORDS, common_git_dir)?;
    if is_legacy_imported(conn, repo_id, CAMPAIGN_RECORDS, &legacy_key)? {
        return Ok(LegacyImportOutcome::default());
    }
    let files = collect_legacy_json_files(&legacy_dir)?;
    if files.is_empty() {
        return Ok(LegacyImportOutcome::default());
    }

    let mut outcome = LegacyImportOutcome::default();
    let mut parsed: Vec<(String, String, i64)> = Vec::with_capacity(files.len());
    for path in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            outcome
                .errors
                .push((path, "filename is not valid UTF-8".to_string()));
            continue;
        };
        let bytes = match read_bounded_nofollow(&path, MAX_LEGACY_RECORD_BYTES) {
            Ok(bytes) => bytes,
            Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let val: Value = match serde_json::from_slice(&bytes) {
            Ok(val) => val,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let updated_at = val["dag"]["updated_at_ms"]
            .as_u64()
            .unwrap_or(0)
            .min(i64::MAX as u64) as i64;
        parsed.push((stem.to_owned(), text, updated_at));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin legacy campaign import transaction: {e}"))?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT OR IGNORE INTO campaigns (repo_id, record_id, payload_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|e| format!("cannot prepare legacy campaign insert: {e}"))?;
        for (record_id, payload_json, updated_at_ms) in &parsed {
            let changed = stmt
                .execute(params![repo_id, record_id, payload_json, updated_at_ms])
                .map_err(|e| format!("cannot insert legacy campaign {record_id}: {e}"))?;
            outcome.imported += changed;
        }
    }
    if outcome.errors.is_empty() {
        tx.execute(
            "INSERT OR IGNORE INTO legacy_imports (repo_id, kind, legacy_key, imported_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![repo_id, CAMPAIGN_RECORDS, legacy_key, now_unix_ms()],
        )
        .map_err(|e| format!("cannot record legacy campaign import: {e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("cannot commit legacy campaign import: {e}"))?;
    Ok(outcome)
}

/// Imports any legacy JSON files from `<state_dir>/restacks/<repo-key>` into the
/// `restacks` table under `repo_id`.
///
/// Idempotent: uses `INSERT OR IGNORE`, records completion in `legacy_imports`
/// when all files parse cleanly, and never deletes the original JSON files.
pub fn import_legacy_restacks(
    conn: &mut Connection,
    repo_id: &str,
    common_git_dir: &Path,
) -> Result<LegacyImportOutcome, String> {
    let (legacy_dir, legacy_key) = legacy_dir_and_key(RESTACK_RECORDS, common_git_dir)?;
    if is_legacy_imported(conn, repo_id, RESTACK_RECORDS, &legacy_key)? {
        return Ok(LegacyImportOutcome::default());
    }
    let files = collect_legacy_json_files(&legacy_dir)?;
    if files.is_empty() {
        return Ok(LegacyImportOutcome::default());
    }

    let mut outcome = LegacyImportOutcome::default();
    let mut parsed: Vec<(String, String, i64)> = Vec::with_capacity(files.len());
    for path in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            outcome
                .errors
                .push((path, "filename is not valid UTF-8".to_string()));
            continue;
        };
        let bytes = match read_bounded_nofollow(&path, MAX_LEGACY_RECORD_BYTES) {
            Ok(bytes) => bytes,
            Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let val: Value = match serde_json::from_slice(&bytes) {
            Ok(val) => val,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                outcome.errors.push((path, e.to_string()));
                continue;
            }
        };
        let created_at = val["record"]["created_at_ms"]
            .as_u64()
            .or_else(|| val["created_at_ms"].as_u64())
            .unwrap_or(0)
            .min(i64::MAX as u64) as i64;
        parsed.push((stem.to_owned(), text, created_at));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin legacy restack import transaction: {e}"))?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT OR IGNORE INTO restacks (repo_id, record_id, payload_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|e| format!("cannot prepare legacy restack insert: {e}"))?;
        for (record_id, payload_json, created_at_ms) in &parsed {
            let changed = stmt
                .execute(params![repo_id, record_id, payload_json, created_at_ms])
                .map_err(|e| format!("cannot insert legacy restack {record_id}: {e}"))?;
            outcome.imported += changed;
        }
    }
    if outcome.errors.is_empty() {
        tx.execute(
            "INSERT OR IGNORE INTO legacy_imports (repo_id, kind, legacy_key, imported_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![repo_id, RESTACK_RECORDS, legacy_key, now_unix_ms()],
        )
        .map_err(|e| format!("cannot record legacy restack import: {e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("cannot commit legacy restack import: {e}"))?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Campaign CRUD
// ---------------------------------------------------------------------------

pub fn put_campaign(
    conn: &Connection,
    repo_id: &str,
    record_id: &str,
    payload_json: &str,
    updated_at_ms: u64,
) -> Result<(), String> {
    let ts = updated_at_ms.min(i64::MAX as u64) as i64;
    conn.execute(
        "INSERT INTO campaigns (repo_id, record_id, payload_json, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo_id, record_id) DO UPDATE SET
             payload_json = excluded.payload_json,
             updated_at_ms = excluded.updated_at_ms",
        params![repo_id, record_id, payload_json, ts],
    )
    .map_err(|e| format!("cannot save campaign {record_id}: {e}"))?;
    Ok(())
}

pub fn get_campaign(
    conn: &Connection,
    repo_id: &str,
    record_id: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT payload_json FROM campaigns WHERE repo_id = ?1 AND record_id = ?2",
        params![repo_id, record_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| format!("cannot read campaign {record_id}: {e}"))
}

pub fn list_campaigns(conn: &Connection, repo_id: &str) -> Result<Vec<(String, String)>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT record_id, payload_json FROM campaigns
             WHERE repo_id = ?1
             ORDER BY record_id ASC",
        )
        .map_err(|e| format!("cannot query campaigns: {e}"))?;
    let rows = stmt
        .query_map(params![repo_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("cannot list campaigns: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot collect campaigns: {e}"))
}

// ---------------------------------------------------------------------------
// Restack CRUD
// ---------------------------------------------------------------------------

pub fn put_restack(
    conn: &Connection,
    repo_id: &str,
    record_id: &str,
    payload_json: &str,
    created_at_ms: u64,
) -> Result<(), String> {
    let ts = created_at_ms.min(i64::MAX as u64) as i64;
    conn.execute(
        "INSERT INTO restacks (repo_id, record_id, payload_json, created_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo_id, record_id) DO UPDATE SET
             payload_json = excluded.payload_json,
             created_at_ms = excluded.created_at_ms",
        params![repo_id, record_id, payload_json, ts],
    )
    .map_err(|e| format!("cannot save restack record {record_id}: {e}"))?;
    Ok(())
}

pub fn delete_restack(conn: &Connection, repo_id: &str, record_id: &str) -> Result<usize, String> {
    conn.execute(
        "DELETE FROM restacks WHERE repo_id = ?1 AND record_id = ?2",
        params![repo_id, record_id],
    )
    .map_err(|e| format!("cannot remove restack record {record_id}: {e}"))
}

pub fn has_restack(conn: &Connection, repo_id: &str, record_id: &str) -> Result<bool, String> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM restacks WHERE repo_id = ?1 AND record_id = ?2",
            params![repo_id, record_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("cannot check restack record {record_id}: {e}"))?;
    Ok(found.is_some())
}

/// Lists all restack records for `repo_id`, newest first (`record_id DESC`).
pub fn list_restacks(conn: &Connection, repo_id: &str) -> Result<Vec<(String, String)>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT record_id, payload_json FROM restacks
             WHERE repo_id = ?1
             ORDER BY record_id DESC",
        )
        .map_err(|e| format!("cannot query restack records: {e}"))?;
    let rows = stmt
        .query_map(params![repo_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("cannot list restack records: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot collect restack records: {e}"))
}

// ---------------------------------------------------------------------------
// Path rebinding for workspace/migrate.rs and workspace_pack.rs
// ---------------------------------------------------------------------------

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rewrite_path_prefix(path: &Path, old_root: &Path, new_root: &Path) -> Option<PathBuf> {
    let norm_path = normalize_lexical_path(path);
    let norm_old = normalize_lexical_path(old_root);
    let tail = norm_path.strip_prefix(&norm_old).ok()?;
    if tail.as_os_str().is_empty() {
        Some(new_root.to_path_buf())
    } else {
        Some(new_root.join(tail))
    }
}

fn rewrite_campaign_payload_prefixes(
    payload_json: &str,
    old_root: &Path,
    new_root: &Path,
    force_repo_root: bool,
) -> Result<Option<String>, String> {
    let mut val: Value = serde_json::from_str(payload_json)
        .map_err(|e| format!("corrupt campaign JSON payload during rebind: {e}"))?;
    let new_root_str = new_root.to_str().ok_or_else(|| {
        format!(
            "destination path is not valid UTF-8: {}",
            new_root.display()
        )
    })?;

    let mut changed = false;
    let prev_repo_path = val
        .pointer("/dag/repo_path")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    if let Some(ref current_repo) = prev_repo_path {
        let rewritten = if force_repo_root {
            Some(new_root_str.to_owned())
        } else {
            rewrite_path_prefix(Path::new(current_repo), old_root, new_root)
                .and_then(|p| p.to_str().map(ToOwned::to_owned))
        };
        if let Some(next_repo) = rewritten {
            if next_repo != *current_repo {
                if let Some(dag) = val.get_mut("dag").and_then(Value::as_object_mut) {
                    dag.insert("repo_path".to_owned(), Value::String(next_repo));
                    changed = true;
                }
            }
        }
    }

    if let Some(nodes) = val.pointer_mut("/dag/nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            let Some(wt) = node.get("worktree_path").and_then(Value::as_str) else {
                continue;
            };
            let wt_path = Path::new(wt);
            let rewritten = rewrite_path_prefix(wt_path, old_root, new_root).or_else(|| {
                if force_repo_root {
                    prev_repo_path
                        .as_deref()
                        .and_then(|prev| rewrite_path_prefix(wt_path, Path::new(prev), new_root))
                } else {
                    None
                }
            });
            if let Some(next_wt) = rewritten.and_then(|p| p.to_str().map(ToOwned::to_owned)) {
                if next_wt != wt {
                    if let Some(obj) = node.as_object_mut() {
                        obj.insert("worktree_path".to_owned(), Value::String(next_wt));
                        changed = true;
                    }
                }
            }
        }
    }

    if !changed {
        return Ok(None);
    }
    let updated = serde_json::to_string_pretty(&val)
        .map_err(|e| format!("cannot encode rebound campaign JSON: {e}"))?;
    Ok(Some(updated))
}

/// Rewrites `CampaignDag.repo_path` and matching `CampaignNode.worktree_path`
/// values from `old_root` to `new_root` in one atomic SQLite transaction on a
/// staged `repo-records.v1.sqlite` database (`workspace/migrate.rs` rebind).
pub fn rebind_campaigns_prefixes(
    staged_db: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<usize, String> {
    validate_sqlite_store(staged_db)?;
    let mut conn = open_staged_rw(staged_db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin repo-records rebind transaction: {e}"))?;

    let rows: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare("SELECT repo_id, record_id, payload_json FROM campaigns")
            .map_err(|e| format!("cannot query campaigns for rebind: {e}"))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("cannot read campaigns for rebind: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect campaigns for rebind: {e}"))?
    };

    let mut updates: Vec<(String, String, String)> = Vec::new();
    for (repo_id, record_id, payload_json) in rows {
        if let Some(updated_json) =
            rewrite_campaign_payload_prefixes(&payload_json, old_root, new_root, false)?
        {
            updates.push((repo_id, record_id, updated_json));
        }
    }

    let updated_count = updates.len();
    if updated_count > 0 {
        let mut stmt = tx
            .prepare("UPDATE campaigns SET payload_json = ?1 WHERE repo_id = ?2 AND record_id = ?3")
            .map_err(|e| format!("cannot prepare campaign rebind update: {e}"))?;
        for (repo_id, record_id, updated_json) in &updates {
            stmt.execute(params![updated_json, repo_id, record_id])
                .map_err(|e| format!("cannot update rebound campaign {record_id}: {e}"))?;
        }
    }

    tx.commit()
        .map_err(|e| format!("cannot commit repo-records rebind transaction: {e}"))?;
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(updated_count)
}

/// Rewrites `CampaignDag.repo_path` and matching `CampaignNode.worktree_path`
/// values for all campaign rows belonging to `repo_id` in a staged
/// `repo-records.v1.sqlite` database (`workspace_pack.rs` unpack).
pub fn rebind_campaigns_for_repo(
    staged_db: &Path,
    repo_id: &str,
    old_root: Option<&Path>,
    new_root: &Path,
) -> Result<usize, String> {
    validate_sqlite_store(staged_db)?;
    let mut conn = open_staged_rw(staged_db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin repo-records unpack rebind transaction: {e}"))?;

    let rows: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT record_id, payload_json FROM campaigns WHERE repo_id = ?1")
            .map_err(|e| format!("cannot query campaigns for unpack rebind: {e}"))?;
        let mapped = stmt
            .query_map(params![repo_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("cannot read campaigns for unpack rebind: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot collect campaigns for unpack rebind: {e}"))?
    };

    let fallback_old = old_root.unwrap_or_else(|| Path::new(""));
    let mut updates: Vec<(String, String)> = Vec::new();
    for (record_id, payload_json) in rows {
        if let Some(updated_json) =
            rewrite_campaign_payload_prefixes(&payload_json, fallback_old, new_root, true)?
        {
            updates.push((record_id, updated_json));
        }
    }

    let updated_count = updates.len();
    if updated_count > 0 {
        let mut stmt = tx
            .prepare("UPDATE campaigns SET payload_json = ?1 WHERE repo_id = ?2 AND record_id = ?3")
            .map_err(|e| format!("cannot prepare campaign unpack rebind update: {e}"))?;
        for (record_id, updated_json) in &updates {
            stmt.execute(params![updated_json, repo_id, record_id])
                .map_err(|e| format!("cannot update unpack-rebound campaign {record_id}: {e}"))?;
        }
    }

    tx.commit()
        .map_err(|e| format!("cannot commit repo-records unpack rebind transaction: {e}"))?;
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(updated_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env::{bind_env, env_serial};

    fn make_fake_repo(root: &Path) -> PathBuf {
        let common = root.join(".git");
        fs::create_dir_all(&common).unwrap();
        fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        common
    }

    #[test]
    fn moving_repo_on_disk_preserves_campaigns_and_restacks_via_portable_repo_id() {
        let serial = env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let _env = bind_env(&serial)
            .remove(crate::path_layout::WAYLODE_HOME_ENV)
            .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &state);

        let old_repo = tmp.path().join("old-repo");
        let old_common = make_fake_repo(&old_repo);
        let repo_id = resolve_repo_id_for_write(&old_common).unwrap();

        let db = db_path().unwrap();
        let conn = open_db(&db).unwrap();
        let camp_payload = serde_json::json!({
            "dag": {
                "id": "camp-1",
                "repo_path": old_repo.to_string_lossy(),
                "nodes": [
                    { "id": "n1", "worktree_path": old_repo.join("wt-1").to_string_lossy() }
                ]
            }
        })
        .to_string();
        put_campaign(&conn, &repo_id, "camp-1", &camp_payload, 100).unwrap();
        put_restack(&conn, &repo_id, "100-1", r#"{"id":"100-1"}"#, 100).unwrap();
        drop(conn);

        // Move the repository to a completely new path on disk.
        let new_repo = tmp.path().join("nested").join("moved-repo");
        fs::create_dir_all(new_repo.parent().unwrap()).unwrap();
        fs::rename(&old_repo, &new_repo).unwrap();
        let new_common = new_repo.join(".git");

        // Portable repo ID travels with `.git/waylode-repo-id`, so lookup succeeds without re-keying.
        let ReadRepoIdentity::Portable(found_id) = resolve_repo_id_for_read(&new_common) else {
            panic!("expected portable repo ID after move");
        };
        assert_eq!(found_id, repo_id);

        let conn = open_db(&db).unwrap();
        assert_eq!(list_campaigns(&conn, &found_id).unwrap().len(), 1);
        assert_eq!(list_restacks(&conn, &found_id).unwrap().len(), 1);
        drop(conn);

        // Rebind updates repo_path and in-repo worktree_path atomically.
        let updated = rebind_campaigns_prefixes(&db, &old_repo, &new_repo).unwrap();
        assert_eq!(updated, 1);

        let conn = open_db(&db).unwrap();
        let raw = get_campaign(&conn, &found_id, "camp-1").unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            parsed["dag"]["repo_path"].as_str().unwrap(),
            new_repo.to_string_lossy()
        );
        assert_eq!(
            parsed["dag"]["nodes"][0]["worktree_path"].as_str().unwrap(),
            new_repo.join("wt-1").to_string_lossy()
        );
    }

    #[test]
    fn legacy_json_dirs_import_idempotently_without_deleting_originals() {
        let serial = env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let _env = bind_env(&serial)
            .remove(crate::path_layout::WAYLODE_HOME_ENV)
            .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &state);

        let repo = tmp.path().join("repo");
        let common = make_fake_repo(&repo);
        let legacy_camp_dir = repo_records_dir(CAMPAIGN_RECORDS, &common).unwrap();
        let legacy_restack_dir = repo_records_dir(RESTACK_RECORDS, &common).unwrap();
        fs::create_dir_all(&legacy_camp_dir).unwrap();
        fs::create_dir_all(&legacy_restack_dir).unwrap();

        let camp_file = legacy_camp_dir.join("c-legacy.json");
        let restack_file = legacy_restack_dir.join("1000-1.json");
        fs::write(
            &camp_file,
            r#"{"dag":{"id":"c-legacy","updated_at_ms":42}}"#,
        )
        .unwrap();
        fs::write(
            &restack_file,
            r#"{"record":{"id":"1000-1","created_at_ms":99}}"#,
        )
        .unwrap();

        let repo_id = resolve_repo_id_for_write(&common).unwrap();
        let db = db_path().unwrap();
        let mut conn = open_db(&db).unwrap();

        let camp_out = import_legacy_campaigns(&mut conn, &repo_id, &common).unwrap();
        assert_eq!(camp_out.imported, 1);
        assert!(camp_out.errors.is_empty());
        assert!(
            camp_file.is_file(),
            "original legacy campaign file must stay"
        );

        let restack_out = import_legacy_restacks(&mut conn, &repo_id, &common).unwrap();
        assert_eq!(restack_out.imported, 1);
        assert!(restack_out.errors.is_empty());
        assert!(
            restack_file.is_file(),
            "original legacy restack file must stay"
        );

        // Second import is a no-op (idempotent) even if the row was deleted from SQLite.
        delete_restack(&conn, &repo_id, "1000-1").unwrap();
        let second = import_legacy_restacks(&mut conn, &repo_id, &common).unwrap();
        assert_eq!(second.imported, 0);
        assert!(!has_restack(&conn, &repo_id, "1000-1").unwrap());
    }

    #[test]
    fn validate_sqlite_store_rejects_unsupported_schema_version() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(REPO_RECORDS_DB_FILE);
        let conn = open_db(&db).unwrap();
        conn.pragma_update(None, "user_version", REPO_RECORDS_SCHEMA_VERSION + 1)
            .unwrap();
        drop(conn);

        let err = validate_sqlite_store(&db).unwrap_err();
        assert!(
            err.contains("unsupported repo-records.v1.sqlite schema version"),
            "{err}"
        );
    }
}
