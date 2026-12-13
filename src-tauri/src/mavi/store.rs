//! Unified host-owned SQLite WAL + FTS5 store for Mavi threads and timelines.
//!
//! Replaces the 60-item `localStorage` thread list and memory-only `Core::ring`
//! replay buffers with a durable, owner-only (`0600` on Unix) SQLite database
//! (`mavi_store.sqlite` in Waylode's app data directory).
//!
//! Every persisted entry and FTS5 turn is scrubbed through `wire::slim`,
//! `dc_redact::redact_secrets`, and `ledger::redact::text` before hitting disk,
//! tool output payloads are capped per entry, oldest archived entry bodies are
//! pruned beyond the configurable retention quota, and WAL growth is bounded
//! via `idle_trim::trim_sqlite_connection`.

use super::history;
use super::session::{MaviBackend, MaviEntry, MaviTarget};
use super::wire;
use crate::idle_trim::trim_sqlite_connection;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Default per-entry cap for stored tool output payloads (stdout, stderr,
/// tool_result content, gitDiff).
pub const DEFAULT_MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;

/// Default total database size budget before pruning oldest archived entry bodies.
pub const DEFAULT_MAX_DB_BYTES: u64 = 128 * 1024 * 1024;

/// Default page size for thread list queries.
pub const DEFAULT_THREADS_LIMIT: usize = 100;
/// Hard cap for thread list queries.
pub const MAX_THREADS_LIMIT: usize = 500;

/// Default page size for thread history queries.
pub const DEFAULT_HISTORY_LIMIT: usize = 2_000;
/// Hard cap for thread history queries.
pub const MAX_HISTORY_LIMIT: usize = 10_000;

/// Default limit for FTS5 search queries.
pub const DEFAULT_SEARCH_LIMIT: usize = 50;
/// Hard cap for FTS5 search queries.
pub const MAX_SEARCH_LIMIT: usize = 200;

/// How many write batches between retention checks.
const RETENTION_CHECK_INTERVAL: usize = 64;

/// Configurable retention budget for `mavi_store.sqlite`.
#[derive(Debug, Clone, Copy)]
pub struct RetentionBudget {
    pub max_tool_output_bytes: usize,
    pub max_db_bytes: u64,
}

impl Default for RetentionBudget {
    fn default() -> Self {
        Self {
            max_tool_output_bytes: DEFAULT_MAX_TOOL_OUTPUT_BYTES,
            max_db_bytes: DEFAULT_MAX_DB_BYTES,
        }
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mavi_threads (
    thread_key              TEXT PRIMARY KEY,
    title                   TEXT NOT NULL,
    backend                 TEXT NOT NULL DEFAULT 'claude',
    target_kind             TEXT NOT NULL,
    target_root             TEXT,
    target_host             TEXT,
    target_dir              TEXT,
    mode                    TEXT NOT NULL DEFAULT 'ask',
    model                   TEXT,
    conversation_id         TEXT,
    created_at_ms           INTEGER NOT NULL,
    last_activity_ms        INTEGER NOT NULL,
    seen_at_ms              INTEGER NOT NULL,
    moved_to_terminal_at_ms INTEGER,
    archived                INTEGER NOT NULL DEFAULT 0,
    turns                   INTEGER NOT NULL DEFAULT 0,
    touched_json            TEXT NOT NULL DEFAULT '[]',
    work_summary_json       TEXT,
    entries_pruned          INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_mavi_threads_archived_activity
    ON mavi_threads(archived, last_activity_ms DESC);
CREATE INDEX IF NOT EXISTS idx_mavi_threads_target_root
    ON mavi_threads(target_root);

CREATE TABLE IF NOT EXISTS mavi_entries (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_key  TEXT NOT NULL REFERENCES mavi_threads(thread_key) ON DELETE CASCADE,
    seq         INTEGER NOT NULL,
    at_ms       INTEGER NOT NULL,
    turn        INTEGER NOT NULL DEFAULT 0,
    line        TEXT NOT NULL,
    UNIQUE(thread_key, seq)
);
CREATE INDEX IF NOT EXISTS idx_mavi_entries_thread_seq
    ON mavi_entries(thread_key, seq);

CREATE TABLE IF NOT EXISTS mavi_turns (
    thread_key    TEXT NOT NULL REFERENCES mavi_threads(thread_key) ON DELETE CASCADE,
    turn          INTEGER NOT NULL,
    prompt        TEXT NOT NULL DEFAULT '',
    assistant     TEXT NOT NULL DEFAULT '',
    touched_paths TEXT NOT NULL DEFAULT '',
    at_ms         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (thread_key, turn)
);

CREATE VIRTUAL TABLE IF NOT EXISTS mavi_turns_fts USING fts5(
    thread_key UNINDEXED,
    turn UNINDEXED,
    prompt,
    assistant,
    touched_paths,
    tokenize='unicode61'
);
"#;

/// Persisted work summary attached to a thread record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedWorkSummary {
    pub text: String,
    pub model: String,
    pub engine: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

/// Wire shape of a persisted thread record returned to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MaviThreadRecord {
    pub key: String,
    pub title: String,
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub mode: String,
    pub model: Option<String>,
    pub conversation_id: Option<String>,
    pub created_at: u64,
    pub last_activity_at: u64,
    pub seen_at: u64,
    pub moved_to_terminal_at: Option<u64>,
    pub archived: bool,
    pub turns: u32,
    pub touched: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_summary: Option<PersistedWorkSummary>,
    pub entries_pruned: bool,
}

/// Input payload for creating, updating, or migrating thread records from the frontend.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MaviThreadUpsert {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub backend: MaviBackend,
    pub target: MaviTargetInput,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub last_activity_at: u64,
    #[serde(default)]
    pub seen_at: u64,
    #[serde(default)]
    pub moved_to_terminal_at: Option<u64>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub turns: Option<u32>,
    #[serde(default)]
    pub touched: Option<Vec<String>>,
    #[serde(default)]
    pub work_summary: Option<PersistedWorkSummary>,
    /// When true, explicitly clears `work_summary` in SQLite.
    #[serde(default)]
    pub clear_work_summary: bool,
}

fn default_mode() -> String {
    "ask".to_owned()
}

/// Deserializable mirror of `MaviTarget` for IPC inputs.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MaviTargetInput {
    Local { root: String },
    Ssh { host: String, dir: String },
}

impl From<MaviTargetInput> for MaviTarget {
    fn from(value: MaviTargetInput) -> Self {
        match value {
            MaviTargetInput::Local { root } => MaviTarget::Local { root },
            MaviTargetInput::Ssh { host, dir } => MaviTarget::Ssh { host, dir },
        }
    }
}

/// Paginated response for `cmd_mavi_threads_list`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviThreadsPage {
    pub records: Vec<MaviThreadRecord>,
    pub total: usize,
    pub active_count: usize,
    pub archived_count: usize,
    pub has_more: bool,
}

/// Source of a thread history read.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    Sqlite,
    ClaudeLegacy,
    Empty,
}

/// Paginated response for `cmd_mavi_thread_history`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviThreadHistoryPage {
    pub thread_key: String,
    pub entries: Vec<MaviEntry>,
    pub total: usize,
    pub next_seq: u64,
    pub has_more: bool,
    pub source: HistorySource,
    pub entries_pruned: bool,
}

/// Ranked FTS5 search hit returned by `cmd_mavi_thread_search`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviSearchHit {
    pub thread_key: String,
    pub title: String,
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub archived: bool,
    pub turn: u32,
    pub snippet: String,
    pub score: f64,
    pub last_activity_at: u64,
    pub matched_at_ms: u64,
}

