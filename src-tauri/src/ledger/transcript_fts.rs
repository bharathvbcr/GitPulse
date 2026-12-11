//! Cross-session SQLite FTS5 provenance search index.
//!
//! Indexes:
//! 1. Saved terminal transcripts (from `terminal::host::transcripts`) and ingested
//!    agent transcript ledger actions (`ingest::transcript::ACTIONS`),
//! 2. Durable `ledger` events (from `<anchor>/.devcouncil/ledger.sqlite`), and
//! 3. Turn-checkpoint summaries and touched file paths
//!
//! into a per-repository WAL SQLite FTS5 store (`<anchor>/.devcouncil/transcript_fts.sqlite`)
//! with BM25 ranking, `[[...]]` snippet highlights, `dc_redact` + `ledger::redact`
//! write-path scrubbing, and bounded `TRUNCATE` WAL checkpointing
//! (`idle_trim::trim_sqlite_connection`).

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::validate_repo;
use crate::engine::turn_checkpoint;
use crate::idle_trim::trim_sqlite_connection;
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery};
use crate::terminal::{TranscriptRead, MAX_TRANSCRIPT_TAIL_BYTES};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(feature = "gui")]
use tauri::State;

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// Rows fetched per ledger page during incremental sync.
pub const LEDGER_SYNC_PAGE_SIZE: u32 = 1000;
/// Maximum ledger pages synced per on-demand search pass so large backfills
/// cannot freeze an interactive search request.
pub const MAX_LEDGER_SYNC_PAGES: usize = 5;
/// Maximum saved terminal transcript sessions inspected per on-demand sync pass.
const MAX_TRANSCRIPT_SESSIONS_PER_SYNC: usize = 32;

const FTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fts_docs (
    doc_id      TEXT PRIMARY KEY,
    source_kind TEXT NOT NULL,
    session_id  TEXT NOT NULL,
    file_path   TEXT,
    timestamp   TEXT NOT NULL,
    body        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_fts_docs_session ON fts_docs(session_id);
CREATE TABLE IF NOT EXISTS fts_sync_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS provenance_fts USING fts5(
    doc_id UNINDEXED,
    source_kind,
    session_id,
    file_path,
    timestamp UNINDEXED,
    body,
    tokenize='unicode61'
);
"#;

/// A single provenance document ready for FTS5 indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceDoc {
    pub doc_id: String,
    /// `"transcript"`, `"ledger"`, or `"turn_checkpoint"`.
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub timestamp: String,
    pub body: String,
}

/// Ranked FTS5 search hit returned to callers and UI (`#138` wire shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptFtsHit {
    pub doc_id: String,
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub timestamp: String,
    pub snippet: String,
    pub score: f64,
}

/// Summary of an on-demand sync pass into `.devcouncil/transcript_fts.sqlite`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncOutcome {
    /// Total documents upserted during this pass.
    pub indexed: usize,
    /// True when more ledger rows remain past the per-call page cap.
    pub backfill_pending: bool,
}

/// Structured IPC response for `cmd_transcript_fts_search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptFtsSearchResponse {
    pub hits: Vec<TranscriptFtsHit>,
    /// Canonical repository anchor resolved via `ledger::bindings::repository_address`.
    pub anchor_path: String,
    /// True when the on-demand sync hit its per-call page cap and more history remains.
    pub backfill_pending: bool,
}

/// Resolves `repo_path` to its repository-wide anchor checkout via
/// [`ledger::bindings::repository_address`], falling back to the canonicalized
/// path when `repo_path` is not a Git repository (e.g. unit-test tempdirs).
pub fn resolve_anchor(repo_path: &str) -> String {
    crate::ledger::bindings::repository_address(repo_path)
        .map(|addr| addr.anchor)
        .unwrap_or_else(|_| {
            std::fs::canonicalize(repo_path)
                .unwrap_or_else(|_| PathBuf::from(repo_path))
                .to_string_lossy()
                .into_owned()
        })
}

/// Canonical path to the FTS5 index database for `repo_path`, anchored on the
/// repository's primary checkout so linked worktrees share one index.
pub fn fts_db_path(repo_path: &str) -> PathBuf {
    PathBuf::from(resolve_anchor(repo_path))
        .join(".devcouncil")
        .join("transcript_fts.sqlite")
}

