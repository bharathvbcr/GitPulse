// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Live MCP Call Inspector bounded ring buffer.
//!
//! Records recent `waylode-mcp` tool invocations in a fixed-capacity (512-entry)
//! ring buffer with timestamp, tool name, repo path, latency_ms, payload_bytes,
//! ok/error status, and `deadline_expired` / `walk_incomplete` / `truncated` flags.
//!
//! Process-wide telemetry is backed by a shared SQLite WAL database
//! (`mcp_inspector.sqlite` in the Waylode state directory) so standalone
//! `waylode-mcp` processes and the `waylode` GUI share one cross-process ring
//! buffer with monotonic sequence numbers.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Bounded capacity of the live MCP Call Inspector ring buffer.
pub const DEFAULT_INSPECTOR_CAPACITY: usize = 512;
/// Default number of recent records returned when `limit` is omitted.
pub const DEFAULT_INSPECTOR_LIMIT: usize = 100;

/// Filename of the shared SQLite WAL inspector database inside the Waylode state dir.
const INSPECTOR_DB_FILENAME: &str = "mcp_inspector.sqlite";
/// Schema version stamped into `PRAGMA user_version` for forward-compatibility checks.
const INSPECTOR_SCHEMA_VERSION: i64 = 1;
/// How long one lock wait may last. Every tool response waits for its record,
/// so this is short: past it the record stays in the calling process's memory.
const INSPECTOR_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
/// Bounded patience when switching a newly created database into WAL mode.
const INSPECTOR_WAL_PATIENCE: Duration = Duration::from_millis(250);

const INSPECTOR_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_call_records (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp        TEXT NOT NULL,
    tool_name        TEXT NOT NULL,
    repo_path        TEXT,
    latency_ms       INTEGER NOT NULL,
    payload_bytes    INTEGER NOT NULL,
    ok               INTEGER NOT NULL,
    error            TEXT,
    deadline_expired INTEGER NOT NULL,
    walk_incomplete  INTEGER NOT NULL,
    truncated        INTEGER NOT NULL
);
"#;

/// One recorded `waylode-mcp` tool invocation (`#138` wire shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallRecord {
    pub seq: u64,
    pub timestamp: String,
    pub tool_name: String,
    pub repo_path: Option<String>,
    pub latency_ms: u64,
    pub payload_bytes: usize,
    pub ok: bool,
    pub error: Option<String>,
    pub deadline_expired: bool,
    pub walk_incomplete: bool,
    pub truncated: bool,
}

/// Snapshot returned to the Live MCP Call Inspector UI (`#138` wire shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInspectorSnapshot {
    pub total_recorded: usize,
    pub error_count: usize,
    pub truncated_count: usize,
    pub entries: Vec<McpCallRecord>,
}

/// Per-tool breakdown inside [`McpInspectorStats`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInspectorStats {
    pub calls: usize,
    pub errors: usize,
    pub avg_latency_ms: u64,
    pub max_latency_ms: u64,
    pub total_payload_bytes: usize,
}

/// Aggregate summary statistics across retained ring-buffer entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInspectorStats {
    pub total_recorded: usize,
    pub retained: usize,
    pub error_count: usize,
    pub deadline_expired_count: usize,
    pub walk_incomplete_count: usize,
    pub truncated_count: usize,
    pub avg_latency_ms: u64,
    pub p95_latency_ms: u64,
    pub total_payload_bytes: usize,
    pub by_tool: BTreeMap<String, ToolInspectorStats>,
}

/// Diagnostic flags extracted from a tool payload before budget fitting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct McpPayloadFlags {
    pub payload_ok: bool,
    pub deadline_expired: bool,
    pub walk_incomplete: bool,
    pub truncated: bool,
}

#[derive(Debug)]
struct RingState {
    capacity: usize,
    total_recorded: usize,
    entries: VecDeque<McpCallRecord>,
    /// The shared store, kept open between calls. See [`HeldStore`].
    store: Option<HeldStore>,
}

/// The write connection to the shared store, with the files it was opened on.
///
/// Every tool response waits for its record. Opened per call, the connection
/// was also the file's last one each time, and closing the last connection
/// checkpoints the WAL, syncs and deletes it: about 0.8 ms a call, against
/// about 10 us for an insert on a connection that stays open.
///
/// To clear the store by hand, remove the database with its `-wal` and `-shm`.
/// With the database alone gone, SQLite refuses the new one for as long as
/// another process holds the old `-shm`, and records stay in memory. They are
/// not cleaned up here: two processes creating the store at once would each
/// remove the files the other had just made.
#[derive(Debug)]
struct HeldStore {
    conn: Connection,
    files: StoreFiles,
}

/// What the state directory, the database, its `-wal` and its `-shm` were when
/// the store was opened. A held connection is used only while all four are
/// unchanged; anything else (removed, replaced, made a link, given to someone
/// else or opened up to other users) goes through the full checks of
/// [`open_inspector_db_rw`] again, as every call did before.
#[derive(Debug, PartialEq, Eq)]
struct StoreFiles([FileKey; 4]);

/// Device, inode, owner and the whole mode, file type included.
#[cfg(unix)]
type FileKey = (u64, u64, u32, u32);
/// Whether it is a plain file or directory and not a link. SQLite opens its
/// files without delete sharing, so a held one cannot be replaced on Windows.
#[cfg(not(unix))]
type FileKey = (bool, bool);

