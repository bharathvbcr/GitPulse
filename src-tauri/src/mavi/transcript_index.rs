// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Incremental SQLite FTS5 transcript index and multi-backend CLI session scanner.
//!
//! Discovers local conversation transcripts written by:
//! - Claude Code (`~/.claude/projects/<encoded-cwd>/<uuid>.jsonl` and multi-account dirs)
//! - Codex CLI (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`)
//! - Manvi CLI (`$MANVI_SESSIONS_DIR`, `$XDG_STATE_HOME/manvi/sessions`,
//!   `~/.manvi/sessions`, `~/.devcouncil/sessions`)
//!
//! All external CLI directories are accessed strictly read-only. Malformed JSONL
//! lines are ignored gracefully. Every extracted title and message body passes
//! through [`crate::ledger::redact::full_text`] and size bounds before being
//! persisted to the WAL-mode SQLite FTS5 index so raw secrets and unbounded blobs
//! are never stored.

use super::history::MAX_READ_BYTES;
use super::session::MaviBackend;
use crate::ledger::redact;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Maximum number of transcript files scanned in one sync pass.
const MAX_SCAN_FILES: usize = 4_096;
/// Maximum number of directories visited per backend root.
const MAX_SCAN_DIRS: usize = 4_096;
/// Maximum indexed body bytes stored per session in FTS5.
const MAX_INDEXED_BODY_BYTES: usize = 512 * 1024;
/// Maximum title character length stored per session.
const MAX_TITLE_CHARS: usize = 120;
/// Default discovery limit.
const DEFAULT_DISCOVER_LIMIT: usize = 100;
/// Hard discovery limit.
const MAX_DISCOVER_LIMIT: usize = 500;
/// Default search limit.
const DEFAULT_SEARCH_LIMIT: usize = 50;
/// Hard search limit.
const MAX_SEARCH_LIMIT: usize = 200;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS mavi_indexed_files (
    source_path   TEXT PRIMARY KEY,
    backend       TEXT NOT NULL,
    resume_id     TEXT NOT NULL,
    repo_root     TEXT,
    title         TEXT NOT NULL,
    model         TEXT,
    launcher_id   TEXT,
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
    backend     UNINDEXED,
    resume_id   UNINDEXED,
    repo_root,
    title,
    body,
    tokenize='unicode61'
);
"#;

/// Request payload for `cmd_mavi_discover_sessions`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviDiscoverSessionsRequest {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub backend: Option<MaviBackend>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: Option<bool>,
}

/// Request payload for `cmd_mavi_search_sessions`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviSearchSessionsRequest {
    pub query: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub backend: Option<MaviBackend>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: Option<bool>,
}

/// A discovered local CLI or Mavi session backed by an on-disk transcript.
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
    pub launcher_id: Option<String>,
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
    pub launcher_id: Option<String>,
    pub snippet: String,
    pub score: f64,
}

/// Summary of work performed during an incremental sync pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub indexed: usize,
    pub skipped: usize,
    pub removed: usize,
}

/// Configured directories to scan for each supported CLI backend.
#[derive(Debug, Clone, Default)]
pub struct ScanRoots {
    pub claude_config_dirs: Vec<PathBuf>,
    pub codex_sessions_root: Option<PathBuf>,
    pub manvi_session_dirs: Vec<PathBuf>,
}

impl ScanRoots {
    /// Resolves local CLI transcript directories from the host environment.
    pub fn from_env() -> Self {
        let claude_config_dirs = crate::workbench::conversation::claude_config_dirs().dirs;
        let codex_sessions_root = crate::ingest::codex_sessions_root();
        let manvi_session_dirs = manvi_session_dirs_from_env();
        Self {
            claude_config_dirs,
            codex_sessions_root,
            manvi_session_dirs,
        }
    }
}

fn manvi_session_dirs_from_env() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |path: PathBuf| {
        if seen.insert(path.clone()) {
            dirs.push(path);
        }
    };
    if let Some(explicit) = std::env::var_os("MANVI_SESSIONS_DIR").filter(|v| !v.is_empty()) {
        push(PathBuf::from(explicit));
    }
    if let Some(xdg_state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        push(PathBuf::from(xdg_state).join("manvi").join("sessions"));
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
    {
        let home = PathBuf::from(home);
        push(home.join(".manvi").join("sessions"));
        push(home.join(".devcouncil").join("sessions"));
        push(
            home.join(".local")
                .join("state")
                .join("manvi")
                .join("sessions"),
        );
    }
    dirs
}

#[derive(Debug, Clone)]
struct DiscoveredFile {
    path: PathBuf,
    source_path: String,
    backend: MaviBackend,
    mtime_ms: u64,
    file_size: u64,
}

