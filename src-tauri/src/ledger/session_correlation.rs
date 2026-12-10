//! SQLite session-correlation index beside `.devcouncil/ledger.sqlite`.
//!
//! Correlates recorded agent activity across five stores by `session_id`,
//! `run_id`, and timestamp:
//! 1. Durable action ledger events (`.devcouncil/ledger.sqlite`),
//! 2. v5 terminal host transcripts (`<pty-host>/transcripts/<id>.log`),
//! 3. MAVI / Claude / Codex read-only conversation turn summaries,
//! 4. Non-standard Git ref namespaces (`refs/backup`, `refs/codex`,
//!    `refs/gitpulse`, `refs/integration`, `refs/rewrite`), and
//! 5. Persisted `McpInspectorStats` rollups and live MCP call telemetry.
//!
//! Runs incrementally in a deduplicated background worker off the UI thread,
//! enforces 14-day retention and byte/row bounds, redacts secrets before
//! persistence, and surfaces explicit partial-data banners whenever a
//! transcript is evicted, unclosed, missing, or FTS5 sync is incomplete.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::validate_repo;
use crate::idle_trim::trim_sqlite_connection;
use crate::ingest::transcript::ConversationTurnSummary;
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery, LedgerEvent};
use crate::mcp::inspector::{McpCallInspector, McpInspectorStats, ToolInspectorStats};
use crate::ops::{self, NonStandardRefInventory};
use crate::workbench::conversation::{
    claude_config_dirs, locate_claude_transcript_in, ClaudeTranscriptLocation,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Same 14-day retention window used by v5 terminal transcripts (`transcripts.rs`).
pub const MAX_RETENTION_SECS: u64 = 14 * 24 * 60 * 60;
/// Maximum persisted `McpInspectorStats` rollup rows retained per repository.
pub const MAX_MCP_ROLLUPS: usize = 2_000;
/// Maximum correlated non-ledger events kept per session.
pub const MAX_EVENTS_PER_SESSION: usize = 2_000;
/// Maximum bytes read from a single Claude/Codex transcript file when indexing turns.
const MAX_TRANSCRIPT_SCAN_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum ledger rows scanned per incremental correlation sync pass.
const SYNC_LEDGER_BATCH: u32 = 1_000;
/// Default page size for `cmd_session_replay_timeline`.
pub const DEFAULT_TIMELINE_LIMIT: usize = 60;
/// Hard ceiling on events returned per timeline page.
pub const MAX_TIMELINE_LIMIT: usize = 250;
/// Maximum ledger rows merged for one session timeline request before setting `truncated`.
const MAX_MERGED_LEDGER_ROWS: usize = 4_000;
/// Page size used when streaming ledger rows from `.devcouncil/ledger.sqlite`.
const LEDGER_STREAM_PAGE: u32 = 500;
/// Byte budget per ledger query page (matching `commands/audit.rs`).
const LEDGER_PAGE_BYTES: usize = 4 << 20;
/// Terminal host end marker used to detect unclosed host writes read-only.
const TERMINAL_ENDED_MARKER: &[u8] = b"[gitpulse: transcript ends]";

const CORRELATION_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    session_id          TEXT PRIMARY KEY,
    run_id              TEXT,
    terminal_session_id TEXT,
    first_ts            TEXT NOT NULL,
    last_ts             TEXT NOT NULL,
    ledger_count        INTEGER NOT NULL DEFAULT 0,
    turn_count          INTEGER NOT NULL DEFAULT 0,
    ref_count           INTEGER NOT NULL DEFAULT 0,
    terminal_status     TEXT NOT NULL DEFAULT 'unknown',
    fts_sync_status     TEXT NOT NULL DEFAULT 'unknown',
    updated_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_run_id ON sessions(run_id) WHERE run_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_sessions_last_ts ON sessions(last_ts DESC);

CREATE TABLE IF NOT EXISTS session_events (
    event_id            TEXT PRIMARY KEY,
    session_id          TEXT NOT NULL,
    run_id              TEXT,
    terminal_session_id TEXT,
    timestamp           TEXT NOT NULL,
    source              TEXT NOT NULL,
    title               TEXT NOT NULL,
    summary             TEXT NOT NULL,
    file_path           TEXT,
    ref_name            TEXT,
    ref_namespace       TEXT,
    action              TEXT,
    outcome             TEXT,
    role                TEXT,
    deadline_expired    INTEGER NOT NULL DEFAULT 0,
    walk_incomplete     INTEGER NOT NULL DEFAULT 0,
    truncated           INTEGER NOT NULL DEFAULT 0,
    latency_ms          INTEGER
);
CREATE INDEX IF NOT EXISTS idx_session_events_sess_ts ON session_events(session_id, timestamp, event_id);
CREATE INDEX IF NOT EXISTS idx_session_events_ts ON session_events(timestamp);

CREATE TABLE IF NOT EXISTS mcp_stats_rollups (
    id                      INTEGER PRIMARY KEY AUTOINCREMENT,
    recorded_at             TEXT NOT NULL,
    session_id              TEXT,
    run_id                  TEXT,
    total_recorded          INTEGER NOT NULL,
    retained                INTEGER NOT NULL,
    error_count             INTEGER NOT NULL,
    deadline_expired_count  INTEGER NOT NULL,
    walk_incomplete_count   INTEGER NOT NULL,
    truncated_count         INTEGER NOT NULL,
    avg_latency_ms          INTEGER NOT NULL,
    p95_latency_ms          INTEGER NOT NULL,
    total_payload_bytes     INTEGER NOT NULL,
    by_tool_json            TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mcp_rollups_recorded_at ON mcp_stats_rollups(recorded_at DESC);
CREATE INDEX IF NOT EXISTS idx_mcp_rollups_session ON mcp_stats_rollups(session_id) WHERE session_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS correlation_sync_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

/// Canonical path to the session-correlation SQLite index beside `.devcouncil/ledger.sqlite`.
pub fn correlation_db_path(repo_path: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
    canonical
        .join(".devcouncil")
        .join("session_correlation.sqlite")
}

/// Scrubs text through `dc_redact` + `ledger::redact` before persistence.
fn scrub(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

/// One persisted `McpInspectorStats` rollup snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStatsRollup {
    pub recorded_at: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub stats: McpInspectorStats,
}

/// One non-standard Git ref correlated with a session or repository inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrelatedRef {
    pub refname: String,
    pub namespace: String,
    pub object_id: String,
    pub timestamp: Option<String>,
    pub age_secs: Option<u64>,
    pub matched_by: String,
}

/// Explicit partial-data banner shown above the replay timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialDataBanner {
    /// `"evicted_terminal_log"`, `"unclosed_host_write"`, `"incomplete_fts_sync"`,
    /// `"missing_transcript"`, `"truncated_ledger"`, or `"unreadable_terminal_log"`.
    pub code: String,
    /// `"warn"` or `"info"`.
    pub severity: String,
    pub message: String,
}