impl StoreFiles {
    /// `None` when one of the four is missing or cannot be read.
    fn read(db_path: &Path) -> Option<Self> {
        let key = |path: &Path| -> Option<FileKey> {
            let meta = std::fs::symlink_metadata(path).ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Some((meta.dev(), meta.ino(), meta.uid(), meta.mode()))
            }
            #[cfg(not(unix))]
            Some((meta.is_file(), meta.is_dir()))
        };
        Some(Self([
            key(db_path.parent()?)?,
            key(db_path)?,
            key(&with_suffix(db_path, "-wal"))?,
            key(&with_suffix(db_path, "-shm"))?,
        ]))
    }
}

impl RingState {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            total_recorded: 0,
            entries: VecDeque::with_capacity(cap),
            store: None,
        }
    }

    /// Writes `record` to the shared store at `db_path` and returns its number.
    ///
    /// Any failure drops the connection, so the next call opens and checks the
    /// store afresh.
    fn persist(&mut self, db_path: &Path, record: &McpCallRecord) -> Result<u64, String> {
        // Taken out first: whatever goes wrong below, a connection that is not
        // put back is closed, and before `open_inspector_db_rw` closes a
        // descriptor of its own on the same file.
        let held = self
            .store
            .take()
            .filter(|held| StoreFiles::read(db_path).as_ref() == Some(&held.files));
        if let Some(mut held) = held {
            let seq = insert_and_prune_sqlite(&mut held.conn, self.capacity, record)?;
            self.store = Some(held);
            return Ok(seq);
        }
        let mut conn = open_inspector_db_rw(db_path)?;
        let seq = insert_and_prune_sqlite(&mut conn, self.capacity, record)?;
        // Read after the insert, which is what creates the `-wal` and `-shm`.
        self.store = StoreFiles::read(db_path).map(|files| HeldStore { conn, files });
        Ok(seq)
    }

    fn push(&mut self, record: McpCallRecord) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.total_recorded += 1;
        self.entries.push_back(record);
    }
}

/// Thread-safe bounded ring buffer for MCP tool call telemetry.
///
/// Can operate either purely in-memory ([`Self::with_capacity`]) for isolated
/// unit tests, or backed by a shared SQLite WAL file ([`Self::with_sqlite_path`]
/// and [`Self::global`]) so standalone `waylode-mcp` processes and the GUI
/// share live telemetry with fail-open fallback.
pub struct McpCallInspector {
    seq: AtomicU64,
    db_path: Option<PathBuf>,
    state: Mutex<RingState>,
}

impl McpCallInspector {
    /// Creates an in-memory ring buffer retaining at most `capacity` (minimum 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            seq: AtomicU64::new(1),
            db_path: None,
            state: Mutex::new(RingState::new(cap)),
        }
    }

    /// Creates a SQLite WAL-backed ring buffer at `db_path` retaining at most
    /// [`DEFAULT_INSPECTOR_CAPACITY`] entries.
    ///
    /// Exists so cross-process producers (`waylode-mcp`) and readers (`waylode`)
    /// — as well as persistence tests — can share a deterministic database path.
    pub fn with_sqlite_path(db_path: impl Into<PathBuf>) -> Self {
        Self::with_sqlite_path_and_capacity(db_path, DEFAULT_INSPECTOR_CAPACITY)
    }

    /// Creates a SQLite WAL-backed ring buffer at `db_path` with a custom
    /// `capacity` (minimum 1).
    ///
    /// Useful for tests that exercise eviction behavior without inserting a full
    /// default-capacity window.
    pub fn with_sqlite_path_and_capacity(db_path: impl Into<PathBuf>, capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            seq: AtomicU64::new(1),
            db_path: Some(db_path.into()),
            state: Mutex::new(RingState::new(cap)),
        }
    }

    /// Process-wide singleton ring buffer (512-entry capacity), backed by
    /// `<state_dir>/mcp_inspector.sqlite` when the state directory
    /// can be resolved, falling back to an in-memory ring buffer otherwise.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpCallInspector> = OnceLock::new();
        GLOBAL.get_or_init(|| match default_inspector_db_path() {
            Some(path) => Self::with_sqlite_path(path),
            None => Self::with_capacity(DEFAULT_INSPECTOR_CAPACITY),
        })
    }

    /// Appends a call record, evicting the oldest record once full.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        tool_name: &str,
        repo_path: Option<String>,
        latency: Duration,
        payload_bytes: usize,
        ok: bool,
        error: Option<&str>,
        deadline_expired: bool,
        walk_incomplete: bool,
        truncated: bool,
    ) -> McpCallRecord {
        let timestamp = ids::iso8601_utc(ids::now_millis());
        let sanitized_error = error.map(crate::ledger::redact::full_text);
        let sanitized_repo = repo_path.map(|r| crate::ledger::redact::full_text(&r));
        let mut record = McpCallRecord {
            seq: 0,
            timestamp,
            tool_name: tool_name.to_string(),
            repo_path: sanitized_repo,
            latency_ms: latency.as_millis() as u64,
            payload_bytes,
            ok,
            error: sanitized_error,
            deadline_expired,
            walk_incomplete,
            truncated,
        };

        // Hold the in-process lock across SQLite operations so
        // `precreate_private_file` never closes an fd on `db_path` while
        // this inspector holds an open SQLite connection: closing one drops
        // every POSIX lock the process has on the file. The running program
        // has one inspector per path, [`Self::global`].
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(ref db_path) = self.db_path {
            match guard.persist(db_path, &record) {
                Ok(seq) => {
                    record.seq = seq;
                    return record;
                }
                Err(err) => {
                    log::warn!(
                        target: "mcp_inspector",
                        "failed to persist MCP inspector record to {}: {err}",
                        db_path.display()
                    );
                }
            }
        }

        record.seq = self.seq.fetch_add(1, Ordering::Relaxed);
        guard.push(record.clone());
        record
    }

    /// Queries recent calls newest-first, optionally filtered by `tool_filter`
    /// (case-insensitive substring match) and capped at `limit`.
    pub fn snapshot(
        &self,
        tool_filter: Option<&str>,
        limit: Option<usize>,
    ) -> McpInspectorSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(ref db_path) = self.db_path {
            match load_sqlite_records(db_path) {
                Ok(Some((total_recorded, entries))) => {
                    if total_recorded > 0 || guard.total_recorded == 0 {
                        return build_snapshot(total_recorded, &entries, tool_filter, limit);
                    }
                }
                Ok(None) => {
                    if guard.total_recorded == 0 {
                        return McpInspectorSnapshot {
                            total_recorded: 0,
                            error_count: 0,
                            truncated_count: 0,
                            entries: Vec::new(),
                        };
                    }
                }
                Err(err) => {
                    log::warn!(
                        target: "mcp_inspector",
                        "failed to read MCP inspector records from {}: {err}",
                        db_path.display()
                    );
                }
            }
        }

        let entries: Vec<McpCallRecord> = guard.entries.iter().rev().cloned().collect();
        build_snapshot(guard.total_recorded, &entries, tool_filter, limit)
    }

    /// Computes summary latency & flag statistics across retained entries.
    pub fn stats(&self) -> McpInspectorStats {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(ref db_path) = self.db_path {
            match load_sqlite_records(db_path) {
                Ok(Some((total_recorded, entries))) => {
                    if total_recorded > 0 || guard.total_recorded == 0 {
                        return build_stats(total_recorded, &entries);
                    }
                }
                Ok(None) => {
                    if guard.total_recorded == 0 {
                        return McpInspectorStats::default();
                    }
                }
                Err(err) => {
                    log::warn!(
                        target: "mcp_inspector",
                        "failed to read MCP inspector stats from {}: {err}",
                        db_path.display()
                    );
                }
            }
        }

        let entries: Vec<McpCallRecord> = guard.entries.iter().cloned().collect();
        build_stats(guard.total_recorded, &entries)
    }
}