#[derive(Debug, Clone)]
struct ParsedTranscript {
    resume_id: String,
    repo_root: Option<String>,
    title: String,
    body: String,
    updated_at_ms: u64,
    turn_count: u32,
    model: Option<String>,
    launcher_id: Option<String>,
}

/// Incremental WAL-mode SQLite FTS5 index for Mavi & external CLI transcripts.
pub struct TranscriptIndex {
    conn: Connection,
}

impl TranscriptIndex {
    /// Opens or creates the index at `db_path` in WAL mode.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create transcript index dir: {e}"))?;
        }
        let conn =
            Connection::open(db_path).map_err(|e| format!("open transcript index db: {e}"))?;
        Self::init(conn, true)
    }

    /// Opens an in-memory index (used for fast deterministic tests).
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("open in-memory transcript index: {e}"))?;
        Self::init(conn, false)
    }

    /// Opens the default durable index under Waylode's state directory.
    pub fn open_default() -> Result<Self, String> {
        let dir = crate::path_layout::state_dir()
            .ok_or_else(|| "Could not determine Waylode state directory.".to_owned())?;
        Self::open(&dir.join("mavi-transcript-index.sqlite"))
    }

    fn init(conn: Connection, wal: bool) -> Result<Self, String> {
        let pragmas = if wal {
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;"
        } else {
            "PRAGMA temp_store = MEMORY;"
        };
        conn.execute_batch(pragmas)
            .map_err(|e| format!("configure transcript index pragmas: {e}"))?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("init transcript index schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Incrementally scans `roots`, indexing only new or modified files and
    /// pruning deleted ones.
    pub fn sync_roots(&mut self, roots: &ScanRoots) -> Result<SyncStats, String> {
        let files = scan_all_files(roots);
        let existing = self.load_watermarks()?;

        let mut seen_paths: HashSet<String> = HashSet::with_capacity(files.len());
        let mut to_index: Vec<(DiscoveredFile, ParsedTranscript)> = Vec::new();
        let mut stats = SyncStats::default();

        for file in files {
            seen_paths.insert(file.source_path.clone());
            if let Some(&(prev_mtime, prev_size)) = existing.get(&file.source_path) {
                if prev_mtime == file.mtime_ms && prev_size == file.file_size {
                    stats.skipped += 1;
                    continue;
                }
            }
            if let Some(parsed) = parse_transcript_file(&file) {
                to_index.push((file, parsed));
            }
        }

        let to_remove: Vec<String> = existing
            .keys()
            .filter(|path| !seen_paths.contains(*path))
            .cloned()
            .collect();

        if to_index.is_empty() && to_remove.is_empty() {
            return Ok(stats);
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin transcript index tx: {e}"))?;

        for path in &to_remove {
            tx.execute(
                "DELETE FROM mavi_indexed_files WHERE source_path = ?1",
                params![path],
            )
            .map_err(|e| format!("delete stale metadata row: {e}"))?;
            tx.execute(
                "DELETE FROM mavi_transcript_fts WHERE source_path = ?1",
                params![path],
            )
            .map_err(|e| format!("delete stale fts row: {e}"))?;
            stats.removed += 1;
        }

        for (file, parsed) in &to_index {
            let backend_str = backend_to_str(file.backend);
            tx.execute(
                "INSERT INTO mavi_indexed_files (
                    source_path, backend, resume_id, repo_root, title, model,
                    launcher_id, mtime_ms, file_size, updated_at_ms, turn_count
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(source_path) DO UPDATE SET
                    backend = excluded.backend,
                    resume_id = excluded.resume_id,
                    repo_root = excluded.repo_root,
                    title = excluded.title,
                    model = excluded.model,
                    launcher_id = excluded.launcher_id,
                    mtime_ms = excluded.mtime_ms,
                    file_size = excluded.file_size,
                    updated_at_ms = excluded.updated_at_ms,
                    turn_count = excluded.turn_count",
                params![
                    file.source_path,
                    backend_str,
                    parsed.resume_id,
                    parsed.repo_root,
                    parsed.title,
                    parsed.model,
                    parsed.launcher_id,
                    file.mtime_ms as i64,
                    file.file_size as i64,
                    parsed.updated_at_ms as i64,
                    parsed.turn_count as i64,
                ],
            )
            .map_err(|e| format!("upsert indexed file metadata: {e}"))?;

            tx.execute(
                "DELETE FROM mavi_transcript_fts WHERE source_path = ?1",
                params![file.source_path],
            )
            .map_err(|e| format!("clear prior fts row: {e}"))?;

            tx.execute(
                "INSERT INTO mavi_transcript_fts (
                    source_path, backend, resume_id, repo_root, title, body
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    file.source_path,
                    backend_str,
                    parsed.resume_id,
                    parsed.repo_root.as_deref().unwrap_or(""),
                    parsed.title,
                    parsed.body,
                ],
            )
            .map_err(|e| format!("insert fts row: {e}"))?;
            stats.indexed += 1;
        }

        tx.commit()
            .map_err(|e| format!("commit transcript index tx: {e}"))?;
        Ok(stats)
    }

    fn load_watermarks(&self) -> Result<HashMap<String, (u64, u64)>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT source_path, mtime_ms, file_size FROM mavi_indexed_files")
            .map_err(|e| format!("prepare watermark query: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                let path: String = row.get(0)?;
                let mtime_ms: i64 = row.get(1)?;
                let file_size: i64 = row.get(2)?;
                Ok((path, (mtime_ms.max(0) as u64, file_size.max(0) as u64)))
            })
            .map_err(|e| format!("query watermarks: {e}"))?;
        let mut out = HashMap::new();
        for row in rows {
            let (path, wm) = row.map_err(|e| format!("read watermark row: {e}"))?;
            out.insert(path, wm);
        }
        Ok(out)
    }

    /// Lists discovered sessions ordered newest-first.
    pub fn discover(
        &self,
        req: &MaviDiscoverSessionsRequest,
    ) -> Result<Vec<MaviDiscoveredSession>, String> {
        let limit = req
            .limit
            .unwrap_or(DEFAULT_DISCOVER_LIMIT)
            .clamp(1, MAX_DISCOVER_LIMIT) as i64;
        let repo_filter = req
            .repo_path
            .as_deref()
            .map(normalize_repo_root)
            .filter(|s| !s.is_empty());
        let backend_filter = req.backend.map(backend_to_str);

        let mut stmt = self
            .conn
            .prepare(
                "SELECT resume_id, backend, repo_root, title, source_path,
                        updated_at_ms, turn_count, model, launcher_id
                 FROM mavi_indexed_files
                 WHERE (?1 IS NULL OR repo_root = ?1)
                   AND (?2 IS NULL OR backend = ?2)
                 ORDER BY updated_at_ms DESC, source_path ASC
                 LIMIT ?3",
            )
            .map_err(|e| format!("prepare discover query: {e}"))?;

        let rows = stmt
            .query_map(params![repo_filter, backend_filter, limit], |row| {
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
                    launcher_id: row.get(8)?,
                })
            })
            .map_err(|e| format!("execute discover query: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read discover row: {e}"))?);
        }
        Ok(out)
    }

    /// Runs a ranked FTS5 search across indexed transcripts with highlighted snippets.
    pub fn search(
        &self,
        req: &MaviSearchSessionsRequest,
    ) -> Result<Vec<MaviSessionSearchHit>, String> {
        let terms = tokenize_query(&req.query);
        let Some(and_expr) = build_fts5_match_expr(&terms, false) else {
            return Ok(Vec::new());
        };
        let limit = req
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let repo_filter = req
            .repo_path
            .as_deref()
            .map(normalize_repo_root)
            .filter(|s| !s.is_empty());
        let backend_filter = req.backend.map(backend_to_str);

        let hits = self.run_fts_query(&and_expr, repo_filter.as_deref(), backend_filter, limit)?;
        if !hits.is_empty() {
            return Ok(hits);
        }
        if let Some(or_expr) = build_fts5_match_expr(&terms, true) {
            if or_expr != and_expr {
                return self.run_fts_query(&or_expr, repo_filter.as_deref(), backend_filter, limit);
            }
        }
        Ok(hits)
    }

    fn run_fts_query(
        &self,
        match_expr: &str,
        repo_filter: Option<&str>,
        backend_filter: Option<&str>,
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
                        f.launcher_id,
                        snippet(mavi_transcript_fts, 5, '[[', ']]', '…', 20) AS body_snippet,
                        bm25(mavi_transcript_fts, 0.0, 0.0, 0.0, 1.0, 2.0, 1.0) AS rank_score
                 FROM mavi_transcript_fts
                 JOIN mavi_indexed_files f
                   ON f.source_path = mavi_transcript_fts.source_path
                 WHERE mavi_transcript_fts MATCH ?1
                   AND (?2 IS NULL OR f.repo_root = ?2)
                   AND (?3 IS NULL OR f.backend = ?3)
                 ORDER BY rank_score ASC, f.updated_at_ms DESC
                 LIMIT ?4",
            )
            .map_err(|e| format!("prepare fts search query: {e}"))?;

        let rows = stmt
            .query_map(
                params![match_expr, repo_filter, backend_filter, limit as i64],
                |row| {
                    let backend_str: String = row.get(1)?;
                    let title: String = row.get(3)?;
                    let raw_snippet: String = row.get(9)?;
                    let bm25_score: f64 = row.get(10)?;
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
                        launcher_id: row.get(8)?,
                        snippet,
                        // SQLite bm25() is more negative for better matches; negate for intuitive positive score.
                        score: -bm25_score,
                    })
                },
            )
            .map_err(|e| format!("execute fts search query: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read fts search row: {e}"))?);
        }
        Ok(out)
    }
}

