// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A stored full-text index of the Claude Code and Codex conversations saved
//! for one checkout, those started outside Waylode included.
//!
//! **Off by default.** Nothing here reads a conversation or opens the index
//! unless the person turned on `mavi_conversation_index`, which every entry
//! point asks here, in the host. Turning it off in Settings deletes the index
//! ([`delete_index`]). The search that needs no index is
//! [`super::message_search`].
//!
//! What is read, and only when the person opens the list of saved sessions:
//! - Claude Code: `<config>/projects/<checkout>/<uuid>.jsonl`, where `<config>`
//!   is `CLAUDE_CONFIG_DIR` or `~/.claude`. Other account folders are left out.
//! - Codex: the rollouts under its sessions folder. They are not filed by
//!   checkout, so the first line of each is read to tell; one from another
//!   checkout is noted (its path and folder) and read no further.
//!
//! The agents' files are only read. Each title and body goes through
//! [`crate::ledger::redact::full_text`] and a size bound before it is stored,
//! in one SQLite file only this user can read.

use super::history::MAX_READ_BYTES;
use super::session::MaviBackend;
use crate::ledger::redact;
use crate::workbench::conversation::claude_project_dir_name;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock, TryLockError};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Maximum number of transcript files scanned in one sync pass.
const MAX_SCAN_FILES: usize = 4_096;
/// Maximum number of directories visited per backend root.
const MAX_SCAN_DIRS: usize = 4_096;
/// How long one pass may read. Checked between two files; the next pass goes on
/// where this one stopped, newest conversations first.
const TIME_LIMIT: Duration = Duration::from_secs(30);
/// The first line of a Codex rollout, which holds the agent's instructions.
const MAX_HEAD_BYTES: u64 = 1024 * 1024;
/// Maximum indexed body bytes stored per session in FTS5.
const MAX_INDEXED_BODY_BYTES: usize = 512 * 1024;
/// Maximum title character length stored per session.
const MAX_TITLE_CHARS: usize = 120;
const MAX_QUERY_CHARS: usize = 200;
/// Default discovery limit.
const DEFAULT_DISCOVER_LIMIT: usize = 100;
/// Hard discovery limit.
const MAX_DISCOVER_LIMIT: usize = 500;
/// Default search limit.
const DEFAULT_SEARCH_LIMIT: usize = 50;
/// Hard search limit.
const MAX_SEARCH_LIMIT: usize = 200;

pub(crate) const INDEX_FILE: &str = "mavi-transcript-index.sqlite";
const OFF: &str = "The conversation index is off. Turn it on in Settings → Agents.";

/// `PRAGMA user_version` of [`SCHEMA_SQL`]. An index of another version is
/// built again: it holds nothing the transcripts do not.
const SCHEMA_VERSION: i64 = 1;
/// `mavi_indexed_files.state`: its text is in the index.
const INDEXED: &str = "indexed";
/// Nothing in the file to index. Kept, so it is not read again until it changes.
const EMPTY: &str = "empty";
/// Another checkout's conversation, of which nothing else is stored.
const ELSEWHERE: &str = "elsewhere";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS mavi_indexed_files (
    source_path   TEXT PRIMARY KEY,
    backend       TEXT NOT NULL,
    state         TEXT NOT NULL,
    resume_id     TEXT NOT NULL,
    repo_root     TEXT,
    title         TEXT NOT NULL,
    model         TEXT,
    mtime_ms      INTEGER NOT NULL,
    file_size     INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    turn_count    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mavi_indexed_updated
    ON mavi_indexed_files(updated_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_mavi_indexed_backend
    ON mavi_indexed_files(backend, updated_at_ms DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS mavi_transcript_fts USING fts5(
    source_path UNINDEXED,
    title,
    body,
    tokenize='unicode61'
);
"#;

/// Request payload for `cmd_mavi_discover_sessions`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaviDiscoverSessionsRequest {
    pub repo_path: String,
    #[serde(default)]
    pub backend: Option<MaviBackend>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// Read the transcripts that are new or changed first. Left out, only the
    /// index is asked.
    #[serde(default)]
    pub refresh: bool,
}

/// Request payload for `cmd_mavi_search_sessions`, which reads no transcript.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaviSearchSessionsRequest {
    pub query: String,
    pub repo_path: String,
    #[serde(default)]
    pub backend: Option<MaviBackend>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// A conversation saved on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviDiscoveredSession {
    pub resume_id: String,
    pub backend: MaviBackend,
    pub repo_root: Option<String>,
    pub title: String,
    pub source_path: String,
    pub updated_at_ms: u64,
    pub turn_count: u32,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviDiscoveredSessions {
    /// Newest first.
    pub sessions: Vec<MaviDiscoveredSession>,
    /// The refresh did not get to every transcript: there may be more.
    pub partial: bool,
}

/// A ranked FTS5 search hit across indexed transcripts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviSessionSearchHit {
    pub resume_id: String,
    pub backend: MaviBackend,
    pub repo_root: Option<String>,
    pub title: String,
    pub source_path: String,
    pub updated_at_ms: u64,
    pub turn_count: u32,
    pub model: Option<String>,
    pub snippet: String,
    pub score: f64,
}

/// Summary of work performed during an incremental sync pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub indexed: usize,
    pub skipped: usize,
    pub removed: usize,
    /// A folder or a file could not be read, or the pass stopped early.
    pub partial: bool,
}

/// The checkout whose conversations are wanted, and where agents keep them.
#[derive(Debug, Clone, Default)]
pub struct ScanScope {
    /// The checkout, spelled as an agent that ran in it records it.
    pub root: String,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_sessions_root: Option<PathBuf>,
}

impl ScanScope {
    fn from_env(root: String) -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            root,
            claude_config_dir: var("CLAUDE_CONFIG_DIR").or_else(|| {
                var("HOME")
                    .or_else(|| var("USERPROFILE"))
                    .map(|home| home.join(".claude"))
            }),
            codex_sessions_root: crate::ingest::codex_sessions_root(),
        }
    }
}

#[derive(Debug, Clone)]
struct DiscoveredFile {
    path: PathBuf,
    source_path: String,
    backend: MaviBackend,
    mtime_ms: u64,
    file_size: u64,
}

/// What one look at the folders found.
#[derive(Debug, Default)]
struct Scan {
    files: Vec<DiscoveredFile>,
    /// The folders that were listed whole: a file of theirs that is not in
    /// `files` is gone.
    listed: Vec<PathBuf>,
    /// Some folder could not be listed whole.
    partial: bool,
}

#[derive(Debug, Clone)]
struct ParsedTranscript {
    resume_id: String,
    title: String,
    body: String,
    updated_at_ms: u64,
    turn_count: u32,
    model: Option<String>,
}

struct Watermark {
    mtime_ms: u64,
    file_size: u64,
    state: String,
    repo_root: Option<String>,
}

/// Incremental WAL-mode SQLite FTS5 index of saved conversations.
pub struct TranscriptIndex {
    conn: Connection,
}

