//! Local SQLite transcript index with FTS5 full-text search for Mavi threads.
//!
//! Persists normalized, [`wire::prepare`]-redacted timeline entries keyed by
//! `(conversation_id, target)` under Waylode's app data directory so stopped
//! local and SSH threads load instantaneously offline after a restart, full
//! history beyond the 4,000-line UI cap is searchable, and forgotten threads
//! are pruned cleanly.

use super::session::{MaviEntry, MaviTarget};
use super::wire;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Current SQLite schema version stored in `PRAGMA user_version`.
pub(crate) const SCHEMA_VERSION: i32 = 1;

/// Default maximum index size in bytes (128 MiB).
pub(crate) const DEFAULT_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// Default maximum number of entries returned by a single history page.
pub(crate) const DEFAULT_PAGE_LIMIT: usize = 1_000;

/// Hard upper bound for a single history page.
pub(crate) const MAX_PAGE_LIMIT: usize = 4_000;

/// Default maximum number of search hits returned.
pub(crate) const DEFAULT_SEARCH_LIMIT: usize = 40;

/// Hard upper bound for search hits.
pub(crate) const MAX_SEARCH_LIMIT: usize = 100;

/// Safe non-HTML sentinel delimiters for FTS5 `snippet(...)` highlights.
/// The frontend splits on these bytes and renders `<mark>` elements safely
/// without ever injecting raw HTML.
pub(crate) const SNIPPET_OPEN: &str = "\x1e";
pub(crate) const SNIPPET_CLOSE: &str = "\x1f";