fn default_inspector_db_path() -> Option<PathBuf> {
    // Fixed for the whole test process: `global` keeps the first answer, which
    // must not be the temporary state directory one test set for itself.
    #[cfg(test)]
    {
        Some(crate::test_support::hermetic_config_dir().join(INSPECTOR_DB_FILENAME))
    }
    #[cfg(not(test))]
    {
        crate::path_layout::state_dir().map(|dir| dir.join(INSPECTOR_DB_FILENAME))
    }
}

fn with_suffix(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn validate_inspector_db_paths(db_path: &Path) -> Result<(), String> {
    if let Some(parent) = db_path.parent() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(format!(
                    "refusing symlinked or non-directory inspector state dir {}",
                    parent.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("failed to stat {}: {err}", parent.display()));
            }
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let candidate = with_suffix(db_path, suffix);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(format!(
                    "refusing symlinked or non-regular inspector file {}",
                    candidate.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("failed to stat {}: {err}", candidate.display()));
            }
        }
    }
    Ok(())
}

fn open_inspector_db_rw(db_path: &Path) -> Result<Connection, String> {
    validate_inspector_db_paths(db_path)?;
    if let Some(parent) = db_path.parent() {
        // Map the error to avoid propagating `meta.uid()` from `ensure_private_dir`
        // into `log::warn!` (CodeQL `rust/cleartext-logging`).
        crate::fs_entry::ensure_private_dir(parent).map_err(|_| {
            format!(
                "inspector state directory {} is unavailable or not private",
                parent.display()
            )
        })?;
    }
    crate::fs_entry::precreate_private_file(db_path)?;
    validate_inspector_db_paths(db_path)?;

    let mut conn = Connection::open(db_path)
        .map_err(|e| format!("failed opening {}: {e}", db_path.display()))?;
    conn.busy_timeout(INSPECTOR_BUSY_TIMEOUT)
        .map_err(|e| format!("inspector busy_timeout: {e}"))?;

    let stamped: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("inspector user_version pragma: {e}"))?;
    if stamped > INSPECTOR_SCHEMA_VERSION {
        return Err(format!(
            "{} uses inspector schema version {stamped}, newer than supported ({INSPECTOR_SCHEMA_VERSION})",
            db_path.display()
        ));
    }

    crate::engine::sqlite_wal::enter_wal(&conn, INSPECTOR_WAL_PATIENCE)
        .map_err(|e| format!("inspector WAL setup: {e}"))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("inspector synchronous pragma: {e}"))?;

    if stamped < INSPECTOR_SCHEMA_VERSION {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("inspector schema transaction: {e}"))?;
        let locked_version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| format!("inspector user_version pragma: {e}"))?;
        if locked_version > INSPECTOR_SCHEMA_VERSION {
            return Err(format!(
                "{} uses inspector schema version {locked_version}, newer than supported ({INSPECTOR_SCHEMA_VERSION})",
                db_path.display()
            ));
        }
        if locked_version < INSPECTOR_SCHEMA_VERSION {
            tx.execute_batch(INSPECTOR_SCHEMA)
                .map_err(|e| format!("inspector schema init: {e}"))?;
            tx.pragma_update(None, "user_version", INSPECTOR_SCHEMA_VERSION)
                .map_err(|e| format!("inspector user_version stamp: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("inspector schema commit: {e}"))?;
    }

    Ok(conn)
}

fn open_inspector_db_readonly(db_path: &Path) -> Result<Option<Connection>, String> {
    match std::fs::symlink_metadata(db_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(format!(
                "refusing symlinked or non-regular inspector file {}",
                db_path.display()
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("failed to stat {}: {err}", db_path.display())),
    }
    validate_inspector_db_paths(db_path)?;

    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("failed opening {} read-only: {e}", db_path.display()))?;
    conn.busy_timeout(INSPECTOR_BUSY_TIMEOUT)
        .map_err(|e| format!("inspector readonly busy_timeout: {e}"))?;

    let stamped: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("inspector readonly user_version pragma: {e}"))?;
    if stamped > INSPECTOR_SCHEMA_VERSION {
        return Err(format!(
            "{} uses inspector schema version {stamped}, newer than supported ({INSPECTOR_SCHEMA_VERSION})",
            db_path.display()
        ));
    }

    Ok(Some(conn))
}