impl TranscriptIndex {
    /// Opens or creates the index at `db_path`, private to this user.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create transcript index dir: {e}"))?;
        }
        make_private(db_path)?;
        narrow_existing(db_path)?;
        let conn =
            Connection::open(db_path).map_err(|e| format!("open transcript index db: {e}"))?;
        Self::init(conn, true)
    }

    /// Opens the index for a question. `None` when there is none: asking does
    /// not create it.
    fn open_existing(db_path: &Path) -> Result<Option<Self>, String> {
        if !db_path.exists() {
            return Ok(None);
        }
        narrow_existing(db_path)?;
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open transcript index db: {e}"))?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")
            .map_err(|e| format!("configure transcript index pragmas: {e}"))?;
        // One another build made, or that is still being made, has no answer.
        if schema_version(&conn)? != SCHEMA_VERSION {
            return Ok(None);
        }
        Ok(Some(Self { conn }))
    }

    /// Opens an in-memory index (used for fast deterministic tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("open in-memory transcript index: {e}"))?;
        Self::init(conn, false)
    }

    fn init(conn: Connection, wal: bool) -> Result<Self, String> {
        // `secure_delete`: text of a conversation that was deleted is
        // overwritten, not left in a free page.
        let pragmas = if wal {
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA secure_delete = ON;
             PRAGMA temp_store = MEMORY;"
        } else {
            "PRAGMA temp_store = MEMORY;"
        };
        conn.execute_batch(pragmas)
            .map_err(|e| format!("configure transcript index pragmas: {e}"))?;
        if schema_version(&conn)? != SCHEMA_VERSION {
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 DROP TABLE IF EXISTS mavi_transcript_fts;
                 DROP TABLE IF EXISTS mavi_indexed_files;
                 {SCHEMA_SQL}
                 PRAGMA user_version = {SCHEMA_VERSION};
                 COMMIT;"
            ))
            .map_err(|e| format!("init transcript index schema: {e}"))?;
        }
        Ok(Self { conn })
    }

    /// Indexes the new and changed conversations of `scope`, and removes those
    /// whose files are gone. `go_on` is asked before each file is read; each
    /// file is stored by itself, so a pass that stops keeps what it did.
    pub fn sync(
        &mut self,
        scope: &ScanScope,
        go_on: &dyn Fn() -> bool,
    ) -> Result<SyncStats, String> {
        let scan = scan_files(scope);
        let existing = self.load_watermarks()?;
        let mut stats = SyncStats {
            partial: scan.partial,
            ..SyncStats::default()
        };

        let seen: std::collections::HashSet<&str> =
            scan.files.iter().map(|f| f.source_path.as_str()).collect();
        for path in existing.keys() {
            let gone = !seen.contains(path.as_str())
                && scan
                    .listed
                    .iter()
                    .any(|dir| Path::new(path).starts_with(dir));
            if gone {
                self.remove(path)?;
                stats.removed += 1;
            }
        }

        for file in &scan.files {
            if let Some(known) = existing.get(&file.source_path) {
                // One set aside as another checkout's may be this one's.
                let wanted = known.state == ELSEWHERE
                    && known.repo_root.as_deref() == Some(scope.root.as_str());
                if known.mtime_ms == file.mtime_ms && known.file_size == file.file_size && !wanted {
                    stats.skipped += 1;
                    continue;
                }
            }
            if !go_on() {
                stats.partial = true;
                break;
            }
            match read_transcript(file, &scope.root) {
                Ok(Transcript::Text(parsed)) => {
                    self.store(file, INDEXED, Some(scope.root.as_str()), Some(&parsed))?;
                    stats.indexed += 1;
                }
                Ok(Transcript::Empty) => {
                    self.store(file, EMPTY, Some(scope.root.as_str()), None)?
                }
                Ok(Transcript::Elsewhere(cwd)) => {
                    self.store(file, ELSEWHERE, cwd.as_deref(), None)?
                }
                // Not stored, so the next pass tries again.
                Err(_) => stats.partial = true,
            }
        }
        Ok(stats)
    }

    fn remove(&mut self, source_path: &str) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin transcript index tx: {e}"))?;
        for table in ["mavi_indexed_files", "mavi_transcript_fts"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE source_path = ?1"),
                params![source_path],
            )
            .map_err(|e| format!("delete stale row: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("commit transcript index tx: {e}"))
    }

    /// Replaces what is kept of `file`; its text only when there is `parsed`.
    fn store(
        &mut self,
        file: &DiscoveredFile,
        state: &str,
        repo_root: Option<&str>,
        parsed: Option<&ParsedTranscript>,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin transcript index tx: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO mavi_indexed_files (
                source_path, backend, state, resume_id, repo_root, title, model,
                mtime_ms, file_size, updated_at_ms, turn_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                file.source_path,
                backend_to_str(file.backend),
                state,
                parsed.map_or("", |p| p.resume_id.as_str()),
                repo_root,
                parsed.map_or("", |p| p.title.as_str()),
                parsed.and_then(|p| p.model.as_deref()),
                file.mtime_ms as i64,
                file.file_size as i64,
                parsed.map_or(file.mtime_ms, |p| p.updated_at_ms) as i64,
                parsed.map_or(0, |p| i64::from(p.turn_count)),
            ],
        )
        .map_err(|e| format!("upsert indexed file metadata: {e}"))?;
        tx.execute(
            "DELETE FROM mavi_transcript_fts WHERE source_path = ?1",
            params![file.source_path],
        )
        .map_err(|e| format!("clear prior fts row: {e}"))?;
        if let Some(parsed) = parsed {
            tx.execute(
                "INSERT INTO mavi_transcript_fts (source_path, title, body) VALUES (?1, ?2, ?3)",
                params![file.source_path, parsed.title, parsed.body],
            )
            .map_err(|e| format!("insert fts row: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("commit transcript index tx: {e}"))
    }

    /// Indexes a redacted, read-only imported session archive so Mavi search
    /// can find it without resuming any external agent process.
    ///
    /// Returns `Ok(true)` if inserted or `Ok(false)` if an archive with the
    /// same `source_path` already exists.
    pub fn upsert_imported_archive(
        &mut self,
        source_path: &str,
        resume_id: &str,
        repo_root: Option<&str>,
        title: &str,
        body: &str,
        updated_at_ms: u64,
        turn_count: u32,
        model: Option<&str>,
    ) -> Result<bool, String> {
        let already: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM mavi_indexed_files WHERE source_path = ?1)",
                params![source_path],
                |row| row.get(0),
            )
            .map_err(|e| format!("check imported archive: {e}"))?;
        if already {
            return Ok(false);
        }
        let clean_title: String = redact::full_text(title)
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect();
        let clean_body_full = redact::full_text(body);
        let mut end = clean_body_full.len().min(MAX_INDEXED_BODY_BYTES);
        while end > 0 && !clean_body_full.is_char_boundary(end) {
            end -= 1;
        }
        let clean_body = &clean_body_full[..end];
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin imported archive tx: {e}"))?;
        tx.execute(
            "INSERT INTO mavi_indexed_files (
                source_path, backend, state, resume_id, repo_root, title, model,
                mtime_ms, file_size, updated_at_ms, turn_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                source_path,
                backend_to_str(MaviBackend::Claude),
                INDEXED,
                resume_id,
                repo_root,
                clean_title,
                model,
                updated_at_ms as i64,
                clean_body.len() as i64,
                updated_at_ms as i64,
                i64::from(turn_count),
            ],
        )
        .map_err(|e| format!("insert imported archive metadata: {e}"))?;
        tx.execute(
            "INSERT INTO mavi_transcript_fts (source_path, title, body) VALUES (?1, ?2, ?3)",
            params![source_path, clean_title, clean_body],
        )
        .map_err(|e| format!("insert imported archive fts: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit imported archive tx: {e}"))?;
        Ok(true)
    }

    fn load_watermarks(&self) -> Result<HashMap<String, Watermark>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT source_path, mtime_ms, file_size, state, repo_root FROM mavi_indexed_files",
            )
            .map_err(|e| format!("prepare watermark query: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Watermark {
                        mtime_ms: row.get::<_, i64>(1)?.max(0) as u64,
                        file_size: row.get::<_, i64>(2)?.max(0) as u64,
                        state: row.get(3)?,
                        repo_root: row.get(4)?,
                    },
                ))
            })
            .map_err(|e| format!("query watermarks: {e}"))?;
        let mut out = HashMap::new();
        for row in rows {
            let (path, wm) = row.map_err(|e| format!("read watermark row: {e}"))?;
            out.insert(path, wm);
        }
        Ok(out)
    }

    /// The indexed sessions of the checkout `root`, newest first.
    pub fn discover(
        &self,
        root: &str,
        backend: Option<MaviBackend>,
        limit: Option<usize>,
    ) -> Result<Vec<MaviDiscoveredSession>, String> {
        let limit = limit
            .unwrap_or(DEFAULT_DISCOVER_LIMIT)
            .clamp(1, MAX_DISCOVER_LIMIT) as i64;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT resume_id, backend, repo_root, title, source_path,
                        updated_at_ms, turn_count, model
                 FROM mavi_indexed_files
                 WHERE state = 'indexed'
                   AND repo_root = ?1
                   AND (?2 IS NULL OR backend = ?2)
                 ORDER BY updated_at_ms DESC, source_path ASC
                 LIMIT ?3",
            )
            .map_err(|e| format!("prepare discover query: {e}"))?;

        let rows = stmt
            .query_map(params![root, backend.map(backend_to_str), limit], |row| {
                let backend_str: String = row.get(1)?;
                Ok(MaviDiscoveredSession {
                    resume_id: row.get(0)?,
                    backend: backend_from_str(&backend_str),
                    repo_root: row.get(2)?,
                    title: row.get(3)?,
                    source_path: row.get(4)?,
                    updated_at_ms: row.get::<_, i64>(5)?.max(0) as u64,
                    turn_count: row.get::<_, i64>(6)?.max(0) as u32,
                    model: row.get(7)?,
                })
            })
            .map_err(|e| format!("execute discover query: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read discover row: {e}"))?);
        }
        Ok(out)
    }

    /// Runs a ranked FTS5 search across the indexed transcripts of `root`, with
    /// highlighted snippets.
    pub fn search(
        &self,
        query: &str,
        root: &str,
        backend: Option<MaviBackend>,
        limit: Option<usize>,
    ) -> Result<Vec<MaviSessionSearchHit>, String> {
        let terms = tokenize_query(query);
        let Some(and_expr) = build_fts5_match_expr(&terms, false) else {
            return Ok(Vec::new());
        };
        let limit = limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let backend = backend.map(backend_to_str);

        let hits = self.run_fts_query(&and_expr, root, backend, limit)?;
        if !hits.is_empty() {
            return Ok(hits);
        }
        if let Some(or_expr) = build_fts5_match_expr(&terms, true) {
            if or_expr != and_expr {
                return self.run_fts_query(&or_expr, root, backend, limit);
            }
        }
        Ok(hits)
    }

    fn run_fts_query(
        &self,
        match_expr: &str,
        root: &str,
        backend: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MaviSessionSearchHit>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.resume_id,
                        f.backend,
                        f.repo_root,
                        f.title,
                        f.source_path,
                        f.updated_at_ms,
                        f.turn_count,
                        f.model,
                        snippet(mavi_transcript_fts, 2, '[[', ']]', '…', 20) AS body_snippet,
                        bm25(mavi_transcript_fts, 0.0, 2.0, 1.0) AS rank_score
                 FROM mavi_transcript_fts
                 JOIN mavi_indexed_files f
                   ON f.source_path = mavi_transcript_fts.source_path
                 WHERE mavi_transcript_fts MATCH ?1
                   AND f.repo_root = ?2
                   AND (?3 IS NULL OR f.backend = ?3)
                 ORDER BY rank_score ASC, f.updated_at_ms DESC
                 LIMIT ?4",
            )
            .map_err(|e| format!("prepare fts search query: {e}"))?;

        let rows = stmt
            .query_map(params![match_expr, root, backend, limit as i64], |row| {
                let backend_str: String = row.get(1)?;
                let title: String = row.get(3)?;
                let raw_snippet: String = row.get(8)?;
                let bm25_score: f64 = row.get(9)?;
                let snippet = if raw_snippet.trim().is_empty() {
                    title.clone()
                } else {
                    raw_snippet
                };
                Ok(MaviSessionSearchHit {
                    resume_id: row.get(0)?,
                    backend: backend_from_str(&backend_str),
                    repo_root: row.get(2)?,
                    title,
                    source_path: row.get(4)?,
                    updated_at_ms: row.get::<_, i64>(5)?.max(0) as u64,
                    turn_count: row.get::<_, i64>(6)?.max(0) as u32,
                    model: row.get(7)?,
                    snippet,
                    // SQLite bm25() is more negative for better matches; negate for intuitive positive score.
                    score: -bm25_score,
                })
            })
            .map_err(|e| format!("execute fts search query: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read fts search row: {e}"))?);
        }
        Ok(out)
    }
}