/// One unified chronological event in a correlated session replay timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReplayEvent {
    pub event_id: String,
    pub timestamp: String,
    /// `"turn"`, `"ledger"`, `"terminal"`, `"git_ref"`, or `"mcp"`.
    pub source: String,
    pub title: String,
    pub summary: String,
    pub session_id: String,
    pub run_id: Option<String>,
    pub terminal_session_id: Option<String>,
    pub file_path: Option<String>,
    pub ref_name: Option<String>,
    pub ref_namespace: Option<String>,
    pub action: Option<String>,
    pub outcome: Option<String>,
    pub role: Option<String>,
    pub deadline_expired: bool,
    pub walk_incomplete: bool,
    pub truncated: bool,
    pub latency_ms: Option<u64>,
    pub ledger_id: Option<i64>,
}

/// Paginated correlated session replay response returned by `cmd_session_replay_timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReplayTimelinePage {
    pub session_id: String,
    pub run_id: Option<String>,
    pub terminal_session_id: Option<String>,
    pub events: Vec<SessionReplayEvent>,
    pub next_cursor: Option<String>,
    pub total_estimated: usize,
    pub truncated: bool,
    pub partial_index: bool,
    pub banners: Vec<PartialDataBanner>,
    pub linked_refs: Vec<CorrelatedRef>,
    pub terminal_status: String,
}

/// Summary returned by an incremental correlation sync pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrelationSyncReport {
    pub sessions_touched: usize,
    pub ledger_rows_scanned: usize,
    pub turns_indexed: usize,
    pub refs_linked: usize,
    pub evicted_transcripts: usize,
    pub unclosed_transcripts: usize,
    pub missing_transcripts: usize,
    pub fts_partial: bool,
    pub pruned_rows: usize,
}

/// Read-only status of a v5 terminal transcript on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalTranscriptStatus {
    Present,
    Missing,
    Evicted,
    Unclosed,
    Unreadable,
    Unknown,
}

impl TerminalTranscriptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
            Self::Evicted => "evicted",
            Self::Unclosed => "unclosed",
            Self::Unreadable => "unreadable",
            Self::Unknown => "unknown",
        }
    }
}

/// WAL-mode SQLite handle for `.devcouncil/session_correlation.sqlite`.
pub struct SessionCorrelationStore {
    conn: Connection,
}

