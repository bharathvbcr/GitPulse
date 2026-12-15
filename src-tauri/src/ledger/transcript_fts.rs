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
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};

/// Default maximum search hits returned when caller omits `limit`.
pub const DEFAULT_FTS_LIMIT: usize = 30;
/// Hard cap on search results per query.
pub const MAX_FTS_LIMIT: usize = 200;
/// Maximum historical Claude JSONL transcript files scanned per backfill pass.
const MAX_BACKFILL_FILES: usize = 32;
/// Maximum tail bytes read from a single historical JSONL file during backfill.
const MAX_BACKFILL_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum body bytes stored per indexed Mavi turn document.
pub const MAX_TURN_BODY_BYTES: usize = 32 * 1024;
/// Bounded queue depth per repository FTS writer thread.
const FTS_WRITER_QUEUE_CAP: usize = 256;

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
        let conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(FTS_SCHEMA)
            .map_err(|e| format!("init FTS5 schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Opens an in-memory FTS5 store (useful for fast deterministic unit tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(FTS_SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self { conn })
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

        // 3) Bounded historical Claude JSONL transcripts for this repository.
        let claude_configs = crate::workbench::conversation::claude_config_dirs();
        let _ = self.collect_claude_transcript_docs(repo_path, &claude_configs.dirs, &mut docs);

        self.index_docs(&docs)
    }

    /// Scans historical Claude JSONL transcript files for `repo_path` under
    /// `config_dirs` and appends any new or updated turn documents to `docs`.
    /// Tracks `<mtime_ms>:<file_len>` in `fts_sync_state` so unchanged files
    /// are skipped without duplicate indexing.
    pub fn sync_claude_transcripts_in(
        &mut self,
        repo_path: &str,
        config_dirs: &[PathBuf],
    ) -> Result<usize, String> {
        let mut docs = Vec::new();
        self.collect_claude_transcript_docs(repo_path, config_dirs, &mut docs)?;
        self.index_docs(&docs)
    }

    fn collect_claude_transcript_docs(
        &mut self,
        repo_path: &str,
        config_dirs: &[PathBuf],
        docs: &mut Vec<ProvenanceDoc>,
    ) -> Result<(), String> {
        let repo = Path::new(repo_path);
        let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
        let mut encoded_names = Vec::new();
        for candidate in [&canon, &repo.to_path_buf()] {
            let encoded = crate::workbench::conversation::claude_project_dir_name(candidate);
            if !encoded.is_empty() && !encoded_names.contains(&encoded) {
                encoded_names.push(encoded);
            }
        }
        if encoded_names.is_empty() {
            return Ok(());
        }

        let mut candidates: Vec<(u64, u64, String, PathBuf)> = Vec::new();
        for dir in config_dirs {
            let projects = dir.join("projects");
            for project_name in &encoded_names {
                let project_dir = projects.join(project_name);
                let Ok(entries) = std::fs::read_dir(&project_dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if stem.is_empty() || stem.len() > 128 {
                        continue;
                    }
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if !meta.is_file() || meta.len() == 0 {
                        continue;
                    }
                    let mtime_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    candidates.push((mtime_ms, meta.len(), stem.to_ascii_lowercase(), path));
                }
            }
        }

        // Most recently modified transcripts first, bounded to MAX_BACKFILL_FILES.
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        let mut seen_sessions = std::collections::HashSet::new();
        let mut scanned = 0usize;

        for (mtime_ms, file_len, session_id, path) in candidates {
            if scanned >= MAX_BACKFILL_FILES {
                break;
            }
            if !seen_sessions.insert(session_id.clone()) {
                continue;
            }
            scanned += 1;

            let state_key = format!("claude_jsonl:{session_id}");
            let stamp = format!("{mtime_ms}:{file_len}");
            let prev: Option<String> = self
                .conn
                .query_row(
                    "SELECT value FROM fts_sync_state WHERE key = ?1",
                    params![state_key],
                    |row| row.get(0),
                )
                .ok();
            if prev.as_deref() == Some(stamp.as_str()) {
                continue;
            }

            let Ok(text) = read_bounded_jsonl_tail(&path, MAX_BACKFILL_BYTES) else {
                continue;
            };
            let fallback_ts = crate::ledger::ids::iso8601_utc(mtime_ms);
            let parsed = extract_jsonl_turn_docs(&session_id, &text, &fallback_ts);
            docs.extend(parsed);

            let _ = self.conn.execute(
                "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![state_key, stamp],
            );
        }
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
                    snippet(provenance_fts, 5, '[[', ']]', '…', 20),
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

fn read_bounded_jsonl_tail(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let cut = len > max_bytes;
    if cut {
        file.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    if cut {
        Ok(text
            .split_once('\n')
            .map(|(_, rest)| rest.to_owned())
            .unwrap_or_default())
    } else {
        Ok(text.into_owned())
    }
}

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

/// Extracts turn-level [`ProvenanceDoc`] records (`source_kind = "mavi_transcript"`)
/// from a Claude JSONL transcript file.
fn extract_jsonl_turn_docs(
    session_id: &str,
    jsonl_text: &str,
    fallback_timestamp: &str,
) -> Vec<ProvenanceDoc> {
    let mut docs = Vec::new();
    let mut turn: u32 = 0;
    let mut cur_user = String::new();
    let mut cur_assistant: Vec<String> = Vec::new();
    let mut cur_ts = fallback_timestamp.to_owned();

    let flush_turn = |docs: &mut Vec<ProvenanceDoc>,
                      turn: u32,
                      user: &mut String,
                      assistant: &mut Vec<String>,
                      ts: &str| {
        if turn == 0 {
            return;
        }
        let u = user.trim();
        let a = assistant.join("\n").trim().to_owned();
        if u.is_empty() && a.is_empty() {
            user.clear();
            assistant.clear();
            return;
        }
        let mut combined = String::new();
        if !u.is_empty() {
            combined.push_str("User: ");
            combined.push_str(u);
        }
        if !a.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str("Assistant: ");
            combined.push_str(&a);
        }
        docs.push(ProvenanceDoc {
            doc_id: format!("mavi:{session_id}:t{turn}"),
            source_kind: "mavi_transcript".to_owned(),
            session_id: session_id.to_owned(),
            file_path: Some(format!("turn:{turn}")),
            timestamp: ts.to_owned(),
            body: truncate_utf8_bytes(&combined, MAX_TURN_BODY_BYTES),
        });
        user.clear();
        assistant.clear();
    };

    for raw_line in jsonl_text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let kind = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "user" => {
                if entry.get("isMeta").and_then(Value::as_bool) == Some(true)
                    || entry.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                let Some(content) = entry.pointer("/message/content") else {
                    continue;
                };
                let user_text = match content {
                    Value::String(s) => s.trim().to_owned(),
                    Value::Array(blocks) => {
                        if blocks
                            .iter()
                            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        {
                            continue;
                        }
                        blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                            .filter_map(|b| b.get("text").and_then(Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                    _ => continue,
                };
                if user_text.is_empty() || user_text.starts_with("[Request interrupted") {
                    continue;
                }
                flush_turn(&mut docs, turn, &mut cur_user, &mut cur_assistant, &cur_ts);
                turn += 1;
                cur_user = truncate_utf8_bytes(&user_text, MAX_TURN_BODY_BYTES / 2);
                cur_ts = entry
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| fallback_timestamp.to_owned());
            }
            "assistant" => {
                let Some(blocks) = entry.pointer("/message/content").and_then(Value::as_array)
                else {
                    continue;
                };
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) != Some("text") {
                        continue;
                    }
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        let clean = text.trim();
                        if !clean.is_empty() {
                            cur_assistant.push(clean.to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush_turn(&mut docs, turn, &mut cur_user, &mut cur_assistant, &cur_ts);
    docs
}

enum FtsWriterJob {
    Doc(ProvenanceDoc),
    SyncRepo(String),
    #[cfg(test)]
    Barrier(mpsc::Sender<()>),
}

fn fts_writer_registry() -> &'static Mutex<HashMap<PathBuf, mpsc::SyncSender<FtsWriterJob>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, mpsc::SyncSender<FtsWriterJob>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn writer_sender_for(repo_path: &str) -> Option<mpsc::SyncSender<FtsWriterJob>> {
    let db_path = fts_db_path(repo_path);
    let mut map = fts_writer_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = map.get(&db_path) {
        return Some(existing.clone());
    }
    let (tx, rx) = mpsc::sync_channel::<FtsWriterJob>(FTS_WRITER_QUEUE_CAP);
    let worker_db = db_path.clone();
    let spawned = crate::supervisor::spawn_one_of_many("fts-writer", "mavi", move || {
        fts_writer_loop(worker_db, rx);
    });
    if spawned.is_err() {
        return None;
    }
    map.insert(db_path, tx.clone());
    Some(tx)
}

fn fts_writer_loop(db_path: PathBuf, rx: mpsc::Receiver<FtsWriterJob>) {
    let mut store: Option<TranscriptFtsStore> = None;
    while let Ok(first) = rx.recv() {
        let mut docs: Vec<ProvenanceDoc> = Vec::new();
        let mut sync_repos: Vec<String> = Vec::new();
        #[cfg(test)]
        let mut barriers: Vec<mpsc::Sender<()>> = Vec::new();

        let mut take_job = |job: FtsWriterJob| -> usize {
            match job {
                FtsWriterJob::Doc(doc) => docs.push(doc),
                FtsWriterJob::SyncRepo(repo) => {
                    if !sync_repos.contains(&repo) {
                        sync_repos.push(repo);
                    }
                }
                #[cfg(test)]
                FtsWriterJob::Barrier(done) => barriers.push(done),
            }
            docs.len()
        };
        let mut count = take_job(first);
        while count < 64 {
            let Ok(next) = rx.try_recv() else {
                break;
            };
            count = take_job(next);
        }

        if store.is_none() {
            match TranscriptFtsStore::open(&db_path) {
                Ok(opened) => store = Some(opened),
                Err(_) => {
                    #[cfg(test)]
                    for b in barriers {
                        let _ = b.send(());
                    }
                    continue;
                }
            }
        }
        if let Some(s) = store.as_mut() {
            if !docs.is_empty() {
                let _ = s.index_docs(&docs);
            }
            for repo in sync_repos {
                let _ = s.sync_repo_sources(&repo);
            }
        }
        #[cfg(test)]
        for b in barriers {
            let _ = b.send(());
        }
    }
}

/// Enqueues a single Mavi turn document for serialized off-thread FTS5 indexing
/// into `repo_path`'s `.devcouncil/transcript_fts.sqlite`. Never blocks the
/// caller (such as `session.rs`'s processor thread).
pub fn enqueue_mavi_turn_doc(repo_path: &str, doc: ProvenanceDoc) {
    if repo_path.trim().is_empty() {
        return;
    }
    if let Some(tx) = writer_sender_for(repo_path) {
        let _ = tx.try_send(FtsWriterJob::Doc(doc));
    }
}

/// Enqueues a bounded background backfill of ledger events, turn checkpoints,
/// and historical Claude JSONL transcripts for `repo_path` on the serialized
/// per-repo FTS writer thread.
pub fn enqueue_repo_backfill(repo_path: &str) {
    if repo_path.trim().is_empty() {
        return;
    }
    if let Some(tx) = writer_sender_for(repo_path) {
        let _ = tx.try_send(FtsWriterJob::SyncRepo(repo_path.to_owned()));
    }
}

/// Waits for all queued FTS writer jobs for `repo_path` to finish (tests only).
#[cfg(test)]
pub fn flush_fts_writer_for_test(repo_path: &str) {
    if let Some(tx) = writer_sender_for(repo_path) {
        let (done_tx, done_rx) = mpsc::channel();
        if tx.send(FtsWriterJob::Barrier(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(std::time::Duration::from_secs(10));
        }
    }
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
    fn backfills_historical_claude_jsonl_transcripts_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_canon = repo.canonicalize().unwrap();
        let repo_str = repo_canon.to_string_lossy().into_owned();

        let claude_cfg = dir.path().join("claude-cfg");
        let project_name = crate::workbench::conversation::claude_project_dir_name(&repo_canon);
        let project_dir = claude_cfg.join("projects").join(project_name);
        std::fs::create_dir_all(&project_dir).unwrap();

        let conv_id = "11111111-2222-3333-4444-555555555555";
        let transcript_path = project_dir.join(format!("{conv_id}.jsonl"));
        let jsonl = [
            r#"{"type":"user","timestamp":"2026-12-01T10:00:00Z","message":{"role":"user","content":"Why did the websocket reconnect fail?"}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The handshake missed the keepalive header."}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-01T10:05:00Z","message":{"role":"user","content":"Please add exponential backoff."}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Added bounded exponential backoff in ssh.rs."}]}}"#,
        ]
        .join("\n");
        std::fs::write(&transcript_path, jsonl).unwrap();

        let db_path = fts_db_path(&repo_str);
        let mut store = TranscriptFtsStore::open(&db_path).unwrap();
        let first_count = store
            .sync_claude_transcripts_in(&repo_str, std::slice::from_ref(&claude_cfg))
            .unwrap();
        assert_eq!(first_count, 2);

        // Repeat sync skips unchanged files and writes 0 duplicates.
        let second_count = store
            .sync_claude_transcripts_in(&repo_str, std::slice::from_ref(&claude_cfg))
            .unwrap();
        assert_eq!(second_count, 0);

        let hits = store.search("keepalive", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source_kind, "mavi_transcript");
        assert_eq!(hits[0].session_id, conv_id);
        assert_eq!(hits[0].file_path.as_deref(), Some("turn:1"));
        assert!(hits[0].snippet.contains("[[keepalive]]"));
    }

    #[test]
    fn off_thread_fts_writer_serializes_concurrent_turn_writes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        std::thread::scope(|scope| {
            for i in 0..8 {
                let r = &repo_str;
                scope.spawn(move || {
                    enqueue_mavi_turn_doc(
                        r,
                        ProvenanceDoc {
                            doc_id: format!("mavi:sess-{i}:t1"),
                            source_kind: "mavi_transcript".into(),
                            session_id: format!("sess-{i}"),
                            file_path: Some("turn:1".into()),
                            timestamp: "2026-12-15T12:00:00Z".into(),
                            body: format!(
                                "User: check worker {i}\nAssistant: verified concurrency_token_{i}"
                            ),
                        },
                    );
                });
            }
        });
        flush_fts_writer_for_test(&repo_str);

        let db = fts_db_path(&repo_str);
        let store = TranscriptFtsStore::open(&db).unwrap();
        for i in 0..8 {
            let hits = store.search(&format!("concurrency_token_{i}"), 5).unwrap();
            assert_eq!(hits.len(), 1, "missing turn doc for worker {i}");
            assert_eq!(hits[0].session_id, format!("sess-{i}"));
        }
    }
}
