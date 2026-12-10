//! Cross-session SQLite FTS5 provenance search index.
//!
//! Indexes:
//! 1. Ingested agent transcripts,
//! 2. Durable `ledger` events (from `.devcouncil/ledger.sqlite`), and
//! 3. Turn-checkpoint summaries and touched file paths
//!
//! into a per-repository WAL SQLite FTS5 store (`.devcouncil/transcript_fts.sqlite`)
//! with BM25 ranking, snippet highlights, `dc_redact` write-path scrubbing,
//! and bounded `TRUNCATE` WAL checkpointing (`idle_trim::trim_sqlite_connection`).

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::validate_repo;
use crate::engine::turn_checkpoint;
use crate::idle_trim::trim_sqlite_connection;
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// Schema version tracked in SQLite `PRAGMA user_version`.
const FTS_SCHEMA_VERSION: i64 = 1;
/// Rows one FTS5 retention prune batch deletes, keeping write locks bounded.
const FTS_PRUNE_BATCH: i64 = 5_000;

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
CREATE INDEX IF NOT EXISTS idx_fts_docs_timestamp ON fts_docs(timestamp);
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
    content='fts_docs',
    content_rowid='rowid',
    tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS fts_docs_ai AFTER INSERT ON fts_docs BEGIN
    INSERT INTO provenance_fts(rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES (new.rowid, new.doc_id, new.source_kind, new.session_id, new.file_path, new.timestamp, new.body);
END;
CREATE TRIGGER IF NOT EXISTS fts_docs_ad AFTER DELETE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES ('delete', old.rowid, old.doc_id, old.source_kind, old.session_id, old.file_path, old.timestamp, old.body);
END;
CREATE TRIGGER IF NOT EXISTS fts_docs_au AFTER UPDATE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES ('delete', old.rowid, old.doc_id, old.source_kind, old.session_id, old.file_path, old.timestamp, old.body);
    INSERT INTO provenance_fts(rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES (new.rowid, new.doc_id, new.source_kind, new.session_id, new.file_path, new.timestamp, new.body);
END;
"#;

const FTS_MIGRATE_V1: &str = r#"
DROP TRIGGER IF EXISTS fts_docs_ai;
DROP TRIGGER IF EXISTS fts_docs_ad;
DROP TRIGGER IF EXISTS fts_docs_au;
DROP TABLE IF EXISTS provenance_fts;
CREATE VIRTUAL TABLE provenance_fts USING fts5(
    doc_id UNINDEXED,
    source_kind,
    session_id,
    file_path,
    timestamp UNINDEXED,
    body,
    content='fts_docs',
    content_rowid='rowid',
    tokenize='unicode61'
);
CREATE TRIGGER fts_docs_ai AFTER INSERT ON fts_docs BEGIN
    INSERT INTO provenance_fts(rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES (new.rowid, new.doc_id, new.source_kind, new.session_id, new.file_path, new.timestamp, new.body);
END;
CREATE TRIGGER fts_docs_ad AFTER DELETE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES ('delete', old.rowid, old.doc_id, old.source_kind, old.session_id, old.file_path, old.timestamp, old.body);
END;
CREATE TRIGGER fts_docs_au AFTER UPDATE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES ('delete', old.rowid, old.doc_id, old.source_kind, old.session_id, old.file_path, old.timestamp, old.body);
    INSERT INTO provenance_fts(rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
    VALUES (new.rowid, new.doc_id, new.source_kind, new.session_id, new.file_path, new.timestamp, new.body);
END;
INSERT INTO provenance_fts(provenance_fts) VALUES('rebuild');
PRAGMA user_version = 1;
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

/// Canonical path to the FTS5 index database for `repo_path`.
pub fn fts_db_path(repo_path: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
    canonical.join(".devcouncil").join("transcript_fts.sqlite")
}

/// Scrubs text through `dc_redact` + `ledger::redact` before disk persistence.
fn scrub_for_index(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

/// Handle wrapping a WAL-mode SQLite FTS5 provenance store.
pub struct TranscriptFtsStore {
    conn: Connection,
}

impl TranscriptFtsStore {
    /// Initializes schema tables and migrates legacy `user_version < 1`
    /// standalone FTS5 tables to external-content FTS5 backed by `fts_docs`.
    fn init_schema(conn: &mut Connection) -> Result<(), String> {
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        let user_version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| format!("read FTS5 user_version: {e}"))?;
        if user_version < FTS_SCHEMA_VERSION {
            let tx = conn
                .transaction()
                .map_err(|e| format!("begin FTS5 v1 migration tx: {e}"))?;
            tx.execute_batch(FTS_MIGRATE_V1)
                .map_err(|e| format!("migrate FTS5 to external content: {e}"))?;
            tx.commit()
                .map_err(|e| format!("commit FTS5 v1 migration tx: {e}"))?;
        }
        Ok(())
    }

    /// Opens (or creates) an FTS5 provenance database at `db_path` in WAL mode.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        Self::init_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact`. External-content triggers on
    /// `fts_docs` keep `provenance_fts` synchronized by integer `rowid`.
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

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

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
                count += 1;
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
        Ok(count)
    }

    /// Deletes one bounded batch of expired `fts_docs` rows older than
    /// `cutoff` while always retaining the newest `keep_newest` rows by
    /// `(timestamp DESC, rowid DESC)`.
    fn prune_expired_batch(
        &mut self,
        cutoff: &str,
        keep_newest: i64,
        batch_size: i64,
    ) -> Result<usize, String> {
        let keep_newest = keep_newest.max(1);
        let batch_size = batch_size.max(1);
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin FTS prune tx: {e}"))?;
        let deleted = tx
            .execute(
                "DELETE FROM fts_docs
                 WHERE rowid IN (
                     SELECT rowid FROM fts_docs
                     WHERE timestamp < ?1
                       AND rowid NOT IN (
                           SELECT rowid FROM fts_docs
                           ORDER BY timestamp DESC, rowid DESC
                           LIMIT ?2
                       )
                     ORDER BY timestamp ASC, rowid ASC
                     LIMIT ?3
                 )",
                params![cutoff, keep_newest, batch_size],
            )
            .map_err(|e| format!("prune expired FTS docs: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS prune tx: {e}"))?;
        Ok(deleted)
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

    fn set_sync_state(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| format!("update fts_sync_state {key}: {e}"))?;
        Ok(())
    }

    /// Runs `PRAGMA shrink_memory` and a bounded `PRAGMA wal_checkpoint(TRUNCATE)`
    /// (falling back to `PASSIVE` if readers block), keeping `-wal` files small.
    pub fn checkpoint_wal_truncated(&self) -> bool {
        trim_sqlite_connection(&self.conn)
    }

    /// Queries the FTS5 index with BM25 ranking and highlighted snippets.
    ///
    /// Returns hits sorted best-score first. Note SQLite FTS5 `bm25()` returns
    /// negative values where *more negative = better match*; we expose positive
    /// `score = -bm25(...)` so higher scores indicate stronger relevance.
    pub fn search(&self, raw_query: &str, limit: usize) -> Result<Vec<TranscriptFtsHit>, String> {
        let Some(match_expr) = build_fts5_match_query(raw_query) else {
            return Ok(Vec::new());
        };
        let capped = limit.clamp(1, MAX_FTS_LIMIT);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT doc_id,
                        source_kind,
                        session_id,
                        NULLIF(file_path, ''),
                        timestamp,
                        snippet(provenance_fts, 5, '[', ']', '…', 20),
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

    /// Syncs new ledger events and recent turn checkpoints for `repo_path` into
    /// this FTS5 index, advancing persisted watermarks only after `index_docs`
    /// commits successfully.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<usize, String> {
        let mut docs = Vec::new();
        let mut next_ledger_id: Option<i64> = None;
        let mut next_turn_checkpoint_id: Option<String> = None;

        // 1) Ledger events since last synced id.
        if ledger::is_initialised(repo_path) {
            let last_id: i64 = self
                .get_sync_state("last_ledger_id")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);

            let query = EventQuery {
                after: last_id,
                limit: 1000,
                descending: false,
                ..EventQuery::default()
            };
            if let Ok(Some(page)) = ledger::query_readonly_page(repo_path, &query, 4 << 20) {
                let mut max_id = last_id;
                for ev in page.events {
                    if ev.id > max_id {
                        max_id = ev.id;
                    }
                    let source_kind = if ev.action.starts_with("session.")
                        || ev.action.starts_with("transcript.")
                        || ev.action.starts_with("agent.")
                    {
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
                    docs.push(ProvenanceDoc {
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
                if max_id > last_id {
                    next_ledger_id = Some(max_id);
                }
            }
        }

        // 2) Turn checkpoints newer than the persisted watermark.
        let last_turn_id = self.get_sync_state("last_turn_checkpoint_id");
        if let Ok(list) =
            turn_checkpoint::list_turn_checkpoints_after(repo_path, 200, last_turn_id.as_deref())
        {
            if let Some(newest) = list.entries.first() {
                next_turn_checkpoint_id = Some(newest.id.clone());
            }
            for cp in list.entries {
                let ts = crate::ledger::ids::iso8601_utc(
                    u64::try_from(cp.created_at)
                        .unwrap_or(0)
                        .saturating_mul(1000),
                );
                let branch = cp.branch.clone().unwrap_or_default();
                let event = cp.event.clone().unwrap_or_default();
                let body = format!(
                    "turn checkpoint {} {} branch={} files={} +{} -{} ref={}",
                    cp.label, event, branch, cp.files, cp.additions, cp.deletions, cp.ref_name
                );
                docs.push(ProvenanceDoc {
                    doc_id: format!("turn:{}", cp.id),
                    source_kind: "turn_checkpoint".to_string(),
                    session_id: cp.session_id.unwrap_or_else(|| "turn".to_string()),
                    file_path: Some(cp.ref_name),
                    timestamp: ts,
                    body,
                });
            }
        }

        let indexed = self.index_docs(&docs)?;

        if let Some(max_id) = next_ledger_id {
            self.set_sync_state("last_ledger_id", &max_id.to_string())?;
        }
        if let Some(newest_turn_id) = next_turn_checkpoint_id {
            self.set_sync_state("last_turn_checkpoint_id", &newest_turn_id)?;
        }

        Ok(indexed)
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

fn looks_like_path(raw: &str) -> bool {
    !raw.contains(' ') && (raw.contains('/') || raw.contains('.'))
}

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "did", "do", "does", "for", "from", "how",
    "in", "is", "it", "of", "on", "or", "that", "the", "this", "to", "was", "what", "when",
    "where", "which", "who", "why", "with", "agent", "session", "touched", "touch",
];

/// Converts a natural-language or symbol query (e.g. `"which agent session touched auth.rs and why?"`)
/// into a syntax-safe FTS5 `MATCH` expression with quoted tokens.
pub fn build_fts5_match_query(raw: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/') {
            cur.push(ch);
        } else if !cur.is_empty() {
            terms.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        terms.push(cur);
    }

    let filtered: Vec<String> = terms
        .iter()
        .filter(|t| !STOP_WORDS.contains(&t.to_ascii_lowercase().as_str()))
        .cloned()
        .collect();

    let chosen = if filtered.is_empty() { terms } else { filtered };
    if chosen.is_empty() {
        return None;
    }

    let quoted: Vec<String> = chosen
        .into_iter()
        .take(16)
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    Some(quoted.join(" OR "))
}

/// Prunes expired `fts_docs` rows from `transcript_fts.sqlite` in bounded
/// batches while keeping at least the newest `keep_newest` rows.
///
/// Returns `Ok(0)` without creating the database when `transcript_fts.sqlite`
/// does not exist or `deadline` has already passed. Runs a bounded `TRUNCATE`
/// WAL checkpoint when rows were deleted so disk space is reclaimed.
pub fn prune_expired_docs(
    repo_path: &str,
    older_than_days: u32,
    keep_newest: i64,
    deadline: Option<std::time::Instant>,
) -> Result<usize, String> {
    let db = fts_db_path(repo_path);
    if !db.exists() {
        return Ok(0);
    }
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return Ok(0);
    }
    let age_ms = u64::from(older_than_days).saturating_mul(86_400_000);
    let cutoff =
        crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis().saturating_sub(age_ms));
    let mut store = TranscriptFtsStore::open(&db)?;
    let mut total_deleted = 0usize;
    for _ in 0..crate::ledger::PRUNE_MAX_BATCHES {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            break;
        }
        let deleted = store.prune_expired_batch(&cutoff, keep_newest, FTS_PRUNE_BATCH)?;
        if deleted == 0 {
            break;
        }
        total_deleted += deleted;
    }
    if total_deleted > 0 {
        let _ = store.checkpoint_wal_truncated();
    }
    Ok(total_deleted)
}

/// Helper opening an existing or fresh FTS5 store for `repo_path`, syncing
/// recent ledger & turn-checkpoint entries, and executing `query`.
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
    repo_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<TranscriptFtsHit>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let repo_str = repo.to_string_lossy().into_owned();
        let lim = limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT);
        search_repo_provenance(&repo_str, &query, lim).map_err(CommandError::plain)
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
    let mut stmt = conn
        .prepare(
            "SELECT doc_id, source_kind, session_id, NULLIF(file_path, ''), timestamp,
                    snippet(provenance_fts, 5, '[', ']', '…', 20),
                    -bm25(provenance_fts, 0.0, 1.0, 1.5, 3.0, 0.0, 2.0) AS rank_score
             FROM provenance_fts
             WHERE provenance_fts MATCH ?1
             ORDER BY rank_score DESC, timestamp DESC
             LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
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
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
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
            hits.iter().any(|h| h.snippet.contains("[auth")),
            "expected highlighted snippet in {hits:?}"
        );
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
    fn syncs_real_ledger_events_into_fts5_index() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-ledger-1".into()),
            action: "file.edit".into(),
            object: Some("src/auth.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"fix oauth pkce verifier\"}".into()),
            ..Default::default()
        });

        let hits = search_repo_provenance(&repo_str, "auth.rs pkce", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess-ledger-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/auth.rs"));
    }

    #[test]
    fn migrates_legacy_user_version_0_store_to_external_content_fts5() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Populate a legacy user_version=0 database with standalone provenance_fts.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE fts_docs (
                     doc_id      TEXT PRIMARY KEY,
                     source_kind TEXT NOT NULL,
                     session_id  TEXT NOT NULL,
                     file_path   TEXT,
                     timestamp   TEXT NOT NULL,
                     body        TEXT NOT NULL
                 );
                 CREATE INDEX idx_fts_docs_session ON fts_docs(session_id);
                 CREATE TABLE fts_sync_state (
                     key   TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 );
                 CREATE VIRTUAL TABLE provenance_fts USING fts5(
                     doc_id UNINDEXED,
                     source_kind,
                     session_id,
                     file_path,
                     timestamp UNINDEXED,
                     body,
                     tokenize='unicode61'
                 );
                 INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES
                     ('legacy-1', 'transcript', 'sess-legacy', 'src/legacy.rs', '2026-01-01T00:00:00.000Z', 'migrated legacy token verification'),
                     ('legacy-2', 'ledger', 'sess-legacy', NULL, '2026-01-02T00:00:00.000Z', 'null filepath legacy entry');
                 INSERT INTO provenance_fts (doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES
                     ('legacy-1', 'transcript', 'sess-legacy', 'src/legacy.rs', '2026-01-01T00:00:00.000Z', 'migrated legacy token verification'),
                     ('legacy-2', 'ledger', 'sess-legacy', '', '2026-01-02T00:00:00.000Z', 'null filepath legacy entry');",
            )
            .unwrap();
            let v: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(v, 0);
        }

        let store = TranscriptFtsStore::open(&db_path).expect("migrate legacy FTS5 store");
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, FTS_SCHEMA_VERSION);

        // Verify FTS5 integrity check passes on the rebuilt external-content table.
        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("FTS5 integrity-check after migration");

        let hits = store.search("legacy.rs verification", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/legacy.rs"));

        let null_hits = store.search("null filepath", 10).unwrap();
        assert_eq!(null_hits.len(), 1);
        assert_eq!(null_hits[0].doc_id, "legacy-2");
        assert_eq!(null_hits[0].file_path, None);
    }

    #[test]
    fn repeated_upserts_update_external_content_index_without_duplicate_hits() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "doc-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: Some("src/old.rs".into()),
                timestamp: "2026-11-28T00:10:00.000Z".into(),
                body: "initial alpha keyword".into(),
            }])
            .unwrap();

        // Upsert the same doc_id with a new body and NULL file_path.
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "doc-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: None,
                timestamp: "2026-11-28T00:11:00.000Z".into(),
                body: "updated beta keyword".into(),
            }])
            .unwrap();

        // Upsert again to confirm repeated updates never duplicate hits.
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "doc-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: Some("src/new.rs".into()),
                timestamp: "2026-11-28T00:12:00.000Z".into(),
                body: "final gamma keyword".into(),
            }])
            .unwrap();

        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("FTS5 integrity-check after repeated upserts");

        assert!(store.search("alpha", 10).unwrap().is_empty());
        assert!(store.search("beta", 10).unwrap().is_empty());
        let hits = store.search("gamma", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "doc-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/new.rs"));
    }

    #[test]
    fn turn_checkpoint_watermark_skips_already_synced_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("app.rs"), "fn main() {}\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "app.rs"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        // Create first turn checkpoint.
        std::fs::write(repo.join("app.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
        let mut cfg = turn_checkpoint::CaptureConfig::production();
        cfg.now_ms = 1_765_000_000_000;
        let cp1 = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("first checkpoint alpha"),
            },
            &cfg,
        );
        assert_eq!(cp1.outcome, turn_checkpoint::CaptureOutcome::Captured);
        let cp1_id = cp1.id.clone().expect("cp1 id");

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();
        let synced1 = store.sync_repo_sources(&repo_str).unwrap();
        assert!(synced1 >= 1);
        assert_eq!(
            store.get_sync_state("last_turn_checkpoint_id").as_deref(),
            Some(cp1_id.as_str())
        );

        // Second sync with no new checkpoints must index 0 docs.
        let synced2 = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(synced2, 0);

        // Direct watermark helper must also return 0 entries at the watermark.
        let skipped =
            turn_checkpoint::list_turn_checkpoints_after(&repo_str, 50, Some(&cp1_id)).unwrap();
        assert!(skipped.entries.is_empty());

        // Capture a newer checkpoint and verify only the new one is synced.
        std::fs::write(repo.join("app.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();
        cfg.now_ms = 1_765_000_060_000;
        let cp2 = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("second checkpoint beta"),
            },
            &cfg,
        );
        assert_eq!(cp2.outcome, turn_checkpoint::CaptureOutcome::Captured);
        let cp2_id = cp2.id.clone().expect("cp2 id");

        let synced3 = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(synced3, 1);
        assert_eq!(
            store.get_sync_state("last_turn_checkpoint_id").as_deref(),
            Some(cp2_id.as_str())
        );
        assert_eq!(store.search("alpha", 10).unwrap().len(), 1);
        assert_eq!(store.search("beta", 10).unwrap().len(), 1);
    }

    #[test]
    fn prune_expired_docs_is_bounded_keeps_newest_and_noops_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        // Missing DB must be a no-op and must not create the file.
        assert_eq!(prune_expired_docs(&repo_str, 30, 5, None).unwrap(), 0);
        assert!(!fts_db_path(&repo_str).exists());

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();
        let mut docs = Vec::new();
        for i in 0..10 {
            docs.push(ProvenanceDoc {
                doc_id: format!("old-{i}"),
                source_kind: "ledger".into(),
                session_id: "sess-old".into(),
                file_path: Some(format!("src/old_{i}.rs")),
                timestamp: format!("2001-01-{:02}T00:00:00.000Z", i + 1),
                body: format!("expired document number {i} oldtoken"),
            });
        }
        for i in 0..3 {
            docs.push(ProvenanceDoc {
                doc_id: format!("fresh-{i}"),
                source_kind: "ledger".into(),
                session_id: "sess-fresh".into(),
                file_path: Some(format!("src/fresh_{i}.rs")),
                timestamp: format!("2099-01-{:02}T00:00:00.000Z", i + 1),
                body: format!("fresh document number {i} freshtoken"),
            });
        }
        store.index_docs(&docs).unwrap();

        // Expired deadline must delete nothing.
        let expired_deadline = std::time::Instant::now() - std::time::Duration::from_secs(1);
        assert_eq!(
            prune_expired_docs(&repo_str, 30, 5, Some(expired_deadline)).unwrap(),
            0
        );

        // Keep newest 5 rows: 3 fresh + 2 newest old rows survive -> 8 old rows deleted.
        let deleted = prune_expired_docs(&repo_str, 30, 5, None).unwrap();
        assert_eq!(deleted, 8);

        let remaining: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_docs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 5);

        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("FTS5 integrity-check after prune");

        let old_hits = store.search("oldtoken", 20).unwrap();
        assert_eq!(old_hits.len(), 2);
        let fresh_hits = store.search("freshtoken", 20).unwrap();
        assert_eq!(fresh_hits.len(), 3);
    }
}