impl SessionCorrelationStore {
    /// Opens (or creates) `.devcouncil/session_correlation.sqlite` in WAL mode.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(CORRELATION_SCHEMA)
            .map_err(|e| format!("init session_correlation schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Opens an in-memory correlation store for fast deterministic unit tests.
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(CORRELATION_SCHEMA)
            .map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    pub fn checkpoint_wal_truncated(&self) -> bool {
        trim_sqlite_connection(&self.conn)
    }

    /// Persists a `McpInspectorStats` rollup snapshot with bounded retention.
    pub fn record_mcp_rollup(
        &mut self,
        stats: &McpInspectorStats,
        session_id: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<(), String> {
        let recorded_at = crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis());
        let by_tool_json =
            serde_json::to_string(&stats.by_tool).map_err(|e| format!("serialize by_tool: {e}"))?;
        let clean_session = session_id.map(scrub);
        let clean_run = run_id.map(scrub);
        self.conn
            .execute(
                "INSERT INTO mcp_stats_rollups (
                    recorded_at, session_id, run_id,
                    total_recorded, retained, error_count,
                    deadline_expired_count, walk_incomplete_count, truncated_count,
                    avg_latency_ms, p95_latency_ms, total_payload_bytes, by_tool_json
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    recorded_at,
                    clean_session,
                    clean_run,
                    stats.total_recorded as i64,
                    stats.retained as i64,
                    stats.error_count as i64,
                    stats.deadline_expired_count as i64,
                    stats.walk_incomplete_count as i64,
                    stats.truncated_count as i64,
                    stats.avg_latency_ms as i64,
                    stats.p95_latency_ms as i64,
                    stats.total_payload_bytes as i64,
                    scrub(&by_tool_json),
                ],
            )
            .map_err(|e| format!("insert mcp rollup: {e}"))?;

        let _ = self.conn.execute(
            "DELETE FROM mcp_stats_rollups
             WHERE id NOT IN (
                 SELECT id FROM mcp_stats_rollups ORDER BY id DESC LIMIT ?1
             )",
            params![MAX_MCP_ROLLUPS as i64],
        );
        let _ = self.checkpoint_wal_truncated();
        Ok(())
    }

    /// Reads historical `McpInspectorStats` rollups, newest first.
    pub fn list_mcp_rollups(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<McpStatsRollup>, String> {
        let cap = limit.clamp(1, 200) as i64;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<McpStatsRollup> {
            let by_tool_str: String = row.get(12)?;
            let by_tool: BTreeMap<String, ToolInspectorStats> =
                serde_json::from_str(&by_tool_str).unwrap_or_default();
            Ok(McpStatsRollup {
                recorded_at: row.get(0)?,
                session_id: row.get(1)?,
                run_id: row.get(2)?,
                stats: McpInspectorStats {
                    total_recorded: row.get::<_, i64>(3)?.max(0) as usize,
                    retained: row.get::<_, i64>(4)?.max(0) as usize,
                    error_count: row.get::<_, i64>(5)?.max(0) as usize,
                    deadline_expired_count: row.get::<_, i64>(6)?.max(0) as usize,
                    walk_incomplete_count: row.get::<_, i64>(7)?.max(0) as usize,
                    truncated_count: row.get::<_, i64>(8)?.max(0) as usize,
                    avg_latency_ms: row.get::<_, i64>(9)?.max(0) as u64,
                    p95_latency_ms: row.get::<_, i64>(10)?.max(0) as u64,
                    total_payload_bytes: row.get::<_, i64>(11)?.max(0) as usize,
                    by_tool,
                },
            })
        };

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT recorded_at, session_id, run_id,
                            total_recorded, retained, error_count,
                            deadline_expired_count, walk_incomplete_count, truncated_count,
                            avg_latency_ms, p95_latency_ms, total_payload_bytes, by_tool_json
                     FROM mcp_stats_rollups
                     WHERE session_id = ?1
                     ORDER BY id DESC
                     LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![sid, cap], map_row)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT recorded_at, session_id, run_id,
                            total_recorded, retained, error_count,
                            deadline_expired_count, walk_incomplete_count, truncated_count,
                            avg_latency_ms, p95_latency_ms, total_payload_bytes, by_tool_json
                     FROM mcp_stats_rollups
                     ORDER BY id DESC
                     LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cap], map_row)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())
        }
    }

    /// Upserts a session summary row keyed by `session_id` and `run_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_session(
        &self,
        session_id: &str,
        run_id: Option<&str>,
        terminal_session_id: Option<&str>,
        ts: &str,
        terminal_status: &str,
        fts_sync_status: &str,
    ) -> Result<(), String> {
        let now = crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis());
        let sid = scrub(session_id);
        let clean_run = run_id.map(scrub);
        let clean_term = terminal_session_id.map(scrub);
        self.conn
            .execute(
                "INSERT INTO sessions (
                    session_id, run_id, terminal_session_id,
                    first_ts, last_ts, terminal_status, fts_sync_status, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)
                 ON CONFLICT(session_id) DO UPDATE SET
                    run_id = COALESCE(excluded.run_id, sessions.run_id),
                    terminal_session_id = COALESCE(excluded.terminal_session_id, sessions.terminal_session_id),
                    first_ts = CASE WHEN excluded.first_ts < sessions.first_ts THEN excluded.first_ts ELSE sessions.first_ts END,
                    last_ts  = CASE WHEN excluded.last_ts  > sessions.last_ts  THEN excluded.last_ts  ELSE sessions.last_ts  END,
                    terminal_status = CASE WHEN excluded.terminal_status != 'unknown' THEN excluded.terminal_status ELSE sessions.terminal_status END,
                    fts_sync_status = CASE WHEN excluded.fts_sync_status != 'unknown' THEN excluded.fts_sync_status ELSE sessions.fts_sync_status END,
                    updated_at = excluded.updated_at",
                params![
                    sid,
                    clean_run,
                    clean_term,
                    ts,
                    terminal_status,
                    fts_sync_status,
                    now
                ],
            )
            .map_err(|e| format!("upsert session: {e}"))?;
        Ok(())
    }

    /// Upserts one correlated non-ledger event, scrubbing secrets before write.
    pub fn upsert_event(&self, event: &SessionReplayEvent) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO session_events (
                    event_id, session_id, run_id, terminal_session_id, timestamp,
                    source, title, summary, file_path, ref_name, ref_namespace,
                    action, outcome, role, deadline_expired, walk_incomplete,
                    truncated, latency_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(event_id) DO UPDATE SET
                    run_id = COALESCE(excluded.run_id, session_events.run_id),
                    terminal_session_id = COALESCE(excluded.terminal_session_id, session_events.terminal_session_id),
                    title = excluded.title,
                    summary = excluded.summary,
                    outcome = COALESCE(excluded.outcome, session_events.outcome)",
                params![
                    scrub(&event.event_id),
                    scrub(&event.session_id),
                    event.run_id.as_deref().map(scrub),
                    event.terminal_session_id.as_deref().map(scrub),
                    scrub(&event.timestamp),
                    scrub(&event.source),
                    scrub(&event.title),
                    scrub(&event.summary),
                    event.file_path.as_deref().map(scrub),
                    event.ref_name.as_deref().map(scrub),
                    event.ref_namespace.as_deref().map(scrub),
                    event.action.as_deref().map(scrub),
                    event.outcome.as_deref().map(scrub),
                    event.role.as_deref().map(scrub),
                    i64::from(event.deadline_expired),
                    i64::from(event.walk_incomplete),
                    i64::from(event.truncated),
                    event.latency_ms.map(|v| v as i64),
                ],
            )
            .map_err(|e| format!("upsert session event: {e}"))?;
        Ok(())
    }

    /// Reads stored correlated non-ledger events for `session_id` (capped at `MAX_EVENTS_PER_SESSION`).
    pub fn load_session_events(&self, session_id: &str) -> Result<Vec<SessionReplayEvent>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT event_id, session_id, run_id, terminal_session_id, timestamp,
                        source, title, summary, file_path, ref_name, ref_namespace,
                        action, outcome, role, deadline_expired, walk_incomplete,
                        truncated, latency_ms
                 FROM session_events
                 WHERE session_id = ?1
                 ORDER BY timestamp ASC, event_id ASC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![session_id, MAX_EVENTS_PER_SESSION as i64], |row| {
                Ok(SessionReplayEvent {
                    event_id: row.get(0)?,
                    session_id: row.get(1)?,
                    run_id: row.get(2)?,
                    terminal_session_id: row.get(3)?,
                    timestamp: row.get(4)?,
                    source: row.get(5)?,
                    title: row.get(6)?,
                    summary: row.get(7)?,
                    file_path: row.get(8)?,
                    ref_name: row.get(9)?,
                    ref_namespace: row.get(10)?,
                    action: row.get(11)?,
                    outcome: row.get(12)?,
                    role: row.get(13)?,
                    deadline_expired: row.get::<_, i64>(14)? != 0,
                    walk_incomplete: row.get::<_, i64>(15)? != 0,
                    truncated: row.get::<_, i64>(16)? != 0,
                    latency_ms: row.get::<_, Option<i64>>(17)?.map(|v| v.max(0) as u64),
                    ledger_id: None,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Reads stored session metadata `(run_id, terminal_session_id, terminal_status, fts_sync_status)`.
    pub fn load_session_meta(
        &self,
        session_id: &str,
    ) -> Option<(Option<String>, Option<String>, String, String)> {
        self.conn
            .query_row(
                "SELECT run_id, terminal_session_id, terminal_status, fts_sync_status
                 FROM sessions
                 WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Prunes correlated records older than 14 days (`MAX_RETENTION_SECS`) to bound index growth.
    pub fn prune_expired_at(&self, now_ms: u64) -> usize {
        let cutoff_ms = now_ms.saturating_sub(MAX_RETENTION_SECS.saturating_mul(1_000));
        let cutoff_iso = crate::ledger::ids::iso8601_utc(cutoff_ms);
        let deleted_events = self
            .conn
            .execute(
                "DELETE FROM session_events WHERE timestamp < ?1",
                params![cutoff_iso],
            )
            .unwrap_or(0);
        let deleted_sessions = self
            .conn
            .execute(
                "DELETE FROM sessions WHERE last_ts < ?1",
                params![cutoff_iso],
            )
            .unwrap_or(0);
        let deleted_rollups = self
            .conn
            .execute(
                "DELETE FROM mcp_stats_rollups WHERE recorded_at < ?1",
                params![cutoff_iso],
            )
            .unwrap_or(0);
        deleted_events + deleted_sessions + deleted_rollups
    }

    fn get_state(&self, key: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM correlation_sync_state WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn set_state(&self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT INTO correlation_sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
    }

    /// Runs one incremental correlation sync pass for `repo_path`.
    /// Never fails on missing or rotated transcripts — records explicit status markers instead.
    pub fn sync_repo_incremental(&mut self, repo_path: &str) -> CorrelationSyncReport {
        let mut report = CorrelationSyncReport::default();
        let mut touched_sessions: HashSet<String> = HashSet::new();
        let fts_partial = check_fts_sync_partial(repo_path);
        report.fts_partial = fts_partial;
        let fts_status = if fts_partial { "partial" } else { "complete" };

        // 1) Incremental ledger scan.
        if ledger::is_initialised(repo_path) {
            let last_id = self
                .get_state("last_ledger_id")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let query = EventQuery {
                after: last_id,
                limit: SYNC_LEDGER_BATCH,
                descending: false,
                ..EventQuery::default()
            };
            if let Ok(Some(page)) =
                ledger::query_readonly_page(repo_path, &query, LEDGER_PAGE_BYTES)
            {
                let mut max_id = last_id;
                for ev in &page.events {
                    if ev.id > max_id {
                        max_id = ev.id;
                    }
                    report.ledger_rows_scanned += 1;
                    let sid = ledger_session_id(ev);
                    let (run_id, term_id) = extract_run_and_terminal_ids(ev);
                    let term_status = term_id
                        .as_deref()
                        .map(|tid| probe_v5_terminal_status(tid, run_id.as_deref()))
                        .unwrap_or(TerminalTranscriptStatus::Unknown);
                    match term_status {
                        TerminalTranscriptStatus::Evicted => report.evicted_transcripts += 1,
                        TerminalTranscriptStatus::Unclosed => report.unclosed_transcripts += 1,
                        TerminalTranscriptStatus::Missing => report.missing_transcripts += 1,
                        _ => {}
                    }
                    let _ = self.upsert_session(
                        &sid,
                        run_id.as_deref(),
                        term_id.as_deref(),
                        &ev.ts_utc,
                        term_status.as_str(),
                        fts_status,
                    );
                    if let Some(tid) = term_id.as_deref() {
                        let term_ev = SessionReplayEvent {
                            event_id: format!("term:{sid}:{tid}"),
                            timestamp: ev.ts_utc.clone(),
                            source: "terminal".to_string(),
                            title: format!("Terminal session {tid}"),
                            summary: format!(
                                "v5 terminal transcript status: {}",
                                term_status.as_str()
                            ),
                            session_id: sid.clone(),
                            run_id: run_id.clone(),
                            terminal_session_id: Some(tid.to_string()),
                            file_path: None,
                            ref_name: None,
                            ref_namespace: None,
                            action: Some(ev.action.clone()),
                            outcome: Some(term_status.as_str().to_string()),
                            role: None,
                            deadline_expired: false,
                            walk_incomplete: false,
                            truncated: false,
                            latency_ms: None,
                            ledger_id: Some(ev.id),
                        };
                        let _ = self.upsert_event(&term_ev);
                    }
                    touched_sessions.insert(sid);
                }
                if max_id > last_id {
                    self.set_state("last_ledger_id", &max_id.to_string());
                }
            }
        }

        // 2) Read-only Claude/MAVI conversation turn summaries for touched sessions.
        let repo_root = Path::new(repo_path);
        for sid in &touched_sessions {
            let turns = load_claude_turn_summaries_for_session(repo_root, sid);
            for (idx, turn) in turns.into_iter().enumerate() {
                let ev = turn_summary_to_event(&turn, idx);
                if self.upsert_event(&ev).is_ok() {
                    report.turns_indexed += 1;
                }
            }
        }

        // 3) Non-standard Git refs across all five namespaces.
        if let Ok(inv) = ops::non_standard_ref_inventory(repo_path) {
            for sid in &touched_sessions {
                let meta = self.load_session_meta(sid);
                let run_id = meta.as_ref().and_then(|m| m.0.as_deref());
                for cref in correlate_refs_for_session(&inv, sid, run_id, None, None) {
                    let ev = correlated_ref_to_event(sid, run_id, &cref);
                    if self.upsert_event(&ev).is_ok() {
                        report.refs_linked += 1;
                    }
                }
            }
        }

        // 4) Persist live MCP stats rollup if any calls were recorded.
        let live_stats = McpCallInspector::global().stats();
        if live_stats.total_recorded > 0 {
            let _ = self.record_mcp_rollup(&live_stats, None, None);
        }

        // 5) Enforce 14-day retention & WAL trim.
        report.pruned_rows = self.prune_expired_at(crate::ledger::ids::now_millis());
        report.sessions_touched = touched_sessions.len();
        self.set_state(
            "last_sync_at",
            &crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis()),
        );
        self.set_state("fts_sync_status", fts_status);
        let _ = self.checkpoint_wal_truncated();
        report
    }
}

/// Deduplicated in-flight guard so background correlation sync never runs twice
/// concurrently for the same repository.
fn in_flight_syncs() -> &'static Mutex<HashSet<String>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Schedules an incremental correlation sync in a background worker thread off
/// the UI thread so repository open and search never regress latency.
pub fn schedule_background_sync(repo_path: &str) {
    let key = std::fs::canonicalize(repo_path)
        .unwrap_or_else(|_| PathBuf::from(repo_path))
        .to_string_lossy()
        .into_owned();
    {
        let mut guard = in_flight_syncs()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.insert(key.clone()) {
            return;
        }
    }
    let repo_owned = key.clone();
    let spawn_res = std::thread::Builder::new()
        .name("session-correlation-sync".to_string())
        .spawn(move || {
            let db = correlation_db_path(&repo_owned);
            if let Ok(mut store) = SessionCorrelationStore::open(&db) {
                let _ = store.sync_repo_incremental(&repo_owned);
            }
            let mut guard = in_flight_syncs()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&repo_owned);
        });
    if spawn_res.is_err() {
        let mut guard = in_flight_syncs()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&key);
    }
}

/// Records a periodic `McpInspectorStats` rollup into `.devcouncil/session_correlation.sqlite`.
pub fn persist_mcp_stats_rollup(
    repo_path: &str,
    stats: &McpInspectorStats,
    session_id: Option<&str>,
    run_id: Option<&str>,
) {
    let db = correlation_db_path(repo_path);
    if let Ok(mut store) = SessionCorrelationStore::open(&db) {
        let _ = store.record_mcp_rollup(stats, session_id, run_id);
    }
}

/// Loads historical `McpInspectorStats` rollups from `.devcouncil/session_correlation.sqlite`.
pub fn load_mcp_stats_rollups(
    repo_path: &str,
    session_id: Option<&str>,
    limit: usize,
) -> Vec<McpStatsRollup> {
    let db = correlation_db_path(repo_path);
    if !db.exists() {
        return Vec::new();
    }
    SessionCorrelationStore::open(&db)
        .and_then(|store| store.list_mcp_rollups(session_id, limit))
        .unwrap_or_default()
}

/// Queries and merges a paginated correlated session replay timeline across all five stores.
#[allow(clippy::too_many_arguments)]
pub fn build_session_replay_timeline(
    repo_path: &str,
    session_id: &str,
    run_id_hint: Option<&str>,
    cursor: Option<&str>,
    limit: usize,
    sources: Option<&[String]>,
    mcp_flag_filter: Option<&str>,
) -> Result<SessionReplayTimelinePage, String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Err("session_id must not be empty".to_string());
    }
    let page_limit = limit.clamp(1, MAX_TIMELINE_LIMIT);
    let offset = cursor
        .and_then(|c| c.strip_prefix("offset:"))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);

    let db = correlation_db_path(repo_path);
    let store = SessionCorrelationStore::open(&db).ok();
    let stored_meta = store.as_ref().and_then(|s| s.load_session_meta(sid));
    let mut resolved_run_id = run_id_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| stored_meta.as_ref().and_then(|m| m.0.clone()));
    let mut resolved_terminal_id = stored_meta.as_ref().and_then(|m| m.1.clone());

    let mut events: Vec<SessionReplayEvent> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut banners: Vec<PartialDataBanner> = Vec::new();
    let mut truncated = false;
    let mut partial_index = false;

    // 1) Paginate through durable ledger rows for this session (supports >1,000 rows).
    let (ledger_rows, ledger_truncated) = load_all_ledger_rows_for_session(repo_path, sid);
    if ledger_truncated {
        truncated = true;
        banners.push(PartialDataBanner {
            code: "truncated_ledger".to_string(),
            severity: "info".to_string(),
            message: format!(
                "Ledger history exceeded {MAX_MERGED_LEDGER_ROWS} rows for this session; showing the earliest {MAX_MERGED_LEDGER_ROWS} rows."
            ),
        });
    }

    let mut min_ts: Option<String> = None;
    let mut max_ts: Option<String> = None;
    for ev in &ledger_rows {
        let (ev_run, ev_term) = extract_run_and_terminal_ids(ev);
        if resolved_run_id.is_none() {
            resolved_run_id = ev_run.clone();
        }
        if resolved_terminal_id.is_none() {
            resolved_terminal_id = ev_term.clone();
        }
        update_ts_bounds(&mut min_ts, &mut max_ts, &ev.ts_utc);
        let replay_ev = ledger_event_to_replay_event(
            ev,
            sid,
            ev_run.or_else(|| resolved_run_id.clone()),
            ev_term.or_else(|| resolved_terminal_id.clone()),
        );
        if seen_ids.insert(replay_ev.event_id.clone()) {
            events.push(replay_ev);
        }
    }

    // If the session itself looks like a terminal session id, link it directly.
    if resolved_terminal_id.is_none() && sid.starts_with("term-") {
        resolved_terminal_id = Some(sid.to_string());
    }

    // 2) Stored correlated events (turns, terminal anchors, refs) from SQLite index.
    if let Some(ref st) = store {
        if let Ok(stored_events) = st.load_session_events(sid) {
            for ev in stored_events {
                update_ts_bounds(&mut min_ts, &mut max_ts, &ev.timestamp);
                if seen_ids.insert(ev.event_id.clone()) {
                    events.push(ev);
                }
            }
        }
    }

    // 3) Read-only Claude/MAVI conversation turns directly if not yet indexed.
    let has_indexed_turns = events.iter().any(|e| e.source == "turn");
    if !has_indexed_turns {
        let turns = load_claude_turn_summaries_for_session(Path::new(repo_path), sid);
        for (idx, turn) in turns.into_iter().enumerate() {
            update_ts_bounds(&mut min_ts, &mut max_ts, &turn.ts_utc);
            let ev = turn_summary_to_event(&turn, idx);
            if seen_ids.insert(ev.event_id.clone()) {
                events.push(ev);
            }
        }
    }

    // 4) Non-standard Git refs across all 5 namespaces.
    let linked_refs = match ops::non_standard_ref_inventory(repo_path) {
        Ok(inv) => {
            let correlated = correlate_refs_for_session(
                &inv,
                sid,
                resolved_run_id.as_deref(),
                min_ts.as_deref(),
                max_ts.as_deref(),
            );
            for cref in &correlated {
                let ev = correlated_ref_to_event(sid, resolved_run_id.as_deref(), cref);
                if seen_ids.insert(ev.event_id.clone()) {
                    events.push(ev);
                }
            }
            correlated
        }
        Err(_) => Vec::new(),
    };

    // 5) Live MCP inspector calls scoped to this repository (so deadline_expired / walk_incomplete are filterable).
    let canonical_repo = std::fs::canonicalize(repo_path)
        .unwrap_or_else(|_| PathBuf::from(repo_path))
        .to_string_lossy()
        .into_owned();
    let mcp_snap = McpCallInspector::global().snapshot(None, Some(200));
    for rec in mcp_snap.entries {
        let repo_matches = rec.repo_path.as_deref().is_none_or(|rp| {
            rp == repo_path || rp == canonical_repo || rp.ends_with(&canonical_repo)
        });
        if !repo_matches {
            continue;
        }
        let ev = SessionReplayEvent {
            event_id: format!("mcp:{}", rec.seq),
            timestamp: rec.timestamp.clone(),
            source: "mcp".to_string(),
            title: format!("MCP {}", rec.tool_name),
            summary: match &rec.error {
                Some(err) => format!(
                    "{}ms · {} B · error: {}",
                    rec.latency_ms, rec.payload_bytes, err
                ),
                None => format!("{}ms · {} B · ok", rec.latency_ms, rec.payload_bytes),
            },
            session_id: sid.to_string(),
            run_id: resolved_run_id.clone(),
            terminal_session_id: resolved_terminal_id.clone(),
            file_path: rec.repo_path.clone(),
            ref_name: None,
            ref_namespace: None,
            action: Some(rec.tool_name.clone()),
            outcome: Some(if rec.ok { "ok" } else { "failed" }.to_string()),
            role: None,
            deadline_expired: rec.deadline_expired,
            walk_incomplete: rec.walk_incomplete,
            truncated: rec.truncated,
            latency_ms: Some(rec.latency_ms),
            ledger_id: None,
        };
        if seen_ids.insert(ev.event_id.clone()) {
            events.push(ev);
        }
    }

    // 6) Terminal v5 transcript probe & partial-data banners (never fails UI load).
    let terminal_status = if let Some(ref tid) = resolved_terminal_id {
        let probed = probe_v5_terminal_status(tid, resolved_run_id.as_deref());
        let status_str = probed.as_str().to_string();
        let term_ev_id = format!("term:{sid}:{tid}");
        if seen_ids.insert(term_ev_id.clone()) {
            events.push(SessionReplayEvent {
                event_id: term_ev_id,
                timestamp: min_ts.clone().unwrap_or_else(|| {
                    crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis())
                }),
                source: "terminal".to_string(),
                title: format!("Terminal transcript {tid}"),
                summary: format!("v5 terminal log status: {status_str}"),
                session_id: sid.to_string(),
                run_id: resolved_run_id.clone(),
                terminal_session_id: Some(tid.clone()),
                file_path: None,
                ref_name: None,
                ref_namespace: None,
                action: Some("terminal.transcript".to_string()),
                outcome: Some(status_str.clone()),
                role: None,
                deadline_expired: false,
                walk_incomplete: false,
                truncated: false,
                latency_ms: None,
                ledger_id: None,
            });
        }
        match probed {
            TerminalTranscriptStatus::Evicted => {
                partial_index = true;
                banners.push(PartialDataBanner {
                    code: "evicted_terminal_log".to_string(),
                    severity: "warn".to_string(),
                    message: format!(
                        "Terminal log for {tid} was evicted or aged past the 14-day retention window."
                    ),
                });
            }
            TerminalTranscriptStatus::Unclosed => {
                partial_index = true;
                banners.push(PartialDataBanner {
                    code: "unclosed_host_write".to_string(),
                    severity: "warn".to_string(),
                    message: format!(
                        "Terminal log for {tid} has an unclosed host write; trailing output may be missing."
                    ),
                });
            }
            TerminalTranscriptStatus::Missing => {
                partial_index = true;
                banners.push(PartialDataBanner {
                    code: "missing_transcript".to_string(),
                    severity: "info".to_string(),
                    message: format!("No saved v5 terminal transcript found on disk for {tid}."),
                });
            }
            TerminalTranscriptStatus::Unreadable => {
                partial_index = true;
                banners.push(PartialDataBanner {
                    code: "unreadable_terminal_log".to_string(),
                    severity: "warn".to_string(),
                    message: format!(
                        "Terminal log for {tid} recorded a write error and may be incomplete."
                    ),
                });
            }
            _ => {}
        }
        status_str
    } else {
        stored_meta
            .as_ref()
            .map(|m| m.2.clone())
            .unwrap_or_else(|| "unknown".to_string())
    };

    if check_fts_sync_partial(repo_path) {
        partial_index = true;
        banners.push(PartialDataBanner {
            code: "incomplete_fts_sync".to_string(),
            severity: "info".to_string(),
            message: "FTS5 provenance sync is behind the latest ledger row; background sync has been scheduled.".to_string(),
        });
    }

    // 7) Chronological sort + source/MCP filtering + cursor pagination.
    events.sort_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });

    let allowed_sources: Option<HashSet<&str>> = sources
        .filter(|list| !list.is_empty())
        .map(|list| list.iter().map(String::as_str).collect());
    let mcp_flag = mcp_flag_filter.map(str::trim).filter(|s| !s.is_empty());

    let filtered: Vec<SessionReplayEvent> = events
        .into_iter()
        .filter(|ev| {
            if let Some(ref set) = allowed_sources {
                if !set.contains(ev.source.as_str()) {
                    return false;
                }
            }
            match mcp_flag {
                Some("deadline_expired") => ev.deadline_expired,
                Some("walk_incomplete") => ev.walk_incomplete,
                Some("truncated") => ev.truncated,
                Some("error") => ev.outcome.as_deref() == Some("failed"),
                _ => true,
            }
        })
        .collect();

    let total_estimated = filtered.len();
    let page_events: Vec<SessionReplayEvent> =
        filtered.into_iter().skip(offset).take(page_limit).collect();
    let next_offset = offset.saturating_add(page_events.len());
    let next_cursor = if next_offset < total_estimated {
        Some(format!("offset:{next_offset}"))
    } else {
        None
    };

    // Schedule incremental background refresh without blocking the response.
    schedule_background_sync(repo_path);

    Ok(SessionReplayTimelinePage {
        session_id: sid.to_string(),
        run_id: resolved_run_id,
        terminal_session_id: resolved_terminal_id,
        events: page_events,
        next_cursor,
        total_estimated,
        truncated,
        partial_index,
        banners,
        linked_refs,
        terminal_status,
    })
}

