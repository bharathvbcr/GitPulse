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

const FTS_BASE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fts_docs (
    rowid       INTEGER PRIMARY KEY,
    doc_id      TEXT NOT NULL UNIQUE,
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
"#;

const FTS_EXTERNAL_VIRTUAL_AND_TRIGGERS: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS provenance_fts USING fts5(
    source_kind,
    session_id,
    file_path,
    body,
    content='fts_docs',
    content_rowid='rowid',
    tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS fts_docs_ai AFTER INSERT ON fts_docs BEGIN
    INSERT INTO provenance_fts(rowid, source_kind, session_id, file_path, body)
    VALUES (new.rowid, new.source_kind, new.session_id, new.file_path, new.body);
END;
CREATE TRIGGER IF NOT EXISTS fts_docs_ad AFTER DELETE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, source_kind, session_id, file_path, body)
    VALUES ('delete', old.rowid, old.source_kind, old.session_id, old.file_path, old.body);
END;
CREATE TRIGGER IF NOT EXISTS fts_docs_au AFTER UPDATE ON fts_docs BEGIN
    INSERT INTO provenance_fts(provenance_fts, rowid, source_kind, session_id, file_path, body)
    VALUES ('delete', old.rowid, old.source_kind, old.session_id, old.file_path, old.body);
    INSERT INTO provenance_fts(rowid, source_kind, session_id, file_path, body)
    VALUES (new.rowid, new.source_kind, new.session_id, new.file_path, new.body);
END;
"#;

const FTS_SCHEMA_VERSION: &str = "2";

/// Initializes the external-content FTS5 schema and transparently migrates any
/// legacy contentful `provenance_fts` table in place without losing `fts_docs`.
fn init_or_migrate_fts_schema(conn: &mut Connection) -> Result<(), String> {
    conn.execute_batch(FTS_BASE_SCHEMA)
        .map_err(|e| format!("init FTS5 base schema: {e}"))?;

    let existing_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
            [],
            |row| row.get(0),
        )
        .ok();

    let needs_migration = existing_sql
        .as_deref()
        .is_some_and(|sql| !sql.contains("content='fts_docs'"));

    if needs_migration {
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin FTS5 migration tx: {e}"))?;
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS fts_docs_ai;
             DROP TRIGGER IF EXISTS fts_docs_ad;
             DROP TRIGGER IF EXISTS fts_docs_au;
             DROP TABLE IF EXISTS provenance_fts;",
        )
        .map_err(|e| format!("drop legacy provenance_fts: {e}"))?;
        tx.execute_batch(FTS_EXTERNAL_VIRTUAL_AND_TRIGGERS)
            .map_err(|e| format!("create external-content provenance_fts: {e}"))?;
        tx.execute(
            "INSERT INTO provenance_fts(provenance_fts) VALUES('rebuild')",
            [],
        )
        .map_err(|e| format!("rebuild external-content provenance_fts: {e}"))?;
        tx.execute(
            "INSERT INTO fts_sync_state (key, value) VALUES ('fts_schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![FTS_SCHEMA_VERSION],
        )
        .map_err(|e| format!("stamp fts_schema_version: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS5 migration tx: {e}"))?;
    } else {
        conn.execute_batch(FTS_EXTERNAL_VIRTUAL_AND_TRIGGERS)
            .map_err(|e| format!("init FTS5 virtual table: {e}"))?;
        let current_ver: Option<String> = conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = 'fts_schema_version'",
                [],
                |row| row.get(0),
            )
            .ok();
        if current_ver.as_deref() != Some(FTS_SCHEMA_VERSION) {
            let _ = conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('fts_schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![FTS_SCHEMA_VERSION],
            );
        }
    }
    Ok(())
}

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
        init_or_migrate_fts_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Borrows the underlying SQLite connection (for broker idle trimming).
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        init_or_migrate_fts_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact`. External-content FTS5 triggers
    /// keep `provenance_fts` in sync via indexed `fts_docs(doc_id)` lookups
    /// without scanning `provenance_fts` or truncating the WAL per search.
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
                       body        = excluded.body
                     WHERE source_kind IS NOT excluded.source_kind
                        OR session_id  IS NOT excluded.session_id
                        OR file_path   IS NOT excluded.file_path
                        OR timestamp   IS NOT excluded.timestamp
                        OR body        IS NOT excluded.body",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                let source_kind = scrub_for_index(&doc.source_kind);
                let session_id = scrub_for_index(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_index);
                let timestamp = scrub_for_index(&doc.timestamp);
                let body = scrub_for_index(&doc.body);

                let changed = ins_doc
                    .execute(params![
                        doc.doc_id,
                        source_kind,
                        session_id,
                        file_path,
                        timestamp,
                        body
                    ])
                    .map_err(|e| e.to_string())?;
                if changed > 0 {
                    count += 1;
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
                "SELECT d.doc_id,
                        d.source_kind,
                        d.session_id,
                        NULLIF(d.file_path, ''),
                        d.timestamp,
                        snippet(provenance_fts, 3, '[', ']', '…', 20),
                        -bm25(provenance_fts, 1.0, 1.5, 3.0, 2.0) AS rank_score
                 FROM provenance_fts
                 JOIN fts_docs d ON d.rowid = provenance_fts.rowid
                 WHERE provenance_fts MATCH ?1
                 ORDER BY rank_score DESC, d.timestamp DESC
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

        // 2) Turn checkpoints (watermarked by worktree ref tips so unchanged
        //    checkpoints are skipped without spawning commit/numstat reads).
        let stored_cp_watermark: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = 'turn_checkpoint_watermark'",
                [],
                |row| row.get(0),
            )
            .ok();
        let current_cp_watermark = turn_checkpoint::turn_checkpoint_watermark(repo_path).ok();
        let should_sync_checkpoints = match (&stored_cp_watermark, &current_cp_watermark) {
            (Some(stored), Some(current)) => stored != current,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        let mut new_cp_watermark: Option<String> = None;
        if should_sync_checkpoints {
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
                new_cp_watermark = current_cp_watermark;
            }
        }

        let indexed = self.index_docs(&docs)?;
        if let Some(wm) = new_cp_watermark {
            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('turn_checkpoint_watermark', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![wm],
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

/// Helper opening an existing or fresh FTS5 store for `repo_path`, syncing
/// recent ledger & turn-checkpoint entries, and executing `query`. Routes
/// through the `wayloded` storage broker when available, falling back cleanly
/// to direct local execution when the daemon is absent.
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let params = serde_json::json!({
        "repo_path": repo_path,
        "query": query,
        "limit": limit,
    });
    match crate::daemon::broker_client::call_broker("provenance.search", params) {
        crate::daemon::broker_client::BrokerOutcome::Ok(val) => {
            if let Ok(hits) = serde_json::from_value::<Vec<TranscriptFtsHit>>(val) {
                return Ok(hits);
            }
        }
        crate::daemon::broker_client::BrokerOutcome::RpcError(err) => return Err(err.message),
        crate::daemon::broker_client::BrokerOutcome::Unavailable => {}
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
            "SELECT d.doc_id, d.source_kind, d.session_id, NULLIF(d.file_path, ''), d.timestamp,
                    snippet(provenance_fts, 3, '[', ']', '…', 20),
                    -bm25(provenance_fts, 1.0, 1.5, 3.0, 2.0) AS rank_score
             FROM provenance_fts
             JOIN fts_docs d ON d.rowid = provenance_fts.rowid
             WHERE provenance_fts MATCH ?1
             ORDER BY rank_score DESC, d.timestamp DESC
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
    fn external_content_fts5_uses_indexed_doc_id_and_passes_integrity_check() {
        let mut store = TranscriptFtsStore::open_in_memory().expect("in-memory FTS5");
        let doc_v1 = ProvenanceDoc {
            doc_id: "doc-indexed-1".into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: Some("src/broker.rs".into()),
            timestamp: "2026-12-10T00:00:00.000Z".into(),
            body: "initial broker implementation".into(),
        };
        assert_eq!(store.index_docs(&[doc_v1.clone()]).unwrap(), 1);
        // Re-indexing unchanged doc is a no-op.
        assert_eq!(store.index_docs(&[doc_v1]).unwrap(), 0);

        // Updating body triggers external-content AU trigger cleanly.
        let doc_v2 = ProvenanceDoc {
            doc_id: "doc-indexed-1".into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: Some("src/broker.rs".into()),
            timestamp: "2026-12-10T00:01:00.000Z".into(),
            body: "updated broker implementation with pooling".into(),
        };
        assert_eq!(store.index_docs(&[doc_v2]).unwrap(), 1);

        // Verify EXPLAIN QUERY PLAN uses indexed lookup on fts_docs (zero SCAN provenance_fts).
        let mut stmt = store
            .connection()
            .prepare("EXPLAIN QUERY PLAN SELECT doc_id FROM fts_docs WHERE doc_id = ?1")
            .unwrap();
        let details: Vec<String> = stmt
            .query_map(["doc-indexed-1"], |row| row.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let joined = details.join(" | ");
        assert!(
            joined.contains("SEARCH fts_docs USING INDEX")
                || joined.contains("SEARCH fts_docs USING COVERING INDEX"),
            "expected indexed lookup on fts_docs, got: {joined}"
        );
        assert!(
            !joined.contains("SCAN provenance_fts"),
            "unexpected full scan of provenance_fts: {joined}"
        );

        // FTS5 integrity-check must succeed on external-content table.
        store
            .connection()
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("FTS5 integrity-check failed");

        // Old token removed, new token searchable.
        assert!(store.search("initial", 5).unwrap().is_empty());
        let hits = store.search("pooling", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "doc-indexed-1");
    }

    #[test]
    fn migrates_legacy_contentful_fts_table_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Seed a legacy contentful provenance_fts schema (without content='fts_docs').
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE fts_docs (
                    doc_id TEXT PRIMARY KEY,
                    source_kind TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    file_path TEXT,
                    timestamp TEXT NOT NULL,
                    body TEXT NOT NULL
                );
                CREATE VIRTUAL TABLE provenance_fts USING fts5(
                    doc_id UNINDEXED,
                    source_kind,
                    session_id,
                    file_path,
                    timestamp UNINDEXED,
                    body,
                    tokenize = 'unicode61 tokenchars ''_./-'''
                );
                INSERT INTO fts_docs(doc_id, source_kind, session_id, file_path, timestamp, body)
                VALUES ('legacy-1', 'transcript', 'sess-legacy', 'src/old.rs', '2026-01-01T00:00:00Z', 'legacy contentful fts5 row');
                INSERT INTO provenance_fts(doc_id, source_kind, session_id, file_path, timestamp, body)
                VALUES ('legacy-1', 'transcript', 'sess-legacy', 'src/old.rs', '2026-01-01T00:00:00Z', 'legacy contentful fts5 row');",
            )
            .unwrap();
        }

        // Opening via TranscriptFtsStore must migrate in-place to external-content FTS5.
        let store = TranscriptFtsStore::open(&db_path).expect("migrate legacy FTS5");
        let ddl: String = store
            .connection()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            ddl.contains("content='fts_docs'"),
            "expected migrated external-content DDL, got: {ddl}"
        );
        store
            .connection()
            .execute(
                "INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check')",
                [],
            )
            .expect("integrity-check after migration");

        let hits = store.search("legacy contentful", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
        assert_eq!(hits[0].file_path.as_deref(), Some("src/old.rs"));
    }

    #[test]
    fn turn_checkpoint_watermark_skips_unchanged_sync() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("app.rs"), "fn main() {}\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        let idx_dir = tempfile::tempdir().unwrap();
        let mut cfg = turn_checkpoint::CaptureConfig::production();
        cfg.index_dir = Some(idx_dir.path().to_path_buf());
        cfg.now_ms = 1_700_000_000_000;
        let cap = turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &turn_checkpoint::CaptureRequest {
                event: turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-wm"),
                label: Some("watermark verification checkpoint"),
            },
            &cfg,
        );
        assert_eq!(cap.outcome, turn_checkpoint::CaptureOutcome::Captured);

        let db_path = repo.join(".devcouncil").join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).unwrap();
        let first = store.sync_repo_sources(&repo_str).unwrap();
        assert!(first >= 1, "expected checkpoint indexed on first sync");

        // Second sync with unchanged checkpoints must skip re-indexing.
        let second = store.sync_repo_sources(&repo_str).unwrap();
        assert_eq!(second, 0, "expected watermark skip on second sync");

        let hits = store.search("watermark verification", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source_kind, "turn_checkpoint");
    }
}
