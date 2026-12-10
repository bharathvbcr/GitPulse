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

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;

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
    /// scrubbing all text through `dc_redact`, and runs bounded `TRUNCATE` WAL
    /// checkpointing afterwards.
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
        let mut pending_ledger_id: Option<i64> = None;
        let mut pending_cp_watermark: Option<(String, u64)> = None;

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
                    docs.push(ledger_event_to_doc(&ev));
                }
                if max_id > last_id {
                    pending_ledger_id = Some(max_id);
                }
            }
        }

        // 2) Turn checkpoints newer than the per-line millisecond watermark.
        if let Ok(list) =
            turn_checkpoint::list_turn_checkpoints_since_by_key(repo_path, 200, |line_key| {
                let wm_key = format!("{TURN_CHECKPOINT_WATERMARK_PREFIX}{line_key}");
                self.conn
                    .query_row(
                        "SELECT value FROM fts_sync_state WHERE key = ?1",
                        params![wm_key],
                        |row| row.get::<_, String>(0),
                    )
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
            })
        {
            let mut max_cp_stamp: Option<u64> = None;
            for cp in list.entries {
                if let Ok(stamp_ms) = cp.id.parse::<u64>() {
                    max_cp_stamp = Some(max_cp_stamp.map_or(stamp_ms, |cur| cur.max(stamp_ms)));
                }
                docs.push(turn_checkpoint_to_doc(&cp));
            }
            if let Some(stamp_ms) = max_cp_stamp {
                pending_cp_watermark = Some((
                    format!("{TURN_CHECKPOINT_WATERMARK_PREFIX}{}", list.key),
                    stamp_ms,
                ));
            }
        }

        let indexed = self.index_docs(&docs)?;

        if let Some(max_id) = pending_ledger_id {
            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES ('last_ledger_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![max_id.to_string()],
            );
        }
        if let Some((wm_key, max_stamp_ms)) = pending_cp_watermark {
            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![wm_key, max_stamp_ms.to_string()],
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

fn ledger_event_to_doc(ev: &ledger::LedgerEvent) -> ProvenanceDoc {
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
    let body = format!(
        "turn checkpoint {} {} branch={} files={} +{} -{} ref={}",
        cp.label, event, branch, cp.files, cp.additions, cp.deletions, cp.ref_name
    );
    ProvenanceDoc {
        doc_id: format!("turn:{}", cp.id),
        source_kind: "turn_checkpoint".to_string(),
        session_id: cp.session_id.clone().unwrap_or_else(|| "turn".to_string()),
        file_path: Some(cp.ref_name.clone()),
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
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 2);
        // Steady-state second sync returns 0 indexed docs.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 0);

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

        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 1);
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap(), 0);

        assert_eq!(store.search("alpha_checkpoint_one", 10).unwrap().len(), 1);
        assert_eq!(store.search("beta_checkpoint_two", 10).unwrap().len(), 1);
        assert_eq!(store.search("gamma_checkpoint_three", 10).unwrap().len(), 1);
    }
}