/// Session metadata snapshot sent asynchronously from `Session` to the writer.
#[derive(Debug, Clone)]
pub(crate) struct SessionMetaSync {
    pub thread_key: String,
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub mode: String,
    pub model: Option<String>,
    pub conversation_id: Option<String>,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    pub turns: u32,
    pub touched: Vec<String>,
}

/// Canonical path to `mavi_store.sqlite` inside Waylode's app data directory.
pub fn default_store_path() -> Result<PathBuf, String> {
    let dir = crate::workbench::conversation::waylode_config_dir()
        .or_else(crate::tool_config::default_config_dir)
        .ok_or_else(|| "Could not determine Waylode app data directory.".to_owned())?;
    Ok(dir.join("mavi_store.sqlite"))
}

/// Restricts a file on Unix to owner read/write (`0600`). No-op on non-Unix.
fn enforce_owner_only_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Scrubs text through `dc_redact::redact_secrets` and `ledger::redact::text`.
pub(crate) fn scrub_text(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

fn truncate_bytes(text: &str, max: usize) -> Option<String> {
    if text.len() <= max {
        return None;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!(
        "{}\n… [{} more bytes omitted in store]",
        &text[..end],
        text.len() - end
    ))
}

/// Caps oversized tool output fields in a prepared timeline JSON line so a
/// noisy command or large file read cannot bloat `mavi_store.sqlite`.
fn cap_tool_outputs(value: &mut Value, max_bytes: usize) {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return;
    }
    if let Some(result) = value
        .get_mut("tool_use_result")
        .and_then(Value::as_object_mut)
    {
        for key in ["stdout", "stderr", "content", "gitDiff"] {
            if let Some(Value::String(text)) = result.get_mut(key) {
                if let Some(cut) = truncate_bytes(text, max_bytes) {
                    *text = cut;
                }
            }
        }
    }
    if let Some(Value::Array(blocks)) = value.pointer_mut("/message/content") {
        for block in blocks {
            match block.get_mut("content") {
                Some(Value::String(text)) => {
                    if let Some(cut) = truncate_bytes(text, max_bytes) {
                        *text = cut;
                    }
                }
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(Value::String(text)) = part.get_mut("text") {
                            if let Some(cut) = truncate_bytes(text, max_bytes) {
                                *text = cut;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Recursively scrubs every string leaf in a JSON value so contextual
/// redaction can never corrupt JSON syntax.
fn scrub_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            let clean = scrub_text(s);
            if clean != *s {
                *s = clean;
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_json_value(item);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                scrub_json_value(v);
            }
        }
        _ => {}
    }
}

/// Prepares, caps tool output payloads, and runs both `dc_redact::redact_secrets`
/// and `ledger::redact::text` on a timeline line before writing to SQLite.
pub(crate) fn scrub_entry_line(raw: &str, max_tool_output_bytes: usize) -> String {
    let prepared = wire::prepare(raw.to_owned()).text;
    match serde_json::from_str::<Value>(&prepared) {
        Ok(mut value) => {
            wire::slim(&mut value);
            cap_tool_outputs(&mut value, max_tool_output_bytes);
            scrub_json_value(&mut value);
            let serialized = value.to_string();
            let double_scrubbed = scrub_text(&serialized);
            if serde_json::from_str::<Value>(&double_scrubbed).is_ok() {
                double_scrubbed
            } else {
                serialized
            }
        }
        Err(_) => {
            let clean = scrub_text(&prepared);
            truncate_bytes(&clean, max_tool_output_bytes).unwrap_or(clean)
        }
    }
}

fn backend_to_str(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "acp",
    }
}

fn backend_from_str(s: &str) -> MaviBackend {
    match s {
        "codex" => MaviBackend::Codex,
        "acp" => MaviBackend::Acp,
        _ => MaviBackend::Claude,
    }
}

/// Sanitizes a raw user search query into a safe FTS5 `MATCH` expression.
/// Splits into whitespace-delimited tokens, strips FTS5 syntax operators, and
/// matches each token as a quoted prefix (`"token"*`) combined with `AND`.
pub(crate) fn build_fts5_match_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|tok| {
            tok.chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
                .collect::<String>()
        })
        .filter(|tok| !tok.is_empty())
        .take(12)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let expr = tokens
        .into_iter()
        .map(|tok| format!("\"{}\"*", tok.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" AND ");
    Some(expr)
}

/// Extracted searchable text from one timeline line.
struct TurnExtract {
    turn: Option<u32>,
    prompt: Option<String>,
    assistant: Option<String>,
    touched: Vec<String>,
}

fn extract_turn_content(line: &str) -> TurnExtract {
    let mut out = TurnExtract {
        turn: None,
        prompt: None,
        assistant: None,
        touched: Vec::new(),
    };
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return out;
    };
    match value.get("type").and_then(Value::as_str) {
        Some("mavi_user") => {
            out.turn = value
                .get("turn")
                .and_then(Value::as_u64)
                .and_then(|t| u32::try_from(t).ok());
            if value.get("automatic").and_then(Value::as_bool) != Some(true) {
                if let Some(text) = value
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.prompt = Some(text.to_owned());
                }
            }
        }
        Some("assistant") => {
            let is_subagent = value
                .get("parent_tool_use_id")
                .and_then(Value::as_str)
                .is_some();
            let mut prose = Vec::new();
            let blocks = value.pointer("/message/content").and_then(Value::as_array);
            for block in blocks.into_iter().flatten() {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") if !is_subagent => {
                        if let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            prose.push(text.to_owned());
                        }
                    }
                    Some("tool_use") => {
                        if let Some(input) = block.get("input").and_then(Value::as_object) {
                            for key in ["file_path", "notebook_path", "path"] {
                                if let Some(path) = input
                                    .get(key)
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    out.touched.push(path.to_owned());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !prose.is_empty() {
                out.assistant = Some(prose.join("\n"));
            }
        }
        Some("mavi_turn_files") => {
            out.turn = value
                .get("turn")
                .and_then(Value::as_u64)
                .and_then(|t| u32::try_from(t).ok());
            if let Some(moved) = value.get("moved").and_then(Value::as_array) {
                for item in moved {
                    if let Some(path) = item
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        out.touched.push(path.to_owned());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Direct synchronous handle to `mavi_store.sqlite` (owned by the background
/// actor thread in production, and usable directly in unit tests).
pub struct MaviStore {
    conn: Connection,
    db_path: Option<PathBuf>,
    budget: RetentionBudget,
    write_ops_since_retention: usize,
}

impl MaviStore {
    /// Opens (or creates) `mavi_store.sqlite` at `db_path` in WAL mode with
    /// owner-only (`0600`) permissions on Unix.
    pub fn open_at(db_path: &Path) -> Result<Self, String> {
        Self::open_at_with_budget(db_path, RetentionBudget::default())
    }

    /// Opens `mavi_store.sqlite` with a custom retention budget.
    pub fn open_at_with_budget(db_path: &Path, budget: RetentionBudget) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        // Pre-create with 0600 on Unix so the file is never world-readable even briefly.
        #[cfg(unix)]
        if !db_path.exists() {
            use std::os::unix::fs::OpenOptionsExt;
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(db_path);
        }
        let conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        enforce_owner_only_permissions(db_path);
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| format!("foreign_keys pragma: {e}"))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("init mavi_store schema: {e}"))?;
        enforce_owner_only_permissions(db_path);
        enforce_owner_only_permissions(&PathBuf::from(format!("{}-wal", db_path.display())));
        enforce_owner_only_permissions(&PathBuf::from(format!("{}-shm", db_path.display())));
        Ok(Self {
            conn,
            db_path: Some(db_path.to_path_buf()),
            budget,
            write_ops_since_retention: 0,
        })
    }

    /// Opens an in-memory store for fast unit tests.
    #[cfg(test)]
    pub fn open_in_memory_with_budget(budget: RetentionBudget) -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            db_path: None,
            budget,
            write_ops_since_retention: 0,
        })
    }

    /// Runs `PRAGMA shrink_memory` and bounded `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub fn trim_idle(&self) -> bool {
        trim_sqlite_connection(&self.conn)
    }

    /// Approximate database size in bytes (on-disk file + WAL, or SQLite page size * page count).
    pub fn db_size_bytes(&self) -> u64 {
        if let Some(path) = &self.db_path {
            let main_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let wal_path = PathBuf::from(format!("{}-wal", path.display()));
            let wal_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
            return main_len.saturating_add(wal_len);
        }
        let page_count: i64 = self
            .conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap_or(0);
        let page_size: i64 = self
            .conn
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .unwrap_or(4096);
        u64::try_from(page_count.saturating_mul(page_size)).unwrap_or(0)
    }

    /// Prunes oldest archived threads' `mavi_entries` bodies when the database
    /// exceeds `budget.max_db_bytes`, preserving thread metadata and FTS5 turns.
    pub fn enforce_retention(&mut self) -> Result<usize, String> {
        if self.db_size_bytes() <= self.budget.max_db_bytes {
            return Ok(0);
        }
        let mut pruned_threads = 0usize;
        loop {
            let candidate: Option<String> = self
                .conn
                .query_row(
                    "SELECT t.thread_key
                     FROM mavi_threads t
                     WHERE t.archived = 1
                       AND t.entries_pruned = 0
                       AND EXISTS (SELECT 1 FROM mavi_entries e WHERE e.thread_key = t.thread_key)
                     ORDER BY t.last_activity_ms ASC
                     LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some(thread_key) = candidate else {
                break;
            };
            let tx = self.conn.transaction().map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM mavi_entries WHERE thread_key = ?1",
                params![thread_key],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE mavi_threads SET entries_pruned = 1 WHERE thread_key = ?1",
                params![thread_key],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            pruned_threads += 1;

            let _ = self.conn.execute_batch("PRAGMA incremental_vacuum;");
            let _ = trim_sqlite_connection(&self.conn);
            if self.db_size_bytes() <= self.budget.max_db_bytes {
                break;
            }
        }
        Ok(pruned_threads)
    }

    /// Ensures a parent row exists in `mavi_threads` for a live session.
    pub(crate) fn sync_session_meta(&mut self, meta: &SessionMetaSync) -> Result<(), String> {
        let (kind, root, host, dir) = match &meta.target {
            MaviTarget::Local { root } => ("local", Some(root.as_str()), None, None),
            MaviTarget::Ssh { host, dir } => ("ssh", None, Some(host.as_str()), Some(dir.as_str())),
        };
        let clean_touched: Vec<String> = meta.touched.iter().map(|p| scrub_text(p)).collect();
        let touched_json = serde_json::to_string(&clean_touched).unwrap_or_else(|_| "[]".into());
        let backend = backend_to_str(meta.backend);
        self.conn
            .execute(
                "INSERT INTO mavi_threads (
                    thread_key, title, backend, target_kind, target_root, target_host, target_dir,
                    mode, model, conversation_id, created_at_ms, last_activity_ms, seen_at_ms,
                    archived, turns, touched_json
                 ) VALUES (?1, 'Untitled thread', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?10, 0, ?12, ?13)
                 ON CONFLICT(thread_key) DO UPDATE SET
                    backend = excluded.backend,
                    target_kind = excluded.target_kind,
                    target_root = excluded.target_root,
                    target_host = excluded.target_host,
                    target_dir = excluded.target_dir,
                    mode = excluded.mode,
                    model = COALESCE(excluded.model, mavi_threads.model),
                    conversation_id = COALESCE(excluded.conversation_id, mavi_threads.conversation_id),
                    last_activity_ms = MAX(mavi_threads.last_activity_ms, excluded.last_activity_ms),
                    turns = MAX(mavi_threads.turns, excluded.turns),
                    touched_json = CASE
                        WHEN excluded.touched_json != '[]' THEN excluded.touched_json
                        ELSE mavi_threads.touched_json
                    END",
                params![
                    meta.thread_key,
                    backend,
                    kind,
                    root,
                    host,
                    dir,
                    meta.mode,
                    meta.model,
                    meta.conversation_id,
                    meta.started_at_ms as i64,
                    meta.last_activity_ms as i64,
                    meta.turns as i64,
                    touched_json,
                ],
            )
            .map_err(|e| format!("sync session meta: {e}"))?;
        Ok(())
    }

    /// Upserts one or more thread records (used for frontend metadata updates
    /// and one-time `localStorage` migration).
    pub fn upsert_threads(&mut self, records: &[MaviThreadUpsert]) -> Result<usize, String> {
        if records.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let mut count = 0usize;
        for rec in records {
            let key = rec.key.trim();
            if key.is_empty() {
                continue;
            }
            let title = scrub_text(rec.title.trim());
            let title = if title.is_empty() {
                "Untitled thread".to_owned()
            } else {
                title.chars().take(200).collect()
            };
            let backend = backend_to_str(rec.backend);
            let target: MaviTarget = rec.target.clone().into();
            let (kind, root, host, dir) = match &target {
                MaviTarget::Local { root } => ("local", Some(root.as_str()), None, None),
                MaviTarget::Ssh { host, dir } => {
                    ("ssh", None, Some(host.as_str()), Some(dir.as_str()))
                }
            };
            let touched_json = rec.touched.as_ref().map(|paths| {
                let clean: Vec<String> = paths.iter().map(|p| scrub_text(p)).collect();
                serde_json::to_string(&clean).unwrap_or_else(|_| "[]".into())
            });
            let work_summary_json = rec.work_summary.as_ref().map(|ws| {
                let mut clean = ws.clone();
                clean.text = scrub_text(&clean.text);
                serde_json::to_string(&clean).unwrap_or_else(|_| "null".into())
            });
            let archived_val: i64 = if rec.archived.unwrap_or(false) { 1 } else { 0 };
            let archived_provided: i64 = if rec.archived.is_some() { 1 } else { 0 };
            let clear_summary: i64 = if rec.clear_work_summary { 1 } else { 0 };
            let turns_val: i64 = i64::from(rec.turns.unwrap_or(0));

            tx.execute(
                "INSERT INTO mavi_threads (
                    thread_key, title, backend, target_kind, target_root, target_host, target_dir,
                    mode, model, conversation_id, created_at_ms, last_activity_ms, seen_at_ms,
                    moved_to_terminal_at_ms, archived, turns, touched_json, work_summary_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, COALESCE(?17, '[]'), ?18)
                 ON CONFLICT(thread_key) DO UPDATE SET
                    title = excluded.title,
                    backend = CASE
                        WHEN mavi_threads.backend != 'claude' AND excluded.backend = 'claude' THEN mavi_threads.backend
                        ELSE excluded.backend
                    END,
                    target_kind = excluded.target_kind,
                    target_root = excluded.target_root,
                    target_host = excluded.target_host,
                    target_dir = excluded.target_dir,
                    mode = excluded.mode,
                    model = COALESCE(excluded.model, mavi_threads.model),
                    conversation_id = COALESCE(excluded.conversation_id, mavi_threads.conversation_id),
                    created_at_ms = CASE
                        WHEN mavi_threads.created_at_ms > 0 AND excluded.created_at_ms > 0
                        THEN MIN(mavi_threads.created_at_ms, excluded.created_at_ms)
                        ELSE MAX(mavi_threads.created_at_ms, excluded.created_at_ms)
                    END,
                    last_activity_ms = MAX(mavi_threads.last_activity_ms, excluded.last_activity_ms),
                    seen_at_ms = MAX(mavi_threads.seen_at_ms, excluded.seen_at_ms),
                    moved_to_terminal_at_ms = excluded.moved_to_terminal_at_ms,
                    archived = CASE WHEN ?19 = 1 THEN excluded.archived ELSE mavi_threads.archived END,
                    turns = MAX(mavi_threads.turns, excluded.turns),
                    touched_json = COALESCE(?17, mavi_threads.touched_json),
                    work_summary_json = CASE
                        WHEN ?20 = 1 THEN NULL
                        WHEN excluded.work_summary_json IS NOT NULL THEN excluded.work_summary_json
                        ELSE mavi_threads.work_summary_json
                    END",
                params![
                    key,
                    title,
                    backend,
                    kind,
                    root,
                    host,
                    dir,
                    rec.mode,
                    rec.model,
                    rec.conversation_id,
                    rec.created_at as i64,
                    rec.last_activity_at as i64,
                    rec.seen_at as i64,
                    rec.moved_to_terminal_at.map(|v| v as i64),
                    archived_val,
                    turns_val,
                    touched_json,
                    work_summary_json,
                    archived_provided,
                    clear_summary,
                ],
            )
            .map_err(|e| format!("upsert thread {key}: {e}"))?;
            count += 1;
        }
        tx.commit().map_err(|e| format!("commit upsert: {e}"))?;
        Ok(count)
    }

    /// Appends a batch of scrubbed timeline entries and updates `mavi_turns` + `mavi_turns_fts`.
    pub(crate) fn append_entries_batch(&mut self, batch: &[PendingEntry]) -> Result<(), String> {
        if batch.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let mut dirty_turns: HashSet<(String, u32)> = HashSet::new();

        for item in batch {
            // If this is a legacy history seed and SQLite already has entries for the
            // thread, skip it to avoid duplicating earlier turns on resume.
            if item.is_history_seed {
                let existing: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM mavi_entries WHERE thread_key = ?1",
                        params![item.thread_key],
                        |row| row.get(0),
                    )
                    .unwrap_or(0);
                if existing > 0 {
                    continue;
                }
            }

            // Ensure parent row exists even if Session::push races ahead of frontend upsert.
            let (kind, root, host, dir) = match &item.target {
                MaviTarget::Local { root } => ("local", Some(root.as_str()), None, None),
                MaviTarget::Ssh { host, dir } => {
                    ("ssh", None, Some(host.as_str()), Some(dir.as_str()))
                }
            };
            tx.execute(
                "INSERT OR IGNORE INTO mavi_threads (
                    thread_key, title, backend, target_kind, target_root, target_host, target_dir,
                    mode, created_at_ms, last_activity_ms, seen_at_ms, archived, turns
                 ) VALUES (?1, 'Untitled thread', ?2, ?3, ?4, ?5, ?6, 'ask', ?7, ?7, ?7, 0, ?8)",
                params![
                    item.thread_key,
                    backend_to_str(item.backend),
                    kind,
                    root,
                    host,
                    dir,
                    item.at_ms as i64,
                    item.turn as i64,
                ],
            )
            .map_err(|e| format!("ensure parent thread: {e}"))?;

            let scrubbed_line = scrub_entry_line(&item.line, self.budget.max_tool_output_bytes);
            let next_seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM mavi_entries WHERE thread_key = ?1",
                    params![item.thread_key],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;

            let extracted = extract_turn_content(&scrubbed_line);
            let turn = extracted.turn.unwrap_or(item.turn);

            tx.execute(
                "INSERT INTO mavi_entries (thread_key, seq, at_ms, turn, line)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    item.thread_key,
                    next_seq,
                    item.at_ms as i64,
                    turn as i64,
                    scrubbed_line,
                ],
            )
            .map_err(|e| format!("insert entry: {e}"))?;

            tx.execute(
                "UPDATE mavi_threads
                 SET last_activity_ms = MAX(last_activity_ms, ?2),
                     turns = MAX(turns, ?3),
                     entries_pruned = 0
                 WHERE thread_key = ?1",
                params![item.thread_key, item.at_ms as i64, turn as i64],
            )
            .map_err(|e| e.to_string())?;

            let has_fts_content = extracted.prompt.is_some()
                || extracted.assistant.is_some()
                || !extracted.touched.is_empty();
            if has_fts_content {
                let effective_turn = turn.max(1);
                let prompt = extracted
                    .prompt
                    .as_deref()
                    .map(scrub_text)
                    .unwrap_or_default();
                let assistant = extracted
                    .assistant
                    .as_deref()
                    .map(scrub_text)
                    .unwrap_or_default();
                let touched = extracted
                    .touched
                    .iter()
                    .map(|p| scrub_text(p))
                    .collect::<Vec<_>>()
                    .join(" ");

                tx.execute(
                    "INSERT INTO mavi_turns (thread_key, turn, prompt, assistant, touched_paths, at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(thread_key, turn) DO UPDATE SET
                        prompt = CASE
                            WHEN excluded.prompt = '' THEN mavi_turns.prompt
                            WHEN mavi_turns.prompt = '' THEN excluded.prompt
                            ELSE mavi_turns.prompt || char(10) || excluded.prompt
                        END,
                        assistant = CASE
                            WHEN excluded.assistant = '' THEN mavi_turns.assistant
                            WHEN mavi_turns.assistant = '' THEN excluded.assistant
                            ELSE mavi_turns.assistant || char(10) || excluded.assistant
                        END,
                        touched_paths = CASE
                            WHEN excluded.touched_paths = '' THEN mavi_turns.touched_paths
                            WHEN mavi_turns.touched_paths = '' THEN excluded.touched_paths
                            ELSE mavi_turns.touched_paths || ' ' || excluded.touched_paths
                        END,
                        at_ms = MAX(mavi_turns.at_ms, excluded.at_ms)",
                    params![
                        item.thread_key,
                        effective_turn as i64,
                        prompt,
                        assistant,
                        touched,
                        item.at_ms as i64,
                    ],
                )
                .map_err(|e| format!("upsert mavi_turns: {e}"))?;
                dirty_turns.insert((item.thread_key.clone(), effective_turn));
            }
        }

        // Sync dirty turns into the FTS5 virtual table.
        for (thread_key, turn) in dirty_turns {
            tx.execute(
                "DELETE FROM mavi_turns_fts WHERE thread_key = ?1 AND turn = ?2",
                params![thread_key, turn as i64],
            )
            .map_err(|e| format!("delete fts turn: {e}"))?;
            tx.execute(
                "INSERT INTO mavi_turns_fts (thread_key, turn, prompt, assistant, touched_paths)
                 SELECT thread_key, turn, prompt, assistant, touched_paths
                 FROM mavi_turns
                 WHERE thread_key = ?1 AND turn = ?2",
                params![thread_key, turn as i64],
            )
            .map_err(|e| format!("insert fts turn: {e}"))?;
        }

        tx.commit().map_err(|e| format!("commit entries: {e}"))?;

        self.write_ops_since_retention += 1;
        if self.write_ops_since_retention >= RETENTION_CHECK_INTERVAL {
            self.write_ops_since_retention = 0;
            let _ = self.enforce_retention();
        }
        Ok(())
    }

    fn read_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MaviThreadRecord> {
        let target_kind: String = row.get(3)?;
        let target_root: Option<String> = row.get(4)?;
        let target_host: Option<String> = row.get(5)?;
        let target_dir: Option<String> = row.get(6)?;
        let target = if target_kind == "ssh" {
            MaviTarget::Ssh {
                host: target_host.unwrap_or_default(),
                dir: target_dir.unwrap_or_else(|| "~".into()),
            }
        } else {
            MaviTarget::Local {
                root: target_root.unwrap_or_default(),
            }
        };
        let backend_str: String = row.get(2)?;
        let touched_json: String = row.get(16)?;
        let touched: Vec<String> = serde_json::from_str(&touched_json).unwrap_or_default();
        let work_summary_json: Option<String> = row.get(17)?;
        let work_summary: Option<PersistedWorkSummary> = work_summary_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        Ok(MaviThreadRecord {
            key: row.get(0)?,
            title: row.get(1)?,
            backend: backend_from_str(&backend_str),
            target,
            mode: row.get(7)?,
            model: row.get(8)?,
            conversation_id: row.get(9)?,
            created_at: u64::try_from(row.get::<_, i64>(10)?).unwrap_or(0),
            last_activity_at: u64::try_from(row.get::<_, i64>(11)?).unwrap_or(0),
            seen_at: u64::try_from(row.get::<_, i64>(12)?).unwrap_or(0),
            moved_to_terminal_at: row
                .get::<_, Option<i64>>(13)?
                .and_then(|v| u64::try_from(v).ok()),
            archived: row.get::<_, i64>(14)? != 0,
            turns: u32::try_from(row.get::<_, i64>(15)?).unwrap_or(0),
            touched,
            work_summary,
            entries_pruned: row.get::<_, i64>(18)? != 0,
        })
    }

    /// Returns a single thread record by key.
    pub fn get_thread(&self, thread_key: &str) -> Result<Option<MaviThreadRecord>, String> {
        self.conn
            .query_row(
                "SELECT thread_key, title, backend, target_kind, target_root, target_host, target_dir,
                        mode, model, conversation_id, created_at_ms, last_activity_ms, seen_at_ms,
                        moved_to_terminal_at_ms, archived, turns, touched_json, work_summary_json,
                        entries_pruned
                 FROM mavi_threads
                 WHERE thread_key = ?1",
                params![thread_key],
                Self::read_thread_row,
            )
            .optional()
            .map_err(|e| format!("get thread: {e}"))
    }

    /// Lists paginated active or archived thread records, newest activity first.
    pub fn list_threads(
        &self,
        archived: bool,
        limit: usize,
        offset: usize,
    ) -> Result<MaviThreadsPage, String> {
        let capped_limit = limit.clamp(1, MAX_THREADS_LIMIT);
        let archived_flag: i64 = if archived { 1 } else { 0 };
        let active_count: usize = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM mavi_threads WHERE archived = 0",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| usize::try_from(n).unwrap_or(0))
            .map_err(|e| e.to_string())?;
        let archived_count: usize = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM mavi_threads WHERE archived = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| usize::try_from(n).unwrap_or(0))
            .map_err(|e| e.to_string())?;
        let total = if archived {
            archived_count
        } else {
            active_count
        };

        let mut stmt = self
            .conn
            .prepare(
                "SELECT thread_key, title, backend, target_kind, target_root, target_host, target_dir,
                        mode, model, conversation_id, created_at_ms, last_activity_ms, seen_at_ms,
                        moved_to_terminal_at_ms, archived, turns, touched_json, work_summary_json,
                        entries_pruned
                 FROM mavi_threads
                 WHERE archived = ?1
                 ORDER BY last_activity_ms DESC, created_at_ms DESC
                 LIMIT ?2 OFFSET ?3",
            )
            .map_err(|e| e.to_string())?;
        let records = stmt
            .query_map(
                params![archived_flag, capped_limit as i64, offset as i64],
                Self::read_thread_row,
            )
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let has_more = offset.saturating_add(records.len()) < total;
        Ok(MaviThreadsPage {
            records,
            total,
            active_count,
            archived_count,
            has_more,
        })
    }

    /// Reads paged timeline entries for `thread_key` from SQLite without
    /// spawning an agent or opening an SSH connection.
    ///
    /// Falls back to `history::load` for legacy local Claude threads imported
    /// from `localStorage` that have no `mavi_entries` rows yet.
    pub fn thread_history(
        &self,
        thread_key: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<MaviThreadHistoryPage, String> {
        let capped_limit = limit.clamp(1, MAX_HISTORY_LIMIT);
        let thread = self.get_thread(thread_key)?;
        let entries_pruned = thread.as_ref().is_some_and(|t| t.entries_pruned);

        let total: usize = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM mavi_entries WHERE thread_key = ?1",
                params![thread_key],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| usize::try_from(n).unwrap_or(0))
            .map_err(|e| e.to_string())?;

        if total > 0 {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT seq, line, at_ms
                     FROM mavi_entries
                     WHERE thread_key = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let entries: Vec<MaviEntry> = stmt
                .query_map(
                    params![thread_key, after_seq as i64, capped_limit as i64],
                    |row| {
                        Ok(MaviEntry {
                            seq: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                            line: row.get(1)?,
                            at_ms: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                        })
                    },
                )
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            let last_seq = entries.last().map(|e| e.seq).unwrap_or(after_seq);
            let remaining: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM mavi_entries WHERE thread_key = ?1 AND seq > ?2",
                    params![thread_key, last_seq as i64],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            let max_seq: u64 = self
                .conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM mavi_entries WHERE thread_key = ?1",
                    params![thread_key],
                    |row| row.get::<_, i64>(0),
                )
                .map(|n| u64::try_from(n).unwrap_or(0))
                .unwrap_or(last_seq);

            return Ok(MaviThreadHistoryPage {
                thread_key: thread_key.to_owned(),
                entries,
                total,
                next_seq: max_seq.saturating_add(1),
                has_more: remaining > 0,
                source: HistorySource::Sqlite,
                entries_pruned,
            });
        }

        // Legacy fallback: imported local Claude thread with no SQLite rows yet.
        if !entries_pruned && after_seq == 0 {
            if let Some(ref record) = thread {
                if record.backend == MaviBackend::Claude {
                    if let (MaviTarget::Local { root }, Some(conv_id)) =
                        (&record.target, record.conversation_id.as_deref())
                    {
                        if let Ok(loaded) = history::load(Path::new(root), conv_id) {
                            let all_len = loaded.lines.len();
                            let entries: Vec<MaviEntry> = loaded
                                .lines
                                .into_iter()
                                .take(capped_limit)
                                .enumerate()
                                .map(|(idx, line)| MaviEntry {
                                    seq: (idx as u64) + 1,
                                    line,
                                    at_ms: record.last_activity_at,
                                })
                                .collect();
                            let has_more = entries.len() < all_len;
                            let next_seq = (entries.len() as u64).saturating_add(1);
                            return Ok(MaviThreadHistoryPage {
                                thread_key: thread_key.to_owned(),
                                entries,
                                total: all_len,
                                next_seq,
                                has_more,
                                source: HistorySource::ClaudeLegacy,
                                entries_pruned: false,
                            });
                        }
                    }
                }
            }
        }

        Ok(MaviThreadHistoryPage {
            thread_key: thread_key.to_owned(),
            entries: Vec::new(),
            total: 0,
            next_seq: 1,
            has_more: false,
            source: HistorySource::Empty,
            entries_pruned,
        })
    }

    /// Loads all persisted entries (or legacy Claude fallback) for summarization.
    pub fn load_for_summary(
        &self,
        thread_key: &str,
    ) -> Result<(Option<MaviThreadRecord>, Vec<MaviEntry>), String> {
        let record = self.get_thread(thread_key)?;
        let page = self.thread_history(thread_key, 0, MAX_HISTORY_LIMIT)?;
        Ok((record, page.entries))
    }

    /// Searches across all active and archived threads using FTS5 BM25 ranking.
    ///
    /// Highlighted match terms in `snippet` are wrapped in `«` and `»` so the
    /// UI can style them safely without raw HTML injection.
    pub fn search_threads(
        &self,
        raw_query: &str,
        repo_path: Option<&str>,
        archived: Option<bool>,
        limit: usize,
    ) -> Result<Vec<MaviSearchHit>, String> {
        let Some(match_expr) = build_fts5_match_query(raw_query) else {
            return Ok(Vec::new());
        };
        let capped = limit.clamp(1, MAX_SEARCH_LIMIT);
        let archived_filter: Option<i64> = archived.map(|b| if b { 1 } else { 0 });
        let repo_filter = repo_path.map(str::trim).filter(|s| !s.is_empty());

        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.thread_key,
                        t.title,
                        t.backend,
                        t.target_kind,
                        t.target_root,
                        t.target_host,
                        t.target_dir,
                        t.archived,
                        f.turn,
                        COALESCE(
                            NULLIF(snippet(mavi_turns_fts, 3, '«', '»', '…', 18), ''),
                            NULLIF(snippet(mavi_turns_fts, 2, '«', '»', '…', 18), ''),
                            snippet(mavi_turns_fts, 4, '«', '»', '…', 18)
                        ) AS snip,
                        -bm25(mavi_turns_fts, 0.0, 0.0, 2.5, 2.0, 1.5) AS rank_score,
                        t.last_activity_ms,
                        COALESCE(mt.at_ms, t.last_activity_ms) AS matched_at_ms
                 FROM mavi_turns_fts f
                 JOIN mavi_threads t ON t.thread_key = f.thread_key
                 LEFT JOIN mavi_turns mt ON mt.thread_key = f.thread_key AND mt.turn = f.turn
                 WHERE mavi_turns_fts MATCH ?1
                   AND (?2 IS NULL OR t.target_root = ?2)
                   AND (?3 IS NULL OR t.archived = ?3)
                 ORDER BY rank_score DESC, matched_at_ms DESC
                 LIMIT ?4",
            )
            .map_err(|e| format!("prepare FTS5 search: {e}"))?;

        let rows = stmt
            .query_map(
                params![match_expr, repo_filter, archived_filter, capped as i64],
                |row| {
                    let target_kind: String = row.get(3)?;
                    let target_root: Option<String> = row.get(4)?;
                    let target_host: Option<String> = row.get(5)?;
                    let target_dir: Option<String> = row.get(6)?;
                    let target = if target_kind == "ssh" {
                        MaviTarget::Ssh {
                            host: target_host.unwrap_or_default(),
                            dir: target_dir.unwrap_or_else(|| "~".into()),
                        }
                    } else {
                        MaviTarget::Local {
                            root: target_root.unwrap_or_default(),
                        }
                    };
                    let backend_str: String = row.get(2)?;
                    Ok(MaviSearchHit {
                        thread_key: row.get(0)?,
                        title: row.get(1)?,
                        backend: backend_from_str(&backend_str),
                        target,
                        archived: row.get::<_, i64>(7)? != 0,
                        turn: u32::try_from(row.get::<_, i64>(8)?).unwrap_or(1),
                        snippet: row.get(9)?,
                        score: row.get(10)?,
                        last_activity_at: u64::try_from(row.get::<_, i64>(11)?).unwrap_or(0),
                        matched_at_ms: u64::try_from(row.get::<_, i64>(12)?).unwrap_or(0),
                    })
                },
            )
            .map_err(|e| format!("execute FTS5 search: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read FTS5 hit: {e}"))?);
        }
        Ok(out)
    }

    /// Archives or restores a thread record.
    pub fn set_archived(
        &mut self,
        thread_key: &str,
        archived: bool,
    ) -> Result<MaviThreadRecord, String> {
        let updated = self
            .conn
            .execute(
                "UPDATE mavi_threads SET archived = ?2 WHERE thread_key = ?1",
                params![thread_key, if archived { 1i64 } else { 0i64 }],
            )
            .map_err(|e| format!("archive thread: {e}"))?;
        if updated == 0 {
            return Err("That Mavi thread was not found.".into());
        }
        self.get_thread(thread_key)?
            .ok_or_else(|| "That Mavi thread was not found.".into())
    }

    /// Permanently removes a thread and its persisted entries/FTS5 rows.
    pub fn delete_thread(&mut self, thread_key: &str) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM mavi_turns_fts WHERE thread_key = ?1",
            params![thread_key],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM mavi_threads WHERE thread_key = ?1",
            params![thread_key],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// One queued entry for the background SQLite writer.