const WAL_PATIENCE: Duration = Duration::from_secs(5);
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviHistoryPage {
    pub entries: Vec<MaviEntry>,
    pub total_turns: u32,
    pub min_turn: Option<u32>,
    pub max_turn: Option<u32>,
    pub has_older: bool,
    pub has_newer: bool,
    pub from_cache: bool,
    pub backfilled: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MaviHistorySearchHit {
    pub seq: u64,
    pub turn: u32,
    pub at_ms: u64,
    pub entry_kind: String,
    pub snippet: String,
    pub rank: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MaviHistorySearchResult {
    pub hits: Vec<MaviHistorySearchHit>,
    pub total_turns: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadMeta {
    pub source_size: Option<u64>,
    pub source_mtime_ms: Option<i64>,
    pub total_turns: u32,
    pub entry_count: u64,
}

/// Canonical key for a [`MaviTarget`] in the SQLite primary key.
pub(crate) fn target_key(target: &MaviTarget) -> String {
    match target {
        MaviTarget::Local { root } => {
            let trimmed = root.trim_end_matches(['/', '\\']);
            let norm = if trimmed.is_empty() {
                root.as_str()
            } else {
                trimmed
            };
            format!("local:{norm}")
        }
        MaviTarget::Ssh { host, dir } => {
            let trimmed = dir.trim_end_matches('/');
            let norm = if trimmed.is_empty() {
                dir.as_str()
            } else {
                trimmed
            };
            format!("ssh:{host}:{norm}")
        }
    }
}

/// Default database path under Waylode's app data/config directory.
pub(crate) fn default_db_path() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| dir.join("mavi_transcripts.sqlite"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Normalized, redacted entry ready for SQLite insertion.
struct PreparedRow {
    entry_kind: String,
    line_json: String,
    search_text: String,
    turn_hint: Option<u32>,
    at_ms: u64,
}

/// Passes `raw_line` through [`wire::prepare`] and [`dc_redact::redact_secrets`]
/// so no unredacted secrets or streaming deltas are ever written to SQLite.
fn normalize_for_index(raw_line: String, fallback_at_ms: u64) -> Option<PreparedRow> {
    let prepared = wire::prepare(raw_line);
    if !prepared.keep {
        return None;
    }
    let line_json = dc_redact::redact_secrets(&prepared.text);
    let parsed = serde_json::from_str::<Value>(&line_json).ok();
    let entry_kind = parsed
        .as_ref()
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_owned();
    let turn_hint = parsed.as_ref().and_then(|v| {
        if entry_kind == "mavi_user" {
            v.get("turn").and_then(Value::as_u64).map(|n| n as u32)
        } else {
            None
        }
    });
    let at_ms = parsed
        .as_ref()
        .and_then(|v| v.get("at").and_then(Value::as_u64))
        .unwrap_or(fallback_at_ms);
    let raw_search = parsed
        .as_ref()
        .map(extract_search_text)
        .unwrap_or_else(|| line_json.clone());
    let search_text = dc_redact::redact_secrets(&raw_search);
    Some(PreparedRow {
        entry_kind,
        line_json,
        search_text,
        turn_hint,
        at_ms,
    })
}

/// Extracts human-searchable text from a normalized timeline JSON object.
fn extract_search_text(value: &Value) -> String {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let mut parts: Vec<String> = Vec::new();
    match kind {
        "mavi_user" => {
            if let Some(text) = value.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    parts.push(text.to_owned());
                }
            }
            if let Some(atts) = value.get("attachments").and_then(Value::as_array) {
                for att in atts {
                    if let Some(name) = att.get("name").and_then(Value::as_str) {
                        parts.push(name.to_owned());
                    }
                }
            }
        }
        "assistant" => {
            if let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = block.get("text").and_then(Value::as_str) {
                                parts.push(t.to_owned());
                            }
                        }
                        Some("thinking") => {
                            if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                                parts.push(t.to_owned());
                            }
                        }
                        Some("tool_use") => {
                            if let Some(name) = block.get("name").and_then(Value::as_str) {
                                parts.push(name.to_owned());
                            }
                            if let Some(input) = block.get("input").and_then(Value::as_object) {
                                for key in [
                                    "file_path",
                                    "notebook_path",
                                    "path",
                                    "command",
                                    "pattern",
                                    "description",
                                    "url",
                                    "query",
                                ] {
                                    if let Some(s) = input.get(key).and_then(Value::as_str) {
                                        parts.push(s.to_owned());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        "user" => {
            if let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        match block.get("content") {
                            Some(Value::String(s)) => parts.push(s.clone()),
                            Some(Value::Array(arr)) => {
                                for sub in arr {
                                    if let Some(t) = sub.get("text").and_then(Value::as_str) {
                                        parts.push(t.to_owned());
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else if let Some(t) = block.get("text").and_then(Value::as_str) {
                        parts.push(t.to_owned());
                    }
                }
            }
            if let Some(path) = value
                .pointer("/tool_use_result/filePath")
                .and_then(Value::as_str)
            {
                parts.push(path.to_owned());
            }
        }
        "result" => {
            if let Some(res) = value.get("result").and_then(Value::as_str) {
                parts.push(res.to_owned());
            }
        }
        "mavi_stderr" | "mavi_exit" => {
            if let Some(t) = value.get("text").and_then(Value::as_str) {
                parts.push(t.to_owned());
            }
            if let Some(e) = value.get("exit").and_then(Value::as_str) {
                parts.push(e.to_owned());
            }
        }
        _ => {
            if let Some(t) = value.get("text").and_then(Value::as_str) {
                parts.push(t.to_owned());
            }
            if let Some(r) = value.get("reason").and_then(Value::as_str) {
                parts.push(r.to_owned());
            }
        }
    }
    let joined = parts.join("\n");
    // Bound search_text per entry to keep the FTS index compact.
    const MAX_SEARCH_CHARS: usize = 32_000;
    if joined.chars().count() > MAX_SEARCH_CHARS {
        joined.chars().take(MAX_SEARCH_CHARS).collect()
    } else {
        joined
    }
}

/// Converts a user search string into a safe FTS5 MATCH expression.
/// Quotes each whitespace-separated token so punctuation, hyphens, paths,
/// and FTS keywords never cause syntax errors.
pub(crate) fn build_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter_map(|tok| {
            let cleaned = tok.trim();
            if cleaned.is_empty() {
                return None;
            }
            let escaped = cleaned.replace('"', "\"\"");
            Some(format!("\"{escaped}\""))
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

/// Thread-safe handle to the local SQLite transcript index.
pub struct TranscriptIndex {
    conn: Mutex<Connection>,
    max_bytes: u64,
}

impl TranscriptIndex {
    /// Opens or creates the index at Waylode's default app data directory.
    pub(crate) fn open_default() -> Result<Self, String> {
        let path = default_db_path()
            .ok_or_else(|| "Could not determine Waylode app data directory.".to_string())?;
        Self::open_with_cap(&path, DEFAULT_MAX_BYTES)
    }

    /// Opens or creates the index at `path` with the default storage cap.
    #[allow(dead_code)]
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_cap(path, DEFAULT_MAX_BYTES)
    }

    /// Opens or creates the index at `path` with a custom `max_bytes` storage cap.
    pub(crate) fn open_with_cap(path: &Path, max_bytes: u64) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create Mavi index directory: {e}"))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("Could not open Mavi transcript index: {e}"))?;
        Self::configure_and_migrate(&conn, true)?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_bytes,
        })
    }

    /// Opens an in-memory SQLite index (for tests).
    #[cfg(test)]
    pub(crate) fn open_in_memory(max_bytes: u64) -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("Could not open in-memory Mavi index: {e}"))?;
        Self::configure_and_migrate(&conn, false)?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_bytes,
        })
    }

    fn configure_and_migrate(conn: &Connection, use_wal: bool) -> Result<(), String> {
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| format!("Could not configure SQLite busy timeout: {e}"))?;
        if use_wal {
            crate::engine::sqlite_wal::enter_wal(conn, WAL_PATIENCE)
                .map_err(|e| format!("Could not enable WAL mode on Mavi index: {e}"))?;
        }
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")
            .map_err(|e| format!("Could not configure SQLite pragmas: {e}"))?;
        migrate(conn)
    }

    /// Returns cached metadata for `(conversation_id, target)`, if present.
    pub(crate) fn thread_meta(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
    ) -> Result<Option<ThreadMeta>, String> {
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let row = conn
            .query_row(
                "SELECT t.source_size, t.source_mtime_ms, t.total_turns,
                        (SELECT COUNT(*) FROM entries e WHERE e.conversation_id = t.conversation_id AND e.target_key = t.target_key)
                 FROM threads t
                 WHERE t.conversation_id = ?1 AND t.target_key = ?2",
                params![conv, tkey],
                |r| {
                    let size: Option<i64> = r.get(0)?;
                    let mtime: Option<i64> = r.get(1)?;
                    let turns: i64 = r.get(2)?;
                    let count: i64 = r.get(3)?;
                    Ok(ThreadMeta {
                        source_size: size.and_then(|s| u64::try_from(s).ok()),
                        source_mtime_ms: mtime,
                        total_turns: u32::try_from(turns).unwrap_or(0),
                        entry_count: u64::try_from(count).unwrap_or(0),
                    })
                },
            )
            .optional()
            .map_err(|e| format!("Failed to read Mavi index metadata: {e}"))?;
        Ok(row)
    }

    /// Atomically replaces all indexed entries for `(conversation_id, target)`
    /// (used for `.jsonl` backfill and divergence reconciliation).
    pub(crate) fn replace_thread(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
        lines: Vec<String>,
        source_size: Option<u64>,
        source_mtime_ms: Option<i64>,
    ) -> Result<u32, String> {
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let fallback_ms = now_ms() as u64;
        let mut prepared_rows: Vec<(u64, u32, PreparedRow)> = Vec::with_capacity(lines.len());
        let mut current_turn: u32 = 0;
        let mut seq: u64 = 0;
        for line in lines {
            let Some(row) = normalize_for_index(line, fallback_ms) else {
                continue;
            };
            if let Some(t) = row.turn_hint {
                current_turn = t;
            }
            seq += 1;
            prepared_rows.push((seq, current_turn, row));
        }

        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin Mavi index transaction: {e}"))?;

        tx.execute(
            "DELETE FROM entries WHERE conversation_id = ?1 AND target_key = ?2",
            params![conv, tkey],
        )
        .map_err(|e| format!("Failed to clear old Mavi index entries: {e}"))?;

        let mut total_bytes: u64 = 0;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO entries (
                        conversation_id, target_key, seq, turn, at_ms,
                        entry_kind, line_json, search_text, bytes
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(|e| format!("Failed to prepare Mavi index insert: {e}"))?;
            for (row_seq, turn, row) in &prepared_rows {
                let bytes = (row.line_json.len() + row.search_text.len()) as u64;
                total_bytes = total_bytes.saturating_add(bytes);
                stmt.execute(params![
                    conv,
                    tkey,
                    *row_seq as i64,
                    *turn as i64,
                    row.at_ms as i64,
                    row.entry_kind,
                    row.line_json,
                    row.search_text,
                    bytes as i64,
                ])
                .map_err(|e| format!("Failed to insert Mavi index entry: {e}"))?;
            }
        }

        upsert_thread_row(
            &tx,
            &conv,
            &tkey,
            target,
            source_size,
            source_mtime_ms,
            current_turn,
            total_bytes,
        )?;
        enforce_cap(&tx, self.max_bytes, &conv, &tkey)?;
        tx.commit()
            .map_err(|e| format!("Failed to commit Mavi index transaction: {e}"))?;
        Ok(current_turn)
    }

    /// Appends live session entries for `(conversation_id, target)` without
    /// colliding with previously backfilled sequence numbers.
    pub(crate) fn append_entries(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
        entries: Vec<(String, u64)>,
    ) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let mut prepared: Vec<PreparedRow> = Vec::with_capacity(entries.len());
        for (line, at_ms) in entries {
            if let Some(row) = normalize_for_index(line, at_ms) {
                prepared.push(row);
            }
        }
        if prepared.is_empty() {
            return Ok(());
        }

        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin Mavi index append: {e}"))?;

        let (mut next_seq, mut current_turn): (u64, u32) = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0), COALESCE(MAX(turn), 0)
                 FROM entries
                 WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u32)),
            )
            .unwrap_or((0, 0));

        let existing_meta: Option<(Option<u64>, Option<i64>, u64)> = tx
            .query_row(
                "SELECT source_size, source_mtime_ms, total_bytes
                 FROM threads
                 WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
                |r| {
                    let s: Option<i64> = r.get(0)?;
                    let m: Option<i64> = r.get(1)?;
                    let b: i64 = r.get(2)?;
                    Ok((
                        s.and_then(|v| u64::try_from(v).ok()),
                        m,
                        u64::try_from(b).unwrap_or(0),
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("Failed to query Mavi thread row: {e}"))?;

        let (source_size, source_mtime_ms, mut total_bytes) =
            existing_meta.unwrap_or((None, None, 0));

        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO entries (
                        conversation_id, target_key, seq, turn, at_ms,
                        entry_kind, line_json, search_text, bytes
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(|e| format!("Failed to prepare Mavi index append: {e}"))?;
            for row in &prepared {
                if let Some(t) = row.turn_hint {
                    if t > current_turn {
                        current_turn = t;
                    }
                }
                next_seq += 1;
                let bytes = (row.line_json.len() + row.search_text.len()) as u64;
                total_bytes = total_bytes.saturating_add(bytes);
                stmt.execute(params![
                    conv,
                    tkey,
                    next_seq as i64,
                    current_turn as i64,
                    row.at_ms as i64,
                    row.entry_kind,
                    row.line_json,
                    row.search_text,
                    bytes as i64,
                ])
                .map_err(|e| format!("Failed to append Mavi index entry: {e}"))?;
            }
        }

        upsert_thread_row(
            &tx,
            &conv,
            &tkey,
            target,
            source_size,
            source_mtime_ms,
            current_turn,
            total_bytes,
        )?;
        enforce_cap(&tx, self.max_bytes, &conv, &tkey)?;
        tx.commit()
            .map_err(|e| format!("Failed to commit Mavi index append: {e}"))?;
        Ok(())
    }

    /// Reads a page of timeline entries for `(conversation_id, target)`.
    ///
    /// - If `from_turn` or `to_turn` is specified, returns entries in that
    ///   inclusive turn range (ordered by `seq ASC`, bounded to `limit`).
    /// - Otherwise, if `before_seq` is specified, returns up to `limit`
    ///   entries with `seq < before_seq` (the tail before the cursor).
    /// - Otherwise, returns the latest `limit` entries (ordered `seq ASC`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn page(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
        from_turn: Option<u32>,
        to_turn: Option<u32>,
        before_seq: Option<u64>,
        limit: Option<usize>,
        from_cache: bool,
        backfilled: bool,
    ) -> Result<MaviHistoryPage, String> {
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);

        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let total_turns: u32 = conn
            .query_row(
                "SELECT total_turns FROM threads WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
                |r| Ok(r.get::<_, i64>(0)? as u32),
            )
            .optional()
            .map_err(|e| format!("Failed to query Mavi index thread turns: {e}"))?
            .unwrap_or(0);

        let (global_min_seq, global_max_seq): (Option<u64>, Option<u64>) = conn
            .query_row(
                "SELECT MIN(seq), MAX(seq) FROM entries WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
                |r| {
                    let min: Option<i64> = r.get(0)?;
                    let max: Option<i64> = r.get(1)?;
                    Ok((
                        min.and_then(|v| u64::try_from(v).ok()),
                        max.and_then(|v| u64::try_from(v).ok()),
                    ))
                },
            )
            .map_err(|e| format!("Failed to query Mavi index seq bounds: {e}"))?;

        let mut rows: Vec<(MaviEntry, u32)> = Vec::new();
        if from_turn.is_some() || to_turn.is_some() {
            let lo = from_turn.unwrap_or(0) as i64;
            let hi = to_turn.unwrap_or(u32::MAX) as i64;
            let mut stmt = conn
                .prepare(
                    "SELECT seq, line_json, at_ms, turn
                     FROM entries
                     WHERE conversation_id = ?1 AND target_key = ?2
                       AND turn >= ?3 AND turn <= ?4
                     ORDER BY seq ASC
                     LIMIT ?5",
                )
                .map_err(|e| format!("Failed to prepare Mavi turn-range query: {e}"))?;
            let iter = stmt
                .query_map(params![conv, tkey, lo, hi, limit as i64], |r| {
                    Ok((
                        MaviEntry {
                            seq: r.get::<_, i64>(0)? as u64,
                            line: r.get(1)?,
                            at_ms: r.get::<_, i64>(2)? as u64,
                        },
                        r.get::<_, i64>(3)? as u32,
                    ))
                })
                .map_err(|e| format!("Failed to execute Mavi turn-range query: {e}"))?;
            for item in iter {
                rows.push(item.map_err(|e| format!("Failed to read Mavi index row: {e}"))?);
            }
        } else if let Some(cursor) = before_seq {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, line_json, at_ms, turn
                     FROM (
                         SELECT seq, line_json, at_ms, turn
                         FROM entries
                         WHERE conversation_id = ?1 AND target_key = ?2 AND seq < ?3
                         ORDER BY seq DESC
                         LIMIT ?4
                     )
                     ORDER BY seq ASC",
                )
                .map_err(|e| format!("Failed to prepare Mavi cursor query: {e}"))?;
            let iter = stmt
                .query_map(params![conv, tkey, cursor as i64, limit as i64], |r| {
                    Ok((
                        MaviEntry {
                            seq: r.get::<_, i64>(0)? as u64,
                            line: r.get(1)?,
                            at_ms: r.get::<_, i64>(2)? as u64,
                        },
                        r.get::<_, i64>(3)? as u32,
                    ))
                })
                .map_err(|e| format!("Failed to execute Mavi cursor query: {e}"))?;
            for item in iter {
                rows.push(item.map_err(|e| format!("Failed to read Mavi index row: {e}"))?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, line_json, at_ms, turn
                     FROM (
                         SELECT seq, line_json, at_ms, turn
                         FROM entries
                         WHERE conversation_id = ?1 AND target_key = ?2
                         ORDER BY seq DESC
                         LIMIT ?3
                     )
                     ORDER BY seq ASC",
                )
                .map_err(|e| format!("Failed to prepare Mavi tail query: {e}"))?;
            let iter = stmt
                .query_map(params![conv, tkey, limit as i64], |r| {
                    Ok((
                        MaviEntry {
                            seq: r.get::<_, i64>(0)? as u64,
                            line: r.get(1)?,
                            at_ms: r.get::<_, i64>(2)? as u64,
                        },
                        r.get::<_, i64>(3)? as u32,
                    ))
                })
                .map_err(|e| format!("Failed to execute Mavi tail query: {e}"))?;
            for item in iter {
                rows.push(item.map_err(|e| format!("Failed to read Mavi index row: {e}"))?);
            }
        }

        let min_turn = rows.iter().map(|(_, t)| *t).filter(|t| *t > 0).min();
        let max_turn = rows.iter().map(|(_, t)| *t).filter(|t| *t > 0).max();
        let first_seq = rows.first().map(|(e, _)| e.seq);
        let last_seq = rows.last().map(|(e, _)| e.seq);
        let has_older = match (first_seq, global_min_seq) {
            (Some(first), Some(min)) => first > min,
            _ => false,
        };
        let has_newer = match (last_seq, global_max_seq) {
            (Some(last), Some(max)) => last < max,
            _ => false,
        };

        Ok(MaviHistoryPage {
            entries: rows.into_iter().map(|(e, _)| e).collect(),
            total_turns,
            min_turn,
            max_turn,
            has_older,
            has_newer,
            from_cache,
            backfilled,
        })
    }

    /// Runs an FTS5 full-text search across all indexed entries of a thread.
    pub(crate) fn search(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
        query: &str,
        limit: Option<usize>,
    ) -> Result<MaviHistorySearchResult, String> {
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let limit = limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);

        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let total_turns: u32 = conn
            .query_row(
                "SELECT total_turns FROM threads WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
                |r| Ok(r.get::<_, i64>(0)? as u32),
            )
            .optional()
            .map_err(|e| format!("Failed to query Mavi index thread turns: {e}"))?
            .unwrap_or(0);

        let Some(fts_query) = build_fts_query(query) else {
            return Ok(MaviHistorySearchResult {
                hits: Vec::new(),
                total_turns,
            });
        };

        let mut stmt = conn
            .prepare(
                "SELECT e.seq, e.turn, e.at_ms, e.entry_kind,
                        snippet(entries_fts, 0, ?1, ?2, '…', 24) AS snip,
                        bm25(entries_fts) AS score
                 FROM entries_fts
                 JOIN entries e ON e.id = entries_fts.rowid
                 WHERE entries_fts MATCH ?3
                   AND e.conversation_id = ?4
                   AND e.target_key = ?5
                 ORDER BY score ASC, e.seq DESC
                 LIMIT ?6",
            )
            .map_err(|e| format!("Failed to prepare Mavi FTS search: {e}"))?;

        let iter = stmt
            .query_map(
                params![
                    SNIPPET_OPEN,
                    SNIPPET_CLOSE,
                    fts_query,
                    conv,
                    tkey,
                    limit as i64
                ],
                |r| {
                    Ok(MaviHistorySearchHit {
                        seq: r.get::<_, i64>(0)? as u64,
                        turn: r.get::<_, i64>(1)? as u32,
                        at_ms: r.get::<_, i64>(2)? as u64,
                        entry_kind: r.get(3)?,
                        snippet: r.get(4)?,
                        rank: r.get(5)?,
                    })
                },
            )
            .map_err(|e| format!("Failed to run Mavi FTS search: {e}"))?;

        let mut hits = Vec::new();
        for item in iter {
            hits.push(item.map_err(|e| format!("Failed to read Mavi FTS hit: {e}"))?);
        }
        Ok(MaviHistorySearchResult { hits, total_turns })
    }

    /// Deletes all persisted rows (and FTS5 index entries via trigger) for a thread.
    pub(crate) fn forget(
        &self,
        conversation_id: &str,
        target: &MaviTarget,
    ) -> Result<usize, String> {
        let conv = conversation_id.to_ascii_lowercase();
        let tkey = target_key(target);
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin Mavi index forget: {e}"))?;
        let deleted = tx
            .execute(
                "DELETE FROM entries WHERE conversation_id = ?1 AND target_key = ?2",
                params![conv, tkey],
            )
            .map_err(|e| format!("Failed to delete Mavi index entries: {e}"))?;
        tx.execute(
            "DELETE FROM threads WHERE conversation_id = ?1 AND target_key = ?2",
            params![conv, tkey],
        )
        .map_err(|e| format!("Failed to delete Mavi thread metadata: {e}"))?;
        tx.commit()
            .map_err(|e| format!("Failed to commit Mavi index forget: {e}"))?;
        Ok(deleted)
    }

    /// Total tracked bytes across all indexed threads (useful for diagnostics & tests).
    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> u64 {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row(
            "SELECT COALESCE(SUM(total_bytes), 0) FROM threads",
            [],
            |r| Ok(r.get::<_, i64>(0)? as u64),
        )
        .unwrap_or(0)
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_thread_row(
    tx: &rusqlite::Transaction<'_>,
    conv: &str,
    tkey: &str,
    target: &MaviTarget,
    source_size: Option<u64>,
    source_mtime_ms: Option<i64>,
    total_turns: u32,
    total_bytes: u64,
) -> Result<(), String> {
    let (kind, root, host, dir) = match target {
        MaviTarget::Local { root } => ("local", Some(root.as_str()), None, None),
        MaviTarget::Ssh { host, dir } => ("ssh", None, Some(host.as_str()), Some(dir.as_str())),
    };
    tx.execute(
        "INSERT INTO threads (
            conversation_id, target_key, target_kind, target_root,
            target_host, target_dir, source_size, source_mtime_ms,
            total_turns, total_bytes, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(conversation_id, target_key) DO UPDATE SET
            target_kind = excluded.target_kind,
            target_root = excluded.target_root,
            target_host = excluded.target_host,
            target_dir = excluded.target_dir,
            source_size = excluded.source_size,
            source_mtime_ms = excluded.source_mtime_ms,
            total_turns = excluded.total_turns,
            total_bytes = excluded.total_bytes,
            updated_at_ms = excluded.updated_at_ms",
        params![
            conv,
            tkey,
            kind,
            root,
            host,
            dir,
            source_size.map(|s| s as i64),
            source_mtime_ms,
            total_turns as i64,
            total_bytes as i64,
            now_ms(),
        ],
    )
    .map_err(|e| format!("Failed to upsert Mavi thread metadata: {e}"))?;
    Ok(())
}

/// Evicts the least-recently-updated threads (excluding the one just written)
/// whenever total indexed bytes exceed `max_bytes`.
fn enforce_cap(
    tx: &rusqlite::Transaction<'_>,
    max_bytes: u64,
    keep_conv: &str,
    keep_tkey: &str,
) -> Result<(), String> {
    if max_bytes == 0 {
        return Ok(());
    }
    let mut total: u64 = tx
        .query_row(
            "SELECT COALESCE(SUM(total_bytes), 0) FROM threads",
            [],
            |r| Ok(r.get::<_, i64>(0)? as u64),
        )
        .map_err(|e| format!("Failed to compute Mavi index size: {e}"))?;
    if total <= max_bytes {
        return Ok(());
    }
    let victims: Vec<(String, String, u64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT conversation_id, target_key, total_bytes
                 FROM threads
                 WHERE NOT (conversation_id = ?1 AND target_key = ?2)
                 ORDER BY updated_at_ms ASC",
            )
            .map_err(|e| format!("Failed to query Mavi index eviction candidates: {e}"))?;
        let iter = stmt
            .query_map(params![keep_conv, keep_tkey], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as u64,
                ))
            })
            .map_err(|e| format!("Failed to read Mavi index eviction candidates: {e}"))?;
        let mut out = Vec::new();
        for item in iter {
            out.push(item.map_err(|e| format!("Failed to decode eviction row: {e}"))?);
        }
        out
    };
    for (v_conv, v_tkey, v_bytes) in victims {
        if total <= max_bytes {
            break;
        }
        tx.execute(
            "DELETE FROM entries WHERE conversation_id = ?1 AND target_key = ?2",
            params![v_conv, v_tkey],
        )
        .map_err(|e| format!("Failed to evict Mavi index entries: {e}"))?;
        tx.execute(
            "DELETE FROM threads WHERE conversation_id = ?1 AND target_key = ?2",
            params![v_conv, v_tkey],
        )
        .map_err(|e| format!("Failed to evict Mavi thread row: {e}"))?;
        total = total.saturating_sub(v_bytes);
    }
    Ok(())
}

