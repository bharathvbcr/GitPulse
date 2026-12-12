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
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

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
CREATE TABLE IF NOT EXISTS fts_sync_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Slim `doc_id -> provenance_fts.rowid` map so updates delete by the indexed
-- rowid instead of scanning the UNINDEXED `doc_id` column. Holds no body text.
CREATE TABLE IF NOT EXISTS fts_doc_rowids (
    doc_id    TEXT PRIMARY KEY,
    fts_rowid INTEGER NOT NULL
) WITHOUT ROWID;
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

/// Scrubs text through `ledger::redact::text` (contextual redaction including
/// multiline PEM blocks before `dc_redact` vendor-token redaction, which
/// `ledger::redact` delegates to) before disk persistence. A single pass: the
/// input is not scanned by `dc_redact` twice.
fn scrub_for_index(raw: &str) -> String {
    crate::ledger::redact::text(raw)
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

// Distinct from the interim `fts_rowid_aligned` marker so a database aligned
// while `fts_docs` was still kept is re-mapped into `fts_doc_rowids` once.
const FTS_ROWID_ALIGNED_KEY: &str = "fts_doc_rowids_mapped";
const TURN_CHECKPOINT_WATERMARK_PREFIX: &str = "last_turn_checkpoint_stamp:";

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
        let page_count: i64 = conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap_or(1);
        if page_count == 0 {
            let _ = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL");
        }
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        let mut store = Self { conn };
        // Migrate any legacy `fts_docs` copy into rowid-aligned FTS rows and the
        // slim `doc_id -> rowid` map before the duplicate body table is dropped.
        store.ensure_fts_rowid_alignment()?;
        let _ = store.conn.execute_batch("DROP TABLE IF EXISTS fts_docs;");
        Ok(store)
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        let mut store = Self { conn };
        store.ensure_fts_rowid_alignment()?;
        Ok(store)
    }

    /// One-time idempotent migration that builds the `fts_doc_rowids` map so
    /// `index_docs` can delete by indexed `rowid` instead of scanning the
    /// unindexed `doc_id` column.
    ///
    /// A legacy database that still carries the duplicate `fts_docs` table is
    /// rebuilt from it (one row per `doc_id`); otherwise the map is filled from
    /// the existing `provenance_fts` rows, dropping older duplicates of a
    /// `doc_id`. The caller drops `fts_docs` afterwards.
    fn ensure_fts_rowid_alignment(&mut self) -> Result<(), String> {
        let aligned: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![FTS_ROWID_ALIGNED_KEY],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("check FTS rowid alignment: {e}"))?;
        if aligned.as_deref() == Some("1") {
            return Ok(());
        }
        let has_legacy_fts_docs: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fts_docs')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("check legacy fts_docs: {e}"))?;
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin FTS rowid alignment tx: {e}"))?;
        tx.execute("DELETE FROM fts_doc_rowids", [])
            .map_err(|e| format!("clear fts_doc_rowids during alignment: {e}"))?;
        if has_legacy_fts_docs {
            tx.execute("DELETE FROM provenance_fts", [])
                .map_err(|e| format!("clear provenance_fts during alignment: {e}"))?;
            tx.execute(
                "INSERT INTO provenance_fts (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                 SELECT rowid, doc_id, source_kind, session_id, COALESCE(file_path, ''), timestamp, body
                 FROM fts_docs",
                [],
            )
            .map_err(|e| format!("rebuild provenance_fts during alignment: {e}"))?;
        } else {
            tx.execute(
                "DELETE FROM provenance_fts WHERE rowid NOT IN
                 (SELECT MAX(rowid) FROM provenance_fts GROUP BY doc_id)",
                [],
            )
            .map_err(|e| format!("drop duplicate provenance_fts rows during alignment: {e}"))?;
        }
        tx.execute(
            "INSERT INTO fts_doc_rowids (doc_id, fts_rowid)
             SELECT doc_id, MAX(rowid) FROM provenance_fts GROUP BY doc_id",
            [],
        )
        .map_err(|e| format!("map provenance_fts rowids during alignment: {e}"))?;
        tx.execute(
            "INSERT INTO fts_sync_state (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![FTS_ROWID_ALIGNED_KEY],
        )
        .map_err(|e| format!("mark FTS rowid alignment complete: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS rowid alignment tx: {e}"))?;
        Ok(())
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `ledger::redact::text`, and runs bounded
    /// `TRUNCATE` WAL checkpointing afterwards.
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
            let mut sel_rowid = tx
                .prepare("SELECT fts_rowid FROM fts_doc_rowids WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE rowid = ?1")
                .map_err(|e| e.to_string())?;
            let mut upsert_rowid = tx
                .prepare(
                    "INSERT INTO fts_doc_rowids (doc_id, fts_rowid) VALUES (?1, ?2)
                     ON CONFLICT(doc_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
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

                // Delete the previous version by its indexed rowid (never by
                // scanning the UNINDEXED `doc_id` column).
                if let Some(existing_rowid) = sel_rowid
                    .query_row(params![doc.doc_id], |row| row.get::<_, i64>(0))
                    .optional()
                    .map_err(|e| e.to_string())?
                {
                    del_fts
                        .execute(params![existing_rowid])
                        .map_err(|e| e.to_string())?;
                }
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
                let rowid = tx.last_insert_rowid();
                upsert_rowid
                    .execute(params![doc.doc_id, rowid])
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

    /// Collects recently known terminal session IDs already indexed in
    /// `provenance_fts` so saved transcripts for active or recently ended
    /// sessions continue to pick up new output even when no new ledger event
    /// arrived.
    fn known_terminal_sessions(&self) -> BTreeMap<String, String> {
        let mut sessions = BTreeMap::new();
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT session_id, MAX(timestamp)
             FROM provenance_fts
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
    /// and turn checkpoints newer than the per-line millisecond watermark (with
    /// touched file paths) for `repo_path` into this FTS5 index.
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
                for ev in &page.events {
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
                    page_docs.push(ledger_event_to_doc(ev));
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

        // 2) Saved terminal transcripts from terminal::transcripts, tracked by
        //    per-session monotonic `total_bytes` watermark in `fts_sync_state`.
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

        // 3) Turn checkpoints newer than the per-line millisecond watermark, for
        //    this checkout and (for a linked worktree) the repository anchor.
        let mut cp_docs = Vec::new();
        let mut seen_cp_ids = HashSet::new();
        let mut pending_cp_watermarks: Vec<(String, u64)> = Vec::new();
        let mut cp_roots = vec![repo_path.to_string()];
        let canonical_repo = std::fs::canonicalize(repo_path)
            .unwrap_or_else(|_| PathBuf::from(repo_path))
            .to_string_lossy()
            .into_owned();
        if anchor != canonical_repo && anchor != repo_path {
            cp_roots.push(anchor);
        }
        for root in cp_roots {
            let Ok(list) =
                turn_checkpoint::list_turn_checkpoints_since_by_key(&root, 200, |line_key| {
                    self.get_sync_state(&format!("{TURN_CHECKPOINT_WATERMARK_PREFIX}{line_key}"))
                        .and_then(|v| v.parse::<u64>().ok())
                })
            else {
                continue;
            };
            let mut max_cp_stamp: Option<u64> = None;
            for cp in &list.entries {
                if let Ok(stamp_ms) = cp.id.parse::<u64>() {
                    max_cp_stamp = Some(max_cp_stamp.map_or(stamp_ms, |cur| cur.max(stamp_ms)));
                }
                if !seen_cp_ids.insert(cp.id.clone()) {
                    continue;
                }
                cp_docs.push(turn_checkpoint_to_doc(cp));
            }
            if let Some(stamp_ms) = max_cp_stamp {
                pending_cp_watermarks.push((
                    format!("{TURN_CHECKPOINT_WATERMARK_PREFIX}{}", list.key),
                    stamp_ms,
                ));
            }
        }
        if !cp_docs.is_empty() {
            total_indexed += self.index_docs(&cp_docs)?;
        }
        for (wm_key, max_stamp_ms) in pending_cp_watermarks {
            self.set_sync_state(&wm_key, &max_stamp_ms.to_string());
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

fn ledger_event_to_doc(ev: &ledger::LedgerEvent) -> ProvenanceDoc {
    let source_kind = if crate::ingest::transcript::ACTIONS.contains(&ev.action.as_str()) {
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
    ProvenanceDoc {
        doc_id: format!("ledger:{}", ev.ulid),
        source_kind: source_kind.to_string(),
        session_id: ev
            .session_id
            .clone()
            .or_else(|| ev.actor_id.clone())
            .unwrap_or_else(|| ev.actor_kind.clone()),
        file_path,
        timestamp: ev.ts_utc.clone(),
        body: body_parts.join(" "),
    }
}

fn turn_checkpoint_to_doc(cp: &turn_checkpoint::TurnCheckpointSummary) -> ProvenanceDoc {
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
        cp.label, event, branch, cp.files, cp.additions, cp.deletions, cp.ref_name, touched_paths
    )
    .trim()
    .to_string();
    ProvenanceDoc {
        doc_id: format!("turn:{}", cp.id),
        source_kind: "turn_checkpoint".to_string(),
        session_id: cp.session_id.clone().unwrap_or_else(|| "turn".to_string()),
        file_path: cp.file_paths.first().cloned(),
        timestamp: ts,
        body,
    }
}

/// Read-only diagnostics for an existing `transcript_fts.sqlite` database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FtsStats {
    pub total_docs: u64,
    pub turn_docs: u64,
    pub ledger_docs: u64,
    pub expired_docs: u64,
    pub has_legacy_fts_docs: bool,
}

/// Summary of documents written during a staging rebuild of `transcript_fts.sqlite`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RebuildStats {
    pub ledger_docs: usize,
    pub turn_docs: usize,
    pub total_docs: usize,
}

/// Inspects an existing `transcript_fts.sqlite` read-only with a short busy timeout.
pub(crate) fn inspect_fts_stats(
    db_path: &Path,
    cutoff_utc: Option<&str>,
    busy_timeout: std::time::Duration,
) -> Result<FtsStats, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {}: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(busy_timeout);

    let has_legacy_fts_docs: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fts_docs')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);

    let has_provenance: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='provenance_fts')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has_provenance {
        return Ok(FtsStats {
            has_legacy_fts_docs,
            ..FtsStats::default()
        });
    }

    let total_docs: u64 = conn
        .query_row("SELECT COUNT(*) FROM provenance_fts", [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|n| u64::try_from(n).unwrap_or(0))
        .map_err(|e| format!("count provenance_fts: {e}"))?;

    let turn_docs: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM provenance_fts WHERE doc_id LIKE 'turn:%'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| u64::try_from(n).unwrap_or(0))
        .unwrap_or(0);

    let ledger_docs: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM provenance_fts WHERE doc_id LIKE 'ledger:%'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| u64::try_from(n).unwrap_or(0))
        .unwrap_or(0);

    let expired_docs: u64 = if let Some(cutoff) = cutoff_utc {
        conn.query_row(
            "SELECT COUNT(*) FROM provenance_fts WHERE timestamp < ?1",
            params![cutoff],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| u64::try_from(n).unwrap_or(0))
        .unwrap_or(0)
    } else {
        0
    };

    Ok(FtsStats {
        total_docs,
        turn_docs,
        ledger_docs,
        expired_docs,
        has_legacy_fts_docs,
    })
}

