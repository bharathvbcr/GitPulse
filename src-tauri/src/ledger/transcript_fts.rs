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
use crate::idle_trim::{
    migrate_legacy_auto_vacuum_if_bloated, trim_sqlite_connection,
    trim_sqlite_connection_with_vacuum, IDLE_INCREMENTAL_VACUUM_PAGES,
};
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery, RETAIN_EVENT_DAYS};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;

/// Maximum rows deleted per maintenance transaction so the write lock stays bounded.
const FTS_PRUNE_BATCH: usize = 1_000;
/// Maximum pruning batches executed in a single background maintenance pass.
const FTS_PRUNE_MAX_BATCHES: usize = 20;
/// How long an already-clean FTS database is skipped by subsequent catch-up passes.
const FTS_CLEAN_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const FTS_BASE_SCHEMA: &str = r#"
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
"#;

const FTS_EXTERNAL_CONTENT_SCHEMA: &str = r#"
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

/// Summary of work performed during an off-IPC `transcript_fts.sqlite`
/// maintenance pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FtsMaintenanceReport {
    pub pruned_turns: usize,
    pub pruned_ledger: usize,
    pub legacy_migrated: bool,
    pub error: String,
}

fn fts_clean_at() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static CLEAN: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    CLEAN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ensure_fts_schema(conn: &mut Connection) -> Result<(), String> {
    conn.execute_batch(FTS_BASE_SCHEMA)
        .map_err(|e| format!("init FTS5 base schema: {e}"))?;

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
            .map_err(|e| format!("begin FTS5 external-content migration: {e}"))?;
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS fts_docs_ai;
             DROP TRIGGER IF EXISTS fts_docs_ad;
             DROP TRIGGER IF EXISTS fts_docs_au;
             DROP TABLE IF EXISTS provenance_fts;",
        )
        .map_err(|e| format!("drop legacy provenance_fts: {e}"))?;
        tx.execute_batch(FTS_EXTERNAL_CONTENT_SCHEMA)
            .map_err(|e| format!("create external-content provenance_fts: {e}"))?;
        tx.execute_batch("INSERT INTO provenance_fts(provenance_fts) VALUES('rebuild');")
            .map_err(|e| format!("rebuild provenance_fts: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit FTS5 external-content migration: {e}"))?;
    } else {
        conn.execute_batch(FTS_EXTERNAL_CONTENT_SCHEMA)
            .map_err(|e| format!("init FTS5 external-content schema: {e}"))?;
    }

    Ok(())
}