/// Top-level helper for `cmd_mavi_discover_sessions` (runs inside `off_thread`).
pub(crate) fn discover_sessions(
    req: MaviDiscoverSessionsRequest,
) -> Result<Vec<MaviDiscoveredSession>, String> {
    let mut index = TranscriptIndex::open_default()?;
    if req.refresh.unwrap_or(true) {
        let roots = ScanRoots::from_env();
        let _ = index.sync_roots(&roots)?;
    }
    index.discover(&req)
}

/// Top-level helper for `cmd_mavi_search_sessions` (runs inside `off_thread`).
pub(crate) fn search_sessions(
    req: MaviSearchSessionsRequest,
) -> Result<Vec<MaviSessionSearchHit>, String> {
    if req.query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut index = TranscriptIndex::open_default()?;
    if req.refresh.unwrap_or(true) {
        let roots = ScanRoots::from_env();
        let _ = index.sync_roots(&roots)?;
    }
    index.search(&req)
}

fn backend_to_str(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "acp",
    }
}

fn backend_from_str(s: &str) -> MaviBackend {
    match s {
        "codex" => MaviBackend::Codex,
        "acp" => MaviBackend::Acp,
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

fn scan_all_files(roots: &ScanRoots) -> Vec<DiscoveredFile> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();

    for config_dir in &roots.claude_config_dirs {
        scan_claude_projects(config_dir, &mut out, &mut seen_paths);
        if out.len() >= MAX_SCAN_FILES {
            return out;
        }
    }

    if let Some(codex_root) = &roots.codex_sessions_root {
        scan_codex_root(codex_root, &mut out, &mut seen_paths);
        if out.len() >= MAX_SCAN_FILES {
            return out;
        }
    }

    for manvi_dir in &roots.manvi_session_dirs {
        scan_manvi_dir(manvi_dir, &mut out, &mut seen_paths);
        if out.len() >= MAX_SCAN_FILES {
            return out;
        }
    }

    out
}

fn push_discovered_file(
    path: PathBuf,
    backend: MaviBackend,
    out: &mut Vec<DiscoveredFile>,
    seen_paths: &mut HashSet<String>,
) {
    if out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Some((mtime_ms, file_size)) = file_watermark(&path) else {
        return;
    };
    let source_path = path.to_string_lossy().into_owned();
    if !seen_paths.insert(source_path.clone()) {
        return;
    }
    out.push(DiscoveredFile {
        path,
        source_path,
        backend,
        mtime_ms,
        file_size,
    });
}

/// Scans `<config_dir>/projects/<encoded-project>/*.jsonl` read-only.
fn scan_claude_projects(
    config_dir: &Path,
    out: &mut Vec<DiscoveredFile>,
    seen_paths: &mut HashSet<String>,
) {
    let projects_dir = config_dir.join("projects");
    let Ok(project_entries) = std::fs::read_dir(&projects_dir) else {
        return;
    };
    let mut dirs_visited = 0usize;
    for project_entry in project_entries.flatten() {
        if dirs_visited >= MAX_SCAN_DIRS || out.len() >= MAX_SCAN_FILES {
            break;
        }
        let Ok(ft) = project_entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        dirs_visited += 1;
        let Ok(files) = std::fs::read_dir(project_entry.path()) else {
            continue;
        };
        for file_entry in files.flatten() {
            if out.len() >= MAX_SCAN_FILES {
                break;
            }
            let path = file_entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            push_discovered_file(path, MaviBackend::Claude, out, seen_paths);
        }
    }
}

/// Scans `<codex_root>/YYYY/MM/DD/rollout-*.jsonl` (and direct `*.jsonl`) read-only.
fn scan_codex_root(
    codex_root: &Path,
    out: &mut Vec<DiscoveredFile>,
    seen_paths: &mut HashSet<String>,
) {
    let mut pending = vec![(codex_root.to_path_buf(), 0u8)];
    let mut dirs_visited = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        if dirs_visited >= MAX_SCAN_DIRS || out.len() >= MAX_SCAN_FILES {
            break;
        }
        dirs_visited += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            if out.len() >= MAX_SCAN_FILES {
                break;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && depth < 3 {
                subdirs.push((path, depth + 1));
            } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                push_discovered_file(path, MaviBackend::Codex, out, seen_paths);
            }
        }
        subdirs.sort();
        pending.extend(subdirs);
    }
}