/// Rebuilds a fresh `transcript_fts.sqlite` into `staging_path` from live
/// `ledger.sqlite` events and active `turn_checkpoint::list_turn_checkpoints`
/// entries within `max_age_days` of `now_ms`.
///
/// The caller owns atomic swap and lock-safety against active readers.
pub(crate) fn rebuild_into_staging(
    repo_path: &str,
    staging_path: &Path,
    max_age_days: u32,
    now_ms: u64,
) -> Result<RebuildStats, String> {
    // Ensure we start from a completely fresh file.
    for suffix in ["", "-wal", "-shm"] {
        let mut p = staging_path.as_os_str().to_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }

    let age_ms = u64::from(max_age_days).saturating_mul(86_400_000);
    let cutoff_utc = crate::ledger::ids::iso8601_utc(now_ms.saturating_sub(age_ms));

    let mut store = TranscriptFtsStore::open(staging_path)?;
    let mut stats = RebuildStats::default();

    // 1) Live ledger events (paginated read-only, bounded to 50 pages / 50k events).
    if ledger::is_initialised(repo_path) {
        const PAGE_LIMIT: u32 = 1000;
        const MAX_PAGES: usize = 50;
        let mut cursor: i64 = 0;
        let mut max_id: i64 = 0;
        for _ in 0..MAX_PAGES {
            let query = EventQuery {
                after: cursor,
                limit: PAGE_LIMIT,
                descending: false,
                ..EventQuery::default()
            };
            let Ok(Some(page)) = ledger::query_readonly_page(repo_path, &query, 4 << 20) else {
                break;
            };
            if page.events.is_empty() {
                break;
            }
            let page_len = page.events.len();
            let mut batch = Vec::new();
            for ev in &page.events {
                if ev.id > max_id {
                    max_id = ev.id;
                }
                if ev.ts_utc.as_str() >= cutoff_utc.as_str() {
                    batch.push(ledger_event_to_doc(ev));
                }
            }
            if !batch.is_empty() {
                stats.ledger_docs += store.index_docs(&batch)?;
            }
            if max_id <= cursor || page_len < PAGE_LIMIT as usize {
                break;
            }
            cursor = max_id;
        }
        if max_id > 0 {
            let _ = store.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('last_ledger_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![max_id.to_string()],
            );
        }
    }

    // 2) Active turn checkpoints within the age ceiling.
    if let Ok(list) = turn_checkpoint::list_turn_checkpoints(repo_path, 200) {
        let mut batch = Vec::new();
        for cp in &list.entries {
            let doc = turn_checkpoint_to_doc(cp);
            if doc.timestamp.as_str() >= cutoff_utc.as_str() {
                batch.push(doc);
            }
        }
        if !batch.is_empty() {
            stats.turn_docs += store.index_docs(&batch)?;
        }
    }

    stats.total_docs = stats.ledger_docs + stats.turn_docs;
    let _ = store.checkpoint_wal_truncated();
    drop(store);

    // Clean staging WAL/SHM sidecars so the swapped-in file is self-contained.
    for suffix in ["-wal", "-shm"] {
        let mut p = staging_path.as_os_str().to_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }

    Ok(stats)
}