fn schema_version(conn: &Connection) -> Result<i64, String> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| format!("read transcript index version: {e}"))
}

/// The database and the two files SQLite keeps beside it.
fn index_files(db_path: &Path) -> [PathBuf; 3] {
    let beside = |suffix: &str| {
        let mut name = db_path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    [db_path.to_path_buf(), beside("-wal"), beside("-shm")]
}

/// Makes those of [`index_files`] that are there private. SQLite gives `-wal`
/// and `-shm` the mode of the database, so new ones follow it.
fn narrow_existing(db_path: &Path) -> Result<(), String> {
    for file in index_files(db_path) {
        if file.exists() {
            make_private(&file)?;
        }
    }
    Ok(())
}

/// Leaves a file that is private already unopened: closing a descriptor of it
/// would drop the locks another connection in this process holds.
fn make_private(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o777 == 0o600)
        {
            return Ok(());
        }
    }
    crate::fs_entry::precreate_private_file(path)
}

/// One pass at a time. Held by [`delete_index`] too, so no pass writes to an
/// index that is being deleted.
static SYNC: Mutex<()> = Mutex::new(());
/// Counts the deletions: a pass that sees it change stops.
static STOPS: AtomicU64 = AtomicU64::new(0);
/// Read while a question has the index open, and written by [`delete_at`], after
/// [`SYNC`]: Windows does not delete a file that is open.
static OPEN: RwLock<()> = RwLock::new(());

fn index_path() -> Option<PathBuf> {
    Some(crate::path_layout::state_dir()?.join(INDEX_FILE))
}

/// The person's choice, asked before anything is opened or read.
fn allowed() -> Result<PathBuf, String> {
    if !crate::tool_config::mavi_conversation_index() {
        return Err(OFF.into());
    }
    index_path().ok_or_else(|| "Could not determine Waylode's state folder.".to_owned())
}

/// The checkout that holds `repo_path`, spelled as an agent records it.
fn checkout(repo_path: &str) -> Result<String, String> {
    let root = super::worktree_root(repo_path)?;
    Ok(crate::engine::process::plain_path_text(
        &root.to_string_lossy(),
    ))
}

