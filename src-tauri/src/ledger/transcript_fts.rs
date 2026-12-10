//! Workspace-wide cross-session SQLite FTS5 provenance search index and
//! bounded background incremental indexer.
//!
//! Indexes across every registered repository worktree anchor (`repo_anchor`,
//! resolved via `ledger::bindings::repository_address`):
//! 1. Exact `ingest::transcript::ACTIONS` agent transcript ledger records
//!    (never raw model reasoning or prompt prose),
//! 2. Settled saved terminal transcript tails (`terminal::TranscriptTail`),
//! 3. Durable `ledger` events (draining paginated queries past 1000 rows), and
//! 4. Turn-checkpoint summaries with full touched file paths.
//!
//! All documents are scrubbed through `dc_redact` + `ledger::redact` before
//! disk persistence into a workspace-level WAL SQLite FTS5 store with bounded
//! `TRUNCATE` WAL checkpointing (`idle_trim::trim_sqlite_connection`) and
//! retention pruning. Interactive search (`cmd_transcript_fts_search`) runs
//! strictly read-only without waiting on ledger or transcript sync.

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::turn_checkpoint;
use crate::idle_trim::trim_sqlite_connection;
#[cfg(feature = "gui")]
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery};
use crate::terminal::TranscriptTail;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// Schema version for automatic migration of the rebuildable FTS5 cache.
const FTS_SCHEMA_VERSION: &str = "2";
/// Ledger page size per incremental read.
const LEDGER_PAGE_SIZE: u32 = 500;
/// Maximum ledger pages drained in a single throttled worker pass per repo
/// before yielding and re-enqueueing if more rows remain.
const MAX_PAGES_PER_PASS: usize = 20;
/// Maximum body bytes stored per indexed document (prevents huge terminal tails
/// from bloating the workspace FTS store).
const MAX_INDEXED_BODY_BYTES: usize = 64 * 1024;
/// Maximum body bytes returned inline in `TranscriptFtsHit::body_excerpt`.
const MAX_EXCERPT_BYTES: usize = 4000;
/// Default retention age (90 days) for indexed documents.
pub const DEFAULT_RETENTION_SECS: i64 = 90 * 24 * 60 * 60;
/// Default maximum documents kept in the workspace FTS5 store.
pub const DEFAULT_MAX_DOCS: usize = 100_000;
/// Bounded queue capacity for dirty repository anchors.
const MAX_PENDING_REPOS: usize = 128;
/// Bounded queue capacity for settled terminal transcript tails.
const MAX_PENDING_TERMINAL_TAILS: usize = 64;
/// Throttle between ledger pages so background indexing never starves Git or UI.
const PAGE_THROTTLE: Duration = Duration::from_millis(25);
/// Throttle between repository sync passes.
const REPO_THROTTLE: Duration = Duration::from_millis(50);
/// Periodic sweep interval for the background worker.
const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(15);

const FTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fts_docs (
    doc_id        TEXT PRIMARY KEY,
    repo_anchor   TEXT NOT NULL,
    source_kind   TEXT NOT NULL,
    session_id    TEXT NOT NULL,
    file_path     TEXT,
    touched_files TEXT,
    timestamp     TEXT NOT NULL,
    body          TEXT NOT NULL,
    indexed_at    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_fts_docs_repo_anchor ON fts_docs(repo_anchor);
CREATE INDEX IF NOT EXISTS idx_fts_docs_session ON fts_docs(session_id);
CREATE INDEX IF NOT EXISTS idx_fts_docs_kind ON fts_docs(source_kind);
CREATE INDEX IF NOT EXISTS idx_fts_docs_indexed_at ON fts_docs(indexed_at);
CREATE TABLE IF NOT EXISTS fts_sync_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS provenance_fts USING fts5(
    doc_id UNINDEXED,
    repo_anchor UNINDEXED,
    source_kind,
    session_id,
    file_path,
    timestamp UNINDEXED,
    body,
    tokenize='unicode61'
);
"#;

const FTS_DROP_SCHEMA: &str = r#"
DROP TABLE IF EXISTS provenance_fts;
DROP TABLE IF EXISTS fts_docs;
DROP TABLE IF EXISTS fts_sync_state;
"#;

/// A single provenance document ready for workspace-wide FTS5 indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceDoc {
    pub doc_id: String,
    /// Canonical repository anchor resolved via `ledger::bindings::repository_address`.
    pub repo_anchor: String,
    /// `"transcript"`, `"terminal_transcript"`, `"ledger"`, or `"turn_checkpoint"`.
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    /// Full list of touched file paths (populated for turn checkpoints).
    #[serde(default)]
    pub touched_files: Vec<String>,
    pub timestamp: String,
    pub body: String,
}

/// Ranked FTS5 search hit returned to callers and UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptFtsHit {
    pub doc_id: String,
    pub repo_anchor: String,
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub touched_files: Vec<String>,
    pub timestamp: String,
    pub snippet: String,
    pub body_excerpt: String,
    pub score: f64,
}

/// Read-only search response carrying unified BM25 hits and workspace index
/// freshness / sync watermark status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptFtsSearchResponse {
    pub hits: Vec<TranscriptFtsHit>,
    pub indexed_repos: Vec<String>,
    pub total_docs: usize,
    pub last_synced_at: Option<String>,
    pub indexing: bool,
}

/// Canonical path to the workspace-wide FTS5 index database.
///
/// Stored in the per-user rebuildable cache directory (`tool_config::default_cache_dir`)
/// so all anchored repositories share one unified BM25 index.
pub fn workspace_fts_db_path() -> PathBuf {
    crate::tool_config::default_cache_dir()
        .or_else(crate::tool_config::default_config_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("provenance_fts.sqlite")
}

/// Legacy per-repo path helper retained for compatibility.
#[allow(dead_code)]
pub fn fts_db_path(repo_path: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
    canonical.join(".devcouncil").join("transcript_fts.sqlite")
}

/// Resolves the canonical worktree-shared repository anchor via
/// `ledger::bindings::repository_address`, falling back to read-only resolution
/// or path canonicalization when a path is inert or not yet initialized.
pub fn resolve_repo_anchor(repo_path: &str) -> String {
    if let Ok(addr) = crate::ledger::bindings::repository_address(repo_path) {
        return addr.anchor;
    }
    if let Ok(addr) = crate::ledger::bindings::repository_address_readonly(repo_path) {
        return addr.anchor;
    }
    std::fs::canonicalize(repo_path)
        .unwrap_or_else(|_| PathBuf::from(repo_path))
        .to_string_lossy()
        .into_owned()
}

/// Scrubs text through `dc_redact` + `ledger::redact` before disk persistence.
fn scrub_for_index(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn now_iso8601_utc() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    crate::ledger::ids::iso8601_utc(ms)
}

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_string()
}