pub(crate) struct PendingEntry {
    pub thread_key: String,
    pub backend: MaviBackend,
    pub target: MaviTarget,
    pub turn: u32,
    pub line: String,
    pub at_ms: u64,
    pub is_history_seed: bool,
}

type SummaryLoadResult = Result<(Option<MaviThreadRecord>, Vec<MaviEntry>), String>;

enum StoreOp {
    AppendEntry(PendingEntry),
    SyncSessionMeta(SessionMetaSync),
    UpsertThreads(
        Vec<MaviThreadUpsert>,
        mpsc::SyncSender<Result<usize, String>>,
    ),
    ListThreads {
        archived: bool,
        limit: usize,
        offset: usize,
        reply: mpsc::SyncSender<Result<MaviThreadsPage, String>>,
    },
    ThreadHistory {
        thread_key: String,
        after_seq: u64,
        limit: usize,
        reply: mpsc::SyncSender<Result<MaviThreadHistoryPage, String>>,
    },
    SearchThreads {
        query: String,
        repo_path: Option<String>,
        archived: Option<bool>,
        limit: usize,
        reply: mpsc::SyncSender<Result<Vec<MaviSearchHit>, String>>,
    },
    SetArchived {
        thread_key: String,
        archived: bool,
        reply: mpsc::SyncSender<Result<MaviThreadRecord, String>>,
    },
    DeleteThread {
        thread_key: String,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
    LoadForSummary {
        thread_key: String,
        reply: mpsc::SyncSender<SummaryLoadResult>,
    },
    Flush(mpsc::SyncSender<()>),
    TrimIdle(mpsc::SyncSender<bool>),
}

/// Cloneable, non-blocking handle to the background `mavi_store.sqlite` actor.
#[derive(Clone)]
pub(crate) struct MaviStoreHandle {
    tx: mpsc::Sender<StoreOp>,
}

impl MaviStoreHandle {
    /// Opens `mavi_store.sqlite` at `db_path` and starts the background writer thread.
    pub(crate) fn open_at(db_path: PathBuf) -> Result<Self, String> {
        Self::open_at_with_budget(db_path, RetentionBudget::default())
    }