fn migrate(conn: &Connection) -> Result<(), String> {
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| format!("Could not read Mavi index schema version: {e}"))?;
    if version < SCHEMA_VERSION {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE IF NOT EXISTS threads (
                 conversation_id TEXT NOT NULL,
                 target_key TEXT NOT NULL,
                 target_kind TEXT NOT NULL,
                 target_root TEXT,
                 target_host TEXT,
                 target_dir TEXT,
                 source_size INTEGER,
                 source_mtime_ms INTEGER,
                 total_turns INTEGER NOT NULL DEFAULT 0,
                 total_bytes INTEGER NOT NULL DEFAULT 0,
                 updated_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (conversation_id, target_key)
             );
             CREATE TABLE IF NOT EXISTS entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 conversation_id TEXT NOT NULL,
                 target_key TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 turn INTEGER NOT NULL,
                 at_ms INTEGER NOT NULL,
                 entry_kind TEXT NOT NULL,
                 line_json TEXT NOT NULL,
                 search_text TEXT NOT NULL,
                 bytes INTEGER NOT NULL,
                 UNIQUE(conversation_id, target_key, seq)
             );
             CREATE INDEX IF NOT EXISTS idx_entries_thread_turn
                 ON entries(conversation_id, target_key, turn, seq);
             CREATE INDEX IF NOT EXISTS idx_entries_thread_seq
                 ON entries(conversation_id, target_key, seq);
             CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
                 search_text,
                 content='entries',
                 content_rowid='id',
                 tokenize='unicode61'
             );
             CREATE TRIGGER IF NOT EXISTS entries_ai AFTER INSERT ON entries BEGIN
                 INSERT INTO entries_fts(rowid, search_text)
                 VALUES (new.id, new.search_text);
             END;
             CREATE TRIGGER IF NOT EXISTS entries_ad AFTER DELETE ON entries BEGIN
                 INSERT INTO entries_fts(entries_fts, rowid, search_text)
                 VALUES ('delete', old.id, old.search_text);
             END;
             CREATE TRIGGER IF NOT EXISTS entries_au AFTER UPDATE ON entries BEGIN
                 INSERT INTO entries_fts(entries_fts, rowid, search_text)
                 VALUES ('delete', old.id, old.search_text);
                 INSERT INTO entries_fts(rowid, search_text)
                 VALUES (new.id, new.search_text);
             END;
             PRAGMA user_version = 1;
             COMMIT;",
        )
        .map_err(|e| format!("Failed to migrate Mavi transcript index to v1: {e}"))?;
    }
    Ok(())
}

