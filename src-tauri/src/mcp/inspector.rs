//! Live MCP Call Inspector bounded ring buffer backed by shared WAL SQLite.
//!
//! Records recent `waylode-mcp` tool invocations in a fixed-capacity (512-entry)
//! WAL SQLite table shared between `waylode-mcp` and the desktop GUI, with an
//! automatic fallback to a process-local ring buffer if SQLite is unavailable.
//! Each entry stores timestamp, tool name, repo path, latency_ms, payload_bytes,
//! ok/error status, and `deadline_expired` / `walk_incomplete` / `truncated` flags.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::sqlite_wal;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use crate::tool_config;
use rusqlite::{params, Connection, TransactionBehavior};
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
/// Busy timeout and WAL-switch patience for concurrent `waylode-mcp` writers.
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
/// Shared SQLite file stored under Waylode's cache directory.
const INSPECTOR_DB_FILENAME: &str = "mcp_inspector.sqlite";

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

/// Thread-safe bounded ring buffer for MCP tool call telemetry, optionally
/// backed by a shared WAL SQLite database for cross-process visibility.
pub struct McpCallInspector {
    capacity: usize,
    seq: AtomicU64,
    state: Mutex<RingState>,
    db_path: Option<PathBuf>,
    db_conn: Mutex<Option<Connection>>,
}

fn default_inspector_db_path() -> Option<PathBuf> {
    tool_config::default_cache_dir()
        .or_else(tool_config::default_config_dir)
        .map(|dir| dir.join(INSPECTOR_DB_FILENAME))
}

fn open_inspector_db(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(err)));
        }
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    sqlite_wal::enter_wal(&conn, SQLITE_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mcp_inspector_calls (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp TEXT NOT NULL,
            tool_name TEXT NOT NULL,
            repo_path TEXT,
            latency_ms INTEGER NOT NULL,
            payload_bytes INTEGER NOT NULL,
            ok INTEGER NOT NULL,
            error TEXT,
            deadline_expired INTEGER NOT NULL,
            walk_incomplete INTEGER NOT NULL,
            truncated INTEGER NOT NULL
        );",
    )?;
    Ok(conn)
}

fn load_sqlite_entries(conn: &Connection) -> rusqlite::Result<(usize, Vec<McpCallRecord>)> {
    let total_recorded: i64 = conn.query_row(
        "SELECT COALESCE(
            (SELECT seq FROM sqlite_sequence WHERE name = 'mcp_inspector_calls'),
            (SELECT MAX(seq) FROM mcp_inspector_calls),
            0
        )",
        [],
        |row| row.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT seq, timestamp, tool_name, repo_path, latency_ms, payload_bytes,
                ok, error, deadline_expired, walk_incomplete, truncated
         FROM mcp_inspector_calls
         ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(McpCallRecord {
            seq: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
            timestamp: row.get(1)?,
            tool_name: row.get(2)?,
            repo_path: row.get(3)?,
            latency_ms: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
            payload_bytes: usize::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
            ok: row.get::<_, i64>(6)? != 0,
            error: row.get(7)?,
            deadline_expired: row.get::<_, i64>(8)? != 0,
            walk_incomplete: row.get::<_, i64>(9)? != 0,
            truncated: row.get::<_, i64>(10)? != 0,
        })
    })?;
    let mut entries = Vec::new();
    for row in rows {
        entries.push(row?);
    }
    Ok((usize::try_from(total_recorded).unwrap_or(0), entries))
}