/// Scans Manvi CLI session directories recursively (up to depth 4) for `*.jsonl`.
fn scan_manvi_dir(root: &Path, out: &mut Vec<DiscoveredFile>, seen_paths: &mut HashSet<String>) {
    let mut pending = vec![(root.to_path_buf(), 0u8)];
    let mut dirs_visited = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        if dirs_visited >= MAX_SCAN_DIRS || out.len() >= MAX_SCAN_FILES {
            break;
        }
        dirs_visited += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            if out.len() >= MAX_SCAN_FILES {
                break;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && depth < 4 {
                subdirs.push((path, depth + 1));
            } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                push_discovered_file(path, MaviBackend::Acp, out, seen_paths);
            }
        }
        subdirs.sort();
        pending.extend(subdirs);
    }
}

/// Reads at most `MAX_READ_BYTES` from the tail of `path`, dropping a partial
/// first line when cut.
fn read_tail_bounded(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cut = len > MAX_READ_BYTES;
    if cut {
        file.seek(SeekFrom::Start(len - MAX_READ_BYTES)).ok()?;
    }
    let mut bytes = Vec::with_capacity(len.min(MAX_READ_BYTES) as usize);
    file.take(MAX_READ_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    if cut {
        Some(
            text.split_once('\n')
                .map(|(_, rest)| rest.to_owned())
                .unwrap_or_default(),
        )
    } else {
        Some(text.into_owned())
    }
}

fn parse_transcript_file(file: &DiscoveredFile) -> Option<ParsedTranscript> {
    let text = read_tail_bounded(&file.path)?;
    match file.backend {
        MaviBackend::Claude => parse_claude_transcript(&file.path, &text, file.mtime_ms),
        MaviBackend::Codex => parse_codex_transcript(&file.path, &text, file.mtime_ms),
        MaviBackend::Acp => parse_manvi_transcript(&file.path, &text, file.mtime_ms),
    }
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

fn derive_title(explicit: Option<&str>, first_prompt: Option<&str>, fallback: &str) -> String {
    let raw = explicit
        .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
        .or_else(|| first_prompt.and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty())))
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
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() {
        return None;
    }
    let mut resume_id = stem.to_owned();
    let mut repo_root: Option<String> = None;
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
        if let Some(sid) = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            resume_id = sid.to_owned();
        }
        if repo_root.is_none() {
            if let Some(cwd) = entry
                .get("cwd")
                .and_then(Value::as_str)
                .map(normalize_repo_root)
                .filter(|s| !s.is_empty())
            {
                repo_root = Some(cwd);
            }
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

    let title = derive_title(None, first_prompt.as_deref(), &resume_id);
    let redacted_body = redact::full_text(&body);

    Some(ParsedTranscript {
        resume_id,
        repo_root,
        title,
        body: redacted_body,
        updated_at_ms,
        turn_count,
        model,
        launcher_id: None,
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
        if rest.len() >= 36 {
            let candidate = &rest[rest.len() - 36..];
            if super::ssh::is_uuid(candidate) {
                return Some(candidate.to_ascii_lowercase());
            }
        }
        return Some(rest.to_owned());
    }
    Some(stem.to_owned())
}

fn parse_codex_transcript(path: &Path, text: &str, mtime_ms: u64) -> Option<ParsedTranscript> {
    let mut resume_id = codex_resume_id_from_filename(path)?;
    let mut repo_root: Option<String> = None;
    let mut model: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut body = String::new();
    let mut turn_count: u32 = 0;
    let mut updated_at_ms = mtime_ms;

    for raw in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(ts) = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(crate::ledger::ids::parse_event_time)
        {
            if ts > updated_at_ms {
                updated_at_ms = ts;
            }
        }
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = entry.get("payload").unwrap_or(&Value::Null);
        match kind {
            "session_meta" => {
                if let Some(id) = payload
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    resume_id = id.to_owned();
                }
                if let Some(cwd) = payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(normalize_repo_root)
                    .filter(|s| !s.is_empty())
                {
                    repo_root = Some(cwd);
                }
                if model.is_none() {
                    model = payload
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
            }
            "turn_context" => {
                if repo_root.is_none() {
                    if let Some(cwd) = payload
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(normalize_repo_root)
                        .filter(|s| !s.is_empty())
                    {
                        repo_root = Some(cwd);
                    }
                }
                if model.is_none() {
                    model = payload
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
            }
            "response_item" => {
                if payload.get("type").and_then(Value::as_str) == Some("message") {
                    let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                    if let Some(msg) = extract_codex_message_text(payload) {
                        if role == "user" {
                            turn_count = turn_count.saturating_add(1);
                            if first_prompt.is_none() {
                                first_prompt = Some(msg.clone());
                            }
                            push_bounded_text(&mut body, &msg);
                        } else if role == "assistant" {
                            push_bounded_text(&mut body, &msg);
                        }
                    }
                }
            }
            "event_msg" => {
                let ev_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                if ev_type == "user_message" {
                    if let Some(msg) = extract_codex_message_text(payload) {
                        turn_count = turn_count.saturating_add(1);
                        if first_prompt.is_none() {
                            first_prompt = Some(msg.clone());
                        }
                        push_bounded_text(&mut body, &msg);
                    }
                } else if ev_type == "agent_message" {
                    if let Some(msg) = extract_codex_message_text(payload) {
                        push_bounded_text(&mut body, &msg);
                    }
                }
            }
            _ => {}
        }
    }

    if body.is_empty() && turn_count == 0 {
        return None;
    }

    let title = derive_title(None, first_prompt.as_deref(), &resume_id);
    let redacted_body = redact::full_text(&body);

    Some(ParsedTranscript {
        resume_id,
        repo_root,
        title,
        body: redacted_body,
        updated_at_ms,
        turn_count,
        model,
        launcher_id: None,
    })
}

fn extract_generic_content(entry: &Value) -> Option<String> {
    for key in ["text", "content", "message"] {
        if let Some(val) = entry.get(key) {
            match val {
                Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
                Value::Array(blocks) => {
                    let joined = blocks
                        .iter()
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !joined.trim().is_empty() {
                        return Some(joined);
                    }
                }
                Value::Object(obj) => {
                    if let Some(inner) = obj.get("content").or_else(|| obj.get("text")) {
                        if let Some(s) = inner.as_str().filter(|s| !s.trim().is_empty()) {
                            return Some(s.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn parse_manvi_transcript(path: &Path, text: &str, mtime_ms: u64) -> Option<ParsedTranscript> {
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() {
        return None;
    }
    let mut resume_id = stem.to_owned();
    let mut repo_root: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut body = String::new();
    let mut turn_count: u32 = 0;
    let mut updated_at_ms = mtime_ms;

    for raw in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(sid) = entry
            .get("session_id")
            .or_else(|| entry.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            resume_id = sid.to_owned();
        }
        if repo_root.is_none() {
            if let Some(cwd) = entry
                .get("cwd")
                .or_else(|| entry.get("repo_root"))
                .or_else(|| entry.get("repoRoot"))
                .or_else(|| entry.get("workspace"))
                .and_then(Value::as_str)
                .map(normalize_repo_root)
                .filter(|s| !s.is_empty())
            {
                repo_root = Some(cwd);
            }
        }
        if explicit_title.is_none() {
            explicit_title = entry
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if model.is_none() {
            model = entry
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if let Some(ts) = entry
            .get("timestamp")
            .or_else(|| entry.get("ts"))
            .and_then(Value::as_str)
            .and_then(crate::ledger::ids::parse_event_time)
        {
            if ts > updated_at_ms {
                updated_at_ms = ts;
            }
        }

        let role = entry
            .get("role")
            .or_else(|| entry.get("type"))
            .or_else(|| entry.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match role {
            "user" | "user_message" | "prompt" => {
                if let Some(msg) = extract_generic_content(&entry) {
                    turn_count = turn_count.saturating_add(1);
                    if first_prompt.is_none() {
                        first_prompt = Some(msg.clone());
                    }
                    push_bounded_text(&mut body, &msg);
                }
            }
            "assistant" | "assistant_message" | "response" => {
                if let Some(msg) = extract_generic_content(&entry) {
                    push_bounded_text(&mut body, &msg);
                }
            }
            _ => {}
        }
    }

    if body.is_empty() && turn_count == 0 {
        return None;
    }

    let title = derive_title(
        explicit_title.as_deref(),
        first_prompt.as_deref(),
        &resume_id,
    );
    let redacted_body = redact::full_text(&body);

    Some(ParsedTranscript {
        resume_id,
        repo_root,
        title,
        body: redacted_body,
        updated_at_ms,
        turn_count,
        model,
        launcher_id: Some("manvi".to_owned()),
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
    use std::time::Instant;

    fn write_claude_transcript(
        claude_dir: &Path,
        project_slug: &str,
        session_id: &str,
        cwd: &str,
        user_msg: &str,
        assistant_msg: &str,
    ) -> PathBuf {
        let dir = claude_dir.join("projects").join(project_slug);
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

    fn write_manvi_transcript(
        manvi_dir: &Path,
        session_id: &str,
        cwd: &str,
        user_msg: &str,
        assistant_msg: &str,
    ) -> PathBuf {
        std::fs::create_dir_all(manvi_dir).unwrap();
        let path = manvi_dir.join(format!("{session_id}.jsonl"));
        let content = [
            json!({
                "type": "session_start",
                "session_id": session_id,
                "cwd": cwd,
                "model": "qwen3-coder",
                "timestamp": "2026-12-22T09:00:00.000Z"
            })
            .to_string(),
            json!({
                "role": "user",
                "content": user_msg,
                "timestamp": "2026-12-22T09:00:02.000Z"
            })
            .to_string(),
            json!({
                "role": "assistant",
                "content": assistant_msg,
                "timestamp": "2026-12-22T09:00:09.000Z"
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn discovers_and_searches_across_claude_codex_and_manvi_backends() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let codex_dir = tmp.path().join("codex-sessions");
        let manvi_dir = tmp.path().join("manvi-sessions");

        let claude_id = "11111111-2222-3333-4444-555555555555";
        let codex_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let manvi_id = "manvi-sess-20261222-01";

        write_claude_transcript(
            &claude_dir,
            "-code-payments",
            claude_id,
            "/code/payments",
            "Investigate stripe webhook signature mismatch",
            "Fixed HMAC verification in webhook_handler.rs",
        );
        write_codex_transcript(
            &codex_dir,
            codex_id,
            "/code/payments",
            "Add retry backoff to ledger writer",
            "Implemented exponential backoff for SQLITE_BUSY",
        );
        write_manvi_transcript(
            &manvi_dir,
            manvi_id,
            "/code/search",
            "Tune BM25 ranking weights for transcripts",
            "Updated title weight to 2.0 in FTS5 query",
        );

        let roots = ScanRoots {
            claude_config_dirs: vec![claude_dir],
            codex_sessions_root: Some(codex_dir),
            manvi_session_dirs: vec![manvi_dir],
        };

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let stats = index.sync_roots(&roots).unwrap();
        assert_eq!(stats.indexed, 3);
        assert_eq!(stats.skipped, 0);

        let discovered = index
            .discover(&MaviDiscoverSessionsRequest::default())
            .unwrap();
        assert_eq!(discovered.len(), 3);
        assert!(discovered.iter().any(|s| s.backend == MaviBackend::Claude));
        assert!(discovered.iter().any(|s| s.backend == MaviBackend::Codex));
        assert!(discovered.iter().any(|s| s.backend == MaviBackend::Acp));

        let manvi_entry = discovered
            .iter()
            .find(|s| s.backend == MaviBackend::Acp)
            .unwrap();
        assert_eq!(manvi_entry.resume_id, manvi_id);
        assert_eq!(manvi_entry.launcher_id.as_deref(), Some("manvi"));

        let claude_hits = index
            .search(&MaviSearchSessionsRequest {
                query: "HMAC webhook_handler".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(claude_hits.len(), 1);
        assert_eq!(claude_hits[0].resume_id, claude_id);
        assert_eq!(claude_hits[0].backend, MaviBackend::Claude);
        assert!(claude_hits[0].snippet.contains("[[HMAC]]"));

        let codex_hits = index
            .search(&MaviSearchSessionsRequest {
                query: "SQLITE_BUSY".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(codex_hits.len(), 1);
        assert_eq!(codex_hits[0].resume_id, codex_id);
        assert_eq!(codex_hits[0].backend, MaviBackend::Codex);

        let manvi_hits = index
            .search(&MaviSearchSessionsRequest {
                query: "BM25 ranking".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(manvi_hits.len(), 1);
        assert_eq!(manvi_hits[0].resume_id, manvi_id);
        assert_eq!(manvi_hits[0].backend, MaviBackend::Acp);
    }

    #[test]
    fn incremental_sync_skips_unchanged_reindexes_modified_and_prunes_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let path = write_claude_transcript(
            &claude_dir,
            "-code-app",
            "0d235a3d-03cf-44a9-ad04-effb59321456",
            "/code/app",
            "Initial prompt about caching",
            "Initial reply about redis",
        );

        let roots = ScanRoots {
            claude_config_dirs: vec![claude_dir],
            codex_sessions_root: None,
            manvi_session_dirs: vec![],
        };

        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let first = index.sync_roots(&roots).unwrap();
        assert_eq!(
            first,
            SyncStats {
                indexed: 1,
                skipped: 0,
                removed: 0
            }
        );

        let second = index.sync_roots(&roots).unwrap();
        assert_eq!(
            second,
            SyncStats {
                indexed: 0,
                skipped: 1,
                removed: 0
            }
        );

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

        let third = index.sync_roots(&roots).unwrap();
        assert_eq!(
            third,
            SyncStats {
                indexed: 1,
                skipped: 0,
                removed: 0
            }
        );

        let hits = index
            .search(&MaviSearchSessionsRequest {
                query: "memcached".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[[memcached]]"));

        // Delete file and verify pruning.
        std::fs::remove_file(&path).unwrap();
        let fourth = index.sync_roots(&roots).unwrap();
        assert_eq!(
            fourth,
            SyncStats {
                indexed: 0,
                skipped: 0,
                removed: 1
            }
        );
        assert!(index
            .discover(&MaviDiscoverSessionsRequest::default())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn ignores_malformed_jsonl_lines_and_redacts_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let manvi_dir = tmp.path().join("manvi");
        std::fs::create_dir_all(&manvi_dir).unwrap();
        let secret = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let path = manvi_dir.join("broken-and-secret.jsonl");
        let content = format!(
            "not json at all\n{{truncated\n{}\n{}\n",
            json!({"role": "user", "cwd": "/code/sec", "content": format!("Rotate token {secret} for deploy")}),
            json!({"role": "assistant", "content": "Rotated the deployment credential safely"})
        );
        std::fs::write(&path, content).unwrap();

        let roots = ScanRoots {
            claude_config_dirs: vec![],
            codex_sessions_root: None,
            manvi_session_dirs: vec![manvi_dir],
        };
        let mut index = TranscriptIndex::open_in_memory().unwrap();
        let stats = index.sync_roots(&roots).unwrap();
        assert_eq!(stats.indexed, 1);

        let hits = index
            .search(&MaviSearchSessionsRequest {
                query: "Rotate deploy".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            !hits[0].snippet.contains(&secret),
            "raw secret must never appear in FTS5 snippets"
        );
        assert!(
            !hits[0].title.contains(&secret),
            "raw secret must never appear in session title"
        );

        let secret_hits = index
            .search(&MaviSearchSessionsRequest {
                query: secret,
                ..Default::default()
            })
            .unwrap();
        assert!(
            secret_hits.is_empty(),
            "raw secret must never be indexed in FTS5"
        );
    }

    #[test]
    fn fts5_search_latency_over_120_synthetic_transcripts_meets_sla() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        let codex_dir = tmp.path().join("codex");
        let manvi_dir = tmp.path().join("manvi");

        for i in 0..40 {
            write_claude_transcript(
                &claude_dir,
                "-code-monorepo",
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
        }
        for i in 0..40 {
            write_codex_transcript(
                &codex_dir,
                &format!("11111111-1111-4111-8111-{i:012x}"),
                "/code/monorepo",
                &format!("Refactor parser grammar rule #{i} for diagnostics"),
                &format!(
                    "Updated AST node spans for rule {i}. {}",
                    if i == 23 {
                        "Added regression test for deadlock_sentinel_alpha recovery."
                    } else {
                        "All unit tests pass."
                    }
                ),
            );
        }
        for i in 0..40 {
            write_manvi_transcript(
                &manvi_dir,
                &format!("manvi-bench-{i:03}"),
                "/code/monorepo",
                &format!("Audit policy gate rule #{i} for worktree writes"),
                &format!(
                    "Verified fnmatch glob parity for rule {i}. {}",
                    if i == 31 {
                        "Documented deadlock_sentinel_alpha mitigation in policy."
                    } else {
                        "No regressions detected."
                    }
                ),
            );
        }

        let roots = ScanRoots {
            claude_config_dirs: vec![claude_dir],
            codex_sessions_root: Some(codex_dir),
            manvi_session_dirs: vec![manvi_dir],
        };

        let db_path = tmp.path().join("bench-index.sqlite");
        let mut index = TranscriptIndex::open(&db_path).unwrap();
        let stats = index.sync_roots(&roots).unwrap();
        assert_eq!(stats.indexed, 120);

        let req = MaviSearchSessionsRequest {
            query: "deadlock_sentinel_alpha".into(),
            limit: Some(20),
            ..Default::default()
        };

        // Warm-up query
        let warmup = index.search(&req).unwrap();
        assert_eq!(warmup.len(), 3);

        // 10 repeated query iterations
        let mut latencies_ms = Vec::with_capacity(10);
        for _ in 0..10 {
            let start = Instant::now();
            let hits = index.search(&req).unwrap();
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(hits.len(), 3);
            latencies_ms.push(elapsed_ms);
        }
        latencies_ms.sort_by(|a, b| a.total_cmp(b));
        let min_ms = latencies_ms[0];
        let p50_ms = latencies_ms[4];
        let p95_ms = latencies_ms[9];
        let max_ms = latencies_ms[9];
        eprintln!(
            "FTS5 120-transcript latency (10 runs): min={min_ms:.3}ms p50={p50_ms:.3}ms p95={p95_ms:.3}ms max={max_ms:.3}ms"
        );
        assert!(p50_ms < 25.0, "p50 latency {p50_ms:.3}ms exceeded 25ms SLA");
        assert!(p95_ms < 75.0, "p95 latency {p95_ms:.3}ms exceeded 75ms SLA");
    }
}