    /// Opens `mavi_store.sqlite` with a custom retention budget.
    pub(crate) fn open_at_with_budget(
        db_path: PathBuf,
        budget: RetentionBudget,
    ) -> Result<Self, String> {
        let store = MaviStore::open_at_with_budget(&db_path, budget)?;
        let (tx, rx) = mpsc::channel::<StoreOp>();
        crate::supervisor::spawn_one_of_many("mavi-store-writer", "mavi", move || {
            run_actor(store, rx);
        })
        .map_err(|e| format!("spawn mavi store writer: {e}"))?;
        Ok(Self { tx })
    }

    /// Enqueues a prepared line for asynchronous persistence without blocking.
    pub(crate) fn enqueue_entry(&self, entry: PendingEntry) {
        let _ = self.tx.send(StoreOp::AppendEntry(entry));
    }

    /// Enqueues a session metadata sync without blocking.
    pub(crate) fn enqueue_session_meta(&self, meta: SessionMetaSync) {
        let _ = self.tx.send(StoreOp::SyncSessionMeta(meta));
    }

    pub(crate) fn upsert_threads(&self, records: Vec<MaviThreadUpsert>) -> Result<usize, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::UpsertThreads(records, reply))
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn list_threads(
        &self,
        archived: bool,
        limit: usize,
        offset: usize,
    ) -> Result<MaviThreadsPage, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::ListThreads {
                archived,
                limit,
                offset,
                reply,
            })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn thread_history(
        &self,
        thread_key: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<MaviThreadHistoryPage, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::ThreadHistory {
                thread_key: thread_key.to_owned(),
                after_seq,
                limit,
                reply,
            })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn search_threads(
        &self,
        query: String,
        repo_path: Option<String>,
        archived: Option<bool>,
        limit: usize,
    ) -> Result<Vec<MaviSearchHit>, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::SearchThreads {
                query,
                repo_path,
                archived,
                limit,
                reply,
            })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn set_archived(
        &self,
        thread_key: String,
        archived: bool,
    ) -> Result<MaviThreadRecord, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::SetArchived {
                thread_key,
                archived,
                reply,
            })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn delete_thread(&self, thread_key: String) -> Result<(), String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::DeleteThread { thread_key, reply })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    pub(crate) fn load_for_summary(
        &self,
        thread_key: &str,
    ) -> Result<(Option<MaviThreadRecord>, Vec<MaviEntry>), String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(StoreOp::LoadForSummary {
                thread_key: thread_key.to_owned(),
                reply,
            })
            .map_err(|_| "Mavi store is closed.".to_owned())?;
        rx.recv().map_err(|_| "Mavi store is closed.".to_owned())?
    }

    /// Waits until all previously enqueued writes have committed (bounded by `timeout`).
    pub(crate) fn flush(&self, timeout: std::time::Duration) {
        let (reply, rx) = mpsc::sync_channel(1);
        if self.tx.send(StoreOp::Flush(reply)).is_ok() {
            let _ = rx.recv_timeout(timeout);
        }
    }

    /// Runs `idle_trim::trim_sqlite_connection` on the store connection.
    pub(crate) fn trim_idle(&self) -> bool {
        let (reply, rx) = mpsc::sync_channel(1);
        if self.tx.send(StoreOp::TrimIdle(reply)).is_err() {
            return false;
        }
        rx.recv_timeout(std::time::Duration::from_millis(200))
            .unwrap_or(false)
    }
}