fn has_records_table(conn: &Connection) -> Result<bool, String> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'mcp_call_records'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("inspector sqlite_master query: {e}"))?;
    Ok(count > 0)
}

fn insert_and_prune_sqlite(
    conn: &mut Connection,
    capacity: usize,
    record: &McpCallRecord,
) -> Result<u64, String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("inspector insert transaction: {e}"))?;
    // Read under the write lock on every insert: a newer Waylode may have
    // changed the schema since this connection was opened.
    let stamped: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("inspector user_version pragma: {e}"))?;
    if stamped != INSPECTOR_SCHEMA_VERSION {
        return Err(format!(
            "the inspector store has schema version {stamped}, not {INSPECTOR_SCHEMA_VERSION}"
        ));
    }

    let latency_ms = i64::try_from(record.latency_ms).unwrap_or(i64::MAX);
    let payload_bytes = i64::try_from(record.payload_bytes).unwrap_or(i64::MAX);

    tx.execute(
        "INSERT INTO mcp_call_records (
            timestamp,
            tool_name,
            repo_path,
            latency_ms,
            payload_bytes,
            ok,
            error,
            deadline_expired,
            walk_incomplete,
            truncated
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            record.timestamp,
            record.tool_name,
            record.repo_path,
            latency_ms,
            payload_bytes,
            i64::from(record.ok),
            record.error,
            i64::from(record.deadline_expired),
            i64::from(record.walk_incomplete),
            i64::from(record.truncated),
        ],
    )
    .map_err(|e| format!("inspector insert: {e}"))?;

    let new_seq = tx.last_insert_rowid();
    let cap = i64::try_from(capacity.max(1)).unwrap_or(DEFAULT_INSPECTOR_CAPACITY as i64);
    if new_seq > cap {
        tx.execute(
            "DELETE FROM mcp_call_records WHERE seq <= ?1",
            params![new_seq - cap],
        )
        .map_err(|e| format!("inspector prune: {e}"))?;
    }

    tx.commit()
        .map_err(|e| format!("inspector insert commit: {e}"))?;
    Ok(u64::try_from(new_seq).unwrap_or(0))
}

fn load_sqlite_records(db_path: &Path) -> Result<Option<(usize, Vec<McpCallRecord>)>, String> {
    let Some(conn) = open_inspector_db_readonly(db_path)? else {
        return Ok(None);
    };
    if !has_records_table(&conn)? {
        return Ok(Some((0, Vec::new())));
    }

    let seq_from_sequence: Option<i64> = conn
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'mcp_call_records'",
            [],
            |row| row.get(0),
        )
        .optional()
        .or_else(|_| Ok::<Option<i64>, rusqlite::Error>(None))
        .unwrap_or(None);

    let total_seq: i64 = match seq_from_sequence {
        Some(v) => v,
        None => conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM mcp_call_records",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("inspector max seq query: {e}"))?,
    };
    let total_recorded = usize::try_from(total_seq).unwrap_or(0);

    let mut stmt = conn
        .prepare(
            "SELECT
                seq,
                timestamp,
                tool_name,
                repo_path,
                latency_ms,
                payload_bytes,
                ok,
                error,
                deadline_expired,
                walk_incomplete,
                truncated
             FROM mcp_call_records
             ORDER BY seq DESC",
        )
        .map_err(|e| format!("inspector select prepare: {e}"))?;

    let rows = stmt
        .query_map([], |row| {
            let seq: i64 = row.get(0)?;
            let latency_ms: i64 = row.get(4)?;
            let payload_bytes: i64 = row.get(5)?;
            let ok: i64 = row.get(6)?;
            let deadline_expired: i64 = row.get(8)?;
            let walk_incomplete: i64 = row.get(9)?;
            let truncated: i64 = row.get(10)?;
            Ok(McpCallRecord {
                seq: u64::try_from(seq).unwrap_or(0),
                timestamp: row.get(1)?,
                tool_name: row.get(2)?,
                repo_path: row.get(3)?,
                latency_ms: u64::try_from(latency_ms).unwrap_or(0),
                payload_bytes: usize::try_from(payload_bytes).unwrap_or(0),
                ok: ok != 0,
                error: row.get(7)?,
                deadline_expired: deadline_expired != 0,
                walk_incomplete: walk_incomplete != 0,
                truncated: truncated != 0,
            })
        })
        .map_err(|e| format!("inspector select query: {e}"))?;

    let mut entries = Vec::new();
    for row in rows {
        entries.push(row.map_err(|e| format!("inspector row decode: {e}"))?);
    }

    Ok(Some((total_recorded, entries)))
}

