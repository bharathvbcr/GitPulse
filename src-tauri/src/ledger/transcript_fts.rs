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
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// On-disk `-wal` threshold (4 MiB) above which [`TranscriptFtsStore::index_docs`]
/// triggers a bounded WAL trim; smaller writes defer checkpointing to idle trim.
const WAL_TRIM_THRESHOLD_BYTES: u64 = 4 << 20;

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
    content='fts_docs',
    content_rowid='rowid',
    tokenize='unicode61'
);
"#;

const EXTERNAL_CONTENT_FTS_DDL: &str = r#"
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
    db_path: Option<PathBuf>,
}

fn fts_cache() -> &'static crate::sqlite_cache::SqliteHandleCache<TranscriptFtsStore> {
    static CACHE: OnceLock<crate::sqlite_cache::SqliteHandleCache<TranscriptFtsStore>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        crate::sqlite_cache::SqliteHandleCache::new(
            "transcript-fts",
            crate::sqlite_cache::DEFAULT_MAX_ENTRIES,
        )
    })
}

/// Best-effort bounded idle trim across already-open cached FTS5 provenance
/// stores (`PRAGMA shrink_memory` + bounded `TRUNCATE` WAL checkpoint with
/// `PASSIVE` fallback).
pub(crate) fn trim_idle() -> usize {
    fts_cache().trim_idle(|store| store.checkpoint_wal_truncated())
}

/// Migrates a legacy standalone `provenance_fts` virtual table (which stored a
/// second copy of `body` and scanned `UNINDEXED doc_id` on every update) to an
/// external-content FTS5 table backed by `fts_docs` (`content='fts_docs',
/// content_rowid='rowid'`), rebuilding the inverted index from `fts_docs`.
fn ensure_external_content_schema(conn: &mut Connection) -> Result<(), String> {
    conn.execute_batch(FTS_SCHEMA)
        .map_err(|e| format!("init FTS5 schema: {e}"))?;

    let existing_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("inspect provenance_fts schema: {e}"))?;

    let needs_migration = existing_sql.as_deref().is_some_and(|sql| {
        let lower = sql.to_ascii_lowercase();
        !lower.contains("content='fts_docs'") && !lower.contains("content=\"fts_docs\"")
    });

    if needs_migration {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin FTS5 external-content migration tx: {e}"))?;
        tx.execute_batch("DROP TABLE provenance_fts;")
            .map_err(|e| format!("drop legacy provenance_fts: {e}"))?;
        tx.execute_batch(EXTERNAL_CONTENT_FTS_DDL)
            .map_err(|e| format!("create external-content provenance_fts: {e}"))?;
        tx.execute(
            "INSERT INTO provenance_fts(provenance_fts) VALUES('rebuild')",
            [],
        )
        .map_err(|e| format!("rebuild external-content provenance_fts: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS5 external-content migration tx: {e}"))?;
    }

    Ok(())
}

fn wal_file_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

