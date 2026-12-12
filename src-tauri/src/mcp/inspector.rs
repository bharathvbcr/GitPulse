//! Live MCP Call Inspector bounded ring buffer and shared SQLite WAL sink.
//!
//! Records recent `waylode-mcp` tool invocations in both a process-local
//! fixed-capacity (512-entry) ring buffer and a shared, user-private SQLite WAL
//! database under the Waylode profile directory (`0700` directory, `0600`
//! database file) so the desktop inspector sees calls from standalone
//! `waylode-mcp` processes even when opened later.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use rusqlite::{params, Connection, OpenFlags};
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
/// Shared SQLite WAL database filename under the Waylode profile directory.
pub const WAL_DB_FILENAME: &str = "mcp_inspector.sqlite";
/// Maximum number of telemetry rows retained in the shared SQLite WAL table.
pub const WAL_RETENTION_CAP: usize = 2_000;
/// Periodic pruning stride: prune once every N inserted rows.
pub const WAL_PRUNE_STRIDE: u64 = 64;
/// Short busy timeout so telemetry writes never stall MCP tool responses.
pub const WAL_BUSY_TIMEOUT: Duration = Duration::from_millis(50);

const WAL_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_calls (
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
CREATE INDEX IF NOT EXISTS idx_mcp_calls_tool_seq ON mcp_calls(tool_name, seq DESC);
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
}

/// Thread-safe bounded ring buffer for MCP tool call telemetry.
pub struct McpCallInspector {
    seq: AtomicU64,
    state: Mutex<RingState>,
}