fn build_snapshot(
    total_recorded: usize,
    newest_first_entries: &[McpCallRecord],
    tool_filter: Option<&str>,
    limit: Option<usize>,
) -> McpInspectorSnapshot {
    let filter_lower = tool_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let lim = limit
        .unwrap_or(DEFAULT_INSPECTOR_LIMIT)
        .clamp(1, DEFAULT_INSPECTOR_CAPACITY);

    let mut error_count = 0usize;
    let mut truncated_count = 0usize;
    let mut entries = Vec::new();

    for rec in newest_first_entries {
        if let Some(ref f) = filter_lower {
            if !rec.tool_name.to_ascii_lowercase().contains(f) {
                continue;
            }
        }
        if !rec.ok {
            error_count += 1;
        }
        if rec.truncated {
            truncated_count += 1;
        }
        if entries.len() < lim {
            entries.push(rec.clone());
        }
    }

    McpInspectorSnapshot {
        total_recorded,
        error_count,
        truncated_count,
        entries,
    }
}

fn build_stats(total_recorded: usize, retained_entries: &[McpCallRecord]) -> McpInspectorStats {
    let retained = retained_entries.len();
    let mut error_count = 0usize;
    let mut deadline_expired_count = 0usize;
    let mut walk_incomplete_count = 0usize;
    let mut truncated_count = 0usize;
    let mut total_latency: u64 = 0;
    let mut total_payload_bytes = 0usize;
    let mut latencies: Vec<u64> = Vec::with_capacity(retained);
    let mut by_tool: BTreeMap<String, ToolInspectorStats> = BTreeMap::new();

    for rec in retained_entries {
        if !rec.ok {
            error_count += 1;
        }
        if rec.deadline_expired {
            deadline_expired_count += 1;
        }
        if rec.walk_incomplete {
            walk_incomplete_count += 1;
        }
        if rec.truncated {
            truncated_count += 1;
        }
        total_latency = total_latency.saturating_add(rec.latency_ms);
        total_payload_bytes = total_payload_bytes.saturating_add(rec.payload_bytes);
        latencies.push(rec.latency_ms);

        let t = by_tool.entry(rec.tool_name.clone()).or_default();
        t.calls += 1;
        if !rec.ok {
            t.errors += 1;
        }
        t.avg_latency_ms = t.avg_latency_ms.saturating_add(rec.latency_ms);
        t.max_latency_ms = t.max_latency_ms.max(rec.latency_ms);
        t.total_payload_bytes = t.total_payload_bytes.saturating_add(rec.payload_bytes);
    }

    for t in by_tool.values_mut() {
        if t.calls > 0 {
            t.avg_latency_ms /= t.calls as u64;
        }
    }
    latencies.sort_unstable();
    let p95_latency_ms = if latencies.is_empty() {
        0
    } else {
        let idx = ((latencies.len() * 95).saturating_sub(1)) / 100;
        latencies[idx]
    };
    let avg_latency_ms = if retained > 0 {
        total_latency / (retained as u64)
    } else {
        0
    };

    McpInspectorStats {
        total_recorded,
        retained,
        error_count,
        deadline_expired_count,
        walk_incomplete_count,
        truncated_count,
        avg_latency_ms,
        p95_latency_ms,
        total_payload_bytes,
        by_tool,
    }
}

/// Inspects a tool payload before `budget::fit` moves it, extracting
/// `deadline_expired`, `walk_incomplete`, `truncated`, and `ok`.
pub fn extract_payload_flags(payload: &Value) -> McpPayloadFlags {
    let payload_ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let deadline_expired = has_truthy_flag(payload, "deadline_expired");
    let walk_incomplete = has_walk_incomplete(payload);
    let truncated = has_truthy_flag(payload, "truncated")
        || payload.get("result_truncation").is_some()
        || payload.get("bulletin_truncated").and_then(Value::as_bool) == Some(true)
        || payload.get("claims_truncated").and_then(Value::as_bool) == Some(true);
    McpPayloadFlags {
        payload_ok,
        deadline_expired,
        walk_incomplete,
        truncated,
    }
}

fn has_truthy_flag(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(map) => {
            if map.get(key).and_then(Value::as_bool) == Some(true) {
                return true;
            }
            map.values().any(|v| has_truthy_flag(v, key))
        }
        Value::Array(arr) => arr.iter().any(|v| has_truthy_flag(v, key)),
        _ => false,
    }
}

fn has_walk_incomplete(value: &Value) -> bool {
    let Some(w) = value.get("walk_incomplete") else {
        return false;
    };
    match w {
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        _ => false,
    }
}

/// Minimal hook called from `mcp::process_request` on successful `handle_tool_call`.
pub fn record_completed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    flags: McpPayloadFlags,
    envelope_response: &Value,
) {
    let is_error = envelope_response
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text_bytes = envelope_response
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .map_or(0, str::len);
    let error_msg = if is_error {
        envelope_response
            .get("content")
            .and_then(|c| c.get(0))
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
    } else {
        None
    };
    let truncated = flags.truncated
        || envelope_response
            .get("structuredContent")
            .is_some_and(|sc| {
                sc.get("result_truncation").is_some() || has_truthy_flag(sc, "truncated")
            });

    McpCallInspector::global().record(
        tool_name,
        repo_path,
        latency,
        text_bytes,
        flags.payload_ok && !is_error,
        error_msg,
        flags.deadline_expired,
        flags.walk_incomplete,
        truncated,
    );
}