fn truncate_utf8_tail(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut start = raw.len() - max_bytes;
    while start < raw.len() && !raw.is_char_boundary(start) {
        start += 1;
    }
    raw[start..].to_string()
}

/// Strips ANSI/VT escape sequences (CSI, OSC, 2-byte ESC) from terminal output
/// so FTS5 indexes clean readable text.
fn strip_ansi_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1B {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ ... final byte 0x40..=0x7E
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC: ESC ] ... BEL or ST (ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        // Copy valid UTF-8 char
        if let Some(ch) = input[i..].chars().next() {
            if ch != '\r' {
                out.push(ch);
            }
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

/// Handle wrapping the workspace-wide WAL-mode SQLite FTS5 provenance store.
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
        init_or_migrate_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        init_or_migrate_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact` + `ledger::redact`, and runs
    /// bounded `TRUNCATE` WAL checkpointing afterwards.
    pub fn index_docs(&mut self, docs: &[ProvenanceDoc]) -> Result<usize, String> {
        if docs.is_empty() {
            return Ok(0);
        }
        let indexed_at = now_epoch_secs();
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
                    "INSERT INTO fts_docs
                       (doc_id, repo_anchor, source_kind, session_id, file_path, touched_files, timestamp, body, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(doc_id) DO UPDATE SET
                       repo_anchor   = excluded.repo_anchor,
                       source_kind   = excluded.source_kind,
                       session_id    = excluded.session_id,
                       file_path     = excluded.file_path,
                       touched_files = excluded.touched_files,
                       timestamp     = excluded.timestamp,
                       body          = excluded.body,
                       indexed_at    = excluded.indexed_at",
                )
                .map_err(|e| e.to_string())?;
            let mut ins_fts = tx
                .prepare(
                    "INSERT INTO provenance_fts
                       (doc_id, repo_anchor, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let repo_anchor = scrub_for_index(&doc.repo_anchor);
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let touched_files: Vec<String> = doc
                    .touched_files
                    .iter()
                    .map(|p| scrub_for_index(p))
                    .filter(|p| !p.is_empty())
                    .collect();
                let touched_json = if touched_files.is_empty() {
                    None
                } else {
                    serde_json::to_string(&touched_files).ok()
                };
                // Combine primary file_path and all touched_files into the FTS5
                // `file_path` column so `file:<path>` queries match any file in
                // a multi-file turn checkpoint.
                let fts_file_col = if !touched_files.is_empty() {
                    let mut parts = Vec::with_capacity(touched_files.len() + 1);
                    if let Some(fp) = &file_path {
                        if !touched_files.iter().any(|t| t == fp) {
                            parts.push(fp.as_str());
                        }
                    }
                    for tf in &touched_files {
                        parts.push(tf.as_str());
                    }
                    parts.join(" ")
                } else {
                    file_path.clone().unwrap_or_default()
                };
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = truncate_utf8(&scrub_for_index(&doc.body), MAX_INDEXED_BODY_BYTES);

                del_fts
                    .execute(params![doc.doc_id])
                    .map_err(|e| e.to_string())?;
                ins_doc
                    .execute(params![
                        doc.doc_id,
                        repo_anchor,
                        source_kind,
                        session_id,
                        file_path,
                        touched_json,
                        timestamp,
                        body,
                        indexed_at
                    ])
                    .map_err(|e| e.to_string())?;
                ins_fts
                    .execute(params![
                        doc.doc_id,
                        repo_anchor,
                        source_kind,
                        session_id,
                        fts_file_col,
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

    /// Queries the workspace FTS5 index with optional `repo_anchor` and
    /// `source_kind` filters, returning unified BM25-ranked hits with `[[...]]`
    /// snippet highlights.
    pub fn search_filtered(
        &self,
        raw_query: &str,
        repo_anchor: Option<&str>,
        source_kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TranscriptFtsHit>, String> {
        query_connection_filtered(&self.conn, raw_query, repo_anchor, source_kind, limit)
    }

    /// Convenience wrapper searching across all repos and source kinds.
    pub fn search(&self, raw_query: &str, limit: usize) -> Result<Vec<TranscriptFtsHit>, String> {
        self.search_filtered(raw_query, None, None, limit)
    }

    /// Returns sync watermark status from this store.
    pub fn sync_status(&self, indexing: bool) -> TranscriptFtsSearchResponse {
        read_sync_status(&self.conn, Vec::new(), indexing)
    }

    /// Incrementally syncs ledger events (paginating past 1000 rows) and turn
    /// checkpoints (with full touched file paths) for `repo_path` under its
    /// resolved `repo_anchor`.
    ///
    /// Returns `(indexed_docs_count, has_more_ledger_pages)`.
    pub fn sync_repo_sources_incremental(
        &mut self,
        repo_path: &str,
        max_pages: usize,
        page_throttle: Duration,
    ) -> Result<(usize, bool), String> {
        let anchor = resolve_repo_anchor(repo_path);
        let mut total_indexed = 0usize;
        let mut has_more = false;

        // 1) Drain paginated ledger events for this anchor beyond 1000 rows.
        if ledger::is_initialised(&anchor) {
            let state_key = format!("repo:{anchor}:last_ledger_id");
            let mut last_id: i64 = self
                .conn
                .query_row(
                    "SELECT value FROM fts_sync_state WHERE key = ?1",
                    params![state_key],
                    |row| row.get::<_, String>(0),
                )
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);

            let pages_limit = max_pages.max(1);
            for page_idx in 0..pages_limit {
                if page_idx > 0 && !page_throttle.is_zero() {
                    std::thread::sleep(page_throttle);
                }
                let query = EventQuery {
                    after: last_id,
                    limit: LEDGER_PAGE_SIZE,
                    descending: false,
                    ..EventQuery::default()
                };
                let Ok(Some(page)) = ledger::query_readonly_page(&anchor, &query, 4 << 20) else {
                    break;
                };
                if page.events.is_empty() {
                    break;
                }
                let fetched = page.events.len();
                let mut page_docs = Vec::with_capacity(fetched);
                let mut max_id = last_id;
                for ev in page.events {
                    if ev.id > max_id {
                        max_id = ev.id;
                    }
                    // Exact match on `ingest::transcript::ACTIONS` (never prefix matching
                    // `session.spawn` etc., and never raw reasoning/prompt prose).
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
                        doc_id: format!("ledger:{anchor}:{}", ev.ulid),
                        repo_anchor: anchor.clone(),
                        source_kind: source_kind.to_string(),
                        session_id: ev
                            .session_id
                            .clone()
                            .or_else(|| ev.actor_id.clone())
                            .unwrap_or_else(|| ev.actor_kind.clone()),
                        file_path,
                        touched_files: Vec::new(),
                        timestamp: ev.ts_utc,
                        body: body_parts.join(" "),
                    });
                }

                total_indexed += self.index_docs(&page_docs)?;
                if max_id > last_id {
                    last_id = max_id;
                    let _ = self.set_sync_state(&state_key, &last_id.to_string());
                } else {
                    break;
                }

                if fetched < LEDGER_PAGE_SIZE as usize {
                    break;
                }
                if page_idx + 1 == pages_limit {
                    has_more = true;
                }
            }
        }

        // 2) Turn checkpoints with full touched file paths (not `cp.ref_name`).
        if let Ok(list) = turn_checkpoint::list_turn_checkpoints(repo_path, 200) {
            let mut cp_docs = Vec::with_capacity(list.entries.len());
            for cp in list.entries {
                let ts = crate::ledger::ids::iso8601_utc(
                    u64::try_from(cp.created_at)
                        .unwrap_or(0)
                        .saturating_mul(1000),
                );
                let branch = cp.branch.clone().unwrap_or_default();
                let event = cp.event.clone().unwrap_or_default();
                let touched_summary = if cp.touched_files.is_empty() {
                    String::new()
                } else {
                    format!(" touched=[{}]", cp.touched_files.join(", "))
                };
                let body = format!(
                    "turn checkpoint {} {} branch={} files={} +{} -{} ref={}{}",
                    cp.label,
                    event,
                    branch,
                    cp.files,
                    cp.additions,
                    cp.deletions,
                    cp.ref_name,
                    touched_summary
                );
                let primary_file = cp.touched_files.first().cloned();
                cp_docs.push(ProvenanceDoc {
                    doc_id: format!("turn:{anchor}:{}", cp.id),
                    repo_anchor: anchor.clone(),
                    source_kind: "turn_checkpoint".to_string(),
                    session_id: cp.session_id.unwrap_or_else(|| "turn".to_string()),
                    file_path: primary_file,
                    touched_files: cp.touched_files,
                    timestamp: ts,
                    body,
                });
            }
            total_indexed += self.index_docs(&cp_docs)?;
        }

        let synced_at = now_iso8601_utc();
        let _ = self.set_sync_state(&format!("repo:{anchor}:last_synced_at"), &synced_at);
        let _ = self.set_sync_state("last_synced_at", &synced_at);

        Ok((total_indexed, has_more))
    }

    /// Syncs all pending ledger pages and turn checkpoints for `repo_path`.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<usize, String> {
        let mut total = 0usize;
        // Drain up to 200 pages (100,000 rows) when invoked synchronously in tests.
        for _ in 0..10 {
            let (n, has_more) =
                self.sync_repo_sources_incremental(repo_path, MAX_PAGES_PER_PASS, Duration::ZERO)?;
            total += n;
            if !has_more {
                break;
            }
        }
        Ok(total)
    }

    /// Indexes a settled terminal transcript tail (`tail.settled == true`)
    /// under the repository's resolved `repo_anchor`, skipping unchanged tails
    /// via `total_bytes` watermark.
    pub fn index_terminal_transcript(
        &mut self,
        repo_path: &str,
        session_id: &str,
        tail: &TranscriptTail,
    ) -> Result<usize, String> {
        if !tail.settled || tail.data_b64.is_empty() {
            return Ok(0);
        }
        let anchor = resolve_repo_anchor(repo_path);
        let watermark_key = format!("term:{anchor}:{session_id}:total_bytes");
        let prev_bytes: u64 = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![watermark_key],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let current_bytes = if tail.total_bytes > 0 {
            tail.total_bytes
        } else {
            tail.retained.max(tail.bytes as u64)
        };
        if prev_bytes > 0 && current_bytes <= prev_bytes {
            return Ok(0);
        }

        let decoded = BASE64
            .decode(tail.data_b64.as_bytes())
            .map_err(|e| format!("decode terminal transcript base64: {e}"))?;
        let text = String::from_utf8_lossy(&decoded);
        let clean = strip_ansi_escapes(&text);
        let trimmed = truncate_utf8_tail(clean.trim(), MAX_INDEXED_BODY_BYTES);
        if trimmed.is_empty() {
            return Ok(0);
        }

        let doc = ProvenanceDoc {
            doc_id: format!("term_tx:{anchor}:{session_id}"),
            repo_anchor: anchor.clone(),
            source_kind: "terminal_transcript".to_string(),
            session_id: session_id.to_string(),
            file_path: None,
            touched_files: Vec::new(),
            timestamp: now_iso8601_utc(),
            body: trimmed,
        };
        let indexed = self.index_docs(&[doc])?;
        if current_bytes > 0 {
            let _ = self.set_sync_state(&watermark_key, &current_bytes.to_string());
        }
        let synced_at = now_iso8601_utc();
        let _ = self.set_sync_state(&format!("repo:{anchor}:last_synced_at"), &synced_at);
        let _ = self.set_sync_state("last_synced_at", &synced_at);
        Ok(indexed)
    }

    /// Prunes deleted repositories (whose anchor directory no longer exists on
    /// disk), aged-out documents older than `max_age_secs`, and documents
    /// exceeding `max_docs`.
    pub fn prune_retention(&mut self, max_age_secs: i64, max_docs: usize) -> Result<usize, String> {
        let mut removed = 0usize;

        // 1) Identify anchors whose directory no longer exists on disk.
        let anchors: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT DISTINCT repo_anchor FROM fts_docs")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };

        let missing_anchors: Vec<String> = anchors
            .into_iter()
            .filter(|a| {
                let p = Path::new(a);
                p.is_absolute() && matches!(p.try_exists(), Ok(false))
            })
            .collect();

        let cutoff = now_epoch_secs().saturating_sub(max_age_secs);

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin FTS prune tx: {e}"))?;

        for anchor in &missing_anchors {
            tx.execute(
                "DELETE FROM provenance_fts WHERE doc_id IN (SELECT doc_id FROM fts_docs WHERE repo_anchor = ?1)",
                params![anchor],
            )
            .map_err(|e| e.to_string())?;
            removed += tx
                .execute(
                    "DELETE FROM fts_docs WHERE repo_anchor = ?1",
                    params![anchor],
                )
                .map_err(|e| e.to_string())?;
            let prefix = format!("repo:{anchor}:%");
            let _ = tx.execute(
                "DELETE FROM fts_sync_state WHERE key LIKE ?1",
                params![prefix],
            );
            let term_prefix = format!("term:{anchor}:%");
            let _ = tx.execute(
                "DELETE FROM fts_sync_state WHERE key LIKE ?1",
                params![term_prefix],
            );
        }

        // 2) Aged-out documents.
        if max_age_secs > 0 {
            tx.execute(
                "DELETE FROM provenance_fts WHERE doc_id IN (SELECT doc_id FROM fts_docs WHERE indexed_at > 0 AND indexed_at < ?1)",
                params![cutoff],
            )
            .map_err(|e| e.to_string())?;
            removed += tx
                .execute(
                    "DELETE FROM fts_docs WHERE indexed_at > 0 AND indexed_at < ?1",
                    params![cutoff],
                )
                .map_err(|e| e.to_string())?;
        }

        // 3) Cap total document count by evicting oldest rows.
        if max_docs > 0 {
            let total: i64 = tx
                .query_row("SELECT COUNT(*) FROM fts_docs", [], |r| r.get(0))
                .unwrap_or(0);
            if total > max_docs as i64 {
                let excess = total - max_docs as i64;
                tx.execute(
                    "DELETE FROM provenance_fts WHERE doc_id IN (
                         SELECT doc_id FROM fts_docs ORDER BY indexed_at ASC, timestamp ASC LIMIT ?1
                     )",
                    params![excess],
                )
                .map_err(|e| e.to_string())?;
                removed += tx
                    .execute(
                        "DELETE FROM fts_docs WHERE doc_id IN (
                             SELECT doc_id FROM fts_docs ORDER BY indexed_at ASC, timestamp ASC LIMIT ?1
                         )",
                        params![excess],
                    )
                    .map_err(|e| e.to_string())?;
            }
        }

        tx.commit()
            .map_err(|e| format!("commit FTS prune tx: {e}"))?;
        if removed > 0 {
            let _ = self.checkpoint_wal_truncated();
        }
        Ok(removed)
    }

    fn set_sync_state(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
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

fn init_or_migrate_schema(conn: &Connection) -> Result<(), String> {
    let existing_version: Option<String> = conn
        .query_row(
            "SELECT value FROM fts_sync_state WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .ok();
    if existing_version.as_deref() != Some(FTS_SCHEMA_VERSION) {
        conn.execute_batch(FTS_DROP_SCHEMA)
            .map_err(|e| format!("drop legacy FTS5 schema: {e}"))?;
    }
    conn.execute_batch(FTS_SCHEMA)
        .map_err(|e| format!("init FTS5 schema: {e}"))?;
    conn.execute(
        "INSERT INTO fts_sync_state (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![FTS_SCHEMA_VERSION],
    )
    .map_err(|e| format!("stamp FTS5 schema version: {e}"))?;
    Ok(())
}

fn query_connection_filtered(
    conn: &Connection,
    raw_query: &str,
    repo_anchor: Option<&str>,
    source_kind: Option<&str>,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let Some(match_expr) = build_fts5_match_query(raw_query) else {
        return Ok(Vec::new());
    };
    let capped = limit.clamp(1, MAX_FTS_LIMIT);
    let anchor_filter = repo_anchor.map(str::trim).filter(|s| !s.is_empty());
    let kind_filter = source_kind.map(str::trim).filter(|s| !s.is_empty());

    let mut stmt = conn
        .prepare(
            "SELECT p.doc_id,
                    d.repo_anchor,
                    d.source_kind,
                    d.session_id,
                    d.file_path,
                    d.touched_files,
                    d.timestamp,
                    snippet(provenance_fts, 6, '[[', ']]', '…', 20),
                    d.body,
                    -bm25(provenance_fts, 0.0, 0.0, 1.0, 1.5, 3.0, 0.0, 2.0) AS rank_score
             FROM provenance_fts AS p
             JOIN fts_docs AS d ON d.doc_id = p.doc_id
             WHERE provenance_fts MATCH ?1
               AND (?2 IS NULL OR d.repo_anchor = ?2)
               AND (?3 IS NULL OR d.source_kind = ?3)
             ORDER BY rank_score DESC, d.timestamp DESC
             LIMIT ?4",
        )
        .map_err(|e| format!("prepare FTS5 query: {e}"))?;

    let rows = stmt
        .query_map(
            params![match_expr, anchor_filter, kind_filter, capped as i64],
            |row| {
                let touched_json: Option<String> = row.get(5)?;
                let touched_files: Vec<String> = touched_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                let full_body: String = row.get(8)?;
                Ok(TranscriptFtsHit {
                    doc_id: row.get(0)?,
                    repo_anchor: row.get(1)?,
                    source_kind: row.get(2)?,
                    session_id: row.get(3)?,
                    file_path: row.get(4)?,
                    touched_files,
                    timestamp: row.get(6)?,
                    snippet: row.get(7)?,
                    body_excerpt: truncate_utf8(&full_body, MAX_EXCERPT_BYTES),
                    score: row.get(9)?,
                })
            },
        )
        .map_err(|e| format!("execute FTS5 query: {e}"))?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("read FTS5 row: {e}"))
}

fn read_sync_status(
    conn: &Connection,
    hits: Vec<TranscriptFtsHit>,
    indexing: bool,
) -> TranscriptFtsSearchResponse {
    let total_docs: usize = conn
        .query_row("SELECT COUNT(*) FROM fts_docs", [], |r| r.get::<_, i64>(0))
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let last_synced_at: Option<String> = conn
        .query_row(
            "SELECT value FROM fts_sync_state WHERE key = 'last_synced_at'",
            [],
            |r| r.get(0),
        )
        .ok();
    let indexed_repos: Vec<String> = conn
        .prepare("SELECT DISTINCT repo_anchor FROM fts_docs ORDER BY repo_anchor ASC")
        .ok()
        .and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(0))
                .ok()
                .map(|rows| rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();

    TranscriptFtsSearchResponse {
        hits,
        indexed_repos,
        total_docs,
        last_synced_at,
        indexing,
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
    /// Explicit boolean operator (`OR` or `AND`).
    Or,
    And,
    /// Quoted phrase (`"retry loop"`).
    Phrase(String),
    /// Structured field match (`file:auth.rs`, `session:s1`, `kind:ledger`).
    Field {
        column: &'static str,
        value: String,
    },
    /// Bare unquoted term.
    Bare(String),
}

fn map_field_prefix(prefix: &str) -> Option<&'static str> {
    match prefix.to_ascii_lowercase().as_str() {
        "file" | "path" => Some("file_path"),
        "session" => Some("session_id"),
        "kind" | "source" => Some("source_kind"),
        _ => None,
    }
}

fn tokenize_query(raw: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        // Skip whitespace and non-query punctuation outside quotes.
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }

        // Quoted phrase: "..."
        if chars[i] == '"' {
            i += 1;
            let mut phrase = String::new();
            while i < chars.len() && chars[i] != '"' {
                phrase.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                tokens.push(QueryToken::Phrase(trimmed.to_string()));
            }
            continue;
        }

        // Read contiguous token chunk until whitespace or quote.
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '"' {
            i += 1;
        }
        let chunk: String = chars[start..i].iter().collect();

        // Check for structured field prefix like `file:auth.rs` or `file:"src/auth.rs"`.
        if let Some((prefix, rest)) = chunk.split_once(':') {
            if let Some(column) = map_field_prefix(prefix) {
                let value = if rest.is_empty() && i < chars.len() && chars[i] == '"' {
                    // Consume quoted value immediately after `prefix:`.
                    i += 1;
                    let mut val = String::new();
                    while i < chars.len() && chars[i] != '"' {
                        val.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '"' {
                        i += 1;
                    }
                    val.trim().to_string()
                } else {
                    rest.trim_matches(|c: char| {
                        !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-' | '/')
                    })
                    .to_string()
                };
                if !value.is_empty() {
                    tokens.push(QueryToken::Field { column, value });
                }
                continue;
            }
        }

        // Explicit uppercase boolean operators `OR` / `AND`.
        if chunk == "OR" {
            tokens.push(QueryToken::Or);
            continue;
        }
        if chunk == "AND" {
            tokens.push(QueryToken::And);
            continue;
        }

        // Extract identifier-like sub-terms from punctuation-wrapped words.
        let mut cur = String::new();
        for ch in chunk.chars() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/') {
                cur.push(ch);
            } else if !cur.is_empty() {
                tokens.push(QueryToken::Bare(std::mem::take(&mut cur)));
            }
        }
        if !cur.is_empty() {
            tokens.push(QueryToken::Bare(cur));
        }
    }

    tokens
}

fn fts5_quote(raw: &str) -> String {
    format!("\"{}\"", raw.replace('"', "\"\""))
}

/// Converts a user query into a syntax-safe SQLite FTS5 `MATCH` expression.
///
/// Supports:
/// - Default `AND` semantics between terms (`auth.rs retry` -> `"auth.rs" AND "retry"`)
/// - Quoted phrase matching (`"retry loop"` -> `"retry loop"`)
/// - Explicit `OR` operator (`migration OR rollback` -> `"migration" OR "rollback"`)
/// - Structured field prefixes: `file:`, `session:`, `kind:`
/// - Stop-word filtering on bare natural-language words (preserving quoted phrases
///   and structured field clauses).
pub fn build_fts5_match_query(raw: &str) -> Option<String> {
    let tokens = tokenize_query(raw);
    if tokens.is_empty() {
        return None;
    }

    let has_non_stop_content = tokens.iter().any(|tok| match tok {
        QueryToken::Phrase(_) | QueryToken::Field { .. } => true,
        QueryToken::Bare(w) => !STOP_WORDS.contains(&w.to_ascii_lowercase().as_str()),
        QueryToken::Or | QueryToken::And => false,
    });

    let mut clauses: Vec<String> = Vec::new();
    let mut pending_op: Option<&'static str> = None;
    let mut clause_count = 0usize;

    for tok in tokens {
        if clause_count >= 16 {
            break;
        }
        match tok {
            QueryToken::Or => {
                if !clauses.is_empty() {
                    pending_op = Some("OR");
                }
            }
            QueryToken::And => {
                if !clauses.is_empty() {
                    pending_op = Some("AND");
                }
            }
            QueryToken::Phrase(p) => {
                if !clauses.is_empty() {
                    clauses.push(pending_op.unwrap_or("AND").to_string());
                }
                pending_op = None;
                clauses.push(fts5_quote(&p));
                clause_count += 1;
            }
            QueryToken::Field { column, value } => {
                if !clauses.is_empty() {
                    clauses.push(pending_op.unwrap_or("AND").to_string());
                }
                pending_op = None;
                clauses.push(format!("{column}:{}", fts5_quote(&value)));
                clause_count += 1;
            }
            QueryToken::Bare(word) => {
                if has_non_stop_content && STOP_WORDS.contains(&word.to_ascii_lowercase().as_str())
                {
                    continue;
                }
                if !clauses.is_empty() {
                    clauses.push(pending_op.unwrap_or("AND").to_string());
                }
                pending_op = None;
                clauses.push(fts5_quote(&word));
                clause_count += 1;
            }
        }
    }

    if clauses.is_empty() {
        None
    } else {
        Some(clauses.join(" "))
    }
}

// ── Bounded background incremental indexer ────────────────────────────────────

struct PendingTerminalTail {
    repo_path: String,
    session_id: String,
    tail: TranscriptTail,
}

struct WorkerQueue {
    /// Registered repo paths keyed by canonical `repo_anchor`.
    registered_repos: HashMap<String, String>,
    /// FIFO queue of dirty `repo_anchor`s awaiting incremental sync.
    dirty_anchors: VecDeque<String>,
    dirty_set: HashSet<String>,
    /// Bounded queue of settled terminal transcript tails awaiting indexing.
    terminal_tails: VecDeque<PendingTerminalTail>,
    shutdown: bool,
}

impl WorkerQueue {
    fn new() -> Self {
        Self {
            registered_repos: HashMap::new(),
            dirty_anchors: VecDeque::new(),
            dirty_set: HashSet::new(),
            terminal_tails: VecDeque::new(),
            shutdown: false,
        }
    }

    fn enqueue_repo(&mut self, anchor: String, repo_path: String) {
        self.registered_repos
            .entry(anchor.clone())
            .or_insert(repo_path);
        if self.dirty_set.contains(&anchor) {
            return;
        }
        if self.dirty_anchors.len() >= MAX_PENDING_REPOS {
            if let Some(evicted) = self.dirty_anchors.pop_front() {
                self.dirty_set.remove(&evicted);
            }
        }
        self.dirty_set.insert(anchor.clone());
        self.dirty_anchors.push_back(anchor);
    }

    fn enqueue_terminal_tail(&mut self, item: PendingTerminalTail) {
        if self.terminal_tails.len() >= MAX_PENDING_TERMINAL_TAILS {
            self.terminal_tails.pop_front();
        }
        self.terminal_tails.push_back(item);
    }
}

/// Workspace-wide bounded background incremental FTS5 indexer.
pub struct WorkspaceFtsIndexer {
    db_path: PathBuf,
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    indexing: Arc<AtomicBool>,
}

static GLOBAL_INDEXER: OnceLock<Arc<WorkspaceFtsIndexer>> = OnceLock::new();

impl WorkspaceFtsIndexer {
    /// Starts a bounded background worker writing to `db_path`.
    pub fn start(db_path: PathBuf) -> Arc<Self> {
        let indexer = Arc::new(Self {
            db_path: db_path.clone(),
            queue: Arc::new((Mutex::new(WorkerQueue::new()), Condvar::new())),
            indexing: Arc::new(AtomicBool::new(false)),
        });

        let queue = Arc::clone(&indexer.queue);
        let indexing = Arc::clone(&indexer.indexing);
        let _ = std::thread::Builder::new()
            .name("waylode-fts5-indexer".into())
            .spawn(move || {
                worker_loop(db_path, queue, indexing);
            });

        indexer
    }

    /// Registers a repository and queues an incremental background sync.
    pub fn register_repo(&self, repo_path: &str) {
        let trimmed = repo_path.trim();
        if trimmed.is_empty() {
            return;
        }
        let anchor = resolve_repo_anchor(trimmed);
        let (lock, cvar) = &*self.queue;
        let mut q = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.enqueue_repo(anchor, trimmed.to_string());
        cvar.notify_one();
    }

    /// Enqueues a settled terminal transcript tail for background indexing.
    pub fn notify_terminal_tail(&self, repo_path: &str, session_id: &str, tail: TranscriptTail) {
        if !tail.settled || tail.data_b64.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.queue;
        let mut q = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.enqueue_terminal_tail(PendingTerminalTail {
            repo_path: repo_path.to_string(),
            session_id: session_id.to_string(),
            tail,
        });
        cvar.notify_one();
    }

    /// Returns true while the background worker is actively indexing.
    pub fn is_indexing(&self) -> bool {
        self.indexing.load(Ordering::Relaxed)
    }

    /// Executes a strictly read-only query against this indexer's workspace DB
    /// without waiting on any pending background sync.
    pub fn search_readonly(
        &self,
        query: &str,
        repo_anchor: Option<&str>,
        source_kind: Option<&str>,
        limit: usize,
    ) -> Result<TranscriptFtsSearchResponse, String> {
        search_workspace_readonly(
            &self.db_path,
            query,
            repo_anchor,
            source_kind,
            limit,
            self.is_indexing(),
        )
    }

    /// Signals the background worker to exit (used in tests/shutdown).
    #[doc(hidden)]
    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.queue;
        let mut q = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.shutdown = true;
        cvar.notify_all();
    }
}

fn worker_loop(
    db_path: PathBuf,
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    indexing: Arc<AtomicBool>,
) {
    let mut cycles_since_prune = 0u32;

    loop {
        let (next_repo, next_tail) = {
            let (lock, cvar) = &*queue;
            let mut q = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if q.dirty_anchors.is_empty() && q.terminal_tails.is_empty() && !q.shutdown {
                let (guard, _) = cvar
                    .wait_timeout(q, WORKER_POLL_INTERVAL)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q = guard;
            }
            if q.shutdown {
                break;
            }
            let tail = q.terminal_tails.pop_front();
            let repo = if let Some(anchor) = q.dirty_anchors.pop_front() {
                q.dirty_set.remove(&anchor);
                q.registered_repos
                    .get(&anchor)
                    .cloned()
                    .map(|p| (anchor, p))
            } else if tail.is_none() && !q.registered_repos.is_empty() {
                // Periodic background sweep of registered repositories.
                let all: Vec<(String, String)> = q
                    .registered_repos
                    .iter()
                    .map(|(a, p)| (a.clone(), p.clone()))
                    .collect();
                for (a, p) in all {
                    q.enqueue_repo(a, p);
                }
                q.dirty_anchors.pop_front().and_then(|anchor| {
                    q.dirty_set.remove(&anchor);
                    q.registered_repos
                        .get(&anchor)
                        .cloned()
                        .map(|p| (anchor, p))
                })
            } else {
                None
            };
            (repo, tail)
        };

        if next_repo.is_none() && next_tail.is_none() {
            continue;
        }

        indexing.store(true, Ordering::Relaxed);
        if let Ok(mut store) = TranscriptFtsStore::open(&db_path) {
            if let Some(item) = next_tail {
                let _ =
                    store.index_terminal_transcript(&item.repo_path, &item.session_id, &item.tail);
            }
            if let Some((anchor, repo_path)) = next_repo {
                if let Ok((_, has_more)) = store.sync_repo_sources_incremental(
                    &repo_path,
                    MAX_PAGES_PER_PASS,
                    PAGE_THROTTLE,
                ) {
                    if has_more {
                        let (lock, _) = &*queue;
                        let mut q = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        q.enqueue_repo(anchor, repo_path);
                    }
                }
            }
            cycles_since_prune = cycles_since_prune.saturating_add(1);
            if cycles_since_prune >= 60 {
                cycles_since_prune = 0;
                let _ = store.prune_retention(DEFAULT_RETENTION_SECS, DEFAULT_MAX_DOCS);
            }
        }
        indexing.store(false, Ordering::Relaxed);
        std::thread::sleep(REPO_THROTTLE);
    }
}

/// Starts (or returns) the global workspace FTS5 background indexer.
pub fn start_workspace_indexer() -> Arc<WorkspaceFtsIndexer> {
    Arc::clone(GLOBAL_INDEXER.get_or_init(|| WorkspaceFtsIndexer::start(workspace_fts_db_path())))
}

/// Non-blockingly registers a repository and triggers incremental background
/// indexing (called on repo open, ledger writes, or turn-checkpoint capture).
pub fn notify_repo_activity(repo_path: &str) {
    if let Some(indexer) = GLOBAL_INDEXER.get() {
        indexer.register_repo(repo_path);
    }
}

/// Non-blockingly submits a settled terminal transcript tail for background
/// indexing.
pub fn notify_terminal_transcript(repo_path: &str, session_id: &str, tail: TranscriptTail) {
    if let Some(indexer) = GLOBAL_INDEXER.get() {
        indexer.notify_terminal_tail(repo_path, session_id, tail);
    }
}

/// Executes a strictly read-only FTS5 search against `db_path`.
///
/// Never creates or writes to the database, and never blocks on ledger or
/// transcript sync.
pub fn search_workspace_readonly(
    db_path: &Path,
    query: &str,
    repo_anchor: Option<&str>,
    source_kind: Option<&str>,
    limit: usize,
    indexing: bool,
) -> Result<TranscriptFtsSearchResponse, String> {
    if !db_path.exists() {
        return Ok(TranscriptFtsSearchResponse {
            hits: Vec::new(),
            indexed_repos: Vec::new(),
            total_docs: 0,
            last_synced_at: None,
            indexing,
        });
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open readonly {}: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(500));

    let hits = if query.trim().is_empty() {
        Vec::new()
    } else {
        query_connection_filtered(&conn, query, repo_anchor, source_kind, limit)?
    };
    Ok(read_sync_status(&conn, hits, indexing))
}

/// Helper opening an existing or fresh FTS5 store for `repo_path`, syncing
/// ledger & turn-checkpoint entries, and executing `query` (primarily for tests
/// and synchronous CLI callers).
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let db = fts_db_path(repo_path);
    let mut store = TranscriptFtsStore::open(&db)?;
    let _ = store.sync_repo_sources(repo_path);
    let anchor = resolve_repo_anchor(repo_path);
    store.search_filtered(query, Some(&anchor), None, limit)
}

/// Read-only workspace-wide FTS5 provenance search command.
///
/// Queries the workspace FTS5 store with optional `repo_anchor` (or `repo_path`
/// resolved to its anchor) and `source_kind` filters, returning unified BM25
/// hits and sync watermark status without waiting on background sync.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_transcript_fts_search(
    repo_path: Option<String>,
    repo_anchor: Option<String>,
    source_kind: Option<String>,
    query: String,
    limit: Option<usize>,
) -> Result<TranscriptFtsSearchResponse, IpcError> {
    off_thread(move || {
        let indexer = start_workspace_indexer();
        // Register the active repository with the background indexer (non-blocking).
        if let Some(rp) = repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            indexer.register_repo(rp);
        }
        let resolved_anchor = repo_anchor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(resolve_repo_anchor);
        let lim = limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT);
        indexer
            .search_readonly(
                &query,
                resolved_anchor.as_deref(),
                source_kind.as_deref(),
                lim,
            )
            .map_err(CommandError::plain)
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
    let anchor = resolve_repo_anchor(repo_path);
    search_workspace_readonly(&db, query, Some(&anchor), None, limit, false).map(|r| r.hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts5_answers_natural_language_file_provenance_query_with_bm25_and_snippets() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let docs = vec![
            ProvenanceDoc {
                doc_id: "tx-1".into(),
                repo_anchor: "/workspace/repo-a".into(),
                source_kind: "transcript".into(),
                session_id: "sess-alpha".into(),
                file_path: Some("src/auth.rs".into()),
                touched_files: vec![],
                timestamp: "2026-11-28T00:10:00.000Z".into(),
                body: "Edited src/auth.rs to rotate JWT signing keys and fix expiry check".into(),
            },
            ProvenanceDoc {
                doc_id: "cp-1".into(),
                repo_anchor: "/workspace/repo-a".into(),
                source_kind: "turn_checkpoint".into(),
                session_id: "sess-alpha".into(),
                file_path: Some("src/auth.rs".into()),
                touched_files: vec!["src/auth.rs".into(), "src/jwt.rs".into()],
                timestamp: "2026-11-28T00:11:00.000Z".into(),
                body: "turn checkpoint after fixing src/auth.rs unit tests".into(),
            },
            ProvenanceDoc {
                doc_id: "ledger-1".into(),
                repo_anchor: "/workspace/repo-b".into(),
                source_kind: "ledger".into(),
                session_id: "sess-beta".into(),
                file_path: Some("src/billing.rs".into()),
                touched_files: vec![],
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
        // Double-bracket delimiters match frontend `parseHighlightedSnippet`.
        assert!(
            hits.iter().any(|h| h.snippet.contains("[[auth")),
            "expected [[...]] highlighted snippet in {hits:?}"
        );
    }

    #[test]
    fn build_fts5_match_query_supports_and_default_phrases_or_and_field_prefixes() {
        assert_eq!(
            build_fts5_match_query("auth.rs retry").as_deref(),
            Some("\"auth.rs\" AND \"retry\"")
        );
        assert_eq!(
            build_fts5_match_query("file:auth.rs \"retry loop\"").as_deref(),
            Some("file_path:\"auth.rs\" AND \"retry loop\"")
        );
        assert_eq!(
            build_fts5_match_query("migration OR rollback").as_deref(),
            Some("\"migration\" OR \"rollback\"")
        );
        assert_eq!(
            build_fts5_match_query("session:sess-42 kind:turn_checkpoint").as_deref(),
            Some("session_id:\"sess-42\" AND source_kind:\"turn_checkpoint\"")
        );
        assert_eq!(build_fts5_match_query("   "), None);
    }

    #[test]
    fn structured_and_default_and_queries_filter_precisely_without_or_noise() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        store
            .index_docs(&[
                ProvenanceDoc {
                    doc_id: "d1".into(),
                    repo_anchor: "/ws/repo-a".into(),
                    source_kind: "transcript".into(),
                    session_id: "sess-1".into(),
                    file_path: Some("src/auth.rs".into()),
                    touched_files: vec![],
                    timestamp: "2026-12-01T10:00:00Z".into(),
                    body: "Added exponential backoff retry loop for token refresh".into(),
                },
                ProvenanceDoc {
                    doc_id: "d2".into(),
                    repo_anchor: "/ws/repo-a".into(),
                    source_kind: "transcript".into(),
                    session_id: "sess-2".into(),
                    file_path: Some("src/auth.rs".into()),
                    touched_files: vec![],
                    timestamp: "2026-12-01T10:05:00Z".into(),
                    body: "Updated password hash salt length".into(),
                },
                ProvenanceDoc {
                    doc_id: "d3".into(),
                    repo_anchor: "/ws/repo-b".into(),
                    source_kind: "ledger".into(),
                    session_id: "sess-3".into(),
                    file_path: Some("src/db.rs".into()),
                    touched_files: vec![],
                    timestamp: "2026-12-01T10:10:00Z".into(),
                    body: "Migration failed inside retry loop".into(),
                },
            ])
            .unwrap();

        // Structured field + phrase with default AND matches only d1.
        let hits = store.search("file:auth.rs \"retry loop\"", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "d1");

        // Workspace-wide search with repo_anchor filter and source_kind filter.
        let cross = store.search("\"retry loop\"", 10).unwrap();
        assert_eq!(cross.len(), 2);
        let only_b = store
            .search_filtered("\"retry loop\"", Some("/ws/repo-b"), None, 10)
            .unwrap();
        assert_eq!(only_b.len(), 1);
        assert_eq!(only_b[0].repo_anchor, "/ws/repo-b");

        let only_ledger = store
            .search_filtered("\"retry loop\"", None, Some("ledger"), 10)
            .unwrap();
        assert_eq!(only_ledger.len(), 1);
        assert_eq!(only_ledger[0].source_kind, "ledger");
    }

    #[test]
    fn fts5_scrubs_secrets_and_checkpoints_wal_with_truncate() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("provenance_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).expect("open WAL FTS5");
        let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "tx-secret".into(),
                repo_anchor: dir.path().to_string_lossy().into_owned(),
                source_kind: "transcript".into(),
                session_id: "sess-sec".into(),
                file_path: Some("src/config.rs".into()),
                touched_files: vec![],
                timestamp: "2026-11-28T00:15:00.000Z".into(),
                body: format!("Attempted login with token={ghp} in config.rs"),
            }])
            .unwrap();

        let hits = store.search("config.rs", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains(&ghp), "secret leaked into FTS5");
        assert!(
            !hits[0].body_excerpt.contains(&ghp),
            "secret leaked into body_excerpt"
        );

        // Bounded TRUNCATE checkpointing must succeed and keep WAL empty (0 frames).
        assert!(store.checkpoint_wal_truncated());
        let (busy, log_frames, checkpointed) = store.wal_page_counts();
        assert_eq!(busy, 0);
        assert_eq!(log_frames, 0);
        assert_eq!(checkpointed, 0);
    }

    #[test]
    fn syncs_ledger_past_1000_rows_and_uses_exact_transcript_actions() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        // Insert 1,050 ledger rows to verify pagination drains beyond 1000 rows.
        for i in 0..1048 {
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Agent),
                actor_id: Some("claude".into()),
                session_id: Some("sess-bulk".into()),
                action: "file.edit".into(),
                object: Some(format!("src/file_{i}.rs")),
                outcome: Some(ledger::Outcome::Ok),
                detail_json: Some(format!("{{\"seq\":{i}}}")),
                ..Default::default()
            });
        }
        // Row 1049: `session.spawn` MUST stay `"ledger"` (not `"transcript"`).
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Human),
            session_id: Some("sess-spawn-test".into()),
            action: "session.spawn".into(),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"marker\":\"spawn_only_marker\"}".into()),
            ..Default::default()
        });
        // Row 1050: `session.edit` (in `ingest::transcript::ACTIONS`) MUST be `"transcript"`.
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-tx-final".into()),
            action: "session.edit".into(),
            object: Some("src/auth.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"pkce_beyond_1000\"}".into()),
            ..Default::default()
        });

        let db_path = dir.path().join("workspace_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).unwrap();
        let indexed = store.sync_repo_sources(&repo_str).unwrap();
        assert!(
            indexed >= 1050,
            "expected >= 1050 indexed rows, got {indexed}"
        );

        let tx_hits = store.search("pkce_beyond_1000", 5).unwrap();
        assert_eq!(tx_hits.len(), 1);
        assert_eq!(tx_hits[0].source_kind, "transcript");
        assert_eq!(tx_hits[0].file_path.as_deref(), Some("src/auth.rs"));

        let spawn_hits = store.search("spawn_only_marker", 5).unwrap();
        assert_eq!(spawn_hits.len(), 1);
        assert_eq!(spawn_hits[0].source_kind, "ledger");
    }

    #[test]
    fn indexes_settled_terminal_transcript_tails_and_strips_ansi() {
        let mut store = TranscriptFtsStore::open_in_memory().unwrap();
        let raw = "\x1b[31mERROR\x1b[0m migration 0042 failed on table users\r\n";
        let unsettled = TranscriptTail {
            data_b64: BASE64.encode(raw),
            bytes: raw.len(),
            retained: raw.len() as u64,
            total_bytes: raw.len() as u64,
            truncated: false,
            rotated: false,
            clipped: false,
            gap_markers: 0,
            unrecorded_bytes: 0,
            redacted: true,
            live: true,
            settled: false,
            recording_error: None,
            run_id: None,
        };
        assert_eq!(
            store
                .index_terminal_transcript("/ws/repo-a", "term-1", &unsettled)
                .unwrap(),
            0
        );

        let settled = TranscriptTail {
            settled: true,
            ..unsettled
        };
        assert_eq!(
            store
                .index_terminal_transcript("/ws/repo-a", "term-1", &settled)
                .unwrap(),
            1
        );
        // Re-indexing the same watermark is a no-op.
        assert_eq!(
            store
                .index_terminal_transcript("/ws/repo-a", "term-1", &settled)
                .unwrap(),
            0
        );

        let hits = store
            .search("kind:terminal_transcript \"migration 0042\"", 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "term-1");
        assert!(!hits[0].body_excerpt.contains("\x1b["));
    }

    #[test]
    fn prunes_deleted_repos_and_enforces_max_docs_retention() {
        let dir = tempfile::tempdir().unwrap();
        let existing_repo = dir.path().join("still-here");
        std::fs::create_dir_all(&existing_repo).unwrap();
        let gone_repo = dir.path().join("deleted-repo");

        let mut store = TranscriptFtsStore::open_in_memory().unwrap();
        store
            .index_docs(&[
                ProvenanceDoc {
                    doc_id: "gone-1".into(),
                    repo_anchor: gone_repo.to_string_lossy().into_owned(),
                    source_kind: "ledger".into(),
                    session_id: "s1".into(),
                    file_path: None,
                    touched_files: vec![],
                    timestamp: "2026-12-01T00:00:00Z".into(),
                    body: "deleted repo event".into(),
                },
                ProvenanceDoc {
                    doc_id: "keep-1".into(),
                    repo_anchor: existing_repo.to_string_lossy().into_owned(),
                    source_kind: "ledger".into(),
                    session_id: "s2".into(),
                    file_path: None,
                    touched_files: vec![],
                    timestamp: "2026-12-01T00:00:01Z".into(),
                    body: "active repo event".into(),
                },
            ])
            .unwrap();

        let pruned = store.prune_retention(DEFAULT_RETENTION_SECS, 100).unwrap();
        assert_eq!(pruned, 1);
        assert!(store.search("deleted", 5).unwrap().is_empty());
        assert_eq!(store.search("active", 5).unwrap().len(), 1);
    }

    #[test]
    fn background_worker_indexes_and_readonly_search_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_canon = repo.canonicalize().unwrap();
        let repo_str = repo_canon.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo_canon, &["init", "-b", "main"]);

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            session_id: Some("sess-bg".into()),
            action: "session.command".into(),
            object: Some("cargo test".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"note\":\"bg_worker_token\"}".into()),
            ..Default::default()
        });

        let db_path = dir.path().join("bg_fts.sqlite");
        let indexer = WorkspaceFtsIndexer::start(db_path);
        // Before DB exists, read-only search returns empty immediately.
        let initial = indexer
            .search_readonly("bg_worker_token", None, None, 10)
            .unwrap();
        assert!(initial.hits.is_empty());

        indexer.register_repo(&repo_str);

        let mut found = None;
        for _ in 0..40 {
            let res = indexer
                .search_readonly("bg_worker_token", None, None, 10)
                .unwrap();
            if !res.hits.is_empty() {
                found = Some(res);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        indexer.shutdown();

        let res = found.expect("background worker should index ledger event");
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].source_kind, "transcript");
        assert_eq!(res.hits[0].session_id, "sess-bg");
        assert!(res.total_docs >= 1);
        assert!(res.last_synced_at.is_some());
    }
}