/// Whether the pass was partial. One that is already running is left to it.
fn refresh(db_path: &Path, scope: &ScanScope) -> Result<bool, String> {
    let stops = STOPS.load(Ordering::Acquire);
    let _one = match SYNC.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return Ok(true),
    };
    // Again, now that a deletion would wait: it may have been turned off since.
    allowed()?;
    let until = Instant::now() + TIME_LIMIT;
    let mut index = TranscriptIndex::open(db_path)?;
    let stats = index.sync(scope, &|| {
        Instant::now() < until && STOPS.load(Ordering::Acquire) == stops
    })?;
    Ok(stats.partial)
}

/// Asks the index at `db_path`, which is not deleted meanwhile. The empty answer
/// when there is none.
fn ask_index<T: Default>(
    db_path: &Path,
    question: impl FnOnce(&TranscriptIndex) -> Result<T, String>,
) -> Result<T, String> {
    let _open = OPEN.read().unwrap_or_else(|p| p.into_inner());
    match TranscriptIndex::open_existing(db_path)? {
        Some(index) => question(&index),
        None => Ok(T::default()),
    }
}

/// Top-level helper for `cmd_mavi_discover_sessions` (runs inside `off_thread`).
pub(crate) fn discover_sessions(
    req: MaviDiscoverSessionsRequest,
) -> Result<MaviDiscoveredSessions, String> {
    let db_path = allowed()?;
    let root = checkout(&req.repo_path)?;
    let partial = req.refresh && refresh(&db_path, &ScanScope::from_env(root.clone()))?;
    let sessions = ask_index(&db_path, |index| {
        index.discover(&root, req.backend, req.limit)
    })?;
    Ok(MaviDiscoveredSessions { sessions, partial })
}

/// Top-level helper for `cmd_mavi_search_sessions` (runs inside `off_thread`).
pub(crate) fn search_sessions(
    req: MaviSearchSessionsRequest,
) -> Result<Vec<MaviSessionSearchHit>, String> {
    let db_path = allowed()?;
    if req.query.chars().count() > MAX_QUERY_CHARS {
        return Err(format!("Search for at most {MAX_QUERY_CHARS} characters."));
    }
    let root = checkout(&req.repo_path)?;
    ask_index(&db_path, |index| {
        index.search(&req.query, &root, req.backend, req.limit)
    })
}

/// Deletes the index, whether or not it is on. Whether there was one.
pub(crate) fn delete_index() -> Result<bool, String> {
    index_path().map_or(Ok(false), |path| delete_at(&path))
}

fn delete_at(db_path: &Path) -> Result<bool, String> {
    STOPS.fetch_add(1, Ordering::AcqRel);
    let _one = SYNC.lock().unwrap_or_else(|p| p.into_inner());
    let _closed = OPEN.write().unwrap_or_else(|p| p.into_inner());
    let mut deleted = false;
    for file in index_files(db_path) {
        match std::fs::remove_file(&file) {
            Ok(()) => deleted = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Couldn't delete the conversation index ({}): {error}",
                    file.display()
                ))
            }
        }
    }
    Ok(deleted)
}

fn backend_to_str(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "acp",
        MaviBackend::Manvi => "manvi",
    }
}

/// Only [`scan_files`]'s two kinds are ever stored.
fn backend_from_str(s: &str) -> MaviBackend {
    match s {
        "codex" => MaviBackend::Codex,
        "acp" => MaviBackend::Acp,
        "manvi" => MaviBackend::Manvi,
        _ => MaviBackend::Claude,
    }
}

fn normalize_repo_root(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "/" {
        return "/".to_owned();
    }
    trimmed.trim_end_matches(['/', '\\']).to_owned()
}

fn file_watermark(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some((mtime_ms, meta.len()))
}

/// The transcripts that may be of `scope`, newest first.
fn scan_files(scope: &ScanScope) -> Scan {
    let mut scan = Scan::default();
    if let Some(config_dir) = &scope.claude_config_dir {
        let projects = config_dir.join("projects");
        let name = claude_project_dir_name(Path::new(&scope.root));
        scan_claude_project(&projects, &name, &mut scan);
    }
    if let Some(codex_root) = &scope.codex_sessions_root {
        scan_codex_root(codex_root, &mut scan);
    }
    scan.files
        .sort_by_key(|file| std::cmp::Reverse(file.mtime_ms));
    scan
}

fn push_file(path: PathBuf, backend: MaviBackend, scan: &mut Scan) {
    // Empty, or gone since the folder was listed.
    let Some((mtime_ms, file_size)) = file_watermark(&path) else {
        return;
    };
    scan.files.push(DiscoveredFile {
        source_path: path.to_string_lossy().into_owned(),
        path,
        backend,
        mtime_ms,
        file_size,
    });
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("jsonl")
}

/// Lists `<projects>/<name>/<uuid>.jsonl`, the conversations Claude Code saved
/// for one checkout. A link is not followed.
fn scan_claude_project(projects: &Path, name: &str, scan: &mut Scan) {
    let dir = projects.join(name);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Gone, or never there, only if the folder above it can be read.
            if std::fs::read_dir(projects).is_ok() {
                scan.listed.push(dir);
            }
            return;
        }
        Err(_) => {
            scan.partial = true;
            return;
        }
    };
    let mut whole = true;
    for entry in entries {
        if scan.files.len() >= MAX_SCAN_FILES {
            whole = false;
            break;
        }
        let Some((path, kind)) = entry
            .ok()
            .and_then(|e| Some((e.path(), e.file_type().ok()?)))
        else {
            whole = false;
            continue;
        };
        let named_by_id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(super::ssh::is_uuid);
        if kind.is_file() && is_jsonl(&path) && named_by_id {
            push_file(path, MaviBackend::Claude, scan);
        }
    }
    if whole {
        scan.listed.push(dir);
    } else {
        scan.partial = true;
    }
}

/// Lists `<codex_root>/YYYY/MM/DD/rollout-*.jsonl` (and direct `*.jsonl`),
/// newest days first. A link is not followed.
fn scan_codex_root(codex_root: &Path, scan: &mut Scan) {
    if !codex_root.exists() {
        return;
    }
    let mut pending = vec![(codex_root.to_path_buf(), 0u8)];
    let mut dirs_visited = 0usize;
    let mut whole = true;
    while let Some((dir, depth)) = pending.pop() {
        if dirs_visited >= MAX_SCAN_DIRS || scan.files.len() >= MAX_SCAN_FILES {
            whole = false;
            break;
        }
        dirs_visited += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            whole = false;
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries {
            if scan.files.len() >= MAX_SCAN_FILES {
                whole = false;
                break;
            }
            let Some((path, kind)) = entry
                .ok()
                .and_then(|e| Some((e.path(), e.file_type().ok()?)))
            else {
                whole = false;
                continue;
            };
            if kind.is_dir() && depth < 3 {
                subdirs.push((path, depth + 1));
            } else if kind.is_file() && is_jsonl(&path) {
                push_file(path, MaviBackend::Codex, scan);
            }
        }
        subdirs.sort();
        pending.extend(subdirs);
    }
    if whole {
        scan.listed.push(codex_root.to_path_buf());
    } else {
        scan.partial = true;
    }
}