/// Minimal hook called from `mcp::process_request` when `handle_tool_call` fails.
pub fn record_failed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    error_message: &str,
) {
    McpCallInspector::global().record(
        tool_name,
        repo_path,
        latency,
        error_message.len(),
        false,
        Some(error_message),
        false,
        false,
        false,
    );
}

/// Returns recent `waylode-mcp` tool invocations from the live ring buffer.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_recent(
    tool_filter: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorSnapshot, IpcError> {
    off_thread(move || Ok(McpCallInspector::global().snapshot(tool_filter.as_deref(), limit))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ring_buffer_evicts_oldest_at_capacity_and_filters_newest_first() {
        let insp = McpCallInspector::with_capacity(4);
        for i in 0..6 {
            insp.record(
                if i % 2 == 0 {
                    "waylode_insights"
                } else {
                    "devmap_impact"
                },
                Some("/tmp/repo".into()),
                Duration::from_millis(10 + i as u64),
                128 * (i + 1),
                i != 5,
                if i == 5 { Some("boom") } else { None },
                i == 3,
                i == 5,
                i == 4,
            );
        }

        let snap = insp.snapshot(None, None);
        assert_eq!(snap.total_recorded, 6);
        assert_eq!(snap.entries.len(), 4);
        // Oldest 2 (seq 1, 2) evicted; newest-first starts at seq 6.
        assert_eq!(snap.entries[0].seq, 6);
        assert_eq!(snap.entries[3].seq, 3);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 1);

        let filtered = insp.snapshot(Some("impact"), Some(10));
        assert_eq!(filtered.entries.len(), 2);
        assert!(filtered
            .entries
            .iter()
            .all(|e| e.tool_name == "devmap_impact"));

        let stats = insp.stats();
        assert_eq!(stats.retained, 4);
        assert_eq!(stats.deadline_expired_count, 1);
        assert_eq!(stats.walk_incomplete_count, 1);
        assert_eq!(stats.truncated_count, 1);
        assert_eq!(stats.by_tool.get("devmap_impact").unwrap().errors, 1);
    }

    #[test]
    fn extracts_nested_flags_and_scrubs_secrets_in_errors() {
        let payload = json!({
            "ok": true,
            "walk_incomplete": "cap_reached",
            "facets": {
                "sessions": { "ok": false, "deadline_expired": true, "truncated": true }
            }
        });
        let flags = extract_payload_flags(&payload);
        assert!(flags.payload_ok);
        assert!(flags.deadline_expired);
        assert!(flags.walk_incomplete);
        assert!(flags.truncated);

        let insp = McpCallInspector::with_capacity(8);
        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let rec = insp.record(
            "waylode_status",
            None,
            Duration::from_millis(5),
            42,
            false,
            Some(&format!("auth failed with {secret}")),
            false,
            false,
            false,
        );
        assert!(!rec.error.unwrap().contains(&secret));

        // Too short for a token's shape; the header is what makes it a secret.
        let rec = insp.record(
            "waylode_status",
            None,
            Duration::from_millis(5),
            42,
            false,
            Some("401 for Authorization: Bearer shorttok"),
            false,
            false,
            false,
        );
        let error = rec.error.unwrap();
        assert!(!error.contains("shorttok"));
    }

    #[test]
    fn sqlite_shared_store_bridges_two_inspector_instances_and_filters_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");

        let writer_a = McpCallInspector::with_sqlite_path(&db_path);
        let writer_b = McpCallInspector::with_sqlite_path(&db_path);
        let reader = McpCallInspector::with_sqlite_path(&db_path);

        // Reading before any writes must return an empty snapshot and not create the file.
        let empty = reader.snapshot(None, None);
        assert_eq!(empty.total_recorded, 0);
        assert!(empty.entries.is_empty());
        assert!(!db_path.exists());

        let r1 = writer_a.record(
            "waylode_insights",
            Some("/tmp/repo-a".into()),
            Duration::from_millis(12),
            256,
            true,
            None,
            false,
            false,
            false,
        );
        let r2 = writer_b.record(
            "devmap_Impact",
            Some("/tmp/repo-b".into()),
            Duration::from_millis(34),
            512,
            false,
            Some("timeout"),
            true,
            true,
            true,
        );
        let r3 = writer_a.record(
            "devmap_search",
            None,
            Duration::from_millis(7),
            128,
            true,
            None,
            false,
            false,
            true,
        );

        assert_eq!(r1.seq, 1);
        assert_eq!(r2.seq, 2);
        assert_eq!(r3.seq, 3);

        // Separate reader instance sees all records newest-first with exact counts.
        let snap = reader.snapshot(None, None);
        assert_eq!(snap.total_recorded, 3);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 2);
        assert_eq!(snap.entries.len(), 3);
        assert_eq!(snap.entries[0].seq, 3);
        assert_eq!(snap.entries[1].seq, 2);
        assert_eq!(snap.entries[2].seq, 1);
        assert_eq!(snap.entries[1].error.as_deref(), Some("timeout"));
        assert!(snap.entries[1].deadline_expired);
        assert!(snap.entries[1].walk_incomplete);

        // Case-insensitive substring filter on tool_name.
        let filtered = reader.snapshot(Some("IMPACT"), Some(10));
        assert_eq!(filtered.total_recorded, 3);
        assert_eq!(filtered.error_count, 1);
        assert_eq!(filtered.truncated_count, 1);
        assert_eq!(filtered.entries.len(), 1);
        assert_eq!(filtered.entries[0].tool_name, "devmap_Impact");

        let stats = reader.stats();
        assert_eq!(stats.total_recorded, 3);
        assert_eq!(stats.retained, 3);
        assert_eq!(stats.error_count, 1);
        assert_eq!(stats.truncated_count, 2);
        assert_eq!(stats.by_tool.get("devmap_Impact").unwrap().errors, 1);

        // Verify WAL journal mode is active on disk.
        let conn = Connection::open(&db_path).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn sqlite_ring_buffer_evicts_past_512_and_preserves_total_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let writer = McpCallInspector::with_sqlite_path(&db_path);
        let reader = McpCallInspector::with_sqlite_path(&db_path);

        let total = DEFAULT_INSPECTOR_CAPACITY + 15;
        for i in 0..total {
            writer.record(
                if i % 2 == 0 {
                    "waylode_insights"
                } else {
                    "devmap_search"
                },
                None,
                Duration::from_millis(5),
                64,
                i % 10 != 0,
                if i % 10 == 0 { Some("err") } else { None },
                false,
                false,
                i % 5 == 0,
            );
        }

        let snap = reader.snapshot(None, Some(DEFAULT_INSPECTOR_CAPACITY));
        assert_eq!(snap.total_recorded, total);
        assert_eq!(snap.entries.len(), DEFAULT_INSPECTOR_CAPACITY);
        assert_eq!(snap.entries[0].seq, total as u64);
        assert_eq!(
            snap.entries.last().unwrap().seq,
            (total - DEFAULT_INSPECTOR_CAPACITY + 1) as u64
        );

        let conn = Connection::open(&db_path).unwrap();
        let row_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM mcp_call_records", [], |r| r.get(0))
            .unwrap();
        assert_eq!(row_count as usize, DEFAULT_INSPECTOR_CAPACITY);
    }

    #[test]
    fn sqlite_redacts_secrets_in_error_and_repo_path_before_disk_write() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let insp = McpCallInspector::with_sqlite_path(&db_path);

        let secret_err = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let secret_repo = format!("{}_{}", "ghp", "9876543210zyxwvutsrqponmlkjihgfedcba");
        let rec = insp.record(
            "waylode_status",
            Some(format!("/tmp/{secret_repo}/repo")),
            Duration::from_millis(8),
            96,
            false,
            Some(&format!("token leak {secret_err}")),
            false,
            false,
            false,
        );

        assert!(!rec.error.as_deref().unwrap_or("").contains(&secret_err));
        assert!(!rec
            .repo_path
            .as_deref()
            .unwrap_or("")
            .contains(&secret_repo));

        let conn = Connection::open(&db_path).unwrap();
        let (stored_repo, stored_error): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT repo_path, error FROM mcp_call_records WHERE seq = ?1",
                params![rec.seq as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(!stored_error.unwrap_or_default().contains(&secret_err));
        assert!(!stored_repo.unwrap_or_default().contains(&secret_repo));
    }

    #[test]
    fn sqlite_fails_open_when_database_path_is_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file as the parent path fails directory creation on every OS.
        let blocking_file = dir.path().join("not_a_dir");
        std::fs::write(&blocking_file, b"blocker").unwrap();
        let unwritable_db = blocking_file.join("mcp_inspector.sqlite");

        let insp = McpCallInspector::with_sqlite_path(&unwritable_db);
        let rec = insp.record(
            "waylode_status",
            Some("/tmp/repo".into()),
            Duration::from_millis(3),
            32,
            true,
            None,
            false,
            false,
            false,
        );
        assert_eq!(rec.seq, 1);
        assert_eq!(rec.tool_name, "waylode_status");

        let snap = insp.snapshot(None, None);
        assert_eq!(snap.total_recorded, 1);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].tool_name, "waylode_status");
    }

    #[cfg(unix)]
    #[test]
    fn sqlite_fails_open_when_database_file_is_read_only() {
        use std::os::unix::fs::PermissionsExt;

        struct RestorePerm(PathBuf, u32);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        std::fs::write(&db_path, b"").unwrap();
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let _restore = RestorePerm(db_path.clone(), 0o600);

        let insp = McpCallInspector::with_sqlite_path(&db_path);
        let rec = insp.record(
            "waylode_insights",
            None,
            Duration::from_millis(4),
            64,
            true,
            None,
            false,
            false,
            false,
        );
        assert_eq!(rec.seq, 1);
        assert_eq!(rec.tool_name, "waylode_insights");

        let snap = insp.snapshot(None, None);
        assert_eq!(snap.total_recorded, 1);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].tool_name, "waylode_insights");
    }

    #[test]
    fn sqlite_write_lock_held_elsewhere_keeps_the_record_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let holder = Connection::open(&db_path).unwrap();
        crate::engine::sqlite_wal::enter_wal(&holder, INSPECTOR_WAL_PATIENCE).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();

        let insp = McpCallInspector::with_sqlite_path(&db_path);
        let record = |tool: &str| {
            insp.record(
                tool,
                None,
                Duration::from_millis(4),
                64,
                true,
                None,
                false,
                false,
                false,
            )
        };
        record("waylode_insights");
        let snap = insp.snapshot(None, None);
        assert_eq!(snap.total_recorded, 1);
        assert_eq!(snap.entries[0].tool_name, "waylode_insights");

        // Once the lock clears, the next call reaches the shared store.
        holder.execute_batch("ROLLBACK;").unwrap();
        record("waylode_status");
        let shared = McpCallInspector::with_sqlite_path(&db_path).snapshot(None, None);
        assert_eq!(shared.total_recorded, 1);
        assert_eq!(shared.entries[0].tool_name, "waylode_status");
    }

    fn record_ok(insp: &McpCallInspector, tool: &str) -> McpCallRecord {
        let at = Duration::from_millis(1);
        insp.record(tool, None, at, 8, true, None, false, false, false)
    }

    /// Puts a table only this connection can see on the held connection.
    fn mark_held(insp: &McpCallInspector) {
        let guard = insp.state.lock().unwrap();
        let held = guard.store.as_ref().expect("the store is held");
        held.conn
            .execute_batch("CREATE TEMP TABLE held_mark(x);")
            .unwrap();
    }

    /// Whether the held connection is the one [`mark_held`] marked.
    fn still_marked(insp: &McpCallInspector) -> bool {
        let guard = insp.state.lock().unwrap();
        guard.store.as_ref().is_some_and(|held| {
            held.conn
                .query_row("SELECT COUNT(*) FROM temp.held_mark", [], |r| {
                    r.get::<_, i64>(0)
                })
                .is_ok()
        })
    }

    #[test]
    fn sqlite_store_stays_open_between_calls_and_other_readers_see_each_one() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let insp = McpCallInspector::with_sqlite_path(&db_path);
        assert_eq!(record_ok(&insp, "waylode_status").seq, 1);
        mark_held(&insp);
        for expected in 2..=5 {
            assert_eq!(record_ok(&insp, "waylode_status").seq, expected);
            let other = McpCallInspector::with_sqlite_path(&db_path).snapshot(None, None);
            assert_eq!(other.total_recorded as u64, expected);
        }
        assert!(still_marked(&insp), "a call reopened the store");
    }

    #[test]
    fn sqlite_store_changed_by_a_newer_version_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let insp = McpCallInspector::with_sqlite_path(&db_path);
        record_ok(&insp, "waylode_status");
        let newer = Connection::open(&db_path).unwrap();
        newer
            .pragma_update(None, "user_version", INSPECTOR_SCHEMA_VERSION + 1)
            .unwrap();
        // Refused on the held connection, and again by the open that follows.
        record_ok(&insp, "waylode_insights");
        record_ok(&insp, "waylode_insights");
        let rows: i64 = newer
            .query_row("SELECT COUNT(*) FROM mcp_call_records", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(insp.state.lock().unwrap().total_recorded, 2);
    }

    /// Each of these was checked on every call while the store was opened per
    /// call, so a held connection must not outlive any of them.
    #[cfg(unix)]
    #[test]
    fn sqlite_store_is_checked_again_when_its_files_change() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let open_up = |path: &Path, to: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(to)).unwrap()
        };
        let fresh = || {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("state").join("mcp_inspector.sqlite");
            let insp = McpCallInspector::with_sqlite_path(&db_path);
            record_ok(&insp, "waylode_status");
            mark_held(&insp);
            (dir, db_path, insp)
        };

        // Opened up to other users: made private again.
        let (_dir, db_path, insp) = fresh();
        open_up(&db_path, 0o644);
        assert_eq!(record_ok(&insp, "waylode_status").seq, 2);
        assert_eq!(mode(&db_path), 0o600);
        assert!(!still_marked(&insp));

        let (_dir, db_path, insp) = fresh();
        open_up(db_path.parent().unwrap(), 0o755);
        assert_eq!(record_ok(&insp, "waylode_status").seq, 2);
        assert_eq!(mode(db_path.parent().unwrap()), 0o700);

        // Removed: recorded in a new store, not in the unlinked one.
        let (_dir, db_path, insp) = fresh();
        for suffix in ["", "-wal", "-shm"] {
            std::fs::remove_file(with_suffix(&db_path, suffix)).unwrap();
        }
        assert_eq!(record_ok(&insp, "waylode_insights").seq, 1);
        let shared = McpCallInspector::with_sqlite_path(&db_path).snapshot(None, None);
        assert_eq!(shared.entries.len(), 1);
        assert_eq!(shared.entries[0].tool_name, "waylode_insights");

        // Replaced by a link: refused, and the target is left alone.
        let (dir, db_path, insp) = fresh();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, b"not the store").unwrap();
        std::fs::remove_file(&db_path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &db_path).unwrap();
        record_ok(&insp, "waylode_insights");
        assert_eq!(insp.state.lock().unwrap().total_recorded, 1);
        assert!(insp.state.lock().unwrap().store.is_none());
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"not the store");
    }

    #[cfg(unix)]
    #[test]
    fn sqlite_store_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state").join("mcp_inspector.sqlite");
        let insp = McpCallInspector::with_sqlite_path(&db_path);
        insp.record(
            "waylode_status",
            None,
            Duration::from_millis(1),
            8,
            true,
            None,
            false,
            false,
            false,
        );
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&db_path), 0o600);
        assert_eq!(mode(db_path.parent().unwrap()), 0o700);
    }
}