impl TranscriptFtsStore {
    /// Opens (or creates) an FTS5 provenance database at `db_path` in WAL mode.
    ///
    /// Newly created databases enable `PRAGMA auto_vacuum = INCREMENTAL` before
    /// WAL initialization and schema creation so freed pages can be reclaimed
    /// incrementally during off-IPC maintenance.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        let page_count: i64 = conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(|e| format!("page_count pragma: {e}"))?;
        if page_count == 0 {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
                .map_err(|e| format!("auto_vacuum pragma: {e}"))?;
        }
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        ensure_fts_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .map_err(|e| e.to_string())?;
        ensure_fts_schema(&mut conn)?;
        Ok(Self { conn })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact`, and runs bounded `TRUNCATE` WAL
    /// checkpointing afterwards.
    ///
    /// Document bodies are stored once in `fts_docs`; triggers maintain the
    /// external-content `provenance_fts` inverted index automatically.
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
        let _ = self.checkpoint_wal_truncated();
        Ok(count)
    }

    /// Off-IPC maintenance pass for this FTS5 store:
    /// 1. Deletes orphaned `turn:*` rows whose Git refs no longer exist under
    ///    `refs/gitpulse/turns/` (skipped safely if Git ref listing fails).
    /// 2. Deletes `ledger:*` rows older than `older_than_days`.
    /// 3. Migrates bloated legacy `auto_vacuum = NONE` files once in place, or
    ///    runs bounded `PRAGMA incremental_vacuum` and `wal_checkpoint(TRUNCATE)`.
    ///
    /// Must never be called on the interactive `cmd_transcript_fts_search` path.
    pub fn maintain(
        &mut self,
        repo_path: &str,
        older_than_days: u32,
        deadline: Option<Instant>,
    ) -> FtsMaintenanceReport {
        let mut report = FtsMaintenanceReport::default();

        // 1) Prune orphaned `turn:*` rows whose Git refs were pruned.
        if let Ok(live) = turn_checkpoint::live_checkpoint_refs(repo_path) {
            for _ in 0..FTS_PRUNE_MAX_BATCHES {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    break;
                }
                match self.prune_orphaned_turns_batch(&live, FTS_PRUNE_BATCH) {
                    Ok(0) => break,
                    Ok(n) => report.pruned_turns += n,
                    Err(err) => {
                        report.error = format!("prune orphaned FTS turns: {err}");
                        return report;
                    }
                }
            }
        }

        // 2) Prune aged `ledger:*` rows older than `older_than_days`.
        let age_ms = u64::from(older_than_days).saturating_mul(86_400_000);
        let cutoff = crate::ledger::ids::iso8601_utc(
            crate::ledger::ids::now_millis().saturating_sub(age_ms),
        );
        for _ in 0..FTS_PRUNE_MAX_BATCHES {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            match self.prune_expired_ledger_batch(&cutoff, FTS_PRUNE_BATCH) {
                Ok(0) => break,
                Ok(n) => report.pruned_ledger += n,
                Err(err) => {
                    report.error = format!("prune expired FTS ledger docs: {err}");
                    return report;
                }
            }
        }

        // 3) Reclaim freed pages off-IPC: one-time legacy migration if bloated,
        //    otherwise bounded incremental_vacuum + WAL TRUNCATE checkpoint.
        if !deadline.is_some_and(|d| Instant::now() >= d) {
            if migrate_legacy_auto_vacuum_if_bloated(&self.conn) {
                report.legacy_migrated = true;
            } else {
                let _ =
                    trim_sqlite_connection_with_vacuum(&self.conn, IDLE_INCREMENTAL_VACUUM_PAGES);
            }
        }

        report
    }

    fn prune_orphaned_turns_batch(
        &mut self,
        live: &turn_checkpoint::LiveCheckpoints,
        limit: usize,
    ) -> Result<usize, String> {
        let orphan_ids: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT doc_id, file_path FROM fts_docs WHERE doc_id LIKE 'turn:%'")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for row in rows {
                let (doc_id, file_path) = row.map_err(|e| e.to_string())?;
                let is_live = match file_path.as_deref() {
                    Some(path) if path.starts_with(turn_checkpoint::TURN_REF_PREFIX) => {
                        live.refs.contains(path)
                    }
                    _ => doc_id
                        .strip_prefix("turn:")
                        .is_some_and(|id| live.ids.contains(id)),
                };
                if !is_live {
                    out.push(doc_id);
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            out
        };
        if orphan_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let mut deleted = 0usize;
        {
            let mut del = tx
                .prepare("DELETE FROM fts_docs WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            for id in &orphan_ids {
                deleted += del.execute(params![id]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    fn prune_expired_ledger_batch(
        &mut self,
        cutoff_ts: &str,
        limit: usize,
    ) -> Result<usize, String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let deleted = tx
            .execute(
                "DELETE FROM fts_docs WHERE rowid IN (
                     SELECT rowid FROM fts_docs
                     WHERE doc_id LIKE 'ledger:%'
                       AND timestamp < ?1
                     LIMIT ?2
                 )",
                params![cutoff_ts, limit as i64],
            )
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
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

        // 2) Turn checkpoints (with branch, label, ref_name, session_id).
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
        }

        self.index_docs(&docs)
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

/// Runs the off-IPC maintenance pass for `repo_path`'s `.devcouncil/transcript_fts.sqlite`
/// if the database already exists.
///
/// Never creates a missing database, respects a 24-hour clean-interval cache,
/// and never runs on interactive search IPC paths.
pub fn maintain_repo_fts(repo_path: &str, deadline: Option<Instant>) -> FtsMaintenanceReport {
    let db_path = fts_db_path(repo_path);
    if !db_path.exists() {
        return FtsMaintenanceReport::default();
    }
    let clean = fts_clean_at()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&db_path)
        .is_some_and(|at| at.elapsed() < FTS_CLEAN_INTERVAL);
    if clean {
        return FtsMaintenanceReport::default();
    }
    let mut store = match TranscriptFtsStore::open(&db_path) {
        Ok(store) => store,
        Err(err) => {
            return FtsMaintenanceReport {
                error: err,
                ..FtsMaintenanceReport::default()
            };
        }
    };
    let report = store.maintain(repo_path, RETAIN_EVENT_DAYS, deadline);
    if report.error.is_empty() && !deadline.is_some_and(|d| Instant::now() >= d) {
        fts_clean_at()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(db_path, Instant::now());
    }
    report
}

/// Helper opening an existing or fresh FTS5 store for `repo_path`, syncing
/// recent ledger & turn-checkpoint entries, and executing `query`.
///
/// Deliberately never runs `VACUUM`, `incremental_vacuum`, or batch FTS pruning.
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
    fn new_fts_store_uses_incremental_auto_vacuum_and_external_content_single_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).expect("open FTS5");

        let auto_vacuum: i64 = store
            .conn
            .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .unwrap();
        assert_eq!(
            auto_vacuum, 2,
            "new transcript_fts.sqlite must enable PRAGMA auto_vacuum = 2 (INCREMENTAL)"
        );

        let fts_sql: String = store
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            fts_sql.contains("content='fts_docs'") && fts_sql.contains("content_rowid='rowid'"),
            "provenance_fts must be an external-content FTS5 table, got: {fts_sql}"
        );

        let has_shadow_content: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts_content')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !has_shadow_content,
            "external-content FTS5 must not create provenance_fts_content duplicate body storage"
        );

        // Upsert (insert + update) and verify FTS5 integrity-check passes.
        let doc = ProvenanceDoc {
            doc_id: "tx-upsert".into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: Some("src/lib.rs".into()),
            timestamp: "2026-11-28T00:10:00.000Z".into(),
            body: "initial token alpha_unique".into(),
        };
        store.index_docs(&[doc.clone()]).unwrap();
        assert_eq!(store.search("alpha_unique", 5).unwrap().len(), 1);

        let updated = ProvenanceDoc {
            body: "updated token beta_unique".into(),
            ..doc
        };
        store.index_docs(&[updated]).unwrap();
        assert_eq!(store.search("alpha_unique", 5).unwrap().len(), 0);
        assert_eq!(store.search("beta_unique", 5).unwrap().len(), 1);

        store
            .conn
            .execute_batch("INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check');")
            .expect("FTS5 integrity-check must succeed");
    }

    #[test]
    fn legacy_fts_store_migrates_to_external_content_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        // Create a legacy standalone (duplicate-body) provenance_fts table.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE fts_docs (
                     doc_id TEXT PRIMARY KEY,
                     source_kind TEXT NOT NULL,
                     session_id TEXT NOT NULL,
                     file_path TEXT,
                     timestamp TEXT NOT NULL,
                     body TEXT NOT NULL
                 );
                 CREATE TABLE fts_sync_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE VIRTUAL TABLE provenance_fts USING fts5(
                     doc_id UNINDEXED, source_kind, session_id, file_path, timestamp UNINDEXED, body,
                     tokenize='unicode61'
                 );
                 INSERT INTO fts_docs VALUES (
                     'legacy-1', 'transcript', 'sess-leg', 'src/main.rs',
                     '2026-11-28T00:00:00.000Z', 'migrated legacy provenance entry'
                 );
                 INSERT INTO provenance_fts VALUES (
                     'legacy-1', 'transcript', 'sess-leg', 'src/main.rs',
                     '2026-11-28T00:00:00.000Z', 'migrated legacy provenance entry'
                 );",
            )
            .unwrap();
        }

        let store = TranscriptFtsStore::open(&db_path).expect("migrate legacy FTS5");
        let has_shadow_content: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'provenance_fts_content')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !has_shadow_content,
            "legacy shadow content table must be dropped"
        );

        let hits = store.search("migrated legacy", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "legacy-1");
        assert!(hits[0].snippet.contains("[migrated]"));
    }

    #[test]
    fn maintain_prunes_orphaned_turns_and_expired_ledger_docs_and_reclaims_pages() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("hello.txt"), "hi\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "hello.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);

        // Create one real live turn-checkpoint Git ref.
        let key = turn_checkpoint::worktree_key(Some("main"), &repo.join(".git"));
        let live_stamp = "1700000000001";
        let live_ref = format!("{}{key}/{live_stamp}", turn_checkpoint::TURN_REF_PREFIX);
        crate::test_support::git_in(&repo, &["update-ref", &live_ref, "HEAD"]);

        let db_path = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db_path).expect("open FTS5");

        let now_ms = crate::ledger::ids::now_millis();
        let old_ts = crate::ledger::ids::iso8601_utc(now_ms.saturating_sub(400 * 86_400_000));
        let recent_ts = crate::ledger::ids::iso8601_utc(now_ms);

        let mut docs = vec![
            ProvenanceDoc {
                doc_id: format!("turn:{live_stamp}"),
                source_kind: "turn_checkpoint".into(),
                session_id: "sess-live".into(),
                file_path: Some(live_ref.clone()),
                timestamp: recent_ts.clone(),
                body: "live_checkpoint_marker still backed by git ref".into(),
            },
            ProvenanceDoc {
                doc_id: "turn:1600000000000".into(),
                source_kind: "turn_checkpoint".into(),
                session_id: "sess-orphan".into(),
                file_path: Some(format!(
                    "{}main/1600000000000",
                    turn_checkpoint::TURN_REF_PREFIX
                )),
                timestamp: recent_ts.clone(),
                body: "orphan_checkpoint_marker whose git ref was pruned".into(),
            },
            ProvenanceDoc {
                doc_id: "ledger:RECENT000000000000000001".into(),
                source_kind: "ledger".into(),
                session_id: "sess-recent".into(),
                file_path: Some("src/fresh.rs".into()),
                timestamp: recent_ts,
                body: "recent_ledger_marker must survive maintenance".into(),
            },
        ];
        // Add 200 large expired ledger:* docs so pruning frees many pages.
        let big_body = format!("expired_ledger_marker {}", "q".repeat(3_500));
        for i in 0..200 {
            docs.push(ProvenanceDoc {
                doc_id: format!("ledger:EXPIRED{i:019}"),
                source_kind: "ledger".into(),
                session_id: "sess-old".into(),
                file_path: Some("src/old.rs".into()),
                timestamp: old_ts.clone(),
                body: big_body.clone(),
            });
        }
        store.index_docs(&docs).unwrap();
        let size_before = db_path.metadata().unwrap().len();
        drop(store);

        let report = maintain_repo_fts(&repo_str, None);
        assert!(
            report.error.is_empty(),
            "maintenance error: {}",
            report.error
        );
        assert_eq!(report.pruned_turns, 1);
        assert_eq!(report.pruned_ledger, 200);

        let size_after = db_path.metadata().unwrap().len();
        assert!(
            size_after < size_before,
            "transcript_fts.sqlite should shrink after maintenance: before={size_before}, after={size_after}"
        );

        let store = TranscriptFtsStore::open(&db_path).expect("reopen FTS5");
        assert_eq!(store.search("live_checkpoint_marker", 5).unwrap().len(), 1);
        assert_eq!(
            store.search("orphan_checkpoint_marker", 5).unwrap().len(),
            0
        );
        assert_eq!(store.search("recent_ledger_marker", 5).unwrap().len(), 1);
        assert_eq!(store.search("expired_ledger_marker", 5).unwrap().len(), 0);
        store
            .conn
            .execute_batch("INSERT INTO provenance_fts(provenance_fts) VALUES('integrity-check');")
            .expect("FTS5 integrity-check after maintenance");
    }

    #[test]
    fn maintain_repo_fts_does_not_create_missing_database() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let db_path = fts_db_path(&repo_str);
        assert!(!db_path.exists());

        let report = maintain_repo_fts(&repo_str, None);
        assert!(report.error.is_empty());
        assert_eq!(report.pruned_turns, 0);
        assert_eq!(report.pruned_ledger, 0);
        assert!(
            !db_path.exists(),
            "maintenance must never create a missing transcript_fts.sqlite"
        );
    }
}