/// Reads at most `MAX_READ_BYTES` from the tail of `path`, dropping a partial
/// first line when cut.
fn read_tail_bounded(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let cut = len > MAX_READ_BYTES;
    if cut {
        file.seek(SeekFrom::Start(len - MAX_READ_BYTES))?;
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(if cut {
        text.split_once('\n')
            .map(|(_, rest)| rest.to_owned())
            .unwrap_or_default()
    } else {
        text.into_owned()
    })
}

enum Transcript {
    Text(ParsedTranscript),
    /// Nobody said anything in it.
    Empty,
    /// It ran in another folder, when it says which.
    Elsewhere(Option<String>),
}

/// Reads one transcript, whose agent must have run in `root`.
fn read_transcript(file: &DiscoveredFile, root: &str) -> std::io::Result<Transcript> {
    let parsed = match file.backend {
        MaviBackend::Codex => {
            let head = read_codex_head(&file.path)?;
            if head.cwd.as_deref() != Some(root) {
                return Ok(Transcript::Elsewhere(head.cwd));
            }
            let text = read_tail_bounded(&file.path)?;
            parse_codex_transcript(&file.path, head, &text, file.mtime_ms)
        }
        _ => {
            let text = read_tail_bounded(&file.path)?;
            // Two folders can share a project name, so what the agent wrote down
            // decides. It may have moved to a folder inside the checkout.
            if let Some(cwd) = claude_cwd(&text) {
                if !Path::new(&cwd).starts_with(root) {
                    return Ok(Transcript::Elsewhere(Some(cwd)));
                }
            }
            parse_claude_transcript(&file.path, &text, file.mtime_ms)
        }
    };
    Ok(parsed.map_or(Transcript::Empty, Transcript::Text))
}

/// A field of `value` that holds words.
fn string_at(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn claude_cwd(text: &str) -> Option<String> {
    text.lines()
        .filter(|line| line.contains("\"cwd\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|entry| string_at(&entry, "cwd"))
        .map(|cwd| normalize_repo_root(&cwd))
}

fn push_bounded_text(body: &mut String, segment: &str) {
    let trimmed = segment.trim();
    if trimmed.is_empty() || body.len() >= MAX_INDEXED_BODY_BYTES {
        return;
    }
    if !body.is_empty() {
        body.push('\n');
    }
    let remaining = MAX_INDEXED_BODY_BYTES.saturating_sub(body.len());
    if trimmed.len() <= remaining {
        body.push_str(trimmed);
    } else {
        let mut end = remaining;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        body.push_str(&trimmed[..end]);
    }
}

fn derive_title(first_prompt: Option<&str>, fallback: &str) -> String {
    let raw = first_prompt
        .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or(fallback);
    let redacted = redact::full_text(raw);
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "Untitled session".to_owned();
    }
    if collapsed.chars().count() > MAX_TITLE_CHARS {
        let prefix: String = collapsed.chars().take(MAX_TITLE_CHARS - 1).collect();
        format!("{prefix}…")
    } else {
        collapsed
    }
}

fn extract_claude_user_text(entry: &Value) -> Option<String> {
    if entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        || entry.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = entry.pointer("/message/content")?;
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            if blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            {
                return None;
            }
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => return None,
    };
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("<command-")
        || trimmed.starts_with("<local-command")
        || trimmed.starts_with("<bash-")
        || trimmed.starts_with("Caveat:")
        || trimmed.starts_with("[Request interrupted")
    {
        return None;
    }
    Some(text)
}

fn extract_claude_assistant_text(entry: &Value) -> Option<String> {
    let content = entry.pointer("/message/content")?;
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

fn parse_claude_transcript(path: &Path, text: &str, mtime_ms: u64) -> Option<ParsedTranscript> {
    // Claude Code finds a conversation by its file's name. A forked one starts
    // with entries that still name the conversation it came from.
    let resume_id = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let mut model: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut body = String::new();
    let mut turn_count: u32 = 0;
    let mut updated_at_ms = mtime_ms;

    for raw in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(ts) = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(crate::ledger::ids::parse_event_time)
        {
            if ts > updated_at_ms {
                updated_at_ms = ts;
            }
        }
        match entry.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(prompt) = extract_claude_user_text(&entry) {
                    turn_count = turn_count.saturating_add(1);
                    if first_prompt.is_none() {
                        first_prompt = Some(prompt.clone());
                    }
                    push_bounded_text(&mut body, &prompt);
                }
            }
            Some("assistant") => {
                if model.is_none() {
                    model = entry
                        .pointer("/message/model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if let Some(reply) = extract_claude_assistant_text(&entry) {
                    push_bounded_text(&mut body, &reply);
                }
            }
            _ => {}
        }
    }

    if body.is_empty() && turn_count == 0 {
        return None;
    }

    Some(ParsedTranscript {
        title: derive_title(first_prompt.as_deref(), &resume_id),
        body: redact::full_text(&body),
        resume_id,
        updated_at_ms,
        turn_count,
        model,
    })
}

fn extract_codex_message_text(payload: &Value) -> Option<String> {
    if let Some(content) = payload.get("content") {
        match content {
            Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
            Value::Array(parts) => {
                let joined = parts
                    .iter()
                    .filter_map(|p| {
                        p.get("text")
                            .or_else(|| p.get("input_text"))
                            .or_else(|| p.get("output_text"))
                            .and_then(Value::as_str)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.trim().is_empty() {
                    return Some(joined);
                }
            }
            _ => {}
        }
    }
    payload
        .get("message")
        .or_else(|| payload.get("text"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn codex_resume_id_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    // rollout-2026-11-20T10-00-00-<uuid>
    if let Some(rest) = stem.strip_prefix("rollout-") {
        // The file name is not ours: the cut can fall inside a character.
        let candidate = rest.len().checked_sub(36).and_then(|cut| rest.get(cut..));
        if let Some(candidate) = candidate.filter(|text| super::ssh::is_uuid(text)) {
            return Some(candidate.to_ascii_lowercase());
        }
        return Some(rest.to_owned());
    }
    Some(stem.to_owned())
}

/// What a Codex rollout says of itself on its first line.
#[derive(Debug, Default)]
struct CodexHead {
    id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
}

fn read_codex_head(path: &Path) -> std::io::Result<CodexHead> {
    let file = std::fs::File::open(path)?;
    let mut line = Vec::new();
    BufReader::new(file.take(MAX_HEAD_BYTES)).read_until(b'\n', &mut line)?;
    let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
        return Ok(CodexHead::default());
    };
    let Some(meta) = entry
        .get("payload")
        .filter(|_| entry.get("type").and_then(Value::as_str) == Some("session_meta"))
    else {
        return Ok(CodexHead::default());
    };
    Ok(CodexHead {
        id: string_at(meta, "id"),
        cwd: string_at(meta, "cwd").map(|cwd| normalize_repo_root(&cwd)),
        model: string_at(meta, "model"),
    })
}

/// Codex writes its instructions and the environment as messages of the user.
fn is_codex_preamble(text: &str) -> bool {
    let text = text.trim_start();
    [
        "<environment_context>",
        "<user_instructions>",
        "# AGENTS.md instructions",
    ]
    .iter()
    .any(|start| text.starts_with(start))
}

fn parse_codex_transcript(
    path: &Path,
    head: CodexHead,
    text: &str,
    mtime_ms: u64,
) -> Option<ParsedTranscript> {
    let resume_id = head.id.or_else(|| codex_resume_id_from_filename(path))?;
    let mut model = head.model;
    let mut first_prompt: Option<String> = None;
    let mut body = String::new();
    let mut turn_count: u32 = 0;
    let mut updated_at_ms = mtime_ms;
    // A rollout can hold each message twice, as an event and as what was sent to
    // the model. The events are then the ones read.
    let has_events = text.contains("\"user_message\"");

    for raw in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(ts) = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(crate::ledger::ids::parse_event_time)
        {
            updated_at_ms = updated_at_ms.max(ts);
        }
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = entry.get("payload").unwrap_or(&Value::Null);
        let what = payload.get("type").and_then(Value::as_str).unwrap_or("");
        let role = match (kind, what) {
            ("turn_context", _) => {
                model = model.or_else(|| string_at(payload, "model"));
                continue;
            }
            ("response_item", "message") if !has_events => {
                payload.get("role").and_then(Value::as_str).unwrap_or("")
            }
            ("event_msg", "user_message") => "user",
            ("event_msg", "agent_message") if has_events => "assistant",
            _ => continue,
        };
        let Some(message) = extract_codex_message_text(payload) else {
            continue;
        };
        match role {
            "user" if !is_codex_preamble(&message) => {
                turn_count = turn_count.saturating_add(1);
                push_bounded_text(&mut body, &message);
                if first_prompt.is_none() {
                    first_prompt = Some(message);
                }
            }
            "assistant" => push_bounded_text(&mut body, &message),
            _ => {}
        }
    }

    if body.is_empty() && turn_count == 0 {
        return None;
    }

    Some(ParsedTranscript {
        title: derive_title(first_prompt.as_deref(), &resume_id),
        body: redact::full_text(&body),
        resume_id,
        updated_at_ms,
        turn_count,
        model,
    })
}

/// Splits user input into safe alphanumeric/underscore tokens for FTS5 MATCH.
fn tokenize_query(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens.truncate(16);
    tokens
}

/// Builds a syntax-safe FTS5 MATCH expression with quoted prefix tokens.
pub fn build_fts5_match_expr(tokens: &[String], any: bool) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let joiner = if any { " OR " } else { " AND " };
    let expr = tokens
        .iter()
        .map(|t| {
            let escaped = t.replace('"', "\"\"");
            format!("\"{escaped}\"*")
        })
        .collect::<Vec<_>>()
        .join(joiner);
    Some(expr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLAUDE_ID: &str = "11111111-2222-3333-4444-555555555555";
    const CODEX_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    #[test]
    fn a_codex_file_name_with_a_character_across_the_cut_is_read_whole() {
        let id = |name: &str| codex_resume_id_from_filename(Path::new(name));
        let across = format!("\u{e9}{}", "a".repeat(35));
        assert_eq!(across.len(), 37);
        assert_eq!(id(&format!("rollout-{across}.jsonl")), Some(across));
        let dated = format!(
            "rollout-2026-11-20T10-00-00-{}.jsonl",
            CODEX_ID.to_uppercase()
        );
        assert_eq!(id(&dated).as_deref(), Some(CODEX_ID));
        assert_eq!(id("rollout-\u{e9}.jsonl").as_deref(), Some("\u{e9}"));
    }

    fn write_claude_transcript(
        claude_dir: &Path,
        checkout: &str,
        session_id: &str,
        cwd: &str,
        user_msg: &str,
        assistant_msg: &str,
    ) -> PathBuf {
        let dir = claude_dir
            .join("projects")
            .join(claude_project_dir_name(Path::new(checkout)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{session_id}.jsonl"));
        let content = [
            json!({
                "type": "user",
                "sessionId": session_id,
                "cwd": cwd,
                "timestamp": "2026-12-20T10:00:00.000Z",
                "message": {"role": "user", "content": user_msg}
            })
            .to_string(),
            json!({
                "type": "assistant",
                "sessionId": session_id,
                "cwd": cwd,
                "timestamp": "2026-12-20T10:01:00.000Z",
                "message": {"model": "claude-sonnet-4-6", "content": [{"type": "text", "text": assistant_msg}]}
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn write_codex_transcript(
        codex_root: &Path,
        session_id: &str,
        cwd: &str,
        user_msg: &str,
        assistant_msg: &str,
    ) -> PathBuf {
        let dir = codex_root.join("2026").join("12").join("21");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-12-21T12-00-00-{session_id}.jsonl"));
        let content = [
            json!({
                "timestamp": "2026-12-21T12:00:00.000Z",
                "type": "session_meta",
                "payload": {"id": session_id, "cwd": cwd, "model": "gpt-5-codex"}
            })
            .to_string(),
            json!({
                "timestamp": "2026-12-21T12:00:05.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": user_msg}]
                }
            })
            .to_string(),
            json!({
                "timestamp": "2026-12-21T12:00:10.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": assistant_msg}]
                }
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn scope(root: &str, claude: Option<&Path>, codex: Option<&Path>) -> ScanScope {
        ScanScope {
            root: root.to_owned(),
            claude_config_dir: claude.map(Path::to_path_buf),
            codex_sessions_root: codex.map(Path::to_path_buf),
        }
    }

    fn sync(index: &mut TranscriptIndex, scope: &ScanScope) -> SyncStats {
        index.sync(scope, &|| true).unwrap()
    }

    fn titles(index: &TranscriptIndex, root: &str) -> Vec<String> {
        let found = index.discover(root, None, None).unwrap();
        found.into_iter().map(|session| session.title).collect()
    }

    fn states(index: &TranscriptIndex) -> Vec<String> {
        let mut states: Vec<String> = index
            .load_watermarks()
            .unwrap()
            .into_values()
            .map(|known| known.state)
            .collect();
        states.sort();
        states
    }

    #[test]
    fn discovers_and_searches_the_claude_and_codex_sessions_of_one_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let codex_dir = tmp.path().join("codex-sessions");
        write_claude_transcript(
            &claude_dir,
            "/code/payments",
            CLAUDE_ID,
            "/code/payments/src",
            "Investigate stripe webhook signature mismatch",
            "Fixed HMAC verification in webhook_handler.rs",
        );
        write_codex_transcript(
            &codex_dir,
            CODEX_ID,
            "/code/payments",
            "Add retry backoff to ledger writer",
            "Implemented exponential backoff for SQLITE_BUSY",
        );
        let payments = scope("/code/payments", Some(&claude_dir), Some(&codex_dir));

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let stats = sync(&mut index, &payments);
        assert_eq!((stats.indexed, stats.skipped, stats.partial), (2, 0, false));

        let discovered = index.discover("/code/payments", None, None).unwrap();
        assert_eq!(discovered.len(), 2);
        assert!(discovered
            .iter()
            .all(|s| s.repo_root.as_deref() == Some("/code/payments")));
        let codex_only = index
            .discover("/code/payments", Some(MaviBackend::Codex), None)
            .unwrap();
        assert_eq!(codex_only.len(), 1);
        assert_eq!(codex_only[0].resume_id, CODEX_ID);

        let find = |query: &str| index.search(query, "/code/payments", None, None).unwrap();
        let claude_hits = find("HMAC webhook_handler");
        assert_eq!(claude_hits.len(), 1);
        assert_eq!(claude_hits[0].resume_id, CLAUDE_ID);
        assert_eq!(claude_hits[0].backend, MaviBackend::Claude);
        assert!(claude_hits[0].snippet.contains("[[HMAC]]"));
        let codex_hits = find("SQLITE_BUSY");
        assert_eq!(codex_hits.len(), 1);
        assert_eq!(codex_hits[0].resume_id, CODEX_ID);
        assert_eq!(codex_hits[0].backend, MaviBackend::Codex);
        // The folder's name is no match for every conversation in it.
        assert!(find("payments").is_empty());
    }

    #[test]
    fn stores_no_text_of_another_checkouts_conversations() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let codex_dir = tmp.path().join("codex");
        // Both checkouts share Claude Code's project name `-code-a-b`.
        write_claude_transcript(
            &claude_dir,
            "/code/a-b",
            CLAUDE_ID,
            "/code/a/b",
            "One",
            "Two",
        );
        write_claude_transcript(
            &claude_dir,
            "/code/other",
            CLAUDE_ID,
            "/code/other",
            "Three",
            "Four",
        );
        write_codex_transcript(
            &codex_dir,
            CODEX_ID,
            "/code/other",
            "Private words",
            "Reply",
        );

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let mine = scope("/code/a-b", Some(&claude_dir), Some(&codex_dir));
        assert_eq!(sync(&mut index, &mine).indexed, 0);
        assert_eq!(states(&index), [ELSEWHERE, ELSEWHERE]);
        let texts: i64 = index
            .conn
            .query_row("SELECT count(*) FROM mavi_transcript_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(texts, 0);

        // Asked for in its own checkout, the rollout set aside is read.
        let other = scope("/code/other", None, Some(&codex_dir));
        assert_eq!(sync(&mut index, &other).indexed, 1);
        assert_eq!(titles(&index, "/code/other"), ["Private words"]);
        assert!(titles(&index, "/code/a-b").is_empty());
        assert!(index
            .search("private", "/code/a-b", None, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn incremental_sync_skips_unchanged_reindexes_modified_and_prunes_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let path = write_claude_transcript(
            &claude_dir,
            "/code/app",
            CLAUDE_ID,
            "/code/app",
            "Initial prompt about caching",
            "Initial reply about redis",
        );
        let app = scope("/code/app", Some(&claude_dir), None);
        let counted = |indexed, skipped, removed| SyncStats {
            indexed,
            skipped,
            removed,
            partial: false,
        };

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        assert_eq!(sync(&mut index, &app), counted(1, 0, 0));
        assert_eq!(sync(&mut index, &app), counted(0, 1, 0));

        // Append a new turn (changes file size and mtime).
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push('\n');
        content.push_str(
            &json!({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": "Switched to memcached cluster"}]}
            })
            .to_string(),
        );
        std::fs::write(&path, content).unwrap();
        assert_eq!(sync(&mut index, &app), counted(1, 0, 0));
        let hits = index.search("memcached", "/code/app", None, None).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[[memcached]]"));

        // Delete file and verify pruning.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(sync(&mut index, &app), counted(0, 0, 1));
        assert!(titles(&index, "/code/app").is_empty());
    }

    #[test]
    fn a_folder_that_cannot_be_listed_keeps_its_part_of_the_index() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        write_claude_transcript(
            &claude_dir,
            "/code/app",
            CLAUDE_ID,
            "/code/app",
            "Kept",
            "Yes",
        );
        let app = scope("/code/app", Some(&claude_dir), None);
        let mut index = TranscriptIndex::open_in_memory().unwrap();
        sync(&mut index, &app);

        // The whole folder is away, as on a disk that is not mounted.
        let away = tmp.path().join("away");
        std::fs::rename(&claude_dir, &away).unwrap();
        assert_eq!(sync(&mut index, &app).removed, 0);
        assert_eq!(titles(&index, "/code/app"), ["Kept"]);

        // The checkout's own folder was deleted from one that can be read.
        std::fs::create_dir_all(claude_dir.join("projects")).unwrap();
        assert_eq!(sync(&mut index, &app).removed, 1);
    }

    #[test]
    fn a_transcript_with_no_words_is_read_once() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let path =
            write_claude_transcript(&claude_dir, "/code/app", CLAUDE_ID, "/code/app", "x", "y");
        std::fs::write(&path, "{\"type\":\"summary\"}\nnot json\n").unwrap();
        let app = scope("/code/app", Some(&claude_dir), None);
        let mut index = TranscriptIndex::open_in_memory().unwrap();
        assert_eq!(sync(&mut index, &app).skipped, 0);
        assert_eq!(states(&index), [EMPTY]);
        assert_eq!(sync(&mut index, &app).skipped, 1);
        assert!(titles(&index, "/code/app").is_empty());
    }

    #[test]
    fn a_pass_that_is_stopped_keeps_what_it_did_and_says_it_is_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        for i in 0..3 {
            write_claude_transcript(
                &claude_dir,
                "/code/app",
                &format!("00000000-0000-4000-8000-{i:012x}"),
                "/code/app",
                "Hello",
                "Hi",
            );
        }
        let app = scope("/code/app", Some(&claude_dir), None);
        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let asked = std::cell::Cell::new(0);
        let stats = index
            .sync(&app, &|| {
                asked.set(asked.get() + 1);
                asked.get() < 2
            })
            .unwrap();
        assert_eq!((stats.indexed, stats.partial), (1, true));
        // The next pass goes on from there.
        let stats = sync(&mut index, &app);
        assert_eq!((stats.indexed, stats.skipped, stats.partial), (2, 1, false));
    }

    #[test]
    fn a_codex_message_kept_twice_counts_once_and_its_preamble_is_no_title() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_codex_transcript(
            tmp.path(),
            CODEX_ID,
            "/code/app",
            "<environment_context>cwd</environment_context>",
            "Done",
        );
        let head = || read_codex_head(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let plain = parse_codex_transcript(&path, head(), &text, 1).unwrap();
        assert_eq!((plain.turn_count, plain.body.as_str()), (0, "Done"));

        let event = |kind: &str, message: &str| {
            json!({"type": "event_msg", "payload": {"type": kind, "message": message}}).to_string()
        };
        let text = [
            text,
            event("user_message", "Fix the build"),
            event("agent_message", "Done"),
        ]
        .join("\n");
        let parsed = parse_codex_transcript(&path, head(), &text, 1).unwrap();
        assert_eq!(parsed.title, "Fix the build");
        assert_eq!(parsed.turn_count, 1);
        assert_eq!(parsed.body, "Fix the build\nDone");
    }

    #[test]
    fn ignores_malformed_jsonl_lines_and_redacts_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let secret = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let path = write_claude_transcript(
            &claude_dir,
            "/code/sec",
            CLAUDE_ID,
            "/code/sec",
            &format!("Rotate token {secret} for deploy"),
            "Rotated the deployment credential safely",
        );
        let content = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("not json at all\n{{truncated\n{content}\n")).unwrap();

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let stats = sync(&mut index, &scope("/code/sec", Some(&claude_dir), None));
        assert_eq!(stats.indexed, 1);

        let find = |query: &str| index.search(query, "/code/sec", None, None).unwrap();
        let hits = find("Rotate deploy");
        assert_eq!(hits.len(), 1);
        assert!(
            !hits[0].snippet.contains(&secret),
            "raw secret must never appear in FTS5 snippets"
        );
        assert!(
            !hits[0].title.contains(&secret),
            "raw secret must never appear in session title"
        );
        assert!(
            find(&secret).is_empty(),
            "raw secret must never be indexed in FTS5"
        );
    }

    /// A checkout, transcripts for it, and the setting `on` or off.
    fn with_setting(on: bool, check: impl FnOnce(&str, &Path)) {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let tools = root.join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools)
            .set("WAYLODE_STATE_DIR", root.join("state"))
            .set("CLAUDE_CONFIG_DIR", root.join("claude"))
            .set("CODEX_HOME", root.join("codex"))
            .invalidating(crate::tool_config::invalidate_cache);
        let saved = json!({"version": 1, "mavi_conversation_index": on});
        std::fs::write(&tools, saved.to_string()).unwrap();
        crate::tool_config::invalidate_cache();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let repo = crate::engine::process::plain_path_text(&repo.to_string_lossy());
        write_claude_transcript(
            &root.join("claude"),
            &repo,
            CLAUDE_ID,
            &repo,
            "Find the leak",
            "Found it",
        );
        check(&repo, &root.join("state").join(INDEX_FILE));
    }

    fn ask(repo: &str, refresh: bool) -> Result<MaviDiscoveredSessions, String> {
        discover_sessions(MaviDiscoverSessionsRequest {
            repo_path: repo.to_owned(),
            refresh,
            ..Default::default()
        })
    }

    fn look_for(repo: &str, query: &str) -> Result<Vec<MaviSessionSearchHit>, String> {
        search_sessions(MaviSearchSessionsRequest {
            query: query.to_owned(),
            repo_path: repo.to_owned(),
            ..Default::default()
        })
    }

    #[test]
    fn while_off_both_questions_are_refused_and_nothing_is_stored() {
        with_setting(false, |repo, db| {
            assert_eq!(ask(repo, true).unwrap_err(), OFF);
            assert_eq!(look_for(repo, "leak").unwrap_err(), OFF);
            assert!(!db.exists());
        });
    }

    #[test]
    fn transcripts_are_read_only_for_a_refresh_and_the_index_can_be_deleted() {
        with_setting(true, |repo, db| {
            // Neither a search nor a plain list reads a transcript.
            assert_eq!(ask(repo, false).unwrap(), MaviDiscoveredSessions::default());
            assert!(look_for(repo, "leak").unwrap().is_empty());
            assert!(!db.exists());

            let found = ask(repo, true).unwrap();
            assert_eq!(found.sessions.len(), 1);
            assert!(!found.partial);
            assert_eq!(look_for(repo, "leak").unwrap().len(), 1);

            assert!(delete_index().unwrap());
            assert!(index_files(db).iter().all(|file| !file.exists()));
            assert!(!delete_index().unwrap());
            assert!(look_for(repo, "leak").unwrap().is_empty());
        });
    }

    #[test]
    fn saving_the_setting_as_off_deletes_the_index_and_another_save_keeps_it() {
        with_setting(true, |repo, db| {
            ask(repo, true).unwrap();
            let save = |edit: &dyn Fn(&mut crate::tool_config::ToolConfig)| {
                let base = crate::tool_config::load().unwrap();
                let mut next = base.clone();
                edit(&mut next);
                tauri::async_runtime::block_on(crate::commands::cmd_tool_config_save(
                    next,
                    Some(base),
                ))
                .unwrap();
            };
            save(&|config| config.cursor_command_gate = true);
            assert!(db.exists(), "another setting deleted the index");

            save(&|config| config.mavi_conversation_index = false);
            assert!(!crate::tool_config::mavi_conversation_index());
            assert!(index_files(db).iter().all(|file| !file.exists()));
        });
    }

    #[test]
    fn a_deletion_waits_for_a_question_that_has_the_index_open() {
        with_setting(true, |repo, db| {
            ask(repo, true).unwrap();
            let (done, deleted) = std::sync::mpsc::channel();
            std::thread::scope(|threads| {
                ask_index(db, |_| {
                    threads.spawn(move || done.send(delete_at(db)).unwrap());
                    assert!(
                        deleted.recv_timeout(Duration::from_millis(300)).is_err(),
                        "deleted while it was open"
                    );
                    assert!(db.exists());
                    Ok(())
                })
                .unwrap();
                assert!(deleted
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap()
                    .unwrap());
            });
            assert!(!db.exists());
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_index_and_the_files_beside_it_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state").join(INDEX_FILE);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        {
            let _index = TranscriptIndex::open(&db).unwrap();
            for file in index_files(&db) {
                assert_eq!(mode(&file), 0o600, "{}", file.display());
            }
        }
        // One left wider is narrowed.
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(TranscriptIndex::open(&db).unwrap());
        assert_eq!(mode(&db), 0o600);
        // A question narrows it too, not only a refresh.
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _index = TranscriptIndex::open_existing(&db).unwrap().unwrap();
        assert_eq!(mode(&db), 0o600);
    }

    #[test]
    fn an_index_of_another_version_is_built_again() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(INDEX_FILE);
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE mavi_indexed_files (source_path TEXT);")
            .unwrap();
        assert!(TranscriptIndex::open_existing(&db).unwrap().is_none());
        let index = TranscriptIndex::open(&db).unwrap();
        assert!(titles(&index, "/code/app").is_empty());
        assert!(TranscriptIndex::open_existing(&db).unwrap().is_some());
    }

    #[test]
    fn fts5_search_latency_over_120_synthetic_transcripts_meets_sla() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let codex_dir = tmp.path().join("codex");

        for i in 0..60 {
            write_claude_transcript(
                &claude_dir,
                "/code/monorepo",
                &format!("00000000-0000-4000-8000-{i:012x}"),
                "/code/monorepo",
                &format!("Investigate worker pool contention issue #{i} in scheduler"),
                &format!(
                    "Profiled mutex contention in tokio runtime thread {i}. {}",
                    if i == 17 {
                        "Root cause was deadlock_sentinel_alpha holding lock across await."
                    } else {
                        "Reduced lock scope and verified throughput."
                    }
                ),
            );
            write_codex_transcript(
                &codex_dir,
                &format!("11111111-1111-4111-8111-{i:012x}"),
                "/code/monorepo",
                &format!("Refactor parser grammar rule #{i} for diagnostics"),
                &format!(
                    "Updated AST node spans for rule {i}. {}",
                    if i % 40 == 3 {
                        "Added regression test for deadlock_sentinel_alpha recovery."
                    } else {
                        "All unit tests pass."
                    }
                ),
            );
        }

        let db_path = tmp.path().join("bench-index.sqlite");
        let mut index = TranscriptIndex::open(&db_path).unwrap();
        let monorepo = scope("/code/monorepo", Some(&claude_dir), Some(&codex_dir));
        assert_eq!(sync(&mut index, &monorepo).indexed, 120);

        let find = || {
            index
                .search("deadlock_sentinel_alpha", "/code/monorepo", None, Some(20))
                .unwrap()
        };
        // Warm-up query
        assert_eq!(find().len(), 3);

        // 10 repeated query iterations
        let mut latencies_ms = Vec::with_capacity(10);
        for _ in 0..10 {
            let start = Instant::now();
            let hits = find();
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(hits.len(), 3);
            latencies_ms.push(elapsed_ms);
        }
        latencies_ms.sort_by(|a, b| a.total_cmp(b));
        let p50_ms = latencies_ms[4];
        let p95_ms = latencies_ms[9];
        assert!(p50_ms < 25.0, "p50 latency {p50_ms:.3}ms exceeded 25ms SLA");
        assert!(p95_ms < 75.0, "p95 latency {p95_ms:.3}ms exceeded 75ms SLA");
    }
}