/// Asynchronous mirror handle used by live [`super::session::Session`] instances.
#[derive(Clone)]
pub(crate) struct IndexWriter {
    tx: mpsc::Sender<IndexJob>,
}

enum IndexJob {
    Append {
        conversation_id: String,
        target: MaviTarget,
        entries: Vec<(String, u64)>,
    },
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

impl IndexWriter {
    /// Spawns a single background worker thread draining writes into `index`.
    pub(crate) fn spawn(index: Arc<TranscriptIndex>) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<IndexJob>();
        crate::supervisor::spawn_one_of_many("mavi-index", "mavi", move || {
            while let Ok(job) = rx.recv() {
                match job {
                    IndexJob::Append {
                        conversation_id,
                        target,
                        entries,
                    } => {
                        if let Err(err) = index.append_entries(&conversation_id, &target, entries) {
                            log::warn!("mavi transcript index append failed: {err}");
                        }
                    }
                    #[cfg(test)]
                    IndexJob::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
        Ok(Self { tx })
    }

    pub(crate) fn append(
        &self,
        conversation_id: String,
        target: MaviTarget,
        entries: Vec<(String, u64)>,
    ) {
        if entries.is_empty() {
            return;
        }
        let _ = self.tx.send(IndexJob::Append {
            conversation_id,
            target,
            entries,
        });
    }

    #[cfg(test)]
    pub(crate) fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(IndexJob::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local_target(root: &str) -> MaviTarget {
        MaviTarget::Local {
            root: root.to_owned(),
        }
    }

    fn ssh_target(host: &str, dir: &str) -> MaviTarget {
        MaviTarget::Ssh {
            host: host.to_owned(),
            dir: dir.to_owned(),
        }
    }

    #[test]
    fn migration_is_idempotent_and_sets_user_version() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mavi_transcripts.sqlite");
        {
            let idx = TranscriptIndex::open(&db).unwrap();
            let conn = idx.conn.lock().unwrap();
            let v: i32 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(v, SCHEMA_VERSION);
        }
        // Reopening the same database succeeds without error.
        let idx2 = TranscriptIndex::open(&db).unwrap();
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        assert!(idx2
            .thread_meta(conv, &local_target("/repo"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn secrets_are_redacted_before_writing_to_sqlite_and_fts() {
        let idx = TranscriptIndex::open_in_memory(DEFAULT_MAX_BYTES).unwrap();
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let target = local_target("/repo");
        let secret = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let lines = vec![
            json!({"type": "mavi_user", "text": format!("deploy with {secret}"), "turn": 1})
                .to_string(),
            json!({
                "type": "assistant",
                "message": {"id": "m1", "content": [{"type": "text", "text": format!("Using token {secret}")}]}
            })
            .to_string(),
        ];
        idx.replace_thread(conv, &target, lines, Some(100), Some(1000))
            .unwrap();

        let page = idx
            .page(conv, &target, None, None, None, None, true, false)
            .unwrap();
        assert_eq!(page.entries.len(), 2);
        for entry in &page.entries {
            assert!(
                !entry.line.contains(&secret),
                "raw secret must never be persisted in line_json"
            );
        }
        // Searching for the raw secret must return zero hits.
        let search = idx.search(conv, &target, &secret, None).unwrap();
        assert!(search.hits.is_empty());
        // Searching for non-secret text in the same turn still matches.
        let search_ok = idx.search(conv, &target, "deploy", None).unwrap();
        assert_eq!(search_ok.hits.len(), 1);
        assert_eq!(search_ok.hits[0].turn, 1);
    }

    #[test]
    fn fts_search_finds_turns_older_than_4000_line_cap_and_forgetting_cleans_fts() {
        let idx = TranscriptIndex::open_in_memory(DEFAULT_MAX_BYTES).unwrap();
        let conv = "11111111-2222-3333-4444-555555555555";
        let target = ssh_target("prod-box", "/srv/app");

        let mut lines = Vec::with_capacity(4_100);
        lines.push(
            json!({"type": "mavi_user", "text": "Run kubectl rollout status deployment/payments", "turn": 1})
                .to_string(),
        );
        lines.push(
            json!({
                "type": "assistant",
                "message": {"id": "a1", "content": [{"type": "text", "text": "CrashLoopBackOff in pod payments-7f9c"}]}
            })
            .to_string(),
        );
        for i in 2..=4_050u32 {
            lines.push(
                json!({"type": "mavi_user", "text": format!("routine check number {i}"), "turn": i})
                    .to_string(),
            );
        }
        idx.replace_thread(conv, &target, lines, None, None)
            .unwrap();

        // Tail page returns the newest turns, not turn 1.
        let tail = idx
            .page(conv, &target, None, None, None, Some(100), true, false)
            .unwrap();
        assert_eq!(tail.entries.len(), 100);
        assert!(tail.has_older);
        assert!(!tail.has_newer);
        assert!(tail.min_turn.unwrap() > 1);

        // Full-text search still finds turn 1 (older than the 4,000-line window).
        let hits = idx
            .search(conv, &target, "CrashLoopBackOff payments-7f9c", None)
            .unwrap();
        assert_eq!(hits.total_turns, 4_050);
        assert_eq!(hits.hits.len(), 1);
        assert_eq!(hits.hits[0].turn, 1);
        assert!(hits.hits[0].snippet.contains(SNIPPET_OPEN));

        // Turn-range page loads turn 1 directly.
        let range = idx
            .page(conv, &target, Some(1), Some(2), None, Some(50), true, false)
            .unwrap();
        assert_eq!(range.min_turn, Some(1));
        assert_eq!(range.max_turn, Some(2));
        assert!(range.has_newer);

        // Forgetting deletes both `entries` and `entries_fts` rows.
        let deleted = idx.forget(conv, &target).unwrap();
        assert!(deleted > 4_000);
        let after_forget = idx.search(conv, &target, "CrashLoopBackOff", None).unwrap();
        assert!(after_forget.hits.is_empty());
        assert_eq!(after_forget.total_turns, 0);
        let fts_count: i64 = idx
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM entries_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 0);
    }

    #[test]
    fn storage_cap_evicts_oldest_threads() {
        let idx = TranscriptIndex::open_in_memory(1_200).unwrap();
        let target = local_target("/repo");
        let conv_old = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let conv_new = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

        let big_text = "x".repeat(500);
        idx.replace_thread(
            conv_old,
            &target,
            vec![json!({"type": "mavi_user", "text": big_text, "turn": 1}).to_string()],
            None,
            None,
        )
        .unwrap();
        // Ensure distinct updated_at_ms ordering.
        std::thread::sleep(Duration::from_millis(2));
        idx.replace_thread(
            conv_new,
            &target,
            vec![json!({"type": "mavi_user", "text": big_text, "turn": 1}).to_string()],
            None,
            None,
        )
        .unwrap();

        assert!(
            idx.thread_meta(conv_old, &target).unwrap().is_none(),
            "oldest thread should be evicted when storage cap is exceeded"
        );
        assert!(
            idx.thread_meta(conv_new, &target).unwrap().is_some(),
            "newly written thread must be retained"
        );
        assert!(idx.total_bytes() <= 1_200);
    }

    #[test]
    fn async_writer_mirrors_live_entries_without_seq_collision() {
        let idx = Arc::new(TranscriptIndex::open_in_memory(DEFAULT_MAX_BYTES).unwrap());
        let writer = IndexWriter::spawn(Arc::clone(&idx)).unwrap();
        let conv = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let target = local_target("/repo");

        idx.replace_thread(
            conv,
            &target,
            vec![json!({"type": "mavi_user", "text": "initial turn", "turn": 1}).to_string()],
            Some(50),
            Some(500),
        )
        .unwrap();

        writer.append(
            conv.to_owned(),
            target.clone(),
            vec![
                (
                    json!({"type": "stream_event", "delta": "ignored"}).to_string(),
                    1000,
                ),
                (
                    json!({"type": "mavi_user", "text": "live follow-up", "turn": 2}).to_string(),
                    1001,
                ),
            ],
        );
        writer.flush();

        let page = idx
            .page(conv, &target, None, None, None, None, true, false)
            .unwrap();
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.total_turns, 2);
        assert_eq!(page.entries[0].seq, 1);
        assert_eq!(page.entries[1].seq, 2);
    }

    #[test]
    fn build_fts_query_handles_special_syntax_and_paths() {
        assert_eq!(build_fts_query("   "), None);
        assert_eq!(
            build_fts_query("src/lib/mavi/store.svelte.ts \"foo\" -bar OR baz"),
            Some("\"src/lib/mavi/store.svelte.ts\" \"\"\"foo\"\"\" \"-bar\" \"OR\" \"baz\"".into())
        );
    }
}
