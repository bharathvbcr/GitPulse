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

const FTS_ROWID_BACKFILL_KEY: &str = "fts_doc_rowids_backfilled_v1";
const LAST_LEDGER_ID_KEY: &str = "last_ledger_id";
const LAST_TURN_CHECKPOINT_FINGERPRINT_KEY: &str = "last_turn_checkpoint_fingerprint";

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
CREATE TABLE IF NOT EXISTS fts_doc_rowids (
    doc_id    TEXT PRIMARY KEY,
    fts_rowid INTEGER NOT NULL
);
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
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        backfill_doc_rowids_if_needed(&mut conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        backfill_doc_rowids_if_needed(&mut conn)?;
        Ok(Self { conn })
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

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact` and replacing existing FTS5 rows
    /// by indexed `rowid` lookup via `fts_doc_rowids`.
    ///
    /// Does not run `PRAGMA wal_checkpoint(TRUNCATE)` or `PRAGMA shrink_memory`
    /// on the write path so repeated searches stay fast; callers may invoke
    /// [`Self::checkpoint_wal_truncated`] explicitly during maintenance or idle
    /// trim.
    pub fn index_docs(&mut self, docs: &[ProvenanceDoc]) -> Result<usize, String> {
        self.index_docs_with_sync_state(docs, &[])
    }

    fn index_docs_with_sync_state(
        &mut self,
        docs: &[ProvenanceDoc],
        sync_updates: &[(&str, &str)],
    ) -> Result<usize, String> {
        if docs.is_empty() && sync_updates.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin FTS tx: {e}"))?;
        let mut count = 0usize;
        {
            let mut get_rowid = tx
                .prepare("SELECT fts_rowid FROM fts_doc_rowids WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE rowid = ?1")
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
            let mut upsert_rowid = tx
                .prepare(
                    "INSERT INTO fts_doc_rowids (doc_id, fts_rowid)
                     VALUES (?1, ?2)
                     ON CONFLICT(doc_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

                let existing_rowid: Option<i64> =
                    match get_rowid.query_row(params![doc.doc_id], |row| row.get(0)) {
                        Ok(rowid) => Some(rowid),
                        Err(rusqlite::Error::QueryReturnedNoRows) => None,
                        Err(e) => return Err(e.to_string()),
                    };
                if let Some(rowid) = existing_rowid {
                    del_fts.execute(params![rowid]).map_err(|e| e.to_string())?;
                }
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
                let new_rowid = tx.last_insert_rowid();
                upsert_rowid
                    .execute(params![doc.doc_id, new_rowid])
                    .map_err(|e| e.to_string())?;
                count += 1;
            }

            if !sync_updates.is_empty() {
                let mut upsert_state = tx
                    .prepare(
                        "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    )
                    .map_err(|e| e.to_string())?;
                for (key, value) in sync_updates {
                    upsert_state
                        .execute(params![key, value])
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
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
        let mut pending_ledger_id: Option<String> = None;
        let mut pending_checkpoint_fingerprint: Option<String> = None;

        // 1) Ledger events since last synced id.
        if ledger::is_initialised(repo_path) {
            let last_id: i64 = self
                .get_sync_state(LAST_LEDGER_ID_KEY)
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
                    pending_ledger_id = Some(max_id.to_string());
                }
            }
        }

        // 2) Turn checkpoints (with branch, label, ref_name, session_id).
        //    Watermarked by ref fingerprint so unchanged checkpoints skip the
        //    per-checkpoint `cat-file` and `diff --numstat` fan-out.
        let last_checkpoint_fp = self.get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY);
        if let Ok(current_fp) = turn_checkpoint::turn_checkpoint_refs_fingerprint(repo_path, 200) {
            if last_checkpoint_fp.as_deref() != Some(current_fp.as_str()) {
                if let Ok(list) = turn_checkpoint::list_turn_checkpoints(repo_path, 200) {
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
                            cp.label,
                            event,
                            branch,
                            cp.files,
                            cp.additions,
                            cp.deletions,
                            cp.ref_name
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
                    pending_checkpoint_fingerprint = Some(current_fp);
                }
            }
        }

        let mut sync_updates: Vec<(&str, &str)> = Vec::new();
        if let Some(ref ledger_id) = pending_ledger_id {
            sync_updates.push((LAST_LEDGER_ID_KEY, ledger_id.as_str()));
        }
        if let Some(ref checkpoint_fp) = pending_checkpoint_fingerprint {
            sync_updates.push((LAST_TURN_CHECKPOINT_FINGERPRINT_KEY, checkpoint_fp.as_str()));
        }

        self.index_docs_with_sync_state(&docs, &sync_updates)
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

fn backfill_doc_rowids_if_needed(conn: &mut Connection) -> Result<(), String> {
    let already_backfilled = conn
        .query_row(
            "SELECT value FROM fts_sync_state WHERE key = ?1",
            params![FTS_ROWID_BACKFILL_KEY],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .as_deref()
        == Some("1");
    if already_backfilled {
        return Ok(());
    }

    let tx = conn
        .transaction()
        .map_err(|e| format!("begin fts_doc_rowids backfill tx: {e}"))?;
    tx.execute(
        "INSERT INTO fts_doc_rowids (doc_id, fts_rowid)
         SELECT doc_id, rowid FROM provenance_fts
         WHERE doc_id IS NOT NULL
         ON CONFLICT(doc_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
        [],
    )
    .map_err(|e| format!("backfill fts_doc_rowids: {e}"))?;
    tx.execute(
        "INSERT INTO fts_sync_state (key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![FTS_ROWID_BACKFILL_KEY],
    )
    .map_err(|e| format!("record fts_doc_rowids backfill state: {e}"))?;
    tx.commit()
        .map_err(|e| format!("commit fts_doc_rowids backfill tx: {e}"))?;
    Ok(())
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

    fn init_git_repo_for_fts() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "tracked.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "init"]);
        crate::test_support::trust_repo(&repo);
        (dir, repo, repo_str)
    }

    fn capture_test_checkpoint(
        repo: &Path,
        repo_str: &str,
        index_dir: &Path,
        now_ms: u64,
        label: &str,
        session_id: &str,
        content: &str,
    ) {
        std::fs::write(repo.join("tracked.txt"), content).unwrap();
        let cfg = turn_checkpoint::CaptureConfig {
            now_ms,
            index_dir: Some(index_dir.to_path_buf()),
            ..turn_checkpoint::CaptureConfig::production()
        };
        let res = turn_checkpoint::capture_turn_checkpoint(
            repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some(session_id),
                label: Some(label),
            },
            &cfg,
        );
        assert_eq!(
            res.outcome,
            turn_checkpoint::CaptureOutcome::Captured,
            "{res:?}"
        );
    }

    #[test]
    fn legacy_database_backfills_fts_doc_rowids_and_replaces_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Simulate a legacy DB created before `fts_doc_rowids` existed.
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
                );",
            )
            .unwrap();
            for (doc_id, body) in [
                ("legacy-1", "legacy alpha authentication token"),
                ("legacy-2", "legacy beta billing pipeline"),
            ] {
                conn.execute(
                    "INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, 'transcript', 'sess-legacy', 'src/legacy.rs', '2026-01-01T00:00:00Z', ?2)",
                    params![doc_id, body],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO provenance_fts (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, 'transcript', 'sess-legacy', 'src/legacy.rs', '2026-01-01T00:00:00Z', ?2)",
                    params![doc_id, body],
                )
                .unwrap();
            }
        }

        let mut store = TranscriptFtsStore::open(&db_path).expect("open & backfill legacy DB");
        assert_eq!(
            store.get_sync_state(FTS_ROWID_BACKFILL_KEY).as_deref(),
            Some("1")
        );
        let mapped_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_rowids", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mapped_count, 2);

        // Replacing a legacy document must delete the old rowid cleanly without duplicates.
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "legacy-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-legacy".into(),
                file_path: Some("src/legacy.rs".into()),
                timestamp: "2026-01-02T00:00:00Z".into(),
                body: "updated gamma oauth verifier".into(),
            }])
            .unwrap();

        let fts_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM provenance_fts", [], |r| r.get(0))
            .unwrap();
        let rowid_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_rowids", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 2);
        assert_eq!(rowid_count, 2);
        assert!(store.search("alpha", 10).unwrap().is_empty());
        let hits = store.search("gamma verifier", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
    }

    #[test]
    fn index_docs_replaces_existing_rows_by_rowid_without_duplicates() {
        let mut store = TranscriptFtsStore::open_in_memory().unwrap();
        let initial: Vec<ProvenanceDoc> = (0..20)
            .map(|i| ProvenanceDoc {
                doc_id: format!("doc-{i}"),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: Some(format!("src/mod_{i}.rs")),
                timestamp: "2026-11-28T00:00:00Z".into(),
                body: format!("initial content keyword_old_{i}"),
            })
            .collect();
        assert_eq!(store.index_docs(&initial).unwrap(), 20);

        // Re-index overlapping docs, including duplicate doc_id inside the same batch.
        let mut updates: Vec<ProvenanceDoc> = (0..10)
            .map(|i| ProvenanceDoc {
                doc_id: format!("doc-{i}"),
                source_kind: "transcript".into(),
                session_id: "sess-1".into(),
                file_path: Some(format!("src/mod_{i}.rs")),
                timestamp: "2026-11-29T00:00:00Z".into(),
                body: format!("updated content keyword_new_{i}"),
            })
            .collect();
        updates.push(ProvenanceDoc {
            doc_id: "doc-0".into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: Some("src/mod_0.rs".into()),
            timestamp: "2026-11-30T00:00:00Z".into(),
            body: "final content keyword_final_0".into(),
        });
        assert_eq!(store.index_docs(&updates).unwrap(), 11);

        let fts_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM provenance_fts", [], |r| r.get(0))
            .unwrap();
        let docs_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_docs", [], |r| r.get(0))
            .unwrap();
        let rowid_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_rowids", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 20);
        assert_eq!(docs_count, 20);
        assert_eq!(rowid_count, 20);

        // Every fts_doc_rowids entry must match the live rowid in provenance_fts.
        let mismatches: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM fts_doc_rowids r
                 LEFT JOIN provenance_fts f ON f.rowid = r.fts_rowid AND f.doc_id = r.doc_id
                 WHERE f.rowid IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mismatches, 0);

        assert!(store.search("keyword_old_0", 10).unwrap().is_empty());
        assert!(store.search("keyword_new_0", 10).unwrap().is_empty());
        let hits = store.search("keyword_final_0", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "doc-0");
    }

    #[test]
    fn sync_repo_sources_watermarks_turn_checkpoints_and_handles_zero_checkpoints() {
        let (_dir, repo, repo_str) = init_git_repo_for_fts();
        let index_dir = tempfile::tempdir().unwrap();
        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();

        // 1) Zero checkpoints: records initial fingerprint cleanly with 0 indexed docs.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 0);
        let fp_zero = store
            .get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .expect("empty fingerprint should be persisted");
        assert_eq!(fp_zero.len(), 64);

        // Second sync with zero checkpoints is a no-op.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 0);
        assert_eq!(
            store.get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY),
            Some(fp_zero.clone())
        );

        // 2) Capture first checkpoint -> sync indexes it and updates fingerprint.
        capture_test_checkpoint(
            &repo,
            &repo_str,
            index_dir.path(),
            10_000_000,
            "checkpoint alpha refactor",
            "sess-cp-1",
            "v1\n",
        );
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 1);
        let fp_one = store
            .get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .unwrap();
        assert_ne!(fp_one, fp_zero);
        let rowid_before: i64 = store
            .conn
            .query_row(
                "SELECT fts_rowid FROM fts_doc_rowids WHERE doc_id LIKE 'turn:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        // 3) Repeated sync with unchanged refs skips reload completely (0 docs indexed, rowid unchanged).
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 0);
        let rowid_after: i64 = store
            .conn
            .query_row(
                "SELECT fts_rowid FROM fts_doc_rowids WHERE doc_id LIKE 'turn:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rowid_before, rowid_after);

        // 4) New checkpoint invalidates watermark and becomes searchable.
        capture_test_checkpoint(
            &repo,
            &repo_str,
            index_dir.path(),
            10_001_000,
            "checkpoint nebula migration",
            "sess-cp-2",
            "v2\n",
        );
        assert!(store.sync_repo_sources(&repo_str).unwrap() >= 1);
        let fp_two = store
            .get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .unwrap();
        assert_ne!(fp_two, fp_one);

        let hits = store.search("nebula migration", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess-cp-2");
    }

    #[test]
    fn failed_index_docs_transaction_does_not_advance_watermarks() {
        let (_dir, repo, repo_str) = init_git_repo_for_fts();
        let index_dir = tempfile::tempdir().unwrap();

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-atomic".into()),
            action: "file.edit".into(),
            object: Some("src/atomic.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"verify rollback\"}".into()),
            ..Default::default()
        });
        capture_test_checkpoint(
            &repo,
            &repo_str,
            index_dir.path(),
            11_000_000,
            "atomic rollback checkpoint",
            "sess-atomic",
            "atomic\n",
        );

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_fts_insert
                 BEFORE INSERT ON fts_docs
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated index failure');
                 END;",
            )
            .unwrap();

        let err = store.sync_repo_sources(&repo_str).unwrap_err();
        assert!(err.contains("simulated index failure"), "{err}");
        assert_eq!(store.get_sync_state(LAST_LEDGER_ID_KEY), None);
        assert_eq!(
            store.get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY),
            None
        );

        // Dropping the failure trigger allows the subsequent sync to succeed and advance both watermarks.
        store
            .conn
            .execute_batch("DROP TRIGGER fail_fts_insert;")
            .unwrap();
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 2);
        assert!(store.get_sync_state(LAST_LEDGER_ID_KEY).is_some());
        assert!(store
            .get_sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .is_some());
        assert_eq!(store.search("atomic.rs", 10).unwrap().len(), 1);
    }

    #[test]
    fn benchmark_50_checkpoints_and_1000_docs_skips_reload_on_repeated_search() {
        let (_dir, repo, repo_str) = init_git_repo_for_fts();
        let index_dir = tempfile::tempdir().unwrap();

        for i in 0..turn_checkpoint::MAX_LIST_LIMIT {
            capture_test_checkpoint(
                &repo,
                &repo_str,
                index_dir.path(),
                20_000_000 + (i as u64) * 1_000,
                &format!("turn checkpoint bench label_{i}"),
                "sess-bench",
                &format!("revision {i}\n"),
            );
        }

        let db = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db).unwrap();
        let bulk_docs: Vec<ProvenanceDoc> = (0..1_000)
            .map(|i| ProvenanceDoc {
                doc_id: format!("bulk:{i}"),
                source_kind: "transcript".into(),
                session_id: format!("sess-{}", i % 10),
                file_path: Some(format!("src/module_{i}.rs")),
                timestamp: "2026-12-01T00:00:00Z".into(),
                body: format!("bench document {i} discussing module_{i} provenance"),
            })
            .collect();
        assert_eq!(store.index_docs(&bulk_docs).unwrap(), 1_000);

        // Cold sync: loads and indexes all 50 checkpoints.
        let t_cold = std::time::Instant::now();
        let cold_indexed = store.sync_repo_sources(&repo_str).unwrap();
        let cold_ms = t_cold.elapsed().as_millis();
        assert_eq!(cold_indexed, 50);

        // Compare full list_turn_checkpoints vs fingerprint-only check.
        let t_list = std::time::Instant::now();
        let listed = turn_checkpoint::list_turn_checkpoints(&repo_str, 200).unwrap();
        let list_ms = t_list.elapsed().as_millis();
        assert_eq!(listed.entries.len(), 50);

        let t_fp = std::time::Instant::now();
        let _fp = turn_checkpoint::turn_checkpoint_refs_fingerprint(&repo_str, 200).unwrap();
        let fp_ms = t_fp.elapsed().as_millis();

        // Warm repeated search via search_repo_provenance: skips checkpoint reload and WAL truncate.
        let t_warm = std::time::Instant::now();
        let hits = search_repo_provenance(&repo_str, "label_42", 10).unwrap();
        let warm_ms = t_warm.elapsed().as_millis();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("label_42"));

        // Verify re-indexing 50 existing docs via O(log N) rowid path is fast and duplicate-free.
        let t_reindex = std::time::Instant::now();
        assert_eq!(store.index_docs(&bulk_docs[..50]).unwrap(), 50);
        let reindex_ms = t_reindex.elapsed().as_millis();
        let total_fts: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM provenance_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_fts, 1_050);

        eprintln!(
            "[transcript_fts bench] cold_sync={cold_ms}ms list_50_checkpoints={list_ms}ms \
             fingerprint_only={fp_ms}ms warm_search_1050_docs={warm_ms}ms \
             rowid_reindex_50_docs={reindex_ms}ms"
        );
    }
}