fn default_transcript_reader(session_id: &str) -> TranscriptRead {
    #[cfg(unix)]
    {
        if let Some(dir) = crate::terminal::host::default_transcripts_dir() {
            return crate::terminal::transcripts::read_saved_from_dir(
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

/// Helper opening an existing or fresh FTS5 store for `repo_path`, running a
/// bounded, fresh coalesced catch-up pass when the repository is trusted,
/// syncing recent ledger, saved terminal transcript, and turn-checkpoint
/// entries, and executing `query`.
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    if crate::repository_trust::require(Path::new(repo_path)).is_ok() {
        let _ = crate::ingest::catch_up_coalesced_fresh(repo_path);
    }
    let db = fts_db_path(repo_path);
    let mut store = TranscriptFtsStore::open(&db)?;
    let _ = store.sync_repo_sources(repo_path);
    store.search(query, limit)
}

/// Queries the cross-session SQLite FTS5 provenance index for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_transcript_fts_search(
    terminal_state: tauri::State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<TranscriptFtsSearchResponse, IpcError> {
    let sessions = terminal_state.inner().clone();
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
    fn fts5_scrubs_multiline_pem_via_dc_redact() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let pem_head = concat!("-----BEGIN RSA PRIVATE", " KEY-----");
        let pem_end = concat!("-----END RSA PRIVATE", " KEY-----");
        let body_line_1 = "MIIEowIBAAKCAQEAuniquePemBodyLineOne1234567890";
        let body_line_2 = "SecondBase64KeyBodyLineABCDEF9876543210==";
        let body = format!(
            "Investigated tls_cert_rotation.rs with pasted key:\n{pem_head}\n{body_line_1}\n{body_line_2}\n{pem_end}\npost-key note"
        );
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "tx-pem".into(),
                source_kind: "transcript".into(),
                session_id: "sess-pem".into(),
                file_path: Some("src/tls_cert_rotation.rs".into()),
                timestamp: "2026-11-28T00:16:00.000Z".into(),
                body,
            }])
            .unwrap();

        let hits = store.search("tls_cert_rotation.rs", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            !hits[0].snippet.contains(body_line_1),
            "PEM body line 1 leaked into FTS5 snippet: {}",
            hits[0].snippet
        );
        assert!(
            !hits[0].snippet.contains(body_line_2),
            "PEM body line 2 leaked into FTS5 snippet: {}",
            hits[0].snippet
        );
        assert!(
            store.search(body_line_1, 5).unwrap().is_empty(),
            "PEM body line 1 must not be searchable in FTS5"
        );
        assert!(
            store.search(body_line_2, 5).unwrap().is_empty(),
            "PEM body line 2 must not be searchable in FTS5"
        );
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
    fn fts5_delete_by_rowid_uses_indexed_lookup_plan() {
        let store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let mut stmt = store
            .conn
            .prepare("EXPLAIN QUERY PLAN DELETE FROM provenance_fts WHERE rowid = ?1")
            .expect("prepare EXPLAIN QUERY PLAN");
        let details: Vec<String> = stmt
            .query_map(params![1i64], |row| row.get::<_, String>(3))
            .expect("query plan")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect plan rows");
        assert!(
            details.iter().any(|d| d.contains("INDEX 0:=")),
            "expected indexed rowid delete plan containing 'INDEX 0:=', got: {details:?}"
        );
    }

    #[test]
    fn fts5_migrates_legacy_misaligned_rowids_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Simulate a legacy database where provenance_fts.rowid != fts_docs.rowid
        // and the rowid-map marker is absent.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(FTS_SCHEMA).unwrap();
            conn.execute_batch(
                "CREATE TABLE fts_docs (
                    doc_id      TEXT PRIMARY KEY,
                    source_kind TEXT NOT NULL,
                    session_id  TEXT NOT NULL,
                    file_path   TEXT,
                    timestamp   TEXT NOT NULL,
                    body        TEXT NOT NULL
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO fts_docs (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES (1, 'doc-a', 'transcript', 'sess-1', 'src/a.rs', '2026-11-28T00:00:00Z', 'legacy_alpha_term')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO fts_docs (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES (2, 'doc-b', 'ledger', 'sess-2', NULL, '2026-11-28T00:01:00Z', 'legacy_beta_term')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO provenance_fts (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES (100, 'doc-a', 'transcript', 'sess-1', 'src/a.rs', '2026-11-28T00:00:00Z', 'legacy_alpha_term')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO provenance_fts (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES (200, 'doc-b', 'ledger', 'sess-2', '', '2026-11-28T00:01:00Z', 'legacy_beta_term')",
                [],
            )
            .unwrap();
        }

        let mut store = TranscriptFtsStore::open(&db_path).expect("open migrates legacy DB");
        let marker: String = store
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![FTS_ROWID_ALIGNED_KEY],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, "1");

        let mismatched: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM fts_doc_rowids m
                 LEFT JOIN provenance_fts f ON f.rowid = m.fts_rowid AND f.doc_id = m.doc_id
                 WHERE f.rowid IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mismatched, 0);
        let mapped: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_rowids", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mapped, 2);
        let legacy_left: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fts_docs')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !legacy_left,
            "legacy fts_docs copy is dropped after migration"
        );

        // Updating doc-a must replace the aligned row cleanly without leaving stale hits.
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "doc-a".into(),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: Some("src/a.rs".into()),
                timestamp: "2026-11-28T00:05:00Z".into(),
                body: "updated_gamma_term".into(),
            }])
            .unwrap();
        assert!(store.search("legacy_alpha_term", 10).unwrap().is_empty());
        assert_eq!(store.search("updated_gamma_term", 10).unwrap().len(), 1);
        assert_eq!(store.search("legacy_beta_term", 10).unwrap().len(), 1);
    }

    #[test]
    fn fts5_handles_duplicate_doc_id_updates_within_single_batch() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let docs = vec![
            ProvenanceDoc {
                doc_id: "dup-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-dup".into(),
                file_path: Some("src/dup.rs".into()),
                timestamp: "2026-11-28T00:10:00Z".into(),
                body: "first_obsolete_token".into(),
            },
            ProvenanceDoc {
                doc_id: "dup-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-dup".into(),
                file_path: Some("src/dup.rs".into()),
                timestamp: "2026-11-28T00:11:00Z".into(),
                body: "second_fresh_token".into(),
            },
        ];
        assert_eq!(store.index_docs(&docs).unwrap(), 2);

        let fts_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM provenance_fts", [], |r| r.get(0))
            .unwrap();
        let docs_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_rowids", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 1);
        assert_eq!(docs_count, 1);
        assert!(store.search("first_obsolete_token", 10).unwrap().is_empty());
        assert_eq!(store.search("second_fresh_token", 10).unwrap().len(), 1);
    }

    #[test]
    fn sync_repo_sources_watermarks_turn_checkpoints_and_handles_same_second_stamps() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            crate::test_support::git_in(&repo, &["config", k, v]);
        }
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "tracked.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "init"]);
        crate::test_support::trust_repo(&repo);

        let index_dir = tempfile::tempdir().unwrap();
        let mut cfg = turn_checkpoint::CaptureConfig {
            now_ms: 50_000_100,
            index_dir: Some(index_dir.path().to_path_buf()),
            ..turn_checkpoint::CaptureConfig::production()
        };

        std::fs::write(repo.join("tracked.txt"), "step1\n").unwrap();
        let cp1 = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnStart,
                session_id: Some("sess-wm"),
                label: Some("alpha_checkpoint_one"),
            },
            &cfg,
        );
        assert_eq!(cp1.outcome, turn_checkpoint::CaptureOutcome::Captured);

        // Second checkpoint in the exact same second (created_at == 50_000).
        cfg.now_ms = 50_000_250;
        std::fs::write(repo.join("tracked.txt"), "step2\n").unwrap();
        let cp2 = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("beta_checkpoint_two"),
            },
            &cfg,
        );
        assert_eq!(cp2.outcome, turn_checkpoint::CaptureOutcome::Captured);

        let db_path = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db_path).unwrap();

        // First sync indexes both checkpoints.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 2);
        // Steady-state second sync returns 0 indexed docs.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);

        // Third checkpoint still within the same second (50_000_900 ms) must not be skipped.
        cfg.now_ms = 50_000_900;
        std::fs::write(repo.join("tracked.txt"), "step3\n").unwrap();
        let cp3 = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("gamma_checkpoint_three"),
            },
            &cfg,
        );
        assert_eq!(cp3.outcome, turn_checkpoint::CaptureOutcome::Captured);

        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 1);
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);

        assert_eq!(store.search("alpha_checkpoint_one", 10).unwrap().len(), 1);
        assert_eq!(store.search("beta_checkpoint_two", 10).unwrap().len(), 1);
        assert_eq!(store.search("gamma_checkpoint_three", 10).unwrap().len(), 1);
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

    #[test]
    fn fts5_scrubs_multiline_pem_private_key_blocks() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let cases = [
            ("RSA", "rsa_fts_body_line_one", "rsa_fts_body_line_two"),
            ("EC", "ec_fts_body_line_one", "ec_fts_body_line_two"),
            (
                "OPENSSH",
                "openssh_fts_body_line_one",
                "openssh_fts_body_line_two",
            ),
        ];
        for (idx, (label, line1, line2)) in cases.iter().enumerate() {
            let pem = format!(
                "-----BEGIN {label} PRIVATE KEY-----\n{line1}\n{line2}\n-----END {label} PRIVATE KEY-----"
            );
            store
                .index_docs(&[ProvenanceDoc {
                    doc_id: format!("tx-pem-{idx}"),
                    source_kind: "transcript".into(),
                    session_id: "sess-pem".into(),
                    file_path: Some("src/tls.rs".into()),
                    timestamp: "2026-11-28T00:16:00.000Z".into(),
                    body: format!("Rotated key in tls.rs:\n{pem}\ndone"),
                }])
                .unwrap();

            let stored_body: String = store
                .conn
                .query_row(
                    // The body is stored once, in the FTS table itself.
                    "SELECT body FROM provenance_fts WHERE doc_id = ?1",
                    params![format!("tx-pem-{idx}")],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                !stored_body.contains(line1) && !stored_body.contains(line2),
                "{label} PEM body leaked into fts_docs: {stored_body}"
            );
            assert!(
                stored_body.contains("<private key redacted>"),
                "expected redaction marker for {label} PEM: {stored_body}"
            );
            assert!(
                store.search(line1, 5).unwrap().is_empty(),
                "{label} PEM body indexed in provenance_fts"
            );
        }
    }

    #[test]
    fn search_repo_provenance_ingests_all_four_transcript_sources_before_searching() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let codex_root = tempfile::tempdir().unwrap();
        let agy_root = tempfile::tempdir().unwrap();
        let cursor_root = tempfile::tempdir().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(dir.path()).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);

        std::fs::write(
            claude_root.path().join("c1.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "sessionId": "fts-claude-1",
                    "timestamp": "2026-10-05T10:00:01Z",
                    "version": "2.1.0",
                    "cwd": &repo_str,
                    "message": { "content": [
                        { "type": "tool_use", "name": "Write", "input": { "file_path": format!("{repo_str}/src/claude_hit.rs") } }
                    ]}
                })
            ),
        )
        .unwrap();

        std::fs::write(
            codex_root.path().join("rollout-fts.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "timestamp": "2026-10-05T10:00:02Z",
                    "type": "session_meta",
                    "payload": { "id": "fts-codex-1", "cwd": &repo_str, "cli_version": "0.149.1" }
                }),
                serde_json::json!({
                    "timestamp": "2026-10-05T10:00:03Z",
                    "type": "response_item",
                    "payload": {
                        "type": "function_call",
                        "name": "exec_command",
                        "arguments": serde_json::json!({ "cmd": "cargo check --bin codex_hit" }).to_string()
                    }
                })
            ),
        )
        .unwrap();

        std::fs::write(
            agy_root.path().join("agy-fts.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "toolCall",
                    "schemaVersion": "1.0",
                    "conversationId": "fts-agy-1",
                    "cwd": &repo_str,
                    "timestamp": "2026-10-05T10:00:04Z",
                    "toolCall": { "name": "write_file", "args": { "Path": format!("{repo_str}/src/agy_hit.rs") } }
                })
            ),
        )
        .unwrap();

        std::fs::write(
            cursor_root.path().join("cursor-fts.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "tool_call",
                    "schema_version": 1,
                    "conversation_id": "fts-cursor-1",
                    "cwd": &repo_str,
                    "timestamp": "2026-10-05T10:00:05Z",
                    "tool_name": "Write",
                    "tool_input": { "file_path": format!("{repo_str}/src/cursor_hit.ts") }
                })
            ),
        )
        .unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set("GITPULSE_CODEX_TRANSCRIPT_ROOT", codex_root.path())
            .set("WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT", agy_root.path())
            .set("WAYLODE_CURSOR_TRANSCRIPT_ROOT", cursor_root.path());

        let claude_hits = search_repo_provenance(&repo_str, "claude_hit.rs", 10).unwrap();
        assert!(
            claude_hits.iter().any(|h| h.session_id == "fts-claude-1"),
            "expected Claude hit in {claude_hits:?}"
        );

        let codex_hits = search_repo_provenance(&repo_str, "codex_hit", 10).unwrap();
        assert!(
            codex_hits.iter().any(|h| h.session_id == "fts-codex-1"),
            "expected Codex hit in {codex_hits:?}"
        );

        let agy_hits = search_repo_provenance(&repo_str, "agy_hit.rs", 10).unwrap();
        assert!(
            agy_hits.iter().any(|h| h.session_id == "fts-agy-1"),
            "expected Antigravity hit in {agy_hits:?}"
        );

        let cursor_hits = search_repo_provenance(&repo_str, "cursor_hit.ts", 10).unwrap();
        assert!(
            cursor_hits.iter().any(|h| h.session_id == "fts-cursor-1"),
            "expected Cursor hit in {cursor_hits:?}"
        );
    }

    fn write_claude_transcript(
        dir: &std::path::Path,
        repo: &str,
        session: &str,
        ts: &str,
        file: &str,
    ) {
        let slug = dir.join("project-slug");
        std::fs::create_dir_all(&slug).unwrap();
        let line = serde_json::json!({
            "type": "assistant",
            "sessionId": session,
            "timestamp": ts,
            "version": "2.1.241",
            "cwd": repo,
            "gitBranch": "main",
            "message": { "content": [
                { "type": "tool_use", "name": "Edit", "input": { "file_path": file } }
            ]}
        })
        .to_string();
        std::fs::write(slug.join(format!("{session}.jsonl")), line + "\n").unwrap();
    }

    #[test]
    fn search_repo_provenance_runs_catch_up_for_trusted_repo_and_indexes_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "seed.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "seed"]);
        crate::test_support::trust_repo(&repo);

        let corpus = tempfile::tempdir().unwrap();
        let edited_file = repo.join("src/oauth_refresh.rs");
        write_claude_transcript(
            corpus.path(),
            &repo_str,
            "sess-search-catchup",
            "2026-12-01T10:00:00Z",
            edited_file.to_str().unwrap(),
        );

        let hits = crate::ingest::test_transcript_root::with(corpus.path(), || {
            search_repo_provenance(&repo_str, "oauth_refresh.rs", 10)
        })
        .unwrap();
        assert!(
            hits.iter().any(|h| h.session_id == "sess-search-catchup"),
            "expected search-time catch-up to ingest transcript, got {hits:?}"
        );
    }

    #[test]
    fn search_repo_provenance_skips_catch_up_for_untrusted_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "seed.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "seed"]);
        crate::test_support::name_a_program(&repo);
        let _ = crate::repository_trust::revoke(&repo_str);

        let corpus = tempfile::tempdir().unwrap();
        let edited_file = repo.join("src/untrusted_secret.rs");
        write_claude_transcript(
            corpus.path(),
            &repo_str,
            "sess-untrusted",
            "2026-12-01T10:05:00Z",
            edited_file.to_str().unwrap(),
        );

        let hits = crate::ingest::test_transcript_root::with(corpus.path(), || {
            search_repo_provenance(&repo_str, "untrusted_secret.rs", 10)
        })
        .unwrap();
        assert!(
            hits.is_empty(),
            "untrusted repo must not trigger catch-up during search, got {hits:?}"
        );
    }
}