fn compute_snapshot<'a, I>(
    total_recorded: usize,
    newest_first: I,
    tool_filter: Option<&str>,
    limit: Option<usize>,
) -> McpInspectorSnapshot
where
    I: IntoIterator<Item = &'a McpCallRecord>,
{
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

    for rec in newest_first {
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

fn compute_stats<'a, I>(total_recorded: usize, retained_entries: I) -> McpInspectorStats
where
    I: IntoIterator<Item = &'a McpCallRecord>,
{
    let mut retained = 0usize;
    let mut error_count = 0usize;
    let mut deadline_expired_count = 0usize;
    let mut walk_incomplete_count = 0usize;
    let mut truncated_count = 0usize;
    let mut total_latency: u64 = 0;
    let mut total_payload_bytes = 0usize;
    let mut latencies: Vec<u64> = Vec::new();
    let mut by_tool: BTreeMap<String, ToolInspectorStats> = BTreeMap::new();

    for rec in retained_entries {
        retained += 1;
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

impl McpCallInspector {
    /// Creates an in-memory ring buffer retaining at most `capacity` (minimum 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_optional_sqlite_path(None, capacity)
    }

    /// Creates an inspector backed by a shared WAL SQLite database at `db_path`,
    /// retaining at most `capacity` (minimum 1) rows and falling back to the
    /// in-memory ring buffer if SQLite cannot be opened or written.
    pub fn with_sqlite_path(db_path: PathBuf, capacity: usize) -> Self {
        Self::with_optional_sqlite_path(Some(db_path), capacity)
    }

    fn with_optional_sqlite_path(db_path: Option<PathBuf>, capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            seq: AtomicU64::new(1),
            state: Mutex::new(RingState {
                capacity: cap,
                total_recorded: 0,
                entries: VecDeque::with_capacity(cap),
            }),
            db_path,
            db_conn: Mutex::new(None),
        }
    }

    /// Process-wide singleton backed by `mcp_inspector.sqlite` (512-entry capacity),
    /// falling back to an in-memory ring buffer if the cache/config directory or
    /// database is unavailable.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpCallInspector> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            Self::with_optional_sqlite_path(default_inspector_db_path(), DEFAULT_INSPECTOR_CAPACITY)
        })
    }

    fn with_sqlite<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Option<T> {
        let path = self.db_path.as_deref()?;
        let mut guard = self
            .db_conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            match open_inspector_db(path) {
                Ok(conn) => *guard = Some(conn),
                Err(err) => {
                    log::warn!(
                        "mcp inspector sqlite open failed ({}); falling back to in-memory ring buffer: {err}",
                        path.display()
                    );
                    return None;
                }
            }
        }
        let result = guard.as_mut().map(f)?;
        match result {
            Ok(val) => Some(val),
            Err(err) => {
                log::warn!(
                    "mcp inspector sqlite operation failed ({}); falling back to in-memory ring buffer: {err}",
                    path.display()
                );
                *guard = None;
                None
            }
        }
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
        let latency_ms = latency.as_millis() as u64;
        let sanitized_error = error.map(dc_redact::redact_secrets);
        let sanitized_repo = repo_path.map(|r| dc_redact::redact_secrets(&r));

        if let Some(seq) = self.with_sqlite(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO mcp_inspector_calls (
                    timestamp, tool_name, repo_path, latency_ms, payload_bytes,
                    ok, error, deadline_expired, walk_incomplete, truncated
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    &timestamp,
                    tool_name,
                    sanitized_repo.as_deref(),
                    i64::try_from(latency_ms).unwrap_or(i64::MAX),
                    i64::try_from(payload_bytes).unwrap_or(i64::MAX),
                    i64::from(ok),
                    sanitized_error.as_deref(),
                    i64::from(deadline_expired),
                    i64::from(walk_incomplete),
                    i64::from(truncated),
                ],
            )?;
            let seq = u64::try_from(tx.last_insert_rowid()).unwrap_or(0);
            tx.execute(
                "DELETE FROM mcp_inspector_calls
                 WHERE seq NOT IN (
                     SELECT seq FROM mcp_inspector_calls
                     ORDER BY seq DESC
                     LIMIT ?1
                 )",
                params![i64::try_from(self.capacity).unwrap_or(i64::MAX)],
            )?;
            tx.commit()?;
            Ok(seq)
        }) {
            return McpCallRecord {
                seq,
                timestamp,
                tool_name: tool_name.to_string(),
                repo_path: sanitized_repo,
                latency_ms,
                payload_bytes,
                ok,
                error: sanitized_error,
                deadline_expired,
                walk_incomplete,
                truncated,
            };
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let record = McpCallRecord {
            seq,
            timestamp,
            tool_name: tool_name.to_string(),
            repo_path: sanitized_repo,
            latency_ms,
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
        if let Some((total_recorded, entries)) = self.with_sqlite(|conn| load_sqlite_entries(conn))
        {
            return compute_snapshot(total_recorded, entries.iter().rev(), tool_filter, limit);
        }

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        compute_snapshot(
            guard.total_recorded,
            guard.entries.iter().rev(),
            tool_filter,
            limit,
        )
    }

    /// Computes summary latency & flag statistics across retained entries.
    pub fn stats(&self) -> McpInspectorStats {
        if let Some((total_recorded, entries)) = self.with_sqlite(|conn| load_sqlite_entries(conn))
        {
            return compute_stats(total_recorded, entries.iter());
        }

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        compute_stats(guard.total_recorded, guard.entries.iter())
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

/// Returns recent `waylode-mcp` tool invocations from the shared WAL SQLite store.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_recent(
    tool_filter: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorSnapshot, IpcError> {
    off_thread(move || Ok(McpCallInspector::global().snapshot(tool_filter.as_deref(), limit))).await
}

/// Returns aggregate latency and per-tool metrics from the shared WAL SQLite store.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mcp_inspector_stats() -> Result<McpInspectorStats, IpcError> {
    off_thread(move || Ok(McpCallInspector::global().stats())).await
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
    fn sqlite_persists_records_across_separate_connections() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");

        // Simulates standalone waylode-mcp writing calls and the GUI reading them.
        let writer = McpCallInspector::with_sqlite_path(db_path.clone(), 64);
        let reader = McpCallInspector::with_sqlite_path(db_path.clone(), 64);

        let empty = reader.snapshot(None, None);
        assert_eq!(empty.total_recorded, 0);
        assert!(empty.entries.is_empty());

        writer.record(
            "waylode_insights",
            Some("/tmp/repo-a".into()),
            Duration::from_millis(42),
            1024,
            true,
            None,
            false,
            false,
            false,
        );
        writer.record(
            "devmap_impact",
            Some("/tmp/repo-b".into()),
            Duration::from_millis(120),
            512,
            false,
            Some("timeout waiting for graph"),
            true,
            false,
            true,
        );

        let snap = reader.snapshot(None, None);
        assert_eq!(snap.total_recorded, 2);
        assert_eq!(snap.error_count, 1);
        assert_eq!(snap.truncated_count, 1);
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries[0].seq, 2);
        assert_eq!(snap.entries[0].tool_name, "devmap_impact");
        assert_eq!(
            snap.entries[0].error.as_deref(),
            Some("timeout waiting for graph")
        );
        assert_eq!(snap.entries[1].seq, 1);
        assert_eq!(snap.entries[1].tool_name, "waylode_insights");

        // Verify WAL mode is active on the database file.
        let conn = Connection::open(&db_path).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn sqlite_evicts_oldest_rows_beyond_default_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let inspector =
            McpCallInspector::with_sqlite_path(db_path.clone(), DEFAULT_INSPECTOR_CAPACITY);

        let total = DEFAULT_INSPECTOR_CAPACITY + 20;
        for i in 0..total {
            inspector.record(
                "waylode_insights",
                Some("/tmp/repo".into()),
                Duration::from_millis(i as u64),
                64,
                true,
                None,
                false,
                false,
                false,
            );
        }

        let snap = inspector.snapshot(None, Some(DEFAULT_INSPECTOR_CAPACITY));
        assert_eq!(snap.total_recorded, total);
        assert_eq!(snap.entries.len(), DEFAULT_INSPECTOR_CAPACITY);
        assert_eq!(snap.entries[0].seq, total as u64);
        assert_eq!(
            snap.entries.last().unwrap().seq,
            (total - DEFAULT_INSPECTOR_CAPACITY + 1) as u64
        );

        let stats = inspector.stats();
        assert_eq!(stats.total_recorded, total);
        assert_eq!(stats.retained, DEFAULT_INSPECTOR_CAPACITY);
    }

    #[test]
    fn sqlite_scrubs_secrets_before_persisting_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let inspector = McpCallInspector::with_sqlite_path(db_path.clone(), 16);

        let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let rec = inspector.record(
            "waylode_status",
            Some(format!("/tmp/{secret}")),
            Duration::from_millis(12),
            90,
            false,
            Some(&format!("token rejected: {secret}")),
            false,
            false,
            false,
        );
        assert!(!rec.error.as_deref().unwrap().contains(&secret));
        assert!(!rec.repo_path.as_deref().unwrap().contains(&secret));

        let conn = Connection::open(&db_path).unwrap();
        let (stored_repo, stored_err): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT repo_path, error FROM mcp_inspector_calls WHERE seq = ?1",
                params![rec.seq as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!stored_repo.unwrap().contains(&secret));
        assert!(!stored_err.unwrap().contains(&secret));
    }

    #[test]
    fn sqlite_stats_match_in_memory_stats_parity() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mcp_inspector.sqlite");
        let mem = McpCallInspector::with_capacity(8);
        let sql = McpCallInspector::with_sqlite_path(db_path, 8);

        for i in 0..12 {
            let tool = match i % 3 {
                0 => "waylode_insights",
                1 => "devmap_impact",
                _ => "waylode_status",
            };
            let latency = Duration::from_millis((i as u64 + 1) * 15);
            let bytes = 200 * (i + 1);
            let ok = i % 4 != 0;
            let err = if ok { None } else { Some("failed call") };
            let deadline = i == 5 || i == 9;
            let walk = i == 7;
            let truncated = i % 5 == 0;

            mem.record(
                tool,
                Some("/tmp/repo".into()),
                latency,
                bytes,
                ok,
                err,
                deadline,
                walk,
                truncated,
            );
            sql.record(
                tool,
                Some("/tmp/repo".into()),
                latency,
                bytes,
                ok,
                err,
                deadline,
                walk,
                truncated,
            );
        }

        assert_eq!(sql.stats(), mem.stats());
        assert_eq!(
            sql.snapshot(Some("impact"), Some(5)).error_count,
            mem.snapshot(Some("impact"), Some(5)).error_count
        );
        assert_eq!(
            sql.snapshot(Some("impact"), Some(5)).entries.len(),
            mem.snapshot(Some("impact"), Some(5)).entries.len()
        );
    }

    #[test]
    fn corrupt_sqlite_file_falls_back_to_in_memory_ring_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("corrupt.sqlite");
        std::fs::write(&db_path, b"not a valid sqlite database header!!!").unwrap();

        let inspector = McpCallInspector::with_sqlite_path(db_path, 4);
        let rec = inspector.record(
            "waylode_insights",
            None,
            Duration::from_millis(25),
            128,
            true,
            None,
            false,
            false,
            false,
        );
        assert_eq!(rec.seq, 1);

        let snap = inspector.snapshot(None, None);
        assert_eq!(snap.total_recorded, 1);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].tool_name, "waylode_insights");

        let stats = inspector.stats();
        assert_eq!(stats.retained, 1);
        assert_eq!(stats.avg_latency_ms, 25);
    }
}