impl TranscriptFtsStore {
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
        ensure_external_content_schema(&mut conn)?;
        Ok(Self {
            conn,
            db_path: Some(db_path.to_path_buf()),
        })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        ensure_external_content_schema(&mut conn)?;
        Ok(Self {
            conn,
            db_path: None,
        })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact` + `ledger::redact` and updating
    /// the external-content FTS5 index by `fts_docs.rowid` (zero full-table
    /// scans).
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
            let mut lookup_doc = tx
                .prepare(
                    "SELECT rowid, source_kind, session_id, file_path, timestamp, body
                     FROM fts_docs
                     WHERE doc_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let mut del_fts = tx
                .prepare(
                    "INSERT INTO provenance_fts
                        (provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES ('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|e| e.to_string())?;
            let mut upd_doc = tx
                .prepare(
                    "UPDATE fts_docs
                     SET source_kind = ?1,
                         session_id  = ?2,
                         file_path   = ?3,
                         timestamp   = ?4,
                         body        = ?5
                     WHERE rowid = ?6",
                )
                .map_err(|e| e.to_string())?;
            let mut ins_doc = tx
                .prepare(
                    "INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(|e| e.to_string())?;
            let mut ins_fts = tx
                .prepare(
                    "INSERT INTO provenance_fts (rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

                let existing: Option<(i64, String, String, Option<String>, String, String)> =
                    lookup_doc
                        .query_row(params![doc.doc_id], |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        })
                        .optional()
                        .map_err(|e| e.to_string())?;

                match existing {
                    Some((
                        rowid,
                        old_source_kind,
                        old_session_id,
                        old_file_path,
                        old_timestamp,
                        old_body,
                    )) => {
                        if old_source_kind == source_kind
                            && old_session_id == session_id
                            && old_file_path == file_path
                            && old_timestamp == timestamp
                            && old_body == body
                        {
                            continue;
                        }
                        del_fts
                            .execute(params![
                                rowid,
                                doc.doc_id,
                                old_source_kind,
                                old_session_id,
                                old_file_path,
                                old_timestamp,
                                old_body
                            ])
                            .map_err(|e| e.to_string())?;
                        upd_doc
                            .execute(params![
                                source_kind,
                                session_id,
                                file_path,
                                timestamp,
                                body,
                                rowid
                            ])
                            .map_err(|e| e.to_string())?;
                        ins_fts
                            .execute(params![
                                rowid,
                                doc.doc_id,
                                source_kind,
                                session_id,
                                file_path,
                                timestamp,
                                body
                            ])
                            .map_err(|e| e.to_string())?;
                    }
                    None => {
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
                        let rowid = tx.last_insert_rowid();
                        ins_fts
                            .execute(params![
                                rowid,
                                doc.doc_id,
                                source_kind,
                                session_id,
                                file_path,
                                timestamp,
                                body
                            ])
                            .map_err(|e| e.to_string())?;
                    }
                }
                count += 1;
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
        if let Some(ref db_path) = self.db_path {
            let wal_bytes = std::fs::metadata(wal_file_path(db_path))
                .map(|m| m.len())
                .unwrap_or(0);
            if wal_bytes >= WAL_TRIM_THRESHOLD_BYTES {
                let _ = self.checkpoint_wal_truncated();
            }
        }
        Ok(count)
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
    /// this FTS5 index.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<usize, String> {
        let mut docs = Vec::new();

        // 1) Ledger events since last synced id.
        if ledger::is_initialised(repo_path) {
            let last_id: i64 = self
                .conn
                .query_row(
                    "SELECT value FROM fts_sync_state WHERE key = 'last_ledger_id'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .ok()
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
                    let _ = self.conn.execute(
                        "INSERT INTO fts_sync_state (key, value) VALUES ('last_ledger_id', ?1)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![max_id.to_string()],
                    );
                }
            }
        }

        // 2) Turn checkpoints (watermarked by latest stamp_ms + tip OID so
        // unchanged checkpoints skip cat-file, diff --numstat, and FTS writes).
        let wm_stamp_ms: Option<u64> = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = 'last_turn_checkpoint_stamp_ms'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        let wm_oid: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = 'last_turn_checkpoint_oid'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok();

        let mut new_cp_watermark: Option<(u64, String)> = None;
        if let Ok((list, latest_tip)) = turn_checkpoint::list_turn_checkpoints_since(
            repo_path,
            200,
            wm_stamp_ms,
            wm_oid.as_deref(),
        ) {
            if !list.entries.is_empty() {
                new_cp_watermark = latest_tip;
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
        if let Some((stamp_ms, oid)) = new_cp_watermark {
            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('last_turn_checkpoint_stamp_ms', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![stamp_ms.to_string()],
            );
            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('last_turn_checkpoint_oid', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![oid],
            );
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

/// Helper reusing a cached FTS5 store for `repo_path`, syncing new ledger &
/// turn-checkpoint entries since the last watermark, and executing `query`.
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let db = fts_db_path(repo_path);
    let key = crate::sqlite_cache::CacheKey::new(&db, crate::sqlite_cache::OpenMode::ReadWrite);
    fts_cache().with_handle(
        key,
        |_| Ok(()),
        TranscriptFtsStore::open,
        |store| {
            let _ = store.sync_repo_sources(repo_path);
            store.search(query, limit)
        },
    )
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
    fn explain_query_plan_uses_fts_docs_index_with_zero_provenance_fts_scan() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let doc = ProvenanceDoc {
            doc_id: "doc-plan-1".into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: Some("src/cache.rs".into()),
            timestamp: "2026-12-01T00:00:00.000Z".into(),
            body: "initial cache implementation".into(),
        };
        assert_eq!(store.index_docs(std::slice::from_ref(&doc)).unwrap(), 1);

        // Re-indexing an identical doc skips writes (0 updated).
        assert_eq!(store.index_docs(std::slice::from_ref(&doc)).unwrap(), 0);

        // Updating an existing doc updates by rowid and preserves FTS5 integrity.
        let updated = ProvenanceDoc {
            body: "updated cache implementation with eviction".into(),
            ..doc
        };
        assert_eq!(store.index_docs(&[updated]).unwrap(), 1);

        // Verify EXPLAIN QUERY PLAN for the doc_id lookup uses the fts_docs index
        // and never scans provenance_fts.
        let mut stmt = store
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT rowid, source_kind, session_id, file_path, timestamp, body
                 FROM fts_docs
                 WHERE doc_id = ?1",
            )
            .unwrap();
        let steps: Vec<String> = stmt
            .query_map(["doc-plan-1"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            steps
                .iter()
                .any(|s| s.contains("fts_docs") && s.contains("INDEX")),
            "expected index lookup on fts_docs, got {steps:?}"
        );
        assert!(
            steps.iter().all(|s| !s.contains("SCAN provenance_fts")),
            "unexpected SCAN provenance_fts in {steps:?}"
        );

        // FTS5 integrity-check must pass after inserts and updates.
        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("external-content FTS5 integrity-check must pass");

        let hits = store.search("eviction", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "doc-plan-1");
        // Old term no longer matches after rowid update.
        let old_hits = store.search("initial", 5).unwrap();
        assert!(old_hits.is_empty());
    }

    #[test]
    fn migrates_legacy_standalone_fts_table_to_external_content_without_losing_searchability() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Create a legacy standalone FTS5 database (without content='fts_docs').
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
                 VALUES ('legacy-1', 'transcript', 'sess-old', 'src/legacy.rs', '2026-11-01T00:00:00Z', 'migrated oauth verifier logic');
                 INSERT INTO provenance_fts (doc_id, source_kind, session_id, file_path, timestamp, body)
                 VALUES ('legacy-1', 'transcript', 'sess-old', 'src/legacy.rs', '2026-11-01T00:00:00Z', 'migrated oauth verifier logic');",
            )
            .unwrap();
        }

        // Opening with TranscriptFtsStore::open must migrate in-place to
        // external-content FTS5 and preserve searchability.
        let store = TranscriptFtsStore::open(&db_path).expect("migrate legacy FTS5");
        let ddl: String = store
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            ddl.to_ascii_lowercase().contains("content='fts_docs'"),
            "expected external-content schema after migration, got: {ddl}"
        );
        let has_content_shadow: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts_content'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            has_content_shadow, 0,
            "external-content FTS5 must not duplicate body in provenance_fts_content"
        );
        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("migrated FTS5 integrity-check must pass");

        let hits = store.search("verifier", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/legacy.rs"));
    }

    #[test]
    fn second_provenance_search_skips_unchanged_checkpoints_and_reuses_cached_store() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("notes.txt"), "hello world\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "notes.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        std::fs::write(repo.join("notes.txt"), "hello world updated\n").unwrap();
        let captured = crate::engine::turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &crate::engine::turn_checkpoint::CaptureRequest {
                event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("watermark-label-alpha"),
            },
            &crate::engine::turn_checkpoint::CaptureConfig::production(),
        );
        assert_eq!(
            captured.outcome,
            crate::engine::turn_checkpoint::CaptureOutcome::Captured,
            "expected checkpoint capture: {captured:?}"
        );

        let opens_before = fts_cache().open_count();
        let hits1 = search_repo_provenance(&repo_str, "watermark-label-alpha", 10).unwrap();
        assert_eq!(hits1.len(), 1);
        assert_eq!(hits1[0].source_kind, "turn_checkpoint");
        let opens_after_first = fts_cache().open_count();
        assert_eq!(opens_after_first, opens_before + 1);

        // Second search reuses the cached FTS5 handle and performs zero writes.
        let hits2 = search_repo_provenance(&repo_str, "watermark-label-alpha", 10).unwrap();
        assert_eq!(hits2.len(), 1);
        assert_eq!(
            fts_cache().open_count(),
            opens_after_first,
            "second search must reuse cached TranscriptFtsStore handle"
        );

        // Verify sync_repo_sources directly reports 0 indexed docs when nothing changed.
        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();
        assert_eq!(
            store.sync_repo_sources(&repo_str).unwrap(),
            0,
            "unchanged checkpoints must produce zero FTS5 writes"
        );
    }
}