/// Scrubs text through `dc_redact` + `ledger::redact` before disk persistence.
fn scrub_for_index(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

/// Strips ANSI/VT escape sequences and non-printable control characters from
/// terminal output so saved transcripts index cleanly as searchable prose.
fn strip_ansi_for_index(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                // OSC: ESC ] ... BEL or ST (ESC \)
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // DCS / SOS / PM / APC: terminated by ST (ESC \)
                b'P' | b'X' | b'^' | b'_' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // Two-byte escape sequence
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        // Advance one UTF-8 char from raw[i..].
        if let Some(ch) = raw[i..].chars().next() {
            i += ch.len_utf8();
            if ch == '\r' || ch == '\n' || ch == '\t' {
                out.push(' ');
            } else if !ch.is_control() {
                out.push(ch);
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Handle wrapping a WAL-mode SQLite FTS5 provenance store.
pub struct TranscriptFtsStore {
    conn: Connection,
}

impl TranscriptFtsStore {
    /// Opens (or creates) an FTS5 provenance database at `db_path` in WAL mode.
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
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact` + `ledger::redact`, and runs
    /// bounded `TRUNCATE` WAL checkpointing afterwards.
    pub fn index_docs(&mut self, docs: &[ProvenanceDoc]) -> Result<usize, String> {
        if docs.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin FTS tx: {e}"))?;
        let mut count = 0usize;
        {
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut ins_doc = tx
                .prepare(
                    "INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(doc_id) DO UPDATE SET
                       source_kind = excluded.source_kind,
                       session_id  = excluded.session_id,
                       file_path   = excluded.file_path,
                       timestamp   = excluded.timestamp,
                       body        = excluded.body",
                )
                .map_err(|e| e.to_string())?;
            let mut ins_fts = tx
                .prepare(
                    "INSERT INTO provenance_fts (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

                del_fts
                    .execute(params![doc.doc_id])
                    .map_err(|e| e.to_string())?;
                ins_doc
                    .execute(params![
                        doc.doc_id,
                        source_kind,
                        session_id,
                        file_path,
                        timestamp,
                        body
                    ])
                    .map_err(|e| e.to_string())?;
                ins_fts
                    .execute(params![
                        doc.doc_id,
                        source_kind,
                        session_id,
                        file_path.as_deref().unwrap_or(""),
                        timestamp,
                        body
                    ])
                    .map_err(|e| e.to_string())?;
                count += 1;
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
        let _ = self.checkpoint_wal_truncated();
        Ok(count)
    }

    /// Runs `PRAGMA shrink_memory` and a bounded `PRAGMA wal_checkpoint(TRUNCATE)`
    /// (falling back to `PASSIVE` if readers block), keeping `-wal` files small.
    pub fn checkpoint_wal_truncated(&self) -> bool {
        trim_sqlite_connection(&self.conn)
    }

    fn execute_fts_match(
        conn: &Connection,
        match_expr: &str,
        capped: usize,
    ) -> Result<Vec<TranscriptFtsHit>, String> {
        let mut stmt = conn
            .prepare(
                "SELECT doc_id,
                        source_kind,
                        session_id,
                        NULLIF(file_path, ''),
                        timestamp,
                        snippet(provenance_fts, 5, '[[', ']]', '…', 20),
                        -bm25(provenance_fts, 0.0, 1.0, 1.5, 3.0, 0.0, 2.0) AS rank_score
                 FROM provenance_fts
                 WHERE provenance_fts MATCH ?1
                 ORDER BY rank_score DESC, timestamp DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("prepare FTS5 query: {e}"))?;

        let rows = stmt
            .query_map(params![match_expr, capped as i64], |row| {
                Ok(TranscriptFtsHit {
                    doc_id: row.get(0)?,
                    source_kind: row.get(1)?,
                    session_id: row.get(2)?,
                    file_path: row.get(3)?,
                    timestamp: row.get(4)?,
                    snippet: row.get(5)?,
                    score: row.get(6)?,
                })
            })
            .map_err(|e| format!("execute FTS5 query: {e}"))?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read FTS5 row: {e}"))
    }

    /// Queries the FTS5 index with BM25 ranking and `[[...]]` highlighted snippets.
    ///
    /// Uses `AND` semantics by default (honoring quoted phrases and explicit `OR`),
    /// and falls back to `OR` only when an `AND` query returns zero hits.
    ///
    /// Returns hits sorted best-score first. Note SQLite FTS5 `bm25()` returns
    /// negative values where *more negative = better match*; we expose positive
    /// `score = -bm25(...)` so higher scores indicate stronger relevance.
    pub fn search(&self, raw_query: &str, limit: usize) -> Result<Vec<TranscriptFtsHit>, String> {
        let Some(match_expr) = build_fts5_match_query(raw_query) else {
            return Ok(Vec::new());
        };
        let capped = limit.clamp(1, MAX_FTS_LIMIT);
        let hits = Self::execute_fts_match(&self.conn, &match_expr, capped)?;
        if hits.is_empty() && match_expr.contains(" AND ") {
            if let Some(fallback) = build_fts5_or_fallback_query(raw_query) {
                if fallback != match_expr {
                    return Self::execute_fts_match(&self.conn, &fallback, capped);
                }
            }
        }
        Ok(hits)
    }

    fn get_sync_state(&self, key: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .ok()
    }

    fn set_sync_state(&self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
    }

    /// Collects recently known terminal session IDs already indexed in `fts_docs`
    /// so saved transcripts for active or recently ended sessions continue to
    /// pick up new output even when no new ledger event arrived.
    fn known_terminal_sessions(&self) -> BTreeMap<String, String> {
        let mut sessions = BTreeMap::new();
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT session_id, MAX(timestamp)
             FROM fts_docs
             GROUP BY session_id
             ORDER BY MAX(timestamp) DESC
             LIMIT ?1",
        ) else {
            return sessions;
        };
        if let Ok(rows) = stmt.query_map(params![MAX_TRANSCRIPT_SESSIONS_PER_SYNC as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for (sid, ts) in rows.flatten() {
                if crate::terminal::is_session_id(&sid) {
                    sessions.insert(sid, ts);
                }
            }
        }
        sessions
    }

    /// Syncs new ledger events (paginated up to [`MAX_LEDGER_SYNC_PAGES`]),
    /// saved terminal transcripts (tracked by per-session `total_bytes` watermark),
    /// and recent turn checkpoints (with touched file paths) for `repo_path` into
    /// this FTS5 index.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<SyncOutcome, String> {
        self.sync_repo_sources_with(repo_path, MAX_LEDGER_SYNC_PAGES, default_transcript_reader)
    }

    /// Configurable sync pass allowing callers (such as `cmd_transcript_fts_search`
    /// with live `TerminalSessions` or deterministic unit tests) to inject the
    /// saved-transcript reader and per-call page budget.
    pub fn sync_repo_sources_with<F>(
        &mut self,
        repo_path: &str,
        max_ledger_pages: usize,
        read_transcript: F,
    ) -> Result<SyncOutcome, String>
    where
        F: Fn(&str) -> TranscriptRead,
    {
        let anchor = resolve_anchor(repo_path);
        let mut total_indexed = 0usize;
        let mut backfill_pending = false;
        let mut terminal_sessions = self.known_terminal_sessions();

        // 1) Ledger events since last synced id, paginated across batches.
        if ledger::is_initialised(&anchor) {
            let mut cursor: i64 = self
                .get_sync_state("last_ledger_id")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let page_cap = max_ledger_pages.max(1);

            for page_idx in 0..page_cap {
                let query = EventQuery {
                    after: cursor,
                    limit: LEDGER_SYNC_PAGE_SIZE,
                    descending: false,
                    ..EventQuery::default()
                };
                let Ok(Some(page)) = ledger::query_readonly_page(&anchor, &query, 4 << 20) else {
                    break;
                };
                if page.events.is_empty() {
                    break;
                }
                let mut page_docs = Vec::with_capacity(page.events.len());
                let mut max_id = cursor;
                for ev in page.events {
                    if ev.id > max_id {
                        max_id = ev.id;
                    }
                    if let Some(sid) = ev.session_id.as_deref() {
                        if crate::terminal::is_session_id(sid) {
                            terminal_sessions
                                .entry(sid.to_string())
                                .and_modify(|ts| {
                                    if ev.ts_utc > *ts {
                                        *ts = ev.ts_utc.clone();
                                    }
                                })
                                .or_insert_with(|| ev.ts_utc.clone());
                        }
                    }
                    let source_kind =
                        if crate::ingest::transcript::ACTIONS.contains(&ev.action.as_str()) {
                            "transcript"
                        } else {
                            "ledger"
                        };
                    let mut body_parts = vec![ev.action.clone(), ev.outcome.clone()];
                    if let Some(obj) = &ev.object {
                        body_parts.push(obj.clone());
                    }
                    if let Some(detail) = &ev.detail_json {
                        body_parts.push(detail.clone());
                    }
                    let file_path = ev.object.clone().filter(|o| looks_like_path(o));
                    page_docs.push(ProvenanceDoc {
                        doc_id: format!("ledger:{}", ev.ulid),
                        source_kind: source_kind.to_string(),
                        session_id: ev
                            .session_id
                            .clone()
                            .or_else(|| ev.actor_id.clone())
                            .unwrap_or_else(|| ev.actor_kind.clone()),
                        file_path,
                        timestamp: ev.ts_utc,
                        body: body_parts.join(" "),
                    });
                }

                total_indexed += self.index_docs(&page_docs)?;
                if max_id > cursor {
                    cursor = max_id;
                    self.set_sync_state("last_ledger_id", &cursor.to_string());
                } else {
                    break;
                }

                if page.more || page.byte_capped {
                    if page_idx + 1 == page_cap {
                        backfill_pending = true;
                        break;
                    }
                } else {
                    break;
                }
            }
        }

        // 2) Saved terminal transcripts from host::transcripts, tracked by per-session
        //    monotonic `total_bytes` watermark in `fts_sync_state`.
        let mut transcript_docs = Vec::new();
        let mut updated_watermarks: Vec<(String, u64)> = Vec::new();
        for (session_id, ts) in terminal_sessions
            .into_iter()
            .take(MAX_TRANSCRIPT_SESSIONS_PER_SYNC)
        {
            let TranscriptRead::Found(tail) = read_transcript(&session_id) else {
                continue;
            };
            let watermark = if tail.total_bytes > 0 {
                tail.total_bytes
            } else {
                tail.retained
            };
            if watermark == 0 {
                continue;
            }
            let state_key = format!("transcript_bytes:{session_id}");
            let prev_watermark: u64 = self
                .get_sync_state(&state_key)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            if prev_watermark > 0 && watermark <= prev_watermark {
                continue;
            }
            let Ok(decoded) = BASE64.decode(&tail.data_b64) else {
                continue;
            };
            let raw_text = String::from_utf8_lossy(&decoded);
            let plain = strip_ansi_for_index(&raw_text);
            let trimmed = plain.trim();
            if trimmed.is_empty() {
                updated_watermarks.push((state_key, watermark));
                continue;
            }
            transcript_docs.push(ProvenanceDoc {
                doc_id: format!("term_transcript:{session_id}"),
                source_kind: "transcript".to_string(),
                session_id,
                file_path: None,
                timestamp: ts,
                body: trimmed.to_string(),
            });
            updated_watermarks.push((state_key, watermark));
        }
        if !transcript_docs.is_empty() {
            total_indexed += self.index_docs(&transcript_docs)?;
        }
        for (key, watermark) in updated_watermarks {
            self.set_sync_state(&key, &watermark.to_string());
        }

        // 3) Turn checkpoints (with branch, label, ref_name, session_id, and touched file paths).
        let mut cp_docs = Vec::new();
        let mut seen_cp_ids = HashSet::new();
        let mut cp_roots = vec![repo_path.to_string()];
        let canonical_repo = std::fs::canonicalize(repo_path)
            .unwrap_or_else(|_| PathBuf::from(repo_path))
            .to_string_lossy()
            .into_owned();
        if anchor != canonical_repo && anchor != repo_path {
            cp_roots.push(anchor);
        }
        for root in cp_roots {
            if let Ok(list) = turn_checkpoint::list_turn_checkpoints(&root, 200) {
                for cp in list.entries {
                    if !seen_cp_ids.insert(cp.id.clone()) {
                        continue;
                    }
                    let ts = crate::ledger::ids::iso8601_utc(
                        u64::try_from(cp.created_at)
                            .unwrap_or(0)
                            .saturating_mul(1000),
                    );
                    let branch = cp.branch.clone().unwrap_or_default();
                    let event = cp.event.clone().unwrap_or_default();
                    let touched_paths = cp.file_paths.join(" ");
                    let body = format!(
                        "turn checkpoint {} {} branch={} files={} +{} -{} ref={} {}",
                        cp.label,
                        event,
                        branch,
                        cp.files,
                        cp.additions,
                        cp.deletions,
                        cp.ref_name,
                        touched_paths
                    )
                    .trim()
                    .to_string();
                    cp_docs.push(ProvenanceDoc {
                        doc_id: format!("turn:{}", cp.id),
                        source_kind: "turn_checkpoint".to_string(),
                        session_id: cp.session_id.unwrap_or_else(|| "turn".to_string()),
                        file_path: cp.file_paths.first().cloned(),
                        timestamp: ts,
                        body,
                    });
                }
            }
        }
        if !cp_docs.is_empty() {
            total_indexed += self.index_docs(&cp_docs)?;
        }

        Ok(SyncOutcome {
            indexed: total_indexed,
            backfill_pending,
        })
    }

    /// Reads the raw SQLite WAL checkpoint state for diagnostics/tests.
    #[cfg(test)]
    pub fn wal_page_counts(&self) -> (i64, i64, i64) {
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap_or((-1, -1, -1))
    }
}

fn default_transcript_reader(session_id: &str) -> TranscriptRead {
    #[cfg(unix)]
    {
        if let Some(dir) = crate::terminal::host::default_transcripts_dir() {
            return crate::terminal::host::transcripts::read_saved_from_dir(
                &dir,
                session_id,
                MAX_TRANSCRIPT_TAIL_BYTES,
                true,
            );
        }
        TranscriptRead::Missing
    }
    #[cfg(not(unix))]
    {
        let _ = session_id;
        TranscriptRead::Unavailable {
            reason: "saved terminal transcripts require the unix terminal host".into(),
        }
    }
}

fn looks_like_path(raw: &str) -> bool {
    !raw.contains(' ') && (raw.contains('/') || raw.contains('.'))
}

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "did", "do", "does", "for", "from", "how",
    "in", "is", "it", "of", "on", "or", "that", "the", "this", "to", "was", "what", "when",
    "where", "which", "who", "why", "with", "agent", "session", "touched", "touch",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryToken {
    Phrase(String),
    Term(String),
    Or,
}

fn tokenize_query(raw: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch == '"' {
            chars.next();
            let mut phrase = String::new();
            for next in chars.by_ref() {
                if next == '"' {
                    break;
                }
                phrase.push(next);
            }
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                tokens.push(QueryToken::Phrase(trimmed.to_string()));
            }
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/') {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/') {
                    word.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if word == "OR" {
                tokens.push(QueryToken::Or);
            } else if !word.is_empty() {
                tokens.push(QueryToken::Term(word));
            }
        } else {
            chars.next();
        }
    }
    tokens
}

fn quote_fts_operand(raw: &str) -> String {
    format!("\"{}\"", raw.replace('"', "\"\""))
}

fn filter_tokens(tokens: Vec<QueryToken>) -> Vec<QueryToken> {
    let has_non_stop_operand = tokens.iter().any(|tok| match tok {
        QueryToken::Phrase(_) => true,
        QueryToken::Term(t) => !STOP_WORDS.contains(&t.to_ascii_lowercase().as_str()),
        QueryToken::Or => false,
    });
    if !has_non_stop_operand {
        return tokens;
    }
    tokens
        .into_iter()
        .filter(|tok| match tok {
            QueryToken::Term(t) => !STOP_WORDS.contains(&t.to_ascii_lowercase().as_str()),
            QueryToken::Phrase(_) | QueryToken::Or => true,
        })
        .collect()
}

/// Converts a natural-language or symbol query (e.g. `"\"auth.rs\" retry"` or
/// `"which agent session touched auth.rs and why?"`) into a syntax-safe FTS5
/// `MATCH` expression.
///
/// Preserves quoted phrases, joins adjacent terms with `AND` by default, and
/// honors explicit uppercase `OR` keywords.
pub fn build_fts5_match_query(raw: &str) -> Option<String> {
    let tokens = filter_tokens(tokenize_query(raw));
    let mut parts: Vec<String> = Vec::new();
    let mut operand_count = 0usize;
    let mut pending_or = false;

    for tok in tokens {
        match tok {
            QueryToken::Or => {
                if operand_count > 0 {
                    pending_or = true;
                }
            }
            QueryToken::Phrase(text) | QueryToken::Term(text) => {
                if operand_count >= 16 {
                    break;
                }
                if operand_count > 0 {
                    parts.push(if pending_or {
                        "OR".to_string()
                    } else {
                        "AND".to_string()
                    });
                }
                parts.push(quote_fts_operand(&text));
                operand_count += 1;
                pending_or = false;
            }
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// Builds a relaxed `OR`-joined FTS5 `MATCH` expression from the same query
/// operands, used as a fallback only when an `AND` query returns zero hits.
pub fn build_fts5_or_fallback_query(raw: &str) -> Option<String> {
    let tokens = filter_tokens(tokenize_query(raw));
    let quoted: Vec<String> = tokens
        .into_iter()
        .filter_map(|tok| match tok {
            QueryToken::Phrase(text) | QueryToken::Term(text) => Some(quote_fts_operand(&text)),
            QueryToken::Or => None,
        })
        .take(16)
        .collect();
    if quoted.is_empty() {
        None
    } else {
        Some(quoted.join(" OR "))
    }
}

/// Helper opening an existing or fresh FTS5 store for `repo_path`, syncing
/// recent ledger, saved terminal transcript, and turn-checkpoint entries,
/// and executing `query`.
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let db = fts_db_path(repo_path);
    let mut store = TranscriptFtsStore::open(&db)?;
    let _ = store.sync_repo_sources(repo_path);
    store.search(query, limit)
}

/// Queries the cross-session SQLite FTS5 provenance index for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_transcript_fts_search(
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<TranscriptFtsSearchResponse, IpcError> {
    let sessions = state.inner().clone();
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let repo_str = repo.to_string_lossy().into_owned();
        let address = crate::ledger::bindings::repository_address(&repo_str)
            .map_err(|e| CommandError::plain(e.to_string()))?;
        let lim = limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT);
        let db = PathBuf::from(&address.anchor)
            .join(".devcouncil")
            .join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db).map_err(CommandError::plain)?;
        let sync = store
            .sync_repo_sources_with(&repo_str, MAX_LEDGER_SYNC_PAGES, |sid| {
                match crate::terminal::session_transcript(
                    &sessions,
                    sid,
                    MAX_TRANSCRIPT_TAIL_BYTES,
                    true,
                    None,
                ) {
                    Ok(read @ TranscriptRead::Found(_)) => read,
                    _ => default_transcript_reader(sid),
                }
            })
            .unwrap_or_default();
        let hits = store.search(&query, lim).map_err(CommandError::plain)?;
        Ok(TranscriptFtsSearchResponse {
            hits,
            anchor_path: address.anchor,
            backfill_pending: sync.backfill_pending,
        })
    })
    .await
}

/// Helper used by `open_with_flags(READ_ONLY)` callers if needed.
#[allow(dead_code)]
pub fn search_readonly_if_exists(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let db = fts_db_path(repo_path);
    if !db.exists() {
        return Ok(Vec::new());
    }
    let Some(match_expr) = build_fts5_match_query(query) else {
        return Ok(Vec::new());
    };
    let conn = Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {}: {e}", db.display()))?;
    let capped = limit.clamp(1, MAX_FTS_LIMIT);
    let hits = TranscriptFtsStore::execute_fts_match(&conn, &match_expr, capped)?;
    if hits.is_empty() && match_expr.contains(" AND ") {
        if let Some(fallback) = build_fts5_or_fallback_query(query) {
            if fallback != match_expr {
                return TranscriptFtsStore::execute_fts_match(&conn, &fallback, capped);
            }
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TranscriptTail;

    #[test]
    fn fts5_answers_natural_language_file_provenance_query_with_bm25_and_snippets() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let docs = vec![
            ProvenanceDoc {
                doc_id: "tx-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-alpha".into(),
                file_path: Some("src/auth.rs".into()),
                timestamp: "2026-11-28T00:10:00.000Z".into(),
                body: "Edited src/auth.rs to rotate JWT signing keys and fix expiry check".into(),
            },
            ProvenanceDoc {
                doc_id: "cp-1".into(),
                source_kind: "turn_checkpoint".into(),
                session_id: "sess-alpha".into(),
                file_path: Some("src/auth.rs".into()),
                timestamp: "2026-11-28T00:11:00.000Z".into(),
                body: "turn checkpoint after fixing src/auth.rs unit tests".into(),
            },
            ProvenanceDoc {
                doc_id: "ledger-1".into(),
                source_kind: "ledger".into(),
                session_id: "sess-beta".into(),
                file_path: Some("src/billing.rs".into()),
                timestamp: "2026-11-28T00:12:00.000Z".into(),
                body: "Refactored invoice totals in src/billing.rs".into(),
            },
        ];
        assert_eq!(store.index_docs(&docs).unwrap(), 3);

        let hits = store
            .search("which agent session touched auth.rs and why?", 10)
            .expect("FTS5 search succeeds");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.session_id == "sess-alpha"));
        assert!(hits.iter().all(|h| h.score > 0.0));
        assert!(
            hits.iter().any(|h| h.snippet.contains("[[auth")),
            "expected [[...]] highlighted snippet in {hits:?}"
        );
    }

    #[test]
    fn build_fts5_match_query_preserves_phrases_uses_and_by_default_and_honors_or() {
        assert_eq!(
            build_fts5_match_query("\"auth.rs\" timeout").as_deref(),
            Some("\"auth.rs\" AND \"timeout\"")
        );
        assert_eq!(
            build_fts5_match_query("\"oauth pkce\" retry").as_deref(),
            Some("\"oauth pkce\" AND \"retry\"")
        );
        assert_eq!(
            build_fts5_match_query("\"auth.rs\" OR billing.rs").as_deref(),
            Some("\"auth.rs\" OR \"billing.rs\"")
        );
        assert_eq!(
            build_fts5_match_query("which agent session touched auth.rs and why?").as_deref(),
            Some("\"auth.rs\"")
        );
    }

    #[test]
    fn search_requires_all_terms_by_default_and_falls_back_to_or_only_on_zero_hits() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        store
            .index_docs(&[
                ProvenanceDoc {
                    doc_id: "both".into(),
                    source_kind: "transcript".into(),
                    session_id: "sess-1".into(),
                    file_path: Some("src/auth.rs".into()),
                    timestamp: "2026-11-28T00:10:00.000Z".into(),
                    body: "auth.rs retry loop timed out with timeout error".into(),
                },
                ProvenanceDoc {
                    doc_id: "timeout-only".into(),
                    source_kind: "ledger".into(),
                    session_id: "sess-2".into(),
                    file_path: Some("src/net.rs".into()),
                    timestamp: "2026-11-28T00:11:00.000Z".into(),
                    body: "socket timeout while reading remote branch".into(),
                },
            ])
            .unwrap();

        // Both terms match `both`, so `timeout-only` must NOT be returned.
        let strict = store.search("\"auth.rs\" timeout", 10).unwrap();
        assert_eq!(strict.len(), 1);
        assert_eq!(strict[0].doc_id, "both");

        // When no document satisfies AND, fall back to OR so the user still sees partial matches.
        let fallback = store.search("\"auth.rs\" nonexistent_symbol", 10).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].doc_id, "both");
    }

    #[test]
    fn fts5_scrubs_secrets_and_checkpoints_wal_with_truncate() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).expect("open WAL FTS5");
        let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "tx-secret".into(),
                source_kind: "transcript".into(),
                session_id: "sess-sec".into(),
                file_path: Some("src/config.rs".into()),
                timestamp: "2026-11-28T00:15:00.000Z".into(),
                body: format!("Attempted login with token={ghp} in config.rs"),
            }])
            .unwrap();

        let hits = store.search("config.rs", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains(&ghp), "secret leaked into FTS5");

        // Bounded TRUNCATE checkpointing must succeed and keep WAL empty (0 frames).
        assert!(store.checkpoint_wal_truncated());
        let (busy, log_frames, checkpointed) = store.wal_page_counts();
        assert_eq!(busy, 0);
        assert_eq!(log_frames, 0);
        assert_eq!(checkpointed, 0);
    }

    #[test]
    fn syncs_real_ledger_events_into_fts5_index_with_strict_transcript_classification() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-ledger-1".into()),
            action: "session.spawn".into(),
            object: Some("zsh".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"note\":\"spawn_marker_alpha\"}".into()),
            ..Default::default()
        });
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-ledger-1".into()),
            action: "session.edit".into(),
            object: Some("src/auth.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"fix oauth pkce verifier\"}".into()),
            ..Default::default()
        });

        let hits = search_repo_provenance(&repo_str, "auth.rs pkce", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess-ledger-1");
        assert_eq!(hits[0].source_kind, "transcript");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/auth.rs"));

        // `session.spawn` is NOT in `ingest::transcript::ACTIONS`, so it must be classified as `ledger`.
        let spawn_hits = search_repo_provenance(&repo_str, "spawn_marker_alpha", 10).unwrap();
        assert_eq!(spawn_hits.len(), 1);
        assert_eq!(spawn_hits[0].source_kind, "ledger");
    }

    #[test]
    fn linked_worktree_resolves_anchor_db_and_returns_identical_hits() {
        let dir = tempfile::tempdir().unwrap();
        let main_repo = dir.path().join("main");
        let linked_wt = dir.path().join("wt-feature");
        std::fs::create_dir_all(&main_repo).unwrap();
        crate::test_support::git_in(&main_repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&main_repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&main_repo, &["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("auth.rs"), "pub fn verify() {}\n").unwrap();
        crate::test_support::git_in(&main_repo, &["add", "auth.rs"]);
        crate::test_support::git_in(&main_repo, &["commit", "-m", "init"]);
        crate::test_support::git_in(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature-auth",
                linked_wt.to_str().unwrap(),
            ],
        );

        let main_canon = main_repo.canonicalize().unwrap();
        let wt_canon = linked_wt.canonicalize().unwrap();
        let main_str = main_canon.to_string_lossy().into_owned();
        let wt_str = wt_canon.to_string_lossy().into_owned();

        // Both checkouts must resolve to the exact same anchor FTS5 database.
        assert_eq!(fts_db_path(&wt_str), fts_db_path(&main_str));

        ledger::record(ledger::Draft {
            repo_path: main_str.clone(),
            worktree_path: Some(wt_str.clone()),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-wt-1".into()),
            action: "session.edit".into(),
            object: Some("auth.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"worktree_anchor_token\"}".into()),
            ..Default::default()
        });

        let wt_hits = search_repo_provenance(&wt_str, "worktree_anchor_token", 10).unwrap();
        let main_hits = search_repo_provenance(&main_str, "worktree_anchor_token", 10).unwrap();
        assert_eq!(wt_hits.len(), 1);
        assert_eq!(wt_hits, main_hits);
        assert!(main_canon
            .join(".devcouncil")
            .join("transcript_fts.sqlite")
            .exists());
        assert!(!wt_canon
            .join(".devcouncil")
            .join("transcript_fts.sqlite")
            .exists());
    }

    #[test]
    fn paginates_past_2500_ledger_events_and_respects_page_cap() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        // Seed 2,550 ledger events; the final event carries a unique needle.
        for idx in 0..2550usize {
            let detail = if idx == 2549 {
                Some("{\"needle\":\"deep_paginated_event_2550\"}".into())
            } else {
                None
            };
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Human),
                action: "file.check".into(),
                object: Some(format!("src/f{idx}.rs")),
                outcome: Some(ledger::Outcome::Ok),
                detail_json: detail,
                ..Default::default()
            });
        }

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();

        // Capped to 1 page: should index 1000 rows and report backfill_pending = true.
        let first = store
            .sync_repo_sources_with(&repo_str, 1, |_| TranscriptRead::Missing)
            .unwrap();
        assert_eq!(first.indexed, 1000);
        assert!(first.backfill_pending);
        assert!(store
            .search("deep_paginated_event_2550", 5)
            .unwrap()
            .is_empty());

        // Subsequent pass with default 5-page cap finishes all remaining 1,550 rows.
        let second = store
            .sync_repo_sources_with(&repo_str, MAX_LEDGER_SYNC_PAGES, |_| {
                TranscriptRead::Missing
            })
            .unwrap();
        assert_eq!(second.indexed, 1550);
        assert!(!second.backfill_pending);

        let hits = store.search("deep_paginated_event_2550", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file_path.as_deref(), Some("src/f2549.rs"));
    }

    #[test]
    fn indexes_saved_terminal_transcripts_with_total_bytes_watermark() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("zsh".into()),
            session_id: Some("term-42-1".into()),
            action: "session.spawn".into(),
            object: Some("zsh".into()),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();

        let make_tail = |text: &str, total_bytes: u64| -> TranscriptRead {
            TranscriptRead::Found(TranscriptTail {
                data_b64: BASE64.encode(text.as_bytes()),
                bytes: text.len(),
                retained: text.len() as u64,
                total_bytes,
                truncated: false,
                rotated: false,
                clipped: false,
                gap_markers: 0,
                unrecorded_bytes: 0,
                redacted: true,
                live: true,
                settled: true,
                recording_error: None,
                run_id: None,
            })
        };

        let pass1 = store
            .sync_repo_sources_with(&repo_str, 5, |sid| {
                if sid == "term-42-1" {
                    make_tail("\x1b[32mcargo test auth_retry_pass1\x1b[0m\r\n", 120)
                } else {
                    TranscriptRead::Missing
                }
            })
            .unwrap();
        assert_eq!(pass1.indexed, 2); // 1 ledger row + 1 saved terminal transcript

        let hits = store.search("auth_retry_pass1", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source_kind, "transcript");
        assert_eq!(hits[0].session_id, "term-42-1");
        assert!(hits[0].snippet.contains("[[auth_retry_pass1]]"));

        // Same total_bytes watermark -> skipped (0 docs indexed).
        let pass2 = store
            .sync_repo_sources_with(&repo_str, 5, |sid| {
                if sid == "term-42-1" {
                    make_tail("ignored_same_watermark", 120)
                } else {
                    TranscriptRead::Missing
                }
            })
            .unwrap();
        assert_eq!(pass2.indexed, 0);

        // Higher total_bytes watermark -> re-indexed with new content.
        let pass3 = store
            .sync_repo_sources_with(&repo_str, 5, |sid| {
                if sid == "term-42-1" {
                    make_tail("cargo test auth_retry_pass3_updated\r\n", 240)
                } else {
                    TranscriptRead::Missing
                }
            })
            .unwrap();
        assert_eq!(pass3.indexed, 1);
        let updated = store.search("auth_retry_pass3_updated", 5).unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].session_id, "term-42-1");
    }

    #[test]
    fn indexes_turn_checkpoint_modified_file_paths_instead_of_ref_name() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/auth.rs"),
            "pub fn check() -> bool { true }\n",
        )
        .unwrap();
        crate::test_support::git_in(&repo, &["add", "src/auth.rs"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        // Modify src/auth.rs and capture a turn checkpoint.
        std::fs::write(
            repo.join("src/auth.rs"),
            "pub fn check() -> bool { false }\n",
        )
        .unwrap();
        let capture = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                label: Some("rotated token verifier"),
                session_id: Some("sess-cp-1"),
            },
            &turn_checkpoint::CaptureConfig::production(),
        );
        assert_eq!(capture.outcome, turn_checkpoint::CaptureOutcome::Captured);

        let hits = search_repo_provenance(&repo_str, "\"src/auth.rs\" verifier", 10).unwrap();
        assert_eq!(hits.len(), 1, "expected checkpoint hit in {hits:?}");
        assert_eq!(hits[0].source_kind, "turn_checkpoint");
        assert_eq!(hits[0].session_id, "sess-cp-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/auth.rs"));
        assert!(
            !hits[0]
                .file_path
                .as_deref()
                .unwrap_or("")
                .starts_with("refs/gitpulse/turns/"),
            "file_path must contain touched path, not ref_name"
        );
        assert!(
            hits[0].snippet.contains("[[verifier]]") || hits[0].snippet.contains("[[auth"),
            "expected [[...]] highlight in {hits:?}"
        );
    }
}
