// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-session SQLite FTS5 provenance search index.
//!
//! Indexes:
//! 1. Ingested agent transcripts,
//! 2. Durable `ledger` events (from the anchor's `.devcouncil/ledger.sqlite`), and
//! 3. Turn-checkpoint summaries and touched file paths
//!
//! into a per-repository WAL SQLite FTS5 store (`.devcouncil/transcript_fts.sqlite`
//! of the repository's anchor checkout, which its linked worktrees share) with
//! BM25 ranking, snippet highlights, `dc_redact` write-path scrubbing, and
//! bounded `TRUNCATE` WAL checkpointing (`idle_trim::trim_sqlite_connection`).

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::validate_repo;
use crate::engine::turn_checkpoint;
use crate::idle_trim::trim_sqlite_connection;
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::{self, EventQuery};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// Ledger rows read per page of a sync.
const LEDGER_SYNC_PAGE_ROWS: u32 = 1000;
/// Ledger pages one search indexes before it answers. The rest are left for the
/// next searches, and the answer says so.
const MAX_LEDGER_SYNC_PAGES: usize = 5;
/// Search terms one query may hold.
const MAX_QUERY_TERMS: usize = 16;
/// Number of `index_docs` batches between automatic non-blocking `PASSIVE` WAL checkpoints.
pub const PASSIVE_CHECKPOINT_BATCH_INTERVAL: usize = 16;
/// Cumulative indexed documents between automatic non-blocking `PASSIVE` WAL checkpoints.
pub const PASSIVE_CHECKPOINT_DOC_THRESHOLD: usize = 256;

thread_local! {
    /// Per thread, because only tests and benchmarks read it: each counts the
    /// work of its own calls, which run on its thread, and not that of the
    /// tests running beside it.
    static FTS_METRICS: std::cell::Cell<FtsMetrics> = const {
        std::cell::Cell::new(FtsMetrics {
            opens: 0,
            ddl_runs: 0,
            passive_checkpoints: 0,
            truncate_checkpoints: 0,
        })
    };
}

fn count_fts(bump: impl FnOnce(&mut FtsMetrics)) {
    let mut metrics = FTS_METRICS.get();
    bump(&mut metrics);
    FTS_METRICS.set(metrics);
}

/// Snapshot of this thread's FTS5 open, DDL, and checkpoint counters for tests
/// and benchmarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct FtsMetrics {
    pub opens: u64,
    pub ddl_runs: u64,
    pub passive_checkpoints: u64,
    pub truncate_checkpoints: u64,
}

#[doc(hidden)]
pub fn fts_metrics_snapshot() -> FtsMetrics {
    FTS_METRICS.get()
}

const FTS_ROWID_BACKFILL_KEY: &str = "fts_doc_rowids_backfilled_v1";
const LAST_LEDGER_ID_KEY: &str = "last_ledger_id";
/// `_v2` since the paths a checkpoint touched are indexed: an index filled before
/// that reads its checkpoints once more.
const LAST_TURN_CHECKPOINT_FINGERPRINT_KEY: &str = "last_turn_checkpoint_fingerprint_v2";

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

/// What a search answers: the hits, and whether they are all there is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptFtsSearchResponse {
    pub hits: Vec<TranscriptFtsHit>,
    /// Ledger rows newer than those searched are not in the index yet; another
    /// search indexes more of them.
    pub backfill_pending: bool,
}

/// What one [`TranscriptFtsStore::sync_repo_sources`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    /// Documents written.
    pub indexed: usize,
    /// The pass stopped at its page bound with ledger rows left to read.
    pub backfill_pending: bool,
}

/// The checkout whose `.devcouncil/` holds the repository's ledger and this
/// index, whichever of its worktrees asks: as `attribution::link_commits` finds
/// it. A main checkout (`.git` is a directory) is its own anchor, which costs
/// no process; a path that is not in a repository is read as given.
fn anchor_of(repo_path: &str) -> String {
    if Path::new(repo_path).join(".git").is_dir() {
        return repo_path.to_string();
    }
    super::bindings::repository_address_readonly(repo_path)
        .map_or_else(|_| repo_path.to_string(), |address| address.anchor)
}

/// Canonical path to the FTS5 index database of the repository `repo_path` is a
/// checkout of.
pub fn fts_db_path(repo_path: &str) -> PathBuf {
    db_path_at(&anchor_of(repo_path))
}

fn db_path_at(anchor: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(anchor).unwrap_or_else(|_| PathBuf::from(anchor));
    canonical.join(".devcouncil").join("transcript_fts.sqlite")
}

/// The exclude line for the index's machine files: the database and its `-wal`
/// and `-shm`, and nothing else in `.devcouncil/`.
const FTS_EXCLUDE_PATTERN: &str = "/.devcouncil/transcript_fts.sqlite*";
/// One path the pattern must make git ignore, asked of `git check-ignore`.
const FTS_EXCLUDE_QUERY: &str = ".devcouncil/transcript_fts.sqlite";