impl McpCallInspector {
    /// Creates a ring buffer retaining at most `capacity` (minimum 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(RingState {
                capacity: cap,
                total_recorded: 0,
                entries: VecDeque::with_capacity(cap),
            }),
        }
    }

    /// Process-wide singleton ring buffer (512-entry capacity).
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpCallInspector> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::with_capacity(DEFAULT_INSPECTOR_CAPACITY))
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
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let timestamp = ids::iso8601_utc(ids::now_millis());
        let sanitized_error = error.map(dc_redact::redact_secrets);
        let sanitized_repo = repo_path.map(|r| dc_redact::redact_secrets(&r));
        let record = McpCallRecord {
            seq,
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

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.entries.len() >= guard.capacity {
            guard.entries.pop_front();
        }
        guard.total_recorded += 1;
        guard.entries.push_back(record.clone());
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

        for rec in guard.entries.iter().rev() {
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
            total_recorded: guard.total_recorded,
            error_count,
            truncated_count,
            entries,
        }
    }

    /// Computes summary latency & flag statistics across retained entries.
    pub fn stats(&self) -> McpInspectorStats {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let retained = guard.entries.len();
        let mut error_count = 0usize;
        let mut deadline_expired_count = 0usize;
        let mut walk_incomplete_count = 0usize;
        let mut truncated_count = 0usize;
        let mut total_latency: u64 = 0;
        let mut total_payload_bytes = 0usize;
        let mut latencies: Vec<u64> = Vec::with_capacity(retained);
        let mut by_tool: BTreeMap<String, ToolInspectorStats> = BTreeMap::new();

        for rec in &guard.entries {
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
            total_recorded: guard.total_recorded,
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

/// Shared, user-private SQLite WAL telemetry store for cross-process MCP call
/// observability.
///
/// Standalone `waylode-mcp` processes append redacted [`McpCallRecord`] rows
/// here and the desktop inspector queries them newest-first without needing a
/// background daemon.
pub struct McpTelemetryStore {
    conn: Connection,
    retention_cap: usize,
    prune_stride: u64,
}

impl McpTelemetryStore {
    /// Opens (or creates) the shared telemetry WAL database at `path` with the
    /// default retention cap ([`WAL_RETENTION_CAP`]) and pruning stride
    /// ([`WAL_PRUNE_STRIDE`]).
    ///
    /// Enforces a `0700` symlink-free parent directory and a `0600` non-symlink
    /// database file on Unix before SQLite opens it.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_retention(path, WAL_RETENTION_CAP, WAL_PRUNE_STRIDE)
    }

    /// Opens (or creates) the shared telemetry WAL database at `path` with
    /// explicit retention cap and periodic pruning stride.
    pub fn open_with_retention(
        path: &Path,
        retention_cap: usize,
        prune_stride: u64,
    ) -> Result<Self, String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("telemetry path has no parent directory: {}", path.display()))?;
        #[cfg(unix)]
        crate::local_socket::private_dir(parent)?;
        #[cfg(not(unix))]
        crate::fs_entry::ensure_private_dir(parent)?;
        crate::fs_entry::precreate_private_file(path)?;

        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open {}: {e}", path.display()))?;
        conn.busy_timeout(WAL_BUSY_TIMEOUT)
            .map_err(|e| format!("busy_timeout: {e}"))?;
        let _: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(|e| format!("journal_mode: {e}"))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous: {e}"))?;
        conn.execute_batch(WAL_SCHEMA)
            .map_err(|e| format!("schema: {e}"))?;

        Ok(Self {
            conn,
            retention_cap: retention_cap.max(1),
            prune_stride: prune_stride.max(1),
        })
    }

    /// Redacts secrets in `repo_path` and `error` and appends one record to the
    /// shared WAL table, pruning entries beyond `retention_cap` every
    /// `prune_stride` inserts while preserving a strictly monotonic `seq`.
    pub fn append(&mut self, record: &McpCallRecord) -> Result<u64, String> {
        let sanitized_repo = record.repo_path.as_deref().map(dc_redact::redact_secrets);
        let sanitized_error = record.error.as_deref().map(dc_redact::redact_secrets);
        let latency_ms = i64::try_from(record.latency_ms).unwrap_or(i64::MAX);
        let payload_bytes = i64::try_from(record.payload_bytes).unwrap_or(i64::MAX);

        self.conn
            .execute(
                "INSERT INTO mcp_calls (
                    timestamp, tool_name, repo_path, latency_ms, payload_bytes,
                    ok, error, deadline_expired, walk_incomplete, truncated
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    &record.timestamp,
                    &record.tool_name,
                    sanitized_repo,
                    latency_ms,
                    payload_bytes,
                    i64::from(record.ok),
                    sanitized_error,
                    i64::from(record.deadline_expired),
                    i64::from(record.walk_incomplete),
                    i64::from(record.truncated),
                ],
            )
            .map_err(|e| format!("insert mcp_calls: {e}"))?;

        let seq = u64::try_from(self.conn.last_insert_rowid()).unwrap_or(0);
        if seq > 0 && seq % self.prune_stride == 0 {
            let cap = i64::try_from(self.retention_cap).unwrap_or(i64::MAX);
            if let Err(err) = self.conn.execute(
                "DELETE FROM mcp_calls
                 WHERE seq <= (
                     SELECT seq FROM mcp_calls
                     ORDER BY seq DESC
                     LIMIT 1 OFFSET ?1
                 )",
                params![cap],
            ) {
                log::debug!("mcp inspector WAL prune skipped: {err}");
            }
        }
        Ok(seq)
    }

    /// Queries recent calls newest-first with optional case-insensitive
    /// substring `tool_filter` and `limit`, matching the [`McpInspectorSnapshot`]
    /// wire contract.
    pub fn snapshot(
        &self,
        tool_filter: Option<&str>,
        limit: Option<usize>,
    ) -> Result<McpInspectorSnapshot, String> {
        let filter_lower = tool_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let lim = limit
            .unwrap_or(DEFAULT_INSPECTOR_LIMIT)
            .clamp(1, WAL_RETENTION_CAP);

        let total_recorded: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(
                    (SELECT seq FROM sqlite_sequence WHERE name = 'mcp_calls'),
                    (SELECT MAX(seq) FROM mcp_calls),
                    0
                )",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("query total_recorded: {e}"))?;

        let (error_count, truncated_count): (i64, i64) = match filter_lower.as_deref() {
            Some(filter) => self
                .conn
                .query_row(
                    "SELECT
                        COALESCE(SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN truncated != 0 THEN 1 ELSE 0 END), 0)
                     FROM mcp_calls
                     WHERE instr(lower(tool_name), ?1) > 0",
                    params![filter],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|e| format!("query filtered counts: {e}"))?,
            None => self
                .conn
                .query_row(
                    "SELECT
                        COALESCE(SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN truncated != 0 THEN 1 ELSE 0 END), 0)
                     FROM mcp_calls",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|e| format!("query counts: {e}"))?,
        };

        let lim_i64 = i64::try_from(lim).unwrap_or(i64::MAX);
        let mut entries = Vec::new();
        let row_mapper = |row: &rusqlite::Row<'_>| -> rusqlite::Result<McpCallRecord> {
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
        };

        match filter_lower.as_deref() {
            Some(filter) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT seq, timestamp, tool_name, repo_path, latency_ms,
                                payload_bytes, ok, error, deadline_expired,
                                walk_incomplete, truncated
                         FROM mcp_calls
                         WHERE instr(lower(tool_name), ?1) > 0
                         ORDER BY seq DESC
                         LIMIT ?2",
                    )
                    .map_err(|e| format!("prepare filtered entries: {e}"))?;
                let rows = stmt
                    .query_map(params![filter, lim_i64], row_mapper)
                    .map_err(|e| format!("query filtered entries: {e}"))?;
                for row in rows {
                    entries.push(row.map_err(|e| format!("read entry: {e}"))?);
                }
            }
            None => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT seq, timestamp, tool_name, repo_path, latency_ms,
                                payload_bytes, ok, error, deadline_expired,
                                walk_incomplete, truncated
                         FROM mcp_calls
                         ORDER BY seq DESC
                         LIMIT ?1",
                    )
                    .map_err(|e| format!("prepare entries: {e}"))?;
                let rows = stmt
                    .query_map(params![lim_i64], row_mapper)
                    .map_err(|e| format!("query entries: {e}"))?;
                for row in rows {
                    entries.push(row.map_err(|e| format!("read entry: {e}"))?);
                }
            }
        }

        Ok(McpInspectorSnapshot {
            total_recorded: usize::try_from(total_recorded).unwrap_or(0),
            error_count: usize::try_from(error_count).unwrap_or(0),
            truncated_count: usize::try_from(truncated_count).unwrap_or(0),
            entries,
        })
    }
}

