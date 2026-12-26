// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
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

/// Scrubs text through `dc_redact` + `ledger::redact` before disk persistence.
fn scrub_for_index(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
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
        let conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        count_fts(|metrics| metrics.opens += 1);
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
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
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            batches_since_checkpoint: 0,
            docs_since_checkpoint: 0,
        })
    }

    /// Upserts a batch of [`ProvenanceDoc`] records in a single transaction,
    /// scrubbing all text through `dc_redact`, and periodically runs a
    /// non-blocking `PRAGMA wal_checkpoint(PASSIVE)` (deferring blocking
    /// `TRUNCATE` checkpoints to idle trim and explicit maintenance).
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
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE doc_id = ?1")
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

                del_fts
                    .execute(params![doc.doc_id])
                    .map_err(|e| e.to_string())?;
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
                count += 1;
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
    let db = fts_db_path(repo_path);
    with_cached_store(&db, |store| {
        let _ = store.sync_repo_sources(repo_path);
        store.search(query, limit)
    })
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

    /// Whether this is the process `test` has to itself, where its body runs.
    /// Elsewhere it runs `test` in such a process, fails if that fails, and
    /// answers `false`. For the tests that compare the process-wide
    /// [`FtsMetrics`] exactly: stores used by tests beside them count too.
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
}