/// The index holds transcript text, so it must not show up in a checkout as an
/// untracked file that `git add -A` would commit. Written through the owner the
/// ledger uses. Best effort: a read-only `.git`, or a directory that is not a
/// git work tree, must not fail the index.
fn keep_index_out_of_git_status(repo: &Path) {
    let outcome = crate::devmap::init::ensure_glob_excluded(
        repo,
        FTS_EXCLUDE_QUERY,
        FTS_EXCLUDE_PATTERN,
        "# GitPulse: transcript index (machine-generated, never committed)",
    );
    if !outcome.is_clean() {
        log::warn!(
            target: "transcript_fts",
            "could not keep {}/.devcouncil/transcript_fts.sqlite* out of git status: {outcome:?}",
            repo.display()
        );
    }
}

/// Scrubs text through `ledger::redact::full_text` before disk persistence.
fn scrub_for_index(raw: &str) -> String {
    crate::ledger::redact::full_text(raw)
}

/// Handle wrapping a WAL-mode SQLite FTS5 provenance store.
pub struct TranscriptFtsStore {
    conn: Connection,
    batches_since_checkpoint: usize,
    docs_since_checkpoint: usize,
}

impl TranscriptFtsStore {
    /// Opens (or creates) an FTS5 provenance database at `db_path` in WAL mode.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
            if let Some(repo) = parent.parent() {
                keep_index_out_of_git_status(repo);
            }
        }
        let mut conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        count_fts(|metrics| metrics.opens += 1);
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        backfill_doc_rowids_if_needed(&mut conn)?;
        count_fts(|metrics| metrics.ddl_runs += 1);
        Ok(Self {
            conn,
            batches_since_checkpoint: 0,
            docs_since_checkpoint: 0,
        })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        backfill_doc_rowids_if_needed(&mut conn)?;
        Ok(Self {
            conn,
            batches_since_checkpoint: 0,
            docs_since_checkpoint: 0,
        })
    }

    fn sync_state(&self, key: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .ok()
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact`, and periodically runs a
    /// non-blocking `PRAGMA wal_checkpoint(PASSIVE)` (deferring blocking
    /// `TRUNCATE` checkpoints to idle trim and explicit maintenance).
    pub fn index_docs(&mut self, docs: &[ProvenanceDoc]) -> Result<usize, String> {
        self.index_docs_with_sync_state(docs, &[])
    }

    /// [`Self::index_docs`], also committing `sync_updates` to `fts_sync_state`
    /// in the same transaction, so a watermark never passes a document that was
    /// not indexed.
    fn index_docs_with_sync_state(
        &mut self,
        docs: &[ProvenanceDoc],
        sync_updates: &[(&str, String)],
    ) -> Result<usize, String> {
        if docs.is_empty() && sync_updates.is_empty() {
            return Ok(0);
        }
        // Immediate: the first statement reads, and a deferred transaction that
        // upgrades after another process committed fails with SQLITE_BUSY.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("begin FTS tx: {e}"))?;
        let mut count = 0usize;
        {
            // No row: a new document. A NULL rowid: indexed, but not mapped.
            let mut get_rowid = tx
                .prepare(
                    "SELECT r.fts_rowid FROM fts_docs d
                     LEFT JOIN fts_doc_rowids r ON r.doc_id = d.doc_id
                     WHERE d.doc_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE rowid = ?1 AND doc_id = ?2")
                .map_err(|e| e.to_string())?;
            // `doc_id` is UNINDEXED, so this scans the whole index.
            let mut del_fts_by_scan = tx
                .prepare("DELETE FROM provenance_fts WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut upsert_rowid = tx
                .prepare(
                    "INSERT INTO fts_doc_rowids (doc_id, fts_rowid) VALUES (?1, ?2)
                     ON CONFLICT(doc_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
                )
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

                let indexed: Option<Option<i64>> = get_rowid
                    .query_row(params![doc.doc_id], |row| row.get(0))
                    .optional()
                    .map_err(|e| e.to_string())?;
                if let Some(mapped) = indexed {
                    let deleted = match mapped {
                        Some(rowid) => del_fts
                            .execute(params![rowid, doc.doc_id])
                            .map_err(|e| e.to_string())?,
                        None => 0,
                    };
                    // An app version without `fts_doc_rowids` wrote this
                    // document after the backfill, so the map is behind.
                    if deleted == 0 {
                        del_fts_by_scan
                            .execute(params![doc.doc_id])
                            .map_err(|e| e.to_string())?;
                    }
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
                upsert_rowid
                    .execute(params![doc.doc_id, tx.last_insert_rowid()])
                    .map_err(|e| e.to_string())?;
                count += 1;
            }

            for (key, value) in sync_updates {
                tx.execute(
                    "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| format!("commit FTS tx: {e}"))?;
        self.batches_since_checkpoint += 1;
        self.docs_since_checkpoint += count;
        if self.batches_since_checkpoint >= PASSIVE_CHECKPOINT_BATCH_INTERVAL
            || self.docs_since_checkpoint >= PASSIVE_CHECKPOINT_DOC_THRESHOLD
        {
            let _ = self.checkpoint_wal_passive();
            self.batches_since_checkpoint = 0;
            self.docs_since_checkpoint = 0;
        }
        Ok(count)
    }

    /// Runs a non-blocking `PRAGMA wal_checkpoint(PASSIVE)`.
    pub fn checkpoint_wal_passive(&self) -> bool {
        count_fts(|metrics| metrics.passive_checkpoints += 1);
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .is_ok()
    }

    /// Runs `PRAGMA shrink_memory` and a bounded `PRAGMA wal_checkpoint(TRUNCATE)`
    /// (falling back to `PASSIVE` if readers block), keeping `-wal` files small.
    pub fn checkpoint_wal_truncated(&self) -> bool {
        count_fts(|metrics| metrics.truncate_checkpoints += 1);
        trim_sqlite_connection(&self.conn)
    }

    /// Queries the FTS5 index with BM25 ranking and highlighted snippets.
    ///
    /// Returns hits sorted best-score first. Note SQLite FTS5 `bm25()` returns
    /// negative values where *more negative = better match*; we expose positive
    /// `score = -bm25(...)` so higher scores indicate stronger relevance.
    ///
    /// A document must hold every term, unless the query joins them with `OR`.
    /// When none does, the ones that hold any term are returned instead.
    pub fn search(&self, raw_query: &str, limit: usize) -> Result<Vec<TranscriptFtsHit>, String> {
        search_index(&self.conn, raw_query, limit)
    }

    /// Syncs new ledger events and recent turn checkpoints for `repo_path` into
    /// this FTS5 index. What was synced is recorded only once it is indexed.
    pub fn sync_repo_sources(&mut self, repo_path: &str) -> Result<SyncOutcome, String> {
        self.sync_repo_sources_at(
            repo_path,
            &anchor_of(repo_path),
            LEDGER_SYNC_PAGE_ROWS,
            MAX_LEDGER_SYNC_PAGES,
        )
    }

    /// [`Self::sync_repo_sources`] with the anchor already resolved, reading at
    /// most `max_pages` ledger pages of `page_rows` rows.
    fn sync_repo_sources_at(
        &mut self,
        repo_path: &str,
        anchor: &str,
        page_rows: u32,
        max_pages: usize,
    ) -> Result<SyncOutcome, String> {
        // 1) Ledger events since last synced id, each page committed with the id
        // it reached, so a pass cut short is taken up where it stopped.
        let mut outcome = SyncOutcome::default();
        if ledger::is_initialised(anchor) {
            for _ in 0..max_pages {
                let (indexed, more) = self.sync_ledger_page(anchor, page_rows)?;
                outcome.indexed += indexed;
                outcome.backfill_pending = more;
                if !more {
                    break;
                }
            }
        }

        // 2) Turn checkpoints (with branch, label, ref_name, session_id), read
        // only when their refs changed: listing them runs several git commands
        // per checkpoint. The fingerprint is taken before the list, so a capture
        // in between is picked up by the next sync.
        // Checkpoints are a worktree's own, and the index is shared: a linked
        // worktree has its own fingerprint and names its documents by their refs.
        let linked = db_path_at(repo_path) != db_path_at(anchor);
        let fingerprint_key = if linked {
            format!(
                "{LAST_TURN_CHECKPOINT_FINGERPRINT_KEY}:{}",
                ledger::transcript_key(Path::new(repo_path))
            )
        } else {
            LAST_TURN_CHECKPOINT_FINGERPRINT_KEY.to_string()
        };
        let mut docs = Vec::new();
        let mut sync_updates: Vec<(&str, String)> = Vec::new();
        let fingerprint = turn_checkpoint::turn_checkpoint_refs_fingerprint(repo_path, 200).ok();
        let unchanged = fingerprint.is_some() && fingerprint == self.sync_state(&fingerprint_key);
        if !unchanged {
            if let Ok(list) = turn_checkpoint::list_turn_checkpoints(repo_path, 200) {
                // Statistics that could not be read are asked for again.
                if let Some(fingerprint) =
                    fingerprint.filter(|_| list.entries.iter().all(|cp| cp.stats_complete))
                {
                    sync_updates.push((fingerprint_key.as_str(), fingerprint));
                }
                for cp in list.entries {
                    let ts = crate::ledger::ids::iso8601_utc(
                        u64::try_from(cp.created_at)
                            .unwrap_or(0)
                            .saturating_mul(1000),
                    );
                    let branch = cp.branch.clone().unwrap_or_default();
                    let event = cp.event.clone().unwrap_or_default();
                    let mut body = format!(
                        "turn checkpoint {} {} branch={} files={} +{} -{} ref={}",
                        cp.label, event, branch, cp.files, cp.additions, cp.deletions, cp.ref_name
                    );
                    // In the body too: a snippet is cut from there.
                    let touched = (!cp.touched_files.is_empty()).then(|| {
                        let paths = cp.touched_files.join(", ");
                        body.push(' ');
                        body.push_str(&paths);
                        paths
                    });
                    let id = if linked { &cp.ref_name } else { &cp.id };
                    docs.push(ProvenanceDoc {
                        doc_id: format!("turn:{id}"),
                        source_kind: "turn_checkpoint".to_string(),
                        session_id: cp.session_id.unwrap_or_else(|| "turn".to_string()),
                        file_path: touched,
                        timestamp: ts,
                        body,
                    });
                }
            }
        }

        outcome.indexed += self.index_docs_with_sync_state(&docs, &sync_updates)?;
        Ok(outcome)
    }

    /// Indexes the page of ledger events after the last synced id. Returns how
    /// many it indexed and whether more are left.
    fn sync_ledger_page(&mut self, anchor: &str, rows: u32) -> Result<(usize, bool), String> {
        let last_id: i64 = self
            .sync_state(LAST_LEDGER_ID_KEY)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let query = EventQuery {
            after: last_id,
            limit: rows,
            descending: false,
            ..EventQuery::default()
        };
        let Ok(Some(page)) = ledger::query_readonly_page(anchor, &query, 4 << 20) else {
            return Ok((0, false));
        };
        let more = page.more || page.byte_capped;
        let mut docs = Vec::with_capacity(page.events.len());
        let mut max_id = last_id;
        for ev in page.events {
            if ev.id > max_id {
                max_id = ev.id;
            }
            // Digests and ids: nothing anybody would search for.
            if ev.action == crate::ingest::transcript::CONTEXT {
                continue;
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
        if max_id == last_id {
            return Ok((0, false));
        }
        let indexed =
            self.index_docs_with_sync_state(&docs, &[(LAST_LEDGER_ID_KEY, max_id.to_string())])?;
        Ok((indexed, more))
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

/// Maps the documents of an index created before `fts_doc_rowids` existed, once.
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
        .transaction_with_behavior(TransactionBehavior::Immediate)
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

/// One word or quoted phrase of a query, and whether an `OR` came before it.
struct QueryTerm {
    text: String,
    or_before: bool,
}

/// The words and `"quoted phrases"` of `raw`, without the words that say nothing
/// (unless there is nothing else). An uppercase `OR` between two joins them.
fn query_terms(raw: &str) -> Vec<QueryTerm> {
    // Alternately outside and inside quotes; an unclosed quote runs to the end.
    let mut found: Vec<(String, bool)> = Vec::new();
    for (index, part) in raw.split('"').enumerate() {
        if index % 2 == 1 {
            found.push((part.replace(char::is_control, " "), true));
        } else {
            found.extend(
                part.split(|ch: char| {
                    !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/'))
                })
                .map(|word| (word.to_string(), false)),
            );
        }
    }
    // The index holds letters and digits: a term with neither matches nothing.
    found.retain(|(text, _)| text.chars().any(char::is_alphanumeric));

    let joins = |(text, phrase): &(String, bool)| !phrase && text == "OR";
    let says_nothing = |(text, phrase): &(String, bool)| {
        !phrase && STOP_WORDS.contains(&text.to_ascii_lowercase().as_str())
    };
    let keep_all = found.iter().all(says_nothing);
    let mut terms: Vec<QueryTerm> = Vec::new();
    let mut or_before = false;
    for term in found {
        if joins(&term) {
            or_before = !terms.is_empty();
        } else if keep_all || !says_nothing(&term) {
            terms.push(QueryTerm {
                text: term.0,
                or_before: std::mem::take(&mut or_before),
            });
        }
    }
    terms.truncate(MAX_QUERY_TERMS);
    terms
}

/// Converts a natural-language or symbol query (e.g. `"which agent session touched auth.rs and why?"`)
/// into a syntax-safe FTS5 `MATCH` expression with quoted tokens, all of which a
/// document must hold except across an `OR`.
pub fn build_fts5_match_query(raw: &str) -> Option<String> {
    match_expression(&query_terms(raw), false)
}

/// `terms` as a `MATCH` expression; with `any`, one of them is enough.
fn match_expression(terms: &[QueryTerm], any: bool) -> Option<String> {
    let mut expression = String::new();
    for term in terms {
        if !expression.is_empty() {
            expression.push_str(if any || term.or_before {
                " OR "
            } else {
                " AND "
            });
        }
        expression.push_str(&format!("\"{}\"", term.text));
    }
    (!expression.is_empty()).then_some(expression)
}

/// [`TranscriptFtsStore::search`] on any connection to an index.
fn search_index(
    conn: &Connection,
    raw_query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let terms = query_terms(raw_query);
    let Some(all) = match_expression(&terms, false) else {
        return Ok(Vec::new());
    };
    let hits = matching_docs(conn, &all, limit)?;
    match match_expression(&terms, true) {
        Some(any) if hits.is_empty() && any != all => matching_docs(conn, &any, limit),
        _ => Ok(hits),
    }
}

fn matching_docs(
    conn: &Connection,
    match_expr: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    let capped = limit.clamp(1, MAX_FTS_LIMIT);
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

struct CachedFtsStore {
    store: TranscriptFtsStore,
    file_id: Option<crate::workbench::store_probe::FileId>,
}

type FtsSlot = Arc<Mutex<Option<CachedFtsStore>>>;
type FtsRegistry = Mutex<HashMap<PathBuf, FtsSlot>>;

fn fts_registry() -> &'static FtsRegistry {
    static REGISTRY: OnceLock<FtsRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_db_key(db_path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(db_path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (db_path.parent(), db_path.file_name()) {
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            return canon_parent.join(name);
        }
    }
    db_path.to_path_buf()
}

fn prune_departed_fts_slots(reg: &mut HashMap<PathBuf, FtsSlot>) {
    reg.retain(|path, slot| {
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        let Ok(guard) = slot.try_lock() else {
            return true;
        };
        match guard.as_ref() {
            Some(cached) => {
                let current = crate::workbench::store_probe::FileId::at(path);
                !matches!((cached.file_id, current), (Some(old), Some(now)) if old.replaced_by(&now))
                    && !(cached.file_id.is_some() && current.is_none())
            }
            None => false,
        }
    });
}

/// Executes `body` against the cached [`TranscriptFtsStore`] for `db_path`,
/// initializing WAL and `FTS_SCHEMA` DDL once per canonical path per process
/// lifetime. Invalidates and reopens automatically if the underlying file is
/// replaced or removed, and evicts the cached handle on error.
pub(crate) fn with_cached_store<T>(
    db_path: &Path,
    body: impl FnOnce(&mut TranscriptFtsStore) -> Result<T, String>,
) -> Result<T, String> {
    let key = canonical_db_key(db_path);
    let slot = {
        let mut reg = fts_registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if reg.len() > 32 {
            prune_departed_fts_slots(&mut reg);
        }
        Arc::clone(
            reg.entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(None))),
        )
    };

    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let current_file_id = crate::workbench::store_probe::FileId::at(&key);
    let stale = match guard.as_ref() {
        Some(cached) => match (cached.file_id, current_file_id) {
            (Some(old), Some(now)) => old.replaced_by(&now),
            (Some(_), None) => true,
            _ => false,
        },
        None => true,
    };
    if stale {
        *guard = None;
    }

    if guard.is_none() {
        let store = TranscriptFtsStore::open(&key)?;
        let opened_file_id = crate::workbench::store_probe::FileId::at(&key);
        *guard = Some(CachedFtsStore {
            store,
            file_id: opened_file_id,
        });
    }

    let cached = guard
        .as_mut()
        .ok_or_else(|| "FTS store cache unexpectedly empty".to_string())?;
    let result = body(&mut cached.store);
    if result.is_err() {
        *guard = None;
    }
    result
}

/// Best-effort non-blocking idle trim across all cached [`TranscriptFtsStore`]
/// handles: runs `PRAGMA shrink_memory` and bounded `PRAGMA wal_checkpoint(TRUNCATE)`
/// (with `PASSIVE` fallback) and prunes departed entries.
pub(crate) fn trim_idle() -> usize {
    let slots: Vec<FtsSlot> = {
        let Ok(mut reg) = fts_registry().try_lock() else {
            return 0;
        };
        prune_departed_fts_slots(&mut reg);
        reg.values().cloned().collect()
    };
    let mut trimmed = 0usize;
    for slot in slots {
        let Ok(guard) = slot.try_lock() else {
            continue;
        };
        let Some(cached) = guard.as_ref() else {
            continue;
        };
        if cached.store.checkpoint_wal_truncated() {
            trimmed += 1;
        }
    }
    trimmed
}

/// Benchmark-only wrapper invoking [`trim_idle`].
#[doc(hidden)]
pub fn bench_trim_idle() -> usize {
    trim_idle()
}

/// Helper opening (or reusing a cached) FTS5 store for `repo_path`, syncing
/// recent ledger & turn-checkpoint entries, and executing `query`.
pub fn search_repo_provenance(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<TranscriptFtsHit>, String> {
    search_repo(repo_path, query, limit).map(|response| response.hits)
}

/// [`search_repo_provenance`], with whether the index holds the whole ledger.
fn search_repo(
    repo_path: &str,
    query: &str,
    limit: usize,
) -> Result<TranscriptFtsSearchResponse, String> {
    let anchor = anchor_of(repo_path);
    with_cached_store(&db_path_at(&anchor), |store| {
        let synced = store
            .sync_repo_sources_at(
                repo_path,
                &anchor,
                LEDGER_SYNC_PAGE_ROWS,
                MAX_LEDGER_SYNC_PAGES,
            )
            .unwrap_or_default();
        Ok(TranscriptFtsSearchResponse {
            hits: store.search(query, limit)?,
            backfill_pending: synced.backfill_pending,
        })
    })
}

/// Queries the cross-session SQLite FTS5 provenance index for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_transcript_fts_search(
    repo_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<TranscriptFtsSearchResponse, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let repo_str = repo.to_string_lossy().into_owned();
        let lim = limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT);
        search_repo(&repo_str, &query, lim).map_err(CommandError::plain)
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
    let conn = Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {}: {e}", db.display()))?;
    search_index(&conn, query, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether this is the process `test` has to itself, where its body runs.
    /// Elsewhere it runs `test` in such a process, fails if that fails, and
    /// answers `false`. For the tests that compare [`FtsMetrics`]: they are
    /// counted per thread, but an idle trim in a test beside them can take the
    /// shared stores and do this test's checkpoint on its own thread.
    fn in_own_process(test: &str) -> bool {
        const CHILD: &str = "GITPULSE_TEST_FTS_METRICS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        use crate::procguard::LockedSpawn;
        use std::process::Stdio;
        let (mut command, _harness) = crate::test_support::isolated_libtest_command(&format!(
            "ledger::transcript_fts::tests::{test}"
        ));
        command
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = {
            // The child keeps the environment it starts with, so no other
            // test's override may be in place at that moment.
            let _env = crate::test_support::env::env_serial();
            command
                .spawn_locked()
                .expect("start the test's own process")
        };
        let run = child.wait_with_output().expect("wait for the test");
        let stdout = String::from_utf8_lossy(&run.stdout);
        // `--exact` with a name that matches nothing also exits 0.
        assert!(
            run.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        false
    }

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
            "expected highlighted snippet in {hits:?}"
        );
    }

    #[test]
    fn a_query_asks_for_every_term_unless_it_says_or() {
        for (raw, wanted) in [
            ("auth.rs timeout", r#""auth.rs" AND "timeout""#),
            ("\"oauth pkce\" retry", r#""oauth pkce" AND "retry""#),
            (
                "auth.rs OR billing.rs retry",
                r#""auth.rs" OR "billing.rs" AND "retry""#,
            ),
            (
                "which agent session touched auth.rs and why?",
                r#""auth.rs""#,
            ),
            ("OR auth.rs - OR", r#""auth.rs""#),
            ("what is this", r#""what" AND "is" AND "this""#),
            ("\"unclosed phrase", r#""unclosed phrase""#),
        ] {
            assert_eq!(
                build_fts5_match_query(raw).as_deref(),
                Some(wanted),
                "{raw}"
            );
        }
        for nothing in ["", "  ", "\"\"", "- / ...", "\"!?\""] {
            assert_eq!(build_fts5_match_query(nothing), None, "{nothing}");
        }
    }

    #[test]
    fn a_document_with_only_some_of_the_terms_is_a_hit_when_none_has_them_all() {
        let mut store = TranscriptFtsStore::open_in_memory().unwrap();
        let doc = |id: &str, body: &str| ProvenanceDoc {
            doc_id: id.into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: None,
            timestamp: "2026-11-28T00:00:00Z".into(),
            body: body.into(),
        };
        store
            .index_docs(&[
                doc("both", "the retry loop in auth.rs met a timeout"),
                doc("one", "socket timeout while reading a branch"),
            ])
            .unwrap();
        let found = |query: &str| -> Vec<String> {
            let mut ids: Vec<String> = store
                .search(query, 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.doc_id)
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(found("auth.rs timeout"), ["both"]);
        assert_eq!(found("auth.rs OR timeout"), ["both", "one"]);
        assert_eq!(found("\"timeout auth.rs\""), Vec::<String>::new());
        assert_eq!(found("timeout nonexistent"), ["both", "one"]);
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
    fn the_digests_of_a_steps_inputs_are_not_searchable_and_do_not_stop_the_sync() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let record = |action: &str, object: &str| {
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Agent),
                session_id: Some("s".into()),
                action: action.into(),
                object: Some(object.into()),
                outcome: Some(ledger::Outcome::Ok),
                ..Default::default()
            })
        };
        record("session.context", "lineuuidone");
        assert!(search_repo_provenance(&repo_str, "lineuuidone", 10)
            .unwrap()
            .is_empty());
        record("session.context", "lineuuidtwo");
        record("session.command", "cargotestlater");
        let found = |query: &str| search_repo_provenance(&repo_str, query, 10).unwrap().len();
        assert_eq!(found("lineuuidtwo"), 0);
        assert_eq!(found("cargotestlater"), 1);
    }

    #[test]
    fn search_repo_provenance_reuses_cached_store_without_rerunning_ddl_and_matches_fresh_parity() {
        if !in_own_process("search_repo_provenance_reuses_cached_store_without_rerunning_ddl_and_matches_fresh_parity") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-cache-1".into()),
            action: "file.edit".into(),
            object: Some("src/router.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"reason\":\"cache fts store handle\"}".into()),
            ..Default::default()
        });

        let before = fts_metrics_snapshot();
        let first_hits = search_repo_provenance(&repo_str, "router.rs cache", 10).unwrap();
        for _ in 0..20 {
            let hits = search_repo_provenance(&repo_str, "router.rs cache", 10).unwrap();
            assert_eq!(hits, first_hits);
        }
        let after = fts_metrics_snapshot();
        assert_eq!(
            after.opens - before.opens,
            1,
            "repeated search_repo_provenance should open FTS DB once"
        );
        assert_eq!(
            after.ddl_runs - before.ddl_runs,
            1,
            "repeated search_repo_provenance must execute FTS_SCHEMA DDL once"
        );

        // Parity with a fresh uncached open.
        let fresh = TranscriptFtsStore::open(&fts_db_path(&repo_str)).unwrap();
        let fresh_hits = fresh.search("router.rs cache", 10).unwrap();
        assert_eq!(first_hits, fresh_hits);

        // Error inside `with_cached_store` evicts the handle so the next call reopens.
        let db = fts_db_path(&repo_str);
        let err: Result<(), String> = with_cached_store(&db, |_| Err("simulated failure".into()));
        assert!(err.is_err());
        let before_reopen = fts_metrics_snapshot();
        let recovered = search_repo_provenance(&repo_str, "router.rs cache", 10).unwrap();
        assert_eq!(recovered, first_hits);
        assert_eq!(
            fts_metrics_snapshot().opens - before_reopen.opens,
            1,
            "evicted handle must reopen on next search"
        );

        // Idle trim runs bounded TRUNCATE checkpointing on cached FTS stores.
        let before_trim = fts_metrics_snapshot();
        // It skips a registry another test holds at that moment.
        assert!(crate::test_support::wait_until(
            std::time::Duration::from_secs(10),
            || trim_idle() >= 1
        ));
        assert!(
            fts_metrics_snapshot().truncate_checkpoints > before_trim.truncate_checkpoints,
            "idle trim must run bounded TRUNCATE checkpoint on cached FTS store"
        );
    }

    #[test]
    fn the_index_is_not_an_untracked_file_in_the_checkout() {
        let repo = crate::test_support::git_repo();
        let db = fts_db_path(&repo.path().to_string_lossy());
        let _store = TranscriptFtsStore::open(&db).expect("open the index");
        assert!(db.exists());
        let status = crate::engine::git_cli::git_text(
            repo.path(),
            &["status", "--porcelain", "--untracked-files=all"],
        )
        .expect("git status");
        assert!(!status.contains("transcript_fts"), "{status}");
    }

    #[test]
    fn index_docs_uses_periodic_passive_checkpoints_instead_of_per_batch_truncate() {
        if !in_own_process(
            "index_docs_uses_periodic_passive_checkpoints_instead_of_per_batch_truncate",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&db_path).expect("open WAL FTS5");

        let before = fts_metrics_snapshot();
        for i in 0..20 {
            store
                .index_docs(&[ProvenanceDoc {
                    doc_id: format!("batch-doc-{i}"),
                    source_kind: "transcript".into(),
                    session_id: "sess-batch".into(),
                    file_path: Some(format!("src/mod_{i}.rs")),
                    timestamp: format!("2026-12-20T00:00:{i:02}.000Z"),
                    body: format!("indexed batch {i} without blocking truncate"),
                }])
                .unwrap();
        }
        let after = fts_metrics_snapshot();

        assert_eq!(
            after.truncate_checkpoints - before.truncate_checkpoints,
            0,
            "index_docs must not run blocking TRUNCATE checkpoints per batch"
        );
        assert_eq!(
            after.passive_checkpoints - before.passive_checkpoints,
            (20 / PASSIVE_CHECKPOINT_BATCH_INTERVAL) as u64,
            "index_docs must run periodic PASSIVE checkpoints every {PASSIVE_CHECKPOINT_BATCH_INTERVAL} batches"
        );

        let hits = store.search("mod_19.rs", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, "batch-doc-19");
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
            store.sync_state(FTS_ROWID_BACKFILL_KEY).as_deref(),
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
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);
        let fp_zero = store
            .sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .expect("empty fingerprint should be persisted");
        assert_eq!(fp_zero.len(), 64);

        // Second sync with zero checkpoints is a no-op.
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);
        assert_eq!(
            store.sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY),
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
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 1);
        let fp_one = store
            .sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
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
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);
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
        assert!(store.sync_repo_sources(&repo_str).unwrap().indexed >= 1);
        let fp_two = store
            .sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .unwrap();
        assert_ne!(fp_two, fp_one);

        let hits = store.search("nebula migration", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess-cp-2");

        // 5) A checkpoint is found by a file it changed, which the hit names.
        let hits = store.search("tracked.txt", 10).unwrap();
        assert_eq!(hits.len(), 2);
        for hit in hits
            .iter()
            .chain(&search_readonly_if_exists(&repo_str, "tracked.txt", 10).unwrap())
        {
            assert_eq!(hit.file_path.as_deref(), Some("tracked.txt"));
            assert!(hit.snippet.contains("[[tracked.txt]]"), "{hit:?}");
        }
    }

    #[test]
    fn a_linked_worktree_searches_the_repositorys_ledger_and_index() {
        let (_dir, repo, repo_str) = init_git_repo_for_fts();
        let lanes = tempfile::tempdir().unwrap();
        let lane = lanes.path().canonicalize().unwrap().join("lane");
        let lane_str = lane.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["worktree", "add", "-b", "lane", &lane_str]);
        crate::test_support::trust_repo(&lane);
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-anchor".into()),
            action: "file.edit".into(),
            object: Some("src/auth.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let from_lane = search_repo_provenance(&lane_str, "auth.rs", 10).unwrap();
        assert_eq!(from_lane.len(), 1);
        assert_eq!(from_lane[0].session_id, "sess-anchor");
        assert_eq!(
            search_repo_provenance(&repo_str, "auth.rs", 10).unwrap(),
            from_lane
        );
        assert!(!lane.join(".devcouncil/transcript_fts.sqlite").exists());

        // Each checkout's checkpoints are read again only when its own change,
        // and one cannot replace the other's.
        let index_dir = tempfile::tempdir().unwrap();
        for (at, path, label) in [(&repo, &repo_str, "nebula"), (&lane, &lane_str, "quasar")] {
            capture_test_checkpoint(
                at,
                path,
                index_dir.path(),
                10_000_000,
                label,
                "sess-cp",
                label,
            );
        }
        let mut store = TranscriptFtsStore::open(&fts_db_path(&lane_str)).unwrap();
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 1);
        assert_eq!(store.sync_repo_sources(&lane_str).unwrap().indexed, 1);
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 0);
        assert_eq!(store.sync_repo_sources(&lane_str).unwrap().indexed, 0);
        for label in ["nebula", "quasar"] {
            assert_eq!(store.search(label, 10).unwrap().len(), 1, "{label}");
        }
    }

    #[test]
    fn a_long_ledger_is_indexed_over_several_searches_which_say_so() {
        let (_dir, _repo, repo_str) = init_git_repo_for_fts();
        for index in 0..5 {
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Human),
                action: "file.check".into(),
                object: Some(format!("src/f{index}.rs")),
                outcome: Some(ledger::Outcome::Ok),
                ..Default::default()
            });
        }
        let mut store = TranscriptFtsStore::open(&fts_db_path(&repo_str)).unwrap();

        let first = store
            .sync_repo_sources_at(&repo_str, &repo_str, 2, 2)
            .unwrap();
        assert_eq!(
            first,
            SyncOutcome {
                indexed: 4,
                backfill_pending: true
            }
        );
        assert!(store.search("f4.rs", 5).unwrap().is_empty());

        let second = store
            .sync_repo_sources_at(&repo_str, &repo_str, 2, 2)
            .unwrap();
        assert_eq!(
            second,
            SyncOutcome {
                indexed: 1,
                backfill_pending: false
            }
        );
        assert_eq!(store.search("f4.rs", 5).unwrap().len(), 1);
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
        assert_eq!(store.sync_state(LAST_LEDGER_ID_KEY), None);
        assert_eq!(store.sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY), None);

        // Dropping the failure trigger allows the subsequent sync to succeed and advance both watermarks.
        store
            .conn
            .execute_batch("DROP TRIGGER fail_fts_insert;")
            .unwrap();
        assert_eq!(store.sync_repo_sources(&repo_str).unwrap().indexed, 2);
        assert!(store.sync_state(LAST_LEDGER_ID_KEY).is_some());
        assert!(store
            .sync_state(LAST_TURN_CHECKPOINT_FINGERPRINT_KEY)
            .is_some());
        assert_eq!(store.search("atomic.rs", 10).unwrap().len(), 1);
    }

    #[test]
    fn index_docs_replaces_rows_whose_rowid_mapping_is_stale_or_missing() {
        let mut store = TranscriptFtsStore::open_in_memory().unwrap();
        let doc = |id: &str, body: &str| ProvenanceDoc {
            doc_id: id.into(),
            source_kind: "transcript".into(),
            session_id: "sess-1".into(),
            file_path: None,
            timestamp: "2026-11-28T00:00:00Z".into(),
            body: body.into(),
        };
        store
            .index_docs(&[
                doc("stale", "oldstale"),
                doc("missing", "oldmissing"),
                doc("bystander", "untouched"),
            ])
            .unwrap();
        // What an app version that does not know the map leaves behind.
        store
            .conn
            .execute_batch(
                "UPDATE fts_doc_rowids SET fts_rowid =
                     (SELECT rowid FROM provenance_fts WHERE doc_id = 'bystander')
                 WHERE doc_id = 'stale';
                 DELETE FROM fts_doc_rowids WHERE doc_id = 'missing';",
            )
            .unwrap();

        store
            .index_docs(&[doc("stale", "newstale"), doc("missing", "newmissing")])
            .unwrap();

        assert!(store.search("oldstale oldmissing", 10).unwrap().is_empty());
        assert_eq!(store.search("newstale newmissing", 10).unwrap().len(), 2);
        assert_eq!(store.search("untouched", 10).unwrap().len(), 1);
    }
}