fn shared_wal_path() -> Option<PathBuf> {
    crate::browser::profile_dir().map(|dir| dir.join(WAL_DB_FILENAME))
}

fn shared_wal_cache() -> &'static Mutex<Option<(PathBuf, McpTelemetryStore)>> {
    static CACHE: OnceLock<Mutex<Option<(PathBuf, McpTelemetryStore)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Appends `record` to the shared SQLite WAL database under the Waylode profile
/// directory. Never fails or blocks the caller if the store is locked or
/// unwritable; failures are logged at `debug` level.
fn persist_to_shared_wal(record: &McpCallRecord) {
    let Some(path) = shared_wal_path() else {
        log::debug!("mcp inspector WAL skipped: no Waylode profile directory");
        return;
    };
    let mut guard = shared_wal_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let needs_open = match guard.as_ref() {
        Some((cached_path, _)) => cached_path != &path,
        None => true,
    };
    if needs_open {
        match McpTelemetryStore::open(&path) {
            Ok(store) => *guard = Some((path.clone(), store)),
            Err(err) => {
                log::debug!("mcp inspector WAL open failed ({}): {err}", path.display());
                *guard = None;
                return;
            }
        }
    }
    if let Some((_, store)) = guard.as_mut() {
        if let Err(err) = store.append(record) {
            log::debug!(
                "mcp inspector WAL append failed ({}): {err}",
                path.display()
            );
            *guard = None;
        }
    }
}