/// Streams all ledger events for `session_id` across pages (well beyond 200 rows)
/// up to `MAX_MERGED_LEDGER_ROWS`.
fn load_all_ledger_rows_for_session(repo_path: &str, session_id: &str) -> (Vec<LedgerEvent>, bool) {
    if !ledger::is_initialised(repo_path) {
        return (Vec::new(), false);
    }
    let mut rows = Vec::new();
    let mut after_id: i64 = 0;
    let mut truncated = false;
    loop {
        let remaining = MAX_MERGED_LEDGER_ROWS.saturating_sub(rows.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        let batch_limit = (remaining as u32).min(LEDGER_STREAM_PAGE);
        let query = EventQuery {
            after: after_id,
            limit: batch_limit,
            descending: false,
            session_id: Some(session_id.to_string()),
            ..EventQuery::default()
        };
        let Ok(Some(page)) = ledger::query_readonly_page(repo_path, &query, LEDGER_PAGE_BYTES)
        else {
            break;
        };
        let count = page.events.len();
        if count == 0 {
            break;
        }
        if let Some(last) = page.events.last() {
            after_id = last.id;
        }
        rows.extend(page.events);
        if page.byte_capped {
            truncated = true;
            break;
        }
        if count < batch_limit as usize {
            break;
        }
    }
    (rows, truncated)
}

fn ledger_session_id(ev: &LedgerEvent) -> String {
    ev.session_id
        .clone()
        .or_else(|| ev.actor_id.clone())
        .unwrap_or_else(|| ev.actor_kind.clone())
}

fn extract_run_and_terminal_ids(ev: &LedgerEvent) -> (Option<String>, Option<String>) {
    let mut run_id = None;
    let mut terminal_id = None;
    if let Some(ref sid) = ev.session_id {
        if sid.starts_with("term-") {
            terminal_id = Some(sid.clone());
        }
    }
    if let Some(ref detail) = ev.detail_json {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(detail) {
            run_id = val
                .get("run_id")
                .and_then(|v| v.as_str())
                .or_else(|| val.get("runId").and_then(|v| v.as_str()))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if terminal_id.is_none() {
                terminal_id = val
                    .get("terminal_session_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| val.get("terminalSessionId").and_then(|v| v.as_str()))
                    .or_else(|| val.get("pty_session_id").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }
    }
    (run_id, terminal_id)
}

fn ledger_event_to_replay_event(
    ev: &LedgerEvent,
    session_id: &str,
    run_id: Option<String>,
    terminal_session_id: Option<String>,
) -> SessionReplayEvent {
    let mut summary_parts = Vec::new();
    if let Some(ref obj) = ev.object {
        summary_parts.push(obj.clone());
    }
    if let Some(ref detail) = ev.detail_json {
        summary_parts.push(detail.clone());
    }
    let summary = if summary_parts.is_empty() {
        format!("{} ({})", ev.action, ev.outcome)
    } else {
        let joined = summary_parts.join(" · ");
        if joined.chars().count() > 280 {
            let cut: String = joined.chars().take(279).collect();
            format!("{cut}…")
        } else {
            joined
        }
    };
    let file_path = ev
        .object
        .clone()
        .filter(|o| !o.contains(' ') && (o.contains('/') || o.contains('.')));
    SessionReplayEvent {
        event_id: format!("ledger:{}", ev.id),
        timestamp: ev.ts_utc.clone(),
        source: "ledger".to_string(),
        title: ev.action.clone(),
        summary,
        session_id: session_id.to_string(),
        run_id,
        terminal_session_id,
        file_path,
        ref_name: ev.after_ref.clone().or_else(|| ev.before_ref.clone()),
        ref_namespace: None,
        action: Some(ev.action.clone()),
        outcome: Some(ev.outcome.clone()),
        role: None,
        deadline_expired: false,
        walk_incomplete: false,
        truncated: false,
        latency_ms: ev.duration_ms.map(|d| d.max(0) as u64),
        ledger_id: Some(ev.id),
    }
}

fn turn_summary_to_event(turn: &ConversationTurnSummary, ordinal: usize) -> SessionReplayEvent {
    let title = if turn.role == "user" {
        "User prompt".to_string()
    } else if turn.has_tool_use {
        "Assistant response (with tool calls)".to_string()
    } else {
        "Assistant response".to_string()
    };
    let id_suffix = turn
        .message_id
        .as_deref()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{ordinal}"));
    SessionReplayEvent {
        event_id: format!("turn:{}:{}:{}", turn.session_id, turn.role, id_suffix),
        timestamp: turn.ts_utc.clone(),
        source: "turn".to_string(),
        title,
        summary: turn.summary.clone(),
        session_id: turn.session_id.clone(),
        run_id: None,
        terminal_session_id: None,
        file_path: None,
        ref_name: None,
        ref_namespace: None,
        action: Some(format!("turn.{}", turn.role)),
        outcome: Some("ok".to_string()),
        role: Some(turn.role.clone()),
        deadline_expired: false,
        walk_incomplete: false,
        truncated: turn.char_count > crate::ingest::transcript::MAX_TURN_SUMMARY_CHARS,
        latency_ms: None,
        ledger_id: None,
    }
}

fn correlated_ref_to_event(
    session_id: &str,
    run_id: Option<&str>,
    cref: &CorrelatedRef,
) -> SessionReplayEvent {
    let ts = cref
        .timestamp
        .clone()
        .unwrap_or_else(|| crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis()));
    SessionReplayEvent {
        event_id: format!("ref:{}", cref.refname),
        timestamp: ts,
        source: "git_ref".to_string(),
        title: format!("Git ref ({})", cref.namespace),
        summary: format!(
            "{} -> {} (matched by {})",
            cref.refname,
            &cref.object_id[..cref.object_id.len().min(10)],
            cref.matched_by
        ),
        session_id: session_id.to_string(),
        run_id: run_id.map(str::to_string),
        terminal_session_id: None,
        file_path: None,
        ref_name: Some(cref.refname.clone()),
        ref_namespace: Some(cref.namespace.clone()),
        action: Some("git.ref".to_string()),
        outcome: Some("ok".to_string()),
        role: None,
        deadline_expired: false,
        walk_incomplete: false,
        truncated: false,
        latency_ms: None,
        ledger_id: None,
    }
}

/// Correlates non-standard refs across all 5 namespaces (`refs/backup`, `refs/codex`,
/// `refs/gitpulse`, `refs/integration`, `refs/rewrite`) with a session by explicit
/// `session_id` / `run_id` match or timestamp proximity.
pub(crate) fn correlate_refs_for_session(
    inv: &NonStandardRefInventory,
    session_id: &str,
    run_id: Option<&str>,
    min_ts: Option<&str>,
    max_ts: Option<&str>,
) -> Vec<CorrelatedRef> {
    let mut out = Vec::new();
    for ns in &inv.namespaces {
        for sample in &ns.samples {
            let ts_iso = sample.timestamp.and_then(|secs| {
                u64::try_from(secs)
                    .ok()
                    .map(|s| crate::ledger::ids::iso8601_utc(s.saturating_mul(1_000)))
            });
            let matched_by = if !session_id.is_empty() && sample.refname.contains(session_id) {
                Some("session_id")
            } else if let Some(rid) = run_id.filter(|r| !r.is_empty()) {
                if sample.refname.contains(rid) {
                    Some("run_id")
                } else {
                    None
                }
            } else {
                None
            };
            let matched_by = matched_by.or_else(|| {
                if let (Some(ref ts), Some(lo), Some(hi)) = (&ts_iso, min_ts, max_ts) {
                    if ts.as_str() >= lo && ts.as_str() <= hi {
                        return Some("time_window");
                    }
                }
                None
            });
            if let Some(reason) = matched_by {
                out.push(CorrelatedRef {
                    refname: sample.refname.clone(),
                    namespace: ns.namespace.clone(),
                    object_id: sample.object_id.clone(),
                    timestamp: ts_iso,
                    age_secs: sample.age_secs,
                    matched_by: reason.to_string(),
                });
            }
        }
    }
    out
}

/// Strictly read-only extraction of Claude/MAVI conversation turn summaries for `session_id`.
fn load_claude_turn_summaries_for_session(
    repo_root: &Path,
    session_id: &str,
) -> Vec<ConversationTurnSummary> {
    let path = match locate_claude_transcript_in(&claude_config_dirs(), session_id, Some(repo_root))
    {
        ClaudeTranscriptLocation::Found { path, .. } => path,
        _ => return Vec::new(),
    };
    read_claude_turn_summaries_from_file(&path, MAX_TRANSCRIPT_SCAN_BYTES, 400)
}

/// Reads bounded, redacted turn summaries from a Claude JSONL file strictly read-only.
pub(crate) fn read_claude_turn_summaries_from_file(
    path: &Path,
    max_bytes: u64,
    max_turns: usize,
) -> Vec<ConversationTurnSummary> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut reader = std::io::BufReader::new(file.take(max_bytes));
    let mut out = Vec::new();
    let mut line = String::new();
    while out.len() < max_turns {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(turn) = crate::ingest::transcript::parse_turn_summary(trimmed) {
            out.push(turn);
        }
    }
    out
}

/// Read-only probe of a v5 terminal host transcript on disk to detect
/// evicted, missing, unclosed, or error-noted transcripts without ever writing.
pub(crate) fn probe_v5_terminal_status(
    terminal_session_id: &str,
    _run_id: Option<&str>,
) -> TerminalTranscriptStatus {
    let Some(host_dir) = terminal_transcripts_dir() else {
        return TerminalTranscriptStatus::Unknown;
    };
    probe_v5_terminal_status_in(&host_dir, terminal_session_id)
}

fn terminal_transcripts_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        crate::terminal::host::default_dir().map(|d| d.join("transcripts"))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub(crate) fn probe_v5_terminal_status_in(
    transcripts_dir: &Path,
    terminal_session_id: &str,
) -> TerminalTranscriptStatus {
    if !transcripts_dir.exists() {
        return TerminalTranscriptStatus::Missing;
    }
    let log_path = transcripts_dir.join(format!("{terminal_session_id}.log"));
    let err_path = transcripts_dir.join(format!("{terminal_session_id}.log.err"));
    if err_path.exists() {
        return TerminalTranscriptStatus::Unreadable;
    }
    let Ok(meta) = std::fs::metadata(&log_path) else {
        return TerminalTranscriptStatus::Evicted;
    };
    let len = meta.len();
    if len == 0 {
        return TerminalTranscriptStatus::Unclosed;
    }
    let Ok(mut file) = std::fs::File::open(&log_path) else {
        return TerminalTranscriptStatus::Unreadable;
    };
    let tail_len = len.min(256);
    if file.seek(SeekFrom::End(-(tail_len as i64))).is_err() {
        return TerminalTranscriptStatus::Unreadable;
    }
    let mut tail = Vec::with_capacity(tail_len as usize);
    if file.read_to_end(&mut tail).is_err() {
        return TerminalTranscriptStatus::Unreadable;
    }
    if tail
        .windows(TERMINAL_ENDED_MARKER.len())
        .any(|w| w == TERMINAL_ENDED_MARKER)
    {
        TerminalTranscriptStatus::Present
    } else {
        TerminalTranscriptStatus::Unclosed
    }
}

/// Checks whether the FTS5 index (`transcript_fts.sqlite`) is missing or lags
/// behind the latest row in `.devcouncil/ledger.sqlite`.
fn check_fts_sync_partial(repo_path: &str) -> bool {
    if !ledger::is_initialised(repo_path) {
        return false;
    }
    let latest_ledger_id = ledger::tail_newest(repo_path, 0, 1)
        .ok()
        .and_then(|rows| rows.last().map(|r| r.id))
        .unwrap_or(0);
    if latest_ledger_id == 0 {
        return false;
    }
    let fts_db = crate::ledger::transcript_fts::fts_db_path(repo_path);
    if !fts_db.exists() {
        return true;
    }
    let Ok(conn) = Connection::open_with_flags(
        &fts_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return true;
    };
    let synced_id = conn
        .query_row(
            "SELECT value FROM fts_sync_state WHERE key = 'last_ledger_id'",
            [],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    synced_id < latest_ledger_id
}

fn update_ts_bounds(min_ts: &mut Option<String>, max_ts: &mut Option<String>, ts: &str) {
    if ts.is_empty() {
        return;
    }
    if min_ts.as_deref().is_none_or(|cur| ts < cur) {
        *min_ts = Some(ts.to_string());
    }
    if max_ts.as_deref().is_none_or(|cur| ts > cur) {
        *max_ts = Some(ts.to_string());
    }
}

/// Returns a correlated, cursor-paginated session replay timeline across
/// ledger rows, MAVI/ingested turns, v5 terminal logs, non-standard refs,
/// and MCP tool telemetry with explicit truncation and partial-index flags.
#[cfg(feature = "gui")]
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_session_replay_timeline(
    repo_path: String,
    session_id: String,
    run_id: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
    sources: Option<Vec<String>>,
    mcp_flag_filter: Option<String>,
) -> Result<SessionReplayTimelinePage, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let repo_str = repo.to_string_lossy().into_owned();
        let lim = limit.unwrap_or(DEFAULT_TIMELINE_LIMIT);
        build_session_replay_timeline(
            &repo_str,
            &session_id,
            run_id.as_deref(),
            cursor.as_deref(),
            lim,
            sources.as_deref(),
            mcp_flag_filter.as_deref(),
        )
        .map_err(CommandError::plain)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{NonStandardRefNamespaceSummary, NonStandardRefSample};

    #[test]
    fn paginates_over_1000_ledger_rows_and_correlates_all_five_ref_namespaces() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "README.md"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "init"]);

        // Create refs in all five non-standard namespaces referencing the session.
        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["-C", &repo_str, "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        for ns in ops::NON_STANDARD_REF_NAMESPACES {
            let refname = format!("{ns}/sess-big/snap-1");
            crate::test_support::git_in(&repo, &["update-ref", &refname, &head]);
        }

        // Seed 1,050 ledger rows for sess-big (well beyond 200 cap).
        for i in 0..1_050 {
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Agent),
                actor_id: Some("claude".into()),
                session_id: Some("sess-big".into()),
                action: if i == 0 {
                    "session.spawn".into()
                } else {
                    "session.edit".into()
                },
                object: Some(format!("src/file_{i}.rs")),
                outcome: Some(ledger::Outcome::Ok),
                detail_json: if i == 0 {
                    Some(r#"{"run_id":"run-99","terminal_session_id":"term-123-1"}"#.into())
                } else {
                    None
                },
                ..Default::default()
            });
        }

        // Page 1 (limit 250)
        let page1 =
            build_session_replay_timeline(&repo_str, "sess-big", None, None, 250, None, None)
                .expect("page 1");
        assert_eq!(page1.events.len(), 250);
        assert!(page1.next_cursor.is_some());
        assert!(page1.total_estimated >= 1_055);
        assert_eq!(page1.run_id.as_deref(), Some("run-99"));
        assert_eq!(page1.terminal_session_id.as_deref(), Some("term-123-1"));
        assert_eq!(page1.linked_refs.len(), 5);

        // Walk remaining pages via cursor until exhausted.
        let mut total_seen = page1.events.len();
        let mut cursor = page1.next_cursor;
        while let Some(c) = cursor {
            let next = build_session_replay_timeline(
                &repo_str,
                "sess-big",
                None,
                Some(&c),
                250,
                None,
                None,
            )
            .expect("next page");
            total_seen += next.events.len();
            cursor = next.next_cursor;
        }
        assert_eq!(total_seen, page1.total_estimated);
    }

    #[test]
    fn probes_missing_evicted_unclosed_and_present_v5_terminal_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let tdir = dir.path().join("transcripts");
        // Missing dir -> Missing
        assert_eq!(
            probe_v5_terminal_status_in(&tdir, "term-1-1"),
            TerminalTranscriptStatus::Missing
        );
        std::fs::create_dir_all(&tdir).unwrap();
        // Missing file inside existing dir -> Evicted
        assert_eq!(
            probe_v5_terminal_status_in(&tdir, "term-1-1"),
            TerminalTranscriptStatus::Evicted
        );
        // Log without end marker -> Unclosed
        std::fs::write(tdir.join("term-1-1.log"), b"partial output\r\n").unwrap();
        assert_eq!(
            probe_v5_terminal_status_in(&tdir, "term-1-1"),
            TerminalTranscriptStatus::Unclosed
        );
        // Log with end marker -> Present
        std::fs::write(
            tdir.join("term-1-1.log"),
            b"done\r\n[gitpulse: transcript ends]\r\n",
        )
        .unwrap();
        assert_eq!(
            probe_v5_terminal_status_in(&tdir, "term-1-1"),
            TerminalTranscriptStatus::Present
        );
        // Error sidecar -> Unreadable
        std::fs::write(tdir.join("term-1-1.log.err"), b"disk full").unwrap();
        assert_eq!(
            probe_v5_terminal_status_in(&tdir, "term-1-1"),
            TerminalTranscriptStatus::Unreadable
        );
    }

    #[test]
    fn enforces_14_day_retention_and_persists_mcp_stats_rollups() {
        let mut store = SessionCorrelationStore::open_in_memory().unwrap();
        let old_ts = "2020-01-01T00:00:00.000Z";
        let fresh_ts = crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis());

        store
            .upsert_session("sess-old", None, None, old_ts, "evicted", "complete")
            .unwrap();
        store
            .upsert_session(
                "sess-new",
                Some("run-1"),
                None,
                &fresh_ts,
                "present",
                "complete",
            )
            .unwrap();

        let stats = McpInspectorStats {
            total_recorded: 12,
            retained: 12,
            error_count: 1,
            deadline_expired_count: 2,
            walk_incomplete_count: 1,
            truncated_count: 3,
            avg_latency_ms: 45,
            p95_latency_ms: 120,
            total_payload_bytes: 8192,
            by_tool: BTreeMap::new(),
        };
        store
            .record_mcp_rollup(&stats, Some("sess-new"), Some("run-1"))
            .unwrap();

        let pruned = store.prune_expired_at(crate::ledger::ids::now_millis());
        assert!(pruned >= 1);
        assert!(store.load_session_meta("sess-old").is_none());
        assert!(store.load_session_meta("sess-new").is_some());

        let rollups = store.list_mcp_rollups(Some("sess-new"), 10).unwrap();
        assert_eq!(rollups.len(), 1);
        assert_eq!(rollups[0].stats.p95_latency_ms, 120);
        assert_eq!(rollups[0].stats.deadline_expired_count, 2);
    }

    #[test]
    fn correlate_refs_matches_session_run_and_time_window() {
        let inv = NonStandardRefInventory {
            total_refs: 2,
            namespaces: vec![
                NonStandardRefNamespaceSummary {
                    namespace: "refs/gitpulse".into(),
                    count: 1,
                    oldest_timestamp: Some(1_700_000_000),
                    newest_timestamp: Some(1_700_000_000),
                    oldest_age_secs: Some(10),
                    newest_age_secs: Some(10),
                    samples: vec![NonStandardRefSample {
                        refname: "refs/gitpulse/proposals/sess-xyz".into(),
                        object_id: "abcdef123456".into(),
                        timestamp: Some(1_700_000_000),
                        age_secs: Some(10),
                    }],
                    truncated: false,
                },
                NonStandardRefNamespaceSummary {
                    namespace: "refs/backup".into(),
                    count: 1,
                    oldest_timestamp: Some(1_700_000_005),
                    newest_timestamp: Some(1_700_000_005),
                    oldest_age_secs: Some(5),
                    newest_age_secs: Some(5),
                    samples: vec![NonStandardRefSample {
                        refname: "refs/backup/run-77/pre-rebase".into(),
                        object_id: "123456abcdef".into(),
                        timestamp: Some(1_700_000_005),
                        age_secs: Some(5),
                    }],
                    truncated: false,
                },
            ],
        };
        let refs = correlate_refs_for_session(&inv, "sess-xyz", Some("run-77"), None, None);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].matched_by, "session_id");
        assert_eq!(refs[1].matched_by, "run_id");
    }
}