fn run_actor(mut store: MaviStore, rx: mpsc::Receiver<StoreOp>) {
    let mut entry_batch: Vec<PendingEntry> = Vec::new();
    let flush_batch = |store: &mut MaviStore, batch: &mut Vec<PendingEntry>| {
        if !batch.is_empty() {
            if let Err(err) = store.append_entries_batch(batch) {
                log::warn!(target: "mavi", "mavi_store write batch failed: {err}");
            }
            batch.clear();
        }
    };

    while let Ok(op) = rx.recv() {
        match op {
            StoreOp::AppendEntry(entry) => {
                entry_batch.push(entry);
                // Drain any immediately ready consecutive AppendEntry messages into one transaction.
                while entry_batch.len() < 128 {
                    match rx.try_recv() {
                        Ok(StoreOp::AppendEntry(next)) => entry_batch.push(next),
                        Ok(other) => {
                            flush_batch(&mut store, &mut entry_batch);
                            handle_non_entry(&mut store, other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                flush_batch(&mut store, &mut entry_batch);
            }
            other => {
                flush_batch(&mut store, &mut entry_batch);
                handle_non_entry(&mut store, other);
            }
        }
    }
    flush_batch(&mut store, &mut entry_batch);
    let _ = store.trim_idle();
}

fn handle_non_entry(store: &mut MaviStore, op: StoreOp) {
    match op {
        StoreOp::AppendEntry(_) => unreachable!("handled in batch loop"),
        StoreOp::SyncSessionMeta(meta) => {
            if let Err(err) = store.sync_session_meta(&meta) {
                log::warn!(target: "mavi", "mavi_store meta sync failed: {err}");
            }
        }
        StoreOp::UpsertThreads(records, reply) => {
            let _ = reply.send(store.upsert_threads(&records));
        }
        StoreOp::ListThreads {
            archived,
            limit,
            offset,
            reply,
        } => {
            let _ = reply.send(store.list_threads(archived, limit, offset));
        }
        StoreOp::ThreadHistory {
            thread_key,
            after_seq,
            limit,
            reply,
        } => {
            let _ = reply.send(store.thread_history(&thread_key, after_seq, limit));
        }
        StoreOp::SearchThreads {
            query,
            repo_path,
            archived,
            limit,
            reply,
        } => {
            let _ = reply.send(store.search_threads(&query, repo_path.as_deref(), archived, limit));
        }
        StoreOp::SetArchived {
            thread_key,
            archived,
            reply,
        } => {
            let _ = reply.send(store.set_archived(&thread_key, archived));
        }
        StoreOp::DeleteThread { thread_key, reply } => {
            let _ = reply.send(store.delete_thread(&thread_key));
        }
        StoreOp::LoadForSummary { thread_key, reply } => {
            let _ = reply.send(store.load_for_summary(&thread_key));
        }
        StoreOp::Flush(reply) => {
            let _ = reply.send(());
        }
        StoreOp::TrimIdle(reply) => {
            let _ = reply.send(store.trim_idle());
        }
    }
}

/// Helper used by `MaviStore::open_at` tests to synthesize a realistic user line.
#[cfg(test)]
fn sample_user_line(turn: u32, text: &str) -> String {
    serde_json::json!({"type": "mavi_user", "text": text, "turn": turn}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn sample_assistant_line(text: &str, file_path: Option<&str>) -> String {
        let mut content = vec![json!({"type": "text", "text": text})];
        if let Some(path) = file_path {
            content.push(json!({
                "type": "tool_use",
                "id": "t1",
                "name": "Edit",
                "input": {"file_path": path, "old_string": "a", "new_string": "b"}
            }));
        }
        json!({"type": "assistant", "message": {"content": content}}).to_string()
    }

    fn local_upsert(key: &str, title: &str, root: &str, last_activity_at: u64) -> MaviThreadUpsert {
        MaviThreadUpsert {
            key: key.into(),
            title: title.into(),
            backend: MaviBackend::Claude,
            target: MaviTargetInput::Local { root: root.into() },
            mode: "ask".into(),
            model: None,
            conversation_id: None,
            created_at: last_activity_at,
            last_activity_at,
            seen_at: last_activity_at,
            moved_to_terminal_at: None,
            archived: Some(false),
            turns: Some(1),
            touched: None,
            work_summary: None,
            clear_work_summary: false,
        }
    }

    #[test]
    fn creates_wal_database_with_owner_only_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mavi_store.sqlite");
        let store = MaviStore::open_at(&db_path).unwrap();
        let mode: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(perm, 0o600, "mavi_store.sqlite must be 0600 on Unix");
        }
        assert!(store.trim_idle());
    }

    #[test]
    fn redacts_secrets_before_writing_to_entries_and_fts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mavi_store.sqlite");
        let mut store = MaviStore::open_at(&db_path).unwrap();
        let ghp_token = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let bearer = "super_secret_bearer_token_1234567890";
        let url_pass = "https://alice:TopSecretPass99@git.example.com/repo.git";

        store
            .append_entries_batch(&[
                PendingEntry {
                    thread_key: "t-sec".into(),
                    backend: MaviBackend::Codex,
                    target: MaviTarget::Local {
                        root: "/repos/alpha/service".into(),
                    },
                    turn: 1,
                    line: sample_user_line(
                        1,
                        &format!("Rotate {ghp_token} and check Authorization: Bearer {bearer}"),
                    ),
                    at_ms: 1000,
                    is_history_seed: false,
                },
                PendingEntry {
                    thread_key: "t-sec".into(),
                    backend: MaviBackend::Codex,
                    target: MaviTarget::Local {
                        root: "/repos/alpha/service".into(),
                    },
                    turn: 1,
                    line: sample_assistant_line(
                        &format!("Removed {url_pass} and rotated {ghp_token}."),
                        Some("src/auth.rs"),
                    ),
                    at_ms: 1001,
                    is_history_seed: false,
                },
            ])
            .unwrap();

        let hist = store.thread_history("t-sec", 0, 100).unwrap();
        assert_eq!(hist.entries.len(), 2);
        for entry in &hist.entries {
            assert!(
                !entry.line.contains(&ghp_token),
                "ghp token leaked into mavi_entries"
            );
            assert!(
                !entry.line.contains(bearer),
                "bearer token leaked into mavi_entries"
            );
            assert!(
                !entry.line.contains("TopSecretPass99"),
                "url password leaked into mavi_entries"
            );
        }

        // Verify FTS5 table also never stores raw secrets.
        let fts_dump: String = store
            .conn
            .query_row(
                "SELECT prompt || ' ' || assistant || ' ' || touched_paths FROM mavi_turns_fts WHERE thread_key = 't-sec'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !fts_dump.contains(&ghp_token),
            "ghp token leaked into mavi_turns_fts"
        );
        assert!(
            !fts_dump.contains(bearer),
            "bearer token leaked into mavi_turns_fts"
        );
        assert!(
            !fts_dump.contains("TopSecretPass99"),
            "url password leaked into mavi_turns_fts"
        );
    }

    #[test]
    fn persists_and_searches_across_active_archived_and_multi_backend_threads() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mavi_store.sqlite");
        let handle = MaviStoreHandle::open_at(db_path.clone()).unwrap();

        handle
            .upsert_threads(vec![
                local_upsert("t-claude", "Fix JWT middleware", "/repos/alpha/app", 2000),
                MaviThreadUpsert {
                    backend: MaviBackend::Claude,
                    target: MaviTargetInput::Ssh {
                        host: "prod-box".into(),
                        dir: "~/api".into(),
                    },
                    archived: Some(true),
                    ..local_upsert("t-ssh", "Debug token refresh worker", "/ignored", 1000)
                },
            ])
            .unwrap();

        handle.enqueue_entry(PendingEntry {
            thread_key: "t-claude".into(),
            backend: MaviBackend::Claude,
            target: MaviTarget::Local {
                root: "/repos/alpha/app".into(),
            },
            turn: 3,
            line: sample_user_line(3, "We rotated JWT signing keys in src/auth.rs"),
            at_ms: 2100,
            is_history_seed: false,
        });
        handle.enqueue_entry(PendingEntry {
            thread_key: "t-claude".into(),
            backend: MaviBackend::Claude,
            target: MaviTarget::Local {
                root: "/repos/alpha/app".into(),
            },
            turn: 3,
            line: sample_assistant_line(
                "Updated verify_bearer_token to handle the 15-minute rotation window.",
                Some("src/auth.rs"),
            ),
            at_ms: 2200,
            is_history_seed: false,
        });
        handle.enqueue_entry(PendingEntry {
            thread_key: "t-ssh".into(),
            backend: MaviBackend::Claude,
            target: MaviTarget::Ssh {
                host: "prod-box".into(),
                dir: "~/api".into(),
            },
            turn: 2,
            line: sample_assistant_line(
                "Added graceful rotation fallback when Redis key expires.",
                Some("worker/refresh.rs"),
            ),
            at_ms: 1500,
            is_history_seed: false,
        });
        handle.flush(Duration::from_secs(2));

        // Cross-repo FTS5 search finds both active and archived hits with snippets and turns.
        let hits = handle
            .search_threads("rotation".into(), None, None, 20)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits
            .iter()
            .any(|h| h.thread_key == "t-claude" && h.turn == 3 && !h.archived));
        assert!(hits
            .iter()
            .any(|h| h.thread_key == "t-ssh" && h.turn == 2 && h.archived));
        assert!(hits
            .iter()
            .all(|h| h.snippet.contains('«') && h.snippet.contains('»')));

        // Repo filter narrows to local repo only.
        let scoped = handle
            .search_threads("rotation".into(), Some("/repos/alpha/app".into()), None, 20)
            .unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].thread_key, "t-claude");

        // Re-open after simulated restart: offline SSH history loads immediately without SSH.
        drop(handle);
        let reopened = MaviStoreHandle::open_at(db_path).unwrap();
        let ssh_hist = reopened.thread_history("t-ssh", 0, 100).unwrap();
        assert_eq!(ssh_hist.source, HistorySource::Sqlite);
        assert_eq!(ssh_hist.entries.len(), 1);
        assert!(ssh_hist.entries[0]
            .line
            .contains("graceful rotation fallback"));
    }

    #[test]
    fn supports_more_than_60_threads_with_pagination_and_archiving() {
        let mut store = MaviStore::open_in_memory_with_budget(RetentionBudget::default()).unwrap();
        let records: Vec<MaviThreadUpsert> = (0..75)
            .map(|i| local_upsert(&format!("t-{i:03}"), &format!("Thread {i}"), "/r", 1000 + i))
            .collect();
        assert_eq!(store.upsert_threads(&records).unwrap(), 75);

        let page1 = store.list_threads(false, 40, 0).unwrap();
        assert_eq!(page1.total, 75);
        assert_eq!(page1.active_count, 75);
        assert_eq!(page1.archived_count, 0);
        assert_eq!(page1.records.len(), 40);
        assert!(page1.has_more);

        let page2 = store.list_threads(false, 40, 40).unwrap();
        assert_eq!(page2.records.len(), 35);
        assert!(!page2.has_more);

        let archived = store.set_archived("t-000", true).unwrap();
        assert!(archived.archived);
        let archived_page = store.list_threads(true, 20, 0).unwrap();
        assert_eq!(archived_page.archived_count, 1);
        assert_eq!(archived_page.active_count, 74);
        assert_eq!(archived_page.records[0].key, "t-000");
    }

    #[test]
    fn caps_tool_output_payloads_and_prunes_oldest_archived_entries_over_quota() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mavi_store.sqlite");
        let budget = RetentionBudget {
            max_tool_output_bytes: 256,
            max_db_bytes: 1, // Force pruning on retention check.
        };
        let mut store = MaviStore::open_at_with_budget(&db_path, budget).unwrap();

        let huge_output = "X".repeat(4096);
        let tool_result_line = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "content": huge_output}]
            },
            "tool_use_result": {"stdout": huge_output}
        })
        .to_string();

        store
            .upsert_threads(&[
                MaviThreadUpsert {
                    archived: Some(true),
                    ..local_upsert("t-old-archived", "Old archived", "/r", 100)
                },
                local_upsert("t-active", "Active thread", "/r", 200),
            ])
            .unwrap();

        store
            .append_entries_batch(&[
                PendingEntry {
                    thread_key: "t-old-archived".into(),
                    backend: MaviBackend::Claude,
                    target: MaviTarget::Local { root: "/r".into() },
                    turn: 1,
                    line: tool_result_line.clone(),
                    at_ms: 100,
                    is_history_seed: false,
                },
                PendingEntry {
                    thread_key: "t-active".into(),
                    backend: MaviBackend::Claude,
                    target: MaviTarget::Local { root: "/r".into() },
                    turn: 1,
                    line: tool_result_line,
                    at_ms: 200,
                    is_history_seed: false,
                },
            ])
            .unwrap();

        // Tool output payload was capped well below 4096 bytes.
        let active_hist = store.thread_history("t-active", 0, 10).unwrap();
        assert_eq!(active_hist.entries.len(), 1);
        assert!(active_hist.entries[0].line.len() < 1024);
        assert!(active_hist.entries[0].line.contains("omitted in store"));

        // Retention prunes archived entry bodies while preserving active thread entries.
        let pruned = store.enforce_retention().unwrap();
        assert_eq!(pruned, 1);
        let old_hist = store.thread_history("t-old-archived", 0, 10).unwrap();
        assert!(old_hist.entries.is_empty());
        assert!(old_hist.entries_pruned);
        let active_after = store.thread_history("t-active", 0, 10).unwrap();
        assert_eq!(active_after.entries.len(), 1);
    }
}