/// Queries recent `waylode-mcp` calls from the shared SQLite WAL store, falling
/// back to the process-local ring buffer if the shared store does not exist yet
/// or cannot be read.
pub fn recent_snapshot(tool_filter: Option<&str>, limit: Option<usize>) -> McpInspectorSnapshot {
    if let Some(path) = shared_wal_path() {
        if path.exists() {
            match McpTelemetryStore::open(&path)
                .and_then(|store| store.snapshot(tool_filter, limit))
            {
                Ok(snapshot) => return snapshot,
                Err(err) => {
                    log::warn!(
                        "mcp inspector WAL read failed ({}): {err}; falling back to ring buffer",
                        path.display()
                    );
                }
            }
        }
    }
    McpCallInspector::global().snapshot(tool_filter, limit)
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

    let record = McpCallInspector::global().record(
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
    persist_to_shared_wal(&record);
}

/// Minimal hook called from `mcp::process_request` when `handle_tool_call` fails.
pub fn record_failed_call(
    tool_name: &str,
    repo_path: Option<String>,
    latency: Duration,
    error_message: &str,
) {
    let record = McpCallInspector::global().record(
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
    persist_to_shared_wal(&record);
}

/// Returns recent `waylode-mcp` tool invocations from the shared SQLite WAL store.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_recent(
    tool_filter: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorSnapshot, IpcError> {
    off_thread(move || Ok(recent_snapshot(tool_filter.as_deref(), limit))).await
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
    }

    #[test]
    fn wal_store_persists_redacted_records_across_fresh_readers_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let db_path = profile.join(WAL_DB_FILENAME);

        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        {
            let mut writer = McpTelemetryStore::open(&db_path).unwrap();
            let rec1 = McpCallRecord {
                seq: 1,
                timestamp: "2026-09-01T12:00:00.000Z".into(),
                tool_name: "waylode_insights".into(),
                repo_path: Some(format!("/tmp/repo/{secret}")),
                latency_ms: 12,
                payload_bytes: 512,
                ok: true,
                error: None,
                deadline_expired: false,
                walk_incomplete: false,
                truncated: true,
            };
            let rec2 = McpCallRecord {
                seq: 2,
                timestamp: "2026-09-01T12:00:01.000Z".into(),
                tool_name: "devmap_impact".into(),
                repo_path: Some("/tmp/repo".into()),
                latency_ms: 34,
                payload_bytes: 256,
                ok: false,
                error: Some(format!("token leaked: {secret}")),
                deadline_expired: true,
                walk_incomplete: false,
                truncated: false,
            };
            assert_eq!(writer.append(&rec1).unwrap(), 1);
            assert_eq!(writer.append(&rec2).unwrap(), 2);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "profile dir must be 0700");
            assert_eq!(file_mode, 0o600, "WAL db file must be 0600");
        }

        // Fresh reader (simulating desktop app opening after waylode-mcp exits).
        let reader = McpTelemetryStore::open(&db_path).unwrap();
        let snap = reader.snapshot(None, Some(10)).unwrap();
        assert_eq!(snap.total_recorded, 2);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 1);
        assert_eq!(snap.entries.len(), 2);
        // Newest first.
        assert_eq!(snap.entries[0].seq, 2);
        assert_eq!(snap.entries[0].tool_name, "devmap_impact");
        assert!(!snap.entries[0].ok);
        assert!(snap.entries[0].deadline_expired);
        assert!(!snap.entries[0].error.as_deref().unwrap().contains(&secret));
        assert_eq!(snap.entries[1].seq, 1);
        assert_eq!(snap.entries[1].tool_name, "waylode_insights");
        assert!(!snap.entries[1]
            .repo_path
            .as_deref()
            .unwrap()
            .contains(&secret));

        // Case-insensitive substring filter.
        let filtered = reader.snapshot(Some("IMPACT"), Some(10)).unwrap();
        assert_eq!(filtered.total_recorded, 2);
        assert_eq!(filtered.error_count, 1);
        assert_eq!(filtered.truncated_count, 0);
        assert_eq!(filtered.entries.len(), 1);
        assert_eq!(filtered.entries[0].tool_name, "devmap_impact");

        // Verify the raw secret bytes never landed on disk in the SQLite file.
        let raw_bytes = std::fs::read(&db_path).unwrap();
        assert!(
            !raw_bytes
                .windows(secret.len())
                .any(|w| w == secret.as_bytes()),
            "raw secret must not be persisted in SQLite file"
        );
    }

    #[test]
    fn wal_store_bounds_retention_and_keeps_seq_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("profile").join(WAL_DB_FILENAME);
        let mut store = McpTelemetryStore::open_with_retention(&db_path, 20, 5).unwrap();

        let mut last_seq = 0;
        for i in 0..55u64 {
            let rec = McpCallRecord {
                seq: 0,
                timestamp: format!("2026-09-01T12:00:{:02}.000Z", i % 60),
                tool_name: "waylode_status".into(),
                repo_path: None,
                latency_ms: i,
                payload_bytes: 64,
                ok: true,
                error: None,
                deadline_expired: false,
                walk_incomplete: false,
                truncated: false,
            };
            let seq = store.append(&rec).unwrap();
            assert!(seq > last_seq, "seq must be strictly monotonic");
            last_seq = seq;
        }
        assert_eq!(last_seq, 55);

        let snap = store.snapshot(None, Some(100)).unwrap();
        assert_eq!(snap.total_recorded, 55);
        assert_eq!(snap.entries.len(), 20);
        assert_eq!(snap.entries[0].seq, 55);
        assert_eq!(snap.entries[19].seq, 36);
    }

    #[test]
    fn wal_store_handles_concurrent_writers_without_errors() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("profile").join(WAL_DB_FILENAME);
        // Pre-initialize schema once to avoid concurrent initial creation race.
        let _ = McpTelemetryStore::open_with_retention(&db_path, 100, 10).unwrap();

        let mut handles = Vec::new();
        for t in 0..4u64 {
            let path = db_path.clone();
            handles.push(std::thread::spawn(move || {
                let mut store = McpTelemetryStore::open_with_retention(&path, 100, 10).unwrap();
                for i in 0..35u64 {
                    let rec = McpCallRecord {
                        seq: 0,
                        timestamp: "2026-09-01T12:00:00.000Z".into(),
                        tool_name: format!("tool_{t}"),
                        repo_path: None,
                        latency_ms: i,
                        payload_bytes: 128,
                        ok: true,
                        error: None,
                        deadline_expired: false,
                        walk_incomplete: false,
                        truncated: false,
                    };
                    let _ = store.append(&rec);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let reader = McpTelemetryStore::open(&db_path).unwrap();
        let snap = reader.snapshot(None, Some(200)).unwrap();
        assert!(snap.total_recorded > 0);
        // Row count bounded by retention_cap + at most (prune_stride - 1) between prunes.
        assert!(snap.entries.len() <= 110, "len = {}", snap.entries.len());
    }

    #[test]
    fn record_hooks_persist_to_profile_wal_and_survive_unwritable_path() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("waylode_profile");

        crate::browser::TEST_PROFILE.with(|slot| *slot.borrow_mut() = Some(profile.clone()));
        let envelope = json!({
            "content": [{"type": "text", "text": "{\"ok\":true}"}],
            "isError": false
        });
        record_completed_call(
            "waylode_insights",
            Some("/tmp/demo".into()),
            Duration::from_millis(7),
            McpPayloadFlags {
                payload_ok: true,
                deadline_expired: false,
                walk_incomplete: false,
                truncated: false,
            },
            &envelope,
        );
        record_failed_call(
            "waylode_broken",
            Some("/tmp/demo".into()),
            Duration::from_millis(3),
            "simulated failure",
        );

        let snap = recent_snapshot(None, Some(10));
        assert_eq!(snap.total_recorded, 2);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.entries[0].tool_name, "waylode_broken");
        assert_eq!(snap.entries[1].tool_name, "waylode_insights");

        // Point TEST_PROFILE at a regular file so WAL open fails; hooks must not panic.
        let blocker = dir.path().join("not_a_dir");
        std::fs::write(&blocker, "blocked").unwrap();
        crate::browser::TEST_PROFILE.with(|slot| *slot.borrow_mut() = Some(blocker));
        record_failed_call("waylode_unwritable", None, Duration::from_millis(1), "err");
        crate::browser::TEST_PROFILE.with(|slot| *slot.borrow_mut() = None);
    }
}
