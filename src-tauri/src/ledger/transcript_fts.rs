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
/// Current SQLite `PRAGMA user_version` for the external-content FTS5 schema.
///
/// Legacy standalone `transcript_fts.sqlite` databases have `user_version = 0`
/// and are upgraded automatically on first open; warm opens matching this
/// version skip DDL execution altogether.
const FTS_SCHEMA_VERSION: i64 = 2;
/// WAL size threshold (4 MiB) above which `index_docs` runs a bounded
/// `idle_trim::trim_sqlite_connection` pass instead of truncating on every write.
const WAL_TRIM_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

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
INSERT INTO provenance_fts(provenance_fts) VALUES('rebuild');
"#;

const SQL_LOOKUP_DOC_BY_ID: &str =
    "SELECT rowid, source_kind, session_id, file_path, timestamp, body
     FROM fts_docs
     WHERE doc_id = ?1";

const SQL_UPDATE_DOC_BY_ROWID: &str = "UPDATE fts_docs
     SET source_kind = ?2,
         session_id  = ?3,
         file_path   = ?4,
         timestamp   = ?5,
         body        = ?6
     WHERE rowid = ?1";

const SQL_INSERT_DOC: &str =
    "INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

const SQL_DELETE_FTS_BY_ROWID: &str =
    "INSERT INTO provenance_fts(provenance_fts, rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
     VALUES ('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7)";

const SQL_INSERT_FTS_BY_ROWID: &str =
    "INSERT INTO provenance_fts(rowid, doc_id, source_kind, session_id, file_path, timestamp, body)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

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

impl TranscriptFtsStore {
    /// Opens (or creates) an FTS5 provenance database at `db_path` in WAL mode.
    ///
    /// Existing databases whose `PRAGMA user_version` matches
    /// [`FTS_SCHEMA_VERSION`] skip schema DDL on open; legacy standalone
    /// databases (`user_version < FTS_SCHEMA_VERSION`) are upgraded atomically
    /// to the external-content FTS5 schema on first open.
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
        Self::ensure_schema(&mut conn)?;
        Ok(Self {
            conn,
            db_path: Some(db_path.to_path_buf()),
        })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::ensure_schema(&mut conn)?;
        Ok(Self {
            conn,
            db_path: None,
        })
    }

    fn ensure_schema(conn: &mut Connection) -> Result<(), String> {
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| format!("read FTS5 user_version: {e}"))?;
        if version >= FTS_SCHEMA_VERSION {
            return Ok(());
        }
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin FTS5 schema migration: {e}"))?;
        tx.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        tx.pragma_update(None, "user_version", FTS_SCHEMA_VERSION)
            .map_err(|e| format!("set FTS5 user_version: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS5 schema migration: {e}"))?;
        Ok(())
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact` + `ledger::redact`, updating the
    /// external-content FTS5 index by indexed `rowid`, and trimming WAL only
    /// when the `-wal` file crosses [`WAL_TRIM_THRESHOLD_BYTES`].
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
                .prepare(SQL_LOOKUP_DOC_BY_ID)
                .map_err(|e| e.to_string())?;
            let mut update_doc = tx
                .prepare(SQL_UPDATE_DOC_BY_ROWID)
                .map_err(|e| e.to_string())?;
            let mut insert_doc = tx.prepare(SQL_INSERT_DOC).map_err(|e| e.to_string())?;
            let mut delete_fts = tx
                .prepare(SQL_DELETE_FTS_BY_ROWID)
                .map_err(|e| e.to_string())?;
            let mut insert_fts = tx
                .prepare(SQL_INSERT_FTS_BY_ROWID)
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

                let existing: Option<(i64, String, String, Option<String>, String, String)> =
                    match lookup_doc.query_row(params![doc.doc_id], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    }) {
                        Ok(row) => Some(row),
                        Err(rusqlite::Error::QueryReturnedNoRows) => None,
                        Err(e) => return Err(e.to_string()),
                    };

                if let Some((
                    rowid,
                    old_source_kind,
                    old_session_id,
                    old_file_path,
                    old_timestamp,
                    old_body,
                )) = existing
                {
                    if old_source_kind == source_kind
                        && old_session_id == session_id
                        && old_file_path == file_path
                        && old_timestamp == timestamp
                        && old_body == body
                    {
                        count += 1;
                        continue;
                    }
                    delete_fts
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
                    update_doc
                        .execute(params![
                            rowid,
                            source_kind,
                            session_id,
                            file_path,
                            timestamp,
                            body
                        ])
                        .map_err(|e| e.to_string())?;
                    insert_fts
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
                } else {
                    insert_doc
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
                    insert_fts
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
                count += 1;
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
        if self.wal_file_len() >= WAL_TRIM_THRESHOLD_BYTES {
            let _ = self.checkpoint_wal_truncated();
        }
        Ok(count)
    }

    fn wal_file_len(&self) -> u64 {
        let Some(db_path) = self.db_path.as_ref() else {
            return 0;
        };
        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        std::fs::metadata(PathBuf::from(wal_os))
            .map(|m| m.len())
            .unwrap_or(0)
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

    fn read_turn_watermark(&self, line_key: &str) -> Option<(u64, String)> {
        let state_key = format!("last_turn_checkpoint:{line_key}");
        let raw: String = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![state_key],
                |row| row.get(0),
            )
            .ok()?;
        let (stamp_str, oid) = raw.split_once(':')?;
        let stamp_ms = stamp_str.parse::<u64>().ok()?;
        if oid.is_empty() {
            return None;
        }
        Some((stamp_ms, oid.to_string()))
    }

    fn write_sync_state(&self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
    }

    /// Syncs new ledger events and recent turn checkpoints for `repo_path` into
    /// this FTS5 index, skipping already-indexed ledger rows and turn
    /// checkpoints via watermarks stored in `fts_sync_state`.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<usize, String> {
        let mut docs = Vec::new();
        let mut next_ledger_id: Option<i64> = None;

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
                    next_ledger_id = Some(max_id);
                }
            }
        }

        // 2) Turn checkpoints since the stored `(stamp_ms, oid)` watermark for
        //    this worktree's line. When unchanged, zero `cat-file` or
        //    `diff --numstat` processes are spawned.
        let mut next_turn_watermark: Option<turn_checkpoint::TurnCheckpointWatermark> = None;
        if let Ok((list, latest)) =
            turn_checkpoint::list_turn_checkpoints_since(repo_path, 200, |line_key| {
                self.read_turn_watermark(line_key)
            })
        {
            if !list.entries.is_empty() {
                next_turn_watermark = latest;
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
            self.write_sync_state("last_ledger_id", &max_id.to_string());
        }
        if let Some(wm) = next_turn_watermark {
            let state_key = format!("last_turn_checkpoint:{}", wm.key);
            let state_val = format!("{}:{}", wm.stamp_ms, wm.oid);
            self.write_sync_state(&state_key, &state_val);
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
    fn explain_query_plan_uses_indexed_fts_docs_lookup_without_scanning_provenance_fts() {
        let store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");

        let mut lookup_stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {SQL_LOOKUP_DOC_BY_ID}"))
            .expect("prepare lookup EXPLAIN");
        let lookup_plan: Vec<String> = lookup_stmt
            .query_map(params!["doc-1"], |row| row.get::<_, String>(3))
            .expect("run lookup EXPLAIN")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect lookup EXPLAIN");
        assert!(
            lookup_plan
                .iter()
                .any(|step| step.contains("SEARCH fts_docs USING INDEX")),
            "expected indexed fts_docs lookup, got {lookup_plan:?}"
        );
        assert!(
            !lookup_plan
                .iter()
                .any(|step| step.contains("SCAN provenance_fts")),
            "unexpected SCAN provenance_fts in {lookup_plan:?}"
        );

        let mut update_stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {SQL_UPDATE_DOC_BY_ROWID}"))
            .expect("prepare update EXPLAIN");
        let update_plan: Vec<String> = update_stmt
            .query_map(
                params![
                    1i64,
                    "transcript",
                    "sess-1",
                    Option::<String>::None,
                    "2026-11-28T00:00:00.000Z",
                    "body"
                ],
                |row| row.get::<_, String>(3),
            )
            .expect("run update EXPLAIN")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect update EXPLAIN");
        assert!(
            update_plan
                .iter()
                .any(|step| step.contains("SEARCH fts_docs USING INTEGER PRIMARY KEY")),
            "expected rowid lookup for fts_docs update, got {update_plan:?}"
        );
        assert!(
            !update_plan
                .iter()
                .any(|step| step.contains("SCAN provenance_fts")),
            "unexpected SCAN provenance_fts in {update_plan:?}"
        );
    }

    #[test]
    fn upgrades_legacy_standalone_fts5_database_and_skips_ddl_on_warm_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Create a legacy standalone FTS5 database (user_version = 0, no content='fts_docs').
        {
            let legacy = Connection::open(&db_path).unwrap();
            legacy
                .execute_batch(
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
            legacy
                .execute(
                    "INSERT INTO fts_docs (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        "legacy-1",
                        "transcript",
                        "sess-legacy",
                        Some("src/legacy.rs"),
                        "2026-11-20T00:00:00.000Z",
                        "Legacy standalone provenance note about quantum_router"
                    ],
                )
                .unwrap();
            legacy
                .execute(
                    "INSERT INTO provenance_fts (doc_id, source_kind, session_id, file_path, timestamp, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        "legacy-1",
                        "transcript",
                        "sess-legacy",
                        "src/legacy.rs",
                        "2026-11-20T00:00:00.000Z",
                        "Legacy standalone provenance note about quantum_router"
                    ],
                )
                .unwrap();
        }

        // First open upgrades automatically to external-content FTS5.
        let mut store = TranscriptFtsStore::open(&db_path).expect("upgrade legacy FTS5");
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, FTS_SCHEMA_VERSION);

        let table_sql: String = store
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            table_sql.contains("content='fts_docs'") && table_sql.contains("content_rowid='rowid'"),
            "expected external-content FTS5 DDL, got: {table_sql}"
        );

        // Existing legacy row survived upgrade and is searchable.
        let hits = store.search("quantum_router", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/legacy.rs"));

        // Updating an existing doc_id by rowid replaces tokens cleanly (including Some -> None file_path).
        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "legacy-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-legacy".into(),
                file_path: None,
                timestamp: "2026-11-20T00:05:00.000Z".into(),
                body: "Updated note about photon_dispatcher".into(),
            }])
            .unwrap();
        assert!(store.search("quantum_router", 10).unwrap().is_empty());
        let updated_hits = store.search("photon_dispatcher", 10).unwrap();
        assert_eq!(updated_hits.len(), 1);
        assert_eq!(updated_hits[0].file_path, None);

        // FTS5 integrity check must pass after migration and rowid update.
        store
            .conn
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("FTS5 integrity check");

        // Warm reopen skips DDL (user_version already matches) and preserves data.
        drop(store);
        let reopened = TranscriptFtsStore::open(&db_path).expect("warm reopen");
        let reopened_hits = reopened.search("photon_dispatcher", 10).unwrap();
        assert_eq!(reopened_hits.len(), 1);
        assert_eq!(reopened_hits[0].doc_id, "legacy-1");
    }

    #[test]
    fn index_docs_defers_wal_truncation_below_threshold_until_explicit_trim() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).expect("open WAL FTS5");
        assert!(store.checkpoint_wal_truncated());

        store
            .index_docs(&[ProvenanceDoc {
                doc_id: "wal-small-1".into(),
                source_kind: "transcript".into(),
                session_id: "sess-wal".into(),
                file_path: Some("src/wal.rs".into()),
                timestamp: "2026-11-28T00:20:00.000Z".into(),
                body: "Small write that should not synchronously truncate WAL".into(),
            }])
            .unwrap();

        // Below threshold: WAL still retains uncommitted frames instead of blocking on TRUNCATE.
        assert!(
            store.wal_file_len() > 0,
            "expected small index_docs write to skip synchronous WAL truncation"
        );

        // Explicit idle trim still truncates WAL to 0 frames.
        assert!(store.checkpoint_wal_truncated());
        let (busy, log_frames, checkpointed) = store.wal_page_counts();
        assert_eq!((busy, log_frames, checkpointed), (0, 0, 0));
    }

    #[test]
    fn repeat_provenance_sync_skips_unchanged_turn_checkpoints_with_zero_git_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "tracked.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        // Capture 2 turn checkpoints.
        for (i, label) in ["first_checkpoint_alpha", "second_checkpoint_beta"]
            .iter()
            .enumerate()
        {
            std::fs::write(repo.join("tracked.txt"), format!("v{i}\n")).unwrap();
            let cfg = turn_checkpoint::CaptureConfig {
                now_ms: 50_000_000 + (i as u64) * 1000,
                ..turn_checkpoint::CaptureConfig::production()
            };
            let req = turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-cp"),
                label: Some(label),
            };
            let res = turn_checkpoint::capture_turn_checkpoint(&repo_str, &req, &cfg);
            assert_eq!(res.outcome, turn_checkpoint::CaptureOutcome::Captured);
        }

        let db_path = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db_path).expect("open FTS5");

        // First sync indexes both checkpoints in 1 batched cat-file call + 2 numstat calls.
        turn_checkpoint::reset_list_git_counters();
        let first_indexed = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(first_indexed, 2);
        assert_eq!(turn_checkpoint::list_git_counters(), (1, 2));
        assert_eq!(store.search("first_checkpoint_alpha", 5).unwrap().len(), 1);
        assert_eq!(store.search("second_checkpoint_beta", 5).unwrap().len(), 1);

        // Repeat sync with no new checkpoints performs zero cat-file, zero numstat, zero FTS5 writes.
        turn_checkpoint::reset_list_git_counters();
        let repeat_indexed = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(repeat_indexed, 0);
        assert_eq!(turn_checkpoint::list_git_counters(), (0, 0));

        // Adding a 3rd checkpoint indexes only that 1 new checkpoint.
        std::fs::write(repo.join("tracked.txt"), "v2\n").unwrap();
        let cfg = turn_checkpoint::CaptureConfig {
            now_ms: 50_005_000,
            ..turn_checkpoint::CaptureConfig::production()
        };
        let req = turn_checkpoint::CaptureRequest {
            event: turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-cp"),
            label: Some("third_checkpoint_gamma"),
        };
        let res = turn_checkpoint::capture_turn_checkpoint(&repo_str, &req, &cfg);
        assert_eq!(res.outcome, turn_checkpoint::CaptureOutcome::Captured);

        turn_checkpoint::reset_list_git_counters();
        let delta_indexed = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(delta_indexed, 1);
        assert_eq!(turn_checkpoint::list_git_counters(), (1, 1));
        assert_eq!(store.search("third_checkpoint_gamma", 5).unwrap().len(), 1);
    }
}
