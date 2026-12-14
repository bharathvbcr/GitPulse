//! Pluggable search-catalog ingestion adapters for all six Waylode launchers.
//!
//! While `ledger.sqlite` stays per-repository and action-only (`ingest::source`),
//! the user-level global FTS5 search catalog (`~/.devcouncil/search_index.sqlite`)
//! indexes dual-scrubbed conversational turns, tool summaries, and hosted PTY
//! output across every supported launcher:
//!
//! 1. `claude` — Claude Code JSONL transcripts
//! 2. `codex` — Codex CLI rollout JSONL transcripts
//! 3. `manvi` — Manvi managed session JSONL/JSON logs
//! 4. `grok` — Grok CLI session JSONL/JSON logs
//! 5. `agy` — Antigravity conversation & brain artifacts
//! 6. `shell` — Hosted PTY transcript logs (`waylode-ptyd`), also serving as
//!    fallback PTY output for any launcher whose terminal was hosted.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::ledger::transcript_fts::resolve_repo_anchor;
use crate::terminal::host;
use crate::terminal::session_ledger::SESSION_LEDGER_FILE;
use crate::workbench::conversation::{agy_workspaces_dir, antigravity_homes, claude_config_dirs};

/// Maximum directory depth walked by any catalog adapter.
const MAX_WALK_DEPTH: usize = 6;
/// Maximum files inspected per root in a single incremental pass.
const MAX_FILES_PER_ROOT: usize = 1024;
/// Maximum bytes read from a single file during one incremental pass.
const MAX_BYTES_PER_FILE_PASS: usize = 2 * 1024 * 1024;
/// Maximum characters stored in a single indexed document body.
const MAX_BODY_CHARS: usize = 8192;
/// Chunk size for hosted PTY transcript logs (characters).
const PTY_CHUNK_CHARS: usize = 3072;

/// A single structured turn or PTY chunk ready for dual-scrubbed FTS5 indexing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogDoc {
    pub doc_id: String,
    pub repo_anchor: String,
    pub worktree_path: String,
    pub launcher: String,
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub checkpoint_ref: Option<String>,
    pub timestamp: String,
    pub body: String,
}

/// Persistent incremental cursor storage backed by `fts_sync_state`.
pub trait AdapterCursorStore {
    fn get_cursor(&self, key: &str) -> Option<String>;
    fn set_cursor(&mut self, key: &str, value: &str);
}

/// Pluggable search-catalog ingestion adapter for a single launcher family.
pub trait SearchCatalogAdapter: Sync {
    /// Canonical launcher identifier matching `src/lib/terminal/tabs.ts`.
    fn launcher(&self) -> &'static str;

    /// Default filesystem roots on the host for this launcher.
    fn default_roots(&self) -> Vec<PathBuf>;

    /// Incrementally collects newly appended documents from `roots`.
    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc>;
}

/// All six registered launcher adapters covering every launcher in `tabs.ts`.
pub fn all_adapters() -> [&'static dyn SearchCatalogAdapter; 6] {
    [
        &ClaudeCatalogAdapter,
        &CodexCatalogAdapter,
        &ManviCatalogAdapter,
        &GrokCatalogAdapter,
        &AntigravityCatalogAdapter,
        &HostedPtyCatalogAdapter,
    ]
}

// ── Shared helpers ───────────────────────────────────────────────────────────

fn anchor_and_worktree(cwd: &str) -> (String, String) {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    let path = Path::new(trimmed);
    let anchor = resolve_repo_anchor(path);
    let worktree = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    (
        anchor.to_string_lossy().into_owned(),
        worktree.to_string_lossy().into_owned(),
    )
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn file_mtime_iso(path: &Path) -> String {
    let ms = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    crate::ledger::ids::iso8601_utc(ms)
}

fn walk_files(root: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !root.exists() {
        return files;
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH || files.len() >= MAX_FILES_PER_ROOT {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .collect();
        children.sort();
        for path in children {
            if files.len() >= MAX_FILES_PER_ROOT {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push((path, depth + 1));
            } else if meta.is_file() {
                let ext_ok = extensions.is_empty()
                    || path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| {
                            extensions.iter().any(|want| ext.eq_ignore_ascii_case(want))
                        });
                if ext_ok {
                    files.push(path);
                }
            }
        }
    }
    files
}

fn cursor_key(launcher: &str, path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    format!("adapter:{launcher}:{}", canonical.display())
}

/// Reads newly appended lines from `path` starting at the saved byte offset.
/// Returns `(lines_with_byte_offset, new_offset)`.
fn read_new_lines(
    launcher: &str,
    path: &Path,
    cursors: &mut dyn AdapterCursorStore,
) -> (Vec<(u64, String)>, u64) {
    let key = cursor_key(launcher, path);
    let Ok(meta) = fs::metadata(path) else {
        return (Vec::new(), 0);
    };
    let file_len = meta.len();
    let mut start = cursors
        .get_cursor(&key)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if start > file_len {
        start = 0;
    }
    if start == file_len {
        return (Vec::new(), start);
    }

    let Ok(mut file) = File::open(path) else {
        return (Vec::new(), start);
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), start);
    }

    let mut reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut offset = start;
    let mut bytes_read = 0usize;
    let mut buf = String::new();

    while bytes_read < MAX_BYTES_PER_FILE_PASS {
        buf.clear();
        let Ok(n) = reader.read_line(&mut buf) else {
            break;
        };
        if n == 0 {
            break;
        }
        let line_offset = offset;
        offset = offset.saturating_add(n as u64);
        bytes_read = bytes_read.saturating_add(n);
        let trimmed = buf.trim_end_matches(&['\r', '\n'][..]);
        if !trimmed.is_empty() {
            lines.push((line_offset, trimmed.to_string()));
        }
    }

    if offset > start {
        cursors.set_cursor(&key, &offset.to_string());
    }
    (lines, offset)
}

fn read_new_bytes(
    launcher: &str,
    path: &Path,
    cursors: &mut dyn AdapterCursorStore,
) -> Option<(u64, Vec<u8>)> {
    let key = cursor_key(launcher, path);
    let meta = fs::metadata(path).ok()?;
    let file_len = meta.len();
    let mut start = cursors
        .get_cursor(&key)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if start > file_len {
        start = 0;
    }
    if start == file_len {
        return None;
    }

    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let to_read = ((file_len - start) as usize).min(MAX_BYTES_PER_FILE_PASS);
    let mut buf = vec![0u8; to_read];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    if n == 0 {
        return None;
    }
    let next = start.saturating_add(n as u64);
    cursors.set_cursor(&key, &next.to_string());
    Some((start, buf))
}

fn extract_text_from_value(val: &Value, out: &mut Vec<String>, file_path: &mut Option<String>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_text_from_value(item, out, file_path);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                let t = text.trim();
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
            if let Some(content) = map.get("content") {
                extract_text_from_value(content, out, file_path);
            }
            if let Some(name) = map.get("name").and_then(Value::as_str) {
                if map.get("type").and_then(Value::as_str) == Some("tool_use")
                    || map.contains_key("input")
                {
                    out.push(format!("tool:{name}"));
                }
            }
            if let Some(input) = map.get("input").and_then(Value::as_object) {
                for key in ["file_path", "path", "target_file", "notebook_path"] {
                    if let Some(p) = input.get(key).and_then(Value::as_str) {
                        if !p.trim().is_empty() {
                            if file_path.is_none() {
                                *file_path = Some(p.trim().to_string());
                            }
                            out.push(p.trim().to_string());
                        }
                    }
                }
                if let Some(cmd) = input.get("command").and_then(Value::as_str) {
                    if !cmd.trim().is_empty() {
                        out.push(cmd.trim().to_string());
                    }
                }
            }
        }
        _ => {}
    }
}

fn first_str<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

// ── 1. Claude Code Adapter ───────────────────────────────────────────────────

pub struct ClaudeCatalogAdapter;

impl SearchCatalogAdapter for ClaudeCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "claude"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        if let Some(explicit) =
            crate::env_compat::var_os_compat("WAYLODE_TRANSCRIPT_ROOT", "GITPULSE_TRANSCRIPT_ROOT")
        {
            return vec![PathBuf::from(explicit)];
        }
        claude_config_dirs()
            .dirs
            .into_iter()
            .map(|dir| dir.join("projects"))
            .filter(|p| p.exists())
            .collect()
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        let mut docs = Vec::new();
        for root in roots {
            for path in walk_files(root, &["jsonl"]) {
                let fallback_ts = file_mtime_iso(&path);
                let fallback_session = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("claude-session")
                    .to_string();
                let (lines, _) = read_new_lines(self.launcher(), &path, cursors);
                for (offset, line) in lines {
                    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let cwd = first_str(&obj, &["cwd", "projectPath"]).unwrap_or("");
                    let session_id =
                        first_str(&obj, &["sessionId", "session_id"]).unwrap_or(&fallback_session);
                    let timestamp =
                        first_str(&obj, &["timestamp", "ts_utc"]).unwrap_or(&fallback_ts);
                    let role = first_str(&obj, &["type", "role"]).unwrap_or("turn");

                    let mut parts = Vec::new();
                    let mut file_path = None;
                    if let Some(msg) = obj.get("message") {
                        extract_text_from_value(msg, &mut parts, &mut file_path);
                    }
                    if let Some(content) = obj.get("content") {
                        extract_text_from_value(content, &mut parts, &mut file_path);
                    }
                    if parts.is_empty() {
                        continue;
                    }
                    let (repo_anchor, worktree_path) = anchor_and_worktree(cwd);
                    let body =
                        truncate_chars(&format!("[{role}] {}", parts.join("\n")), MAX_BODY_CHARS);
                    docs.push(CatalogDoc {
                        doc_id: format!("claude:{session_id}:{offset}"),
                        repo_anchor,
                        worktree_path,
                        launcher: self.launcher().to_string(),
                        source_kind: "turn".to_string(),
                        session_id: session_id.to_string(),
                        file_path,
                        checkpoint_ref: None,
                        timestamp: timestamp.to_string(),
                        body,
                    });
                }
            }
        }
        docs
    }
}

// ── 2. Codex Adapter ─────────────────────────────────────────────────────────

pub struct CodexCatalogAdapter;

impl SearchCatalogAdapter for CodexCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "codex"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        if let Some(explicit) = std::env::var_os(super::codex::ROOT_ENV).filter(|p| !p.is_empty()) {
            return vec![PathBuf::from(explicit)];
        }
        let home = std::env::var_os("CODEX_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| super::dirs_home().map(|h| h.join(".codex")));
        home.into_iter()
            .map(|h| h.join("sessions"))
            .filter(|p| p.exists())
            .collect()
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        let mut docs = Vec::new();
        for root in roots {
            for path in walk_files(root, &["jsonl"]) {
                let fallback_ts = file_mtime_iso(&path);
                let mut session_id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("codex-session")
                    .to_string();
                let mut current_cwd = String::new();

                // Recover session_meta / cwd from file head if resuming mid-file.
                let head_key = cursor_key(self.launcher(), &path);
                let saved_offset = cursors
                    .get_cursor(&head_key)
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                if saved_offset > 0 {
                    if let Ok(file) = File::open(&path) {
                        let reader = BufReader::new(file);
                        for line in reader.lines().take(16).flatten() {
                            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) {
                                if obj.get("type").and_then(Value::as_str) == Some("session_meta") {
                                    if let Some(payload) =
                                        obj.get("payload").and_then(Value::as_object)
                                    {
                                        if let Some(id) = first_str(payload, &["id", "session_id"])
                                        {
                                            session_id = id.to_string();
                                        }
                                        if let Some(cwd) = first_str(payload, &["cwd"]) {
                                            current_cwd = cwd.to_string();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let (lines, _) = read_new_lines(self.launcher(), &path, cursors);
                for (offset, line) in lines {
                    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let rec_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
                    let timestamp =
                        first_str(&obj, &["timestamp", "ts_utc"]).unwrap_or(&fallback_ts);
                    let payload = obj.get("payload").and_then(Value::as_object);

                    match rec_type {
                        "session_meta" => {
                            if let Some(p) = payload {
                                if let Some(id) = first_str(p, &["id", "session_id"]) {
                                    session_id = id.to_string();
                                }
                                if let Some(cwd) = first_str(p, &["cwd"]) {
                                    current_cwd = cwd.to_string();
                                }
                            }
                        }
                        "turn_context" => {
                            if let Some(p) = payload {
                                if let Some(cwd) = first_str(p, &["cwd"]) {
                                    current_cwd = cwd.to_string();
                                }
                            }
                        }
                        "response_item" | "event_msg" => {
                            let Some(p) = payload else { continue };
                            let mut parts = Vec::new();
                            let mut file_path = None;
                            let role = first_str(p, &["role", "type"]).unwrap_or("response");

                            if let Some(content) = p.get("content") {
                                extract_text_from_value(content, &mut parts, &mut file_path);
                            }
                            if let Some(msg) = p.get("message") {
                                extract_text_from_value(msg, &mut parts, &mut file_path);
                            }
                            if let Some(output) = p.get("output").and_then(Value::as_str) {
                                if !output.trim().is_empty() {
                                    parts.push(output.trim().to_string());
                                }
                            }
                            if let Some(args) = p.get("arguments").and_then(Value::as_str) {
                                if !args.trim().is_empty() {
                                    parts.push(args.trim().to_string());
                                }
                            }
                            if let Some(input) = p.get("input").and_then(Value::as_str) {
                                if !input.trim().is_empty() {
                                    for patch_line in input.lines() {
                                        for prefix in [
                                            "*** Update File: ",
                                            "*** Add File: ",
                                            "*** Delete File: ",
                                        ] {
                                            if let Some(fp) = patch_line.strip_prefix(prefix) {
                                                if file_path.is_none() {
                                                    file_path = Some(fp.trim().to_string());
                                                }
                                            }
                                        }
                                    }
                                    parts.push(input.trim().to_string());
                                }
                            }
                            if let Some(summary) = p.get("summary") {
                                extract_text_from_value(summary, &mut parts, &mut file_path);
                            }

                            if parts.is_empty() {
                                continue;
                            }
                            let (repo_anchor, worktree_path) = anchor_and_worktree(&current_cwd);
                            let body = truncate_chars(
                                &format!("[{role}] {}", parts.join("\n")),
                                MAX_BODY_CHARS,
                            );
                            docs.push(CatalogDoc {
                                doc_id: format!("codex:{session_id}:{offset}"),
                                repo_anchor,
                                worktree_path,
                                launcher: self.launcher().to_string(),
                                source_kind: "turn".to_string(),
                                session_id: session_id.clone(),
                                file_path,
                                checkpoint_ref: None,
                                timestamp: timestamp.to_string(),
                                body,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        docs
    }
}

// ── 3. Manvi Adapter ─────────────────────────────────────────────────────────

pub struct ManviCatalogAdapter;

impl SearchCatalogAdapter for ManviCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "manvi"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(explicit) = std::env::var_os("MANVI_HOME").filter(|p| !p.is_empty()) {
            roots.push(PathBuf::from(explicit).join("sessions"));
        }
        if let Some(home) = super::dirs_home() {
            roots.push(home.join(".manvi").join("sessions"));
            roots.push(home.join(".devcouncil").join("manvi").join("sessions"));
        }
        roots.into_iter().filter(|p| p.exists()).collect()
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        collect_generic_structured_turns(self.launcher(), roots, cursors)
    }
}

// ── 4. Grok Adapter ──────────────────────────────────────────────────────────

pub struct GrokCatalogAdapter;

impl SearchCatalogAdapter for GrokCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "grok"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(explicit) = std::env::var_os("GROK_HOME").filter(|p| !p.is_empty()) {
            roots.push(PathBuf::from(explicit).join("sessions"));
        }
        if let Some(home) = super::dirs_home() {
            roots.push(home.join(".grok").join("sessions"));
            roots.push(home.join(".config").join("grok").join("sessions"));
        }
        roots.into_iter().filter(|p| p.exists()).collect()
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        collect_generic_structured_turns(self.launcher(), roots, cursors)
    }
}

/// Shared structured JSONL/JSON turn parser for Manvi and Grok session stores.
fn collect_generic_structured_turns(
    launcher: &'static str,
    roots: &[PathBuf],
    cursors: &mut dyn AdapterCursorStore,
) -> Vec<CatalogDoc> {
    let mut docs = Vec::new();
    for root in roots {
        for path in walk_files(root, &["jsonl", "json"]) {
            let fallback_ts = file_mtime_iso(&path);
            let fallback_session = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(launcher)
                .to_string();
            let is_json = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"));

            if is_json {
                let Some((offset, bytes)) = read_new_bytes(launcher, &path, cursors) else {
                    continue;
                };
                if offset > 0 {
                    // JSON files are replaced/rewritten rather than line-appended;
                    // re-read full file when modified.
                    continue;
                }
                let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                extract_json_session_turns(
                    launcher,
                    &fallback_session,
                    &fallback_ts,
                    &val,
                    &mut docs,
                );
            } else {
                let mut current_cwd = String::new();
                let (lines, _) = read_new_lines(launcher, &path, cursors);
                for (offset, line) in lines {
                    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(cwd) =
                        first_str(&obj, &["cwd", "repo_path", "worktree", "workspace"])
                    {
                        current_cwd = cwd.to_string();
                    }
                    let session_id = first_str(&obj, &["session_id", "sessionId", "run_id", "id"])
                        .unwrap_or(&fallback_session);
                    let timestamp = first_str(&obj, &["timestamp", "ts_utc", "created_at"])
                        .unwrap_or(&fallback_ts);
                    let role = first_str(&obj, &["role", "kind", "type"]).unwrap_or("turn");

                    let mut parts = Vec::new();
                    let mut file_path =
                        first_str(&obj, &["file_path", "path"]).map(ToOwned::to_owned);
                    for field in [
                        "prompt", "content", "text", "message", "output", "command", "summary",
                    ] {
                        if let Some(v) = obj.get(field) {
                            extract_text_from_value(v, &mut parts, &mut file_path);
                        }
                    }
                    if parts.is_empty() {
                        continue;
                    }
                    let (repo_anchor, worktree_path) = anchor_and_worktree(&current_cwd);
                    let body =
                        truncate_chars(&format!("[{role}] {}", parts.join("\n")), MAX_BODY_CHARS);
                    docs.push(CatalogDoc {
                        doc_id: format!("{launcher}:{session_id}:{offset}"),
                        repo_anchor,
                        worktree_path,
                        launcher: launcher.to_string(),
                        source_kind: "turn".to_string(),
                        session_id: session_id.to_string(),
                        file_path,
                        checkpoint_ref: None,
                        timestamp: timestamp.to_string(),
                        body,
                    });
                }
            }
        }
    }
    docs
}

fn extract_json_session_turns(
    launcher: &str,
    fallback_session: &str,
    fallback_ts: &str,
    root_val: &Value,
    out: &mut Vec<CatalogDoc>,
) {
    let Some(obj) = root_val.as_object() else {
        return;
    };
    let session_id =
        first_str(obj, &["session_id", "sessionId", "run_id", "id"]).unwrap_or(fallback_session);
    let cwd = first_str(obj, &["cwd", "repo_path", "worktree", "workspace"]).unwrap_or("");
    let (repo_anchor, worktree_path) = anchor_and_worktree(cwd);

    if let Some(messages) = obj
        .get("messages")
        .or_else(|| obj.get("turns"))
        .and_then(Value::as_array)
    {
        for (idx, item) in messages.iter().enumerate() {
            let Some(m) = item.as_object() else { continue };
            let role = first_str(m, &["role", "kind", "type"]).unwrap_or("turn");
            let ts = first_str(m, &["timestamp", "ts_utc", "created_at"]).unwrap_or(fallback_ts);
            let mut parts = Vec::new();
            let mut file_path = first_str(m, &["file_path", "path"]).map(ToOwned::to_owned);
            for field in ["prompt", "content", "text", "message", "output", "command"] {
                if let Some(v) = m.get(field) {
                    extract_text_from_value(v, &mut parts, &mut file_path);
                }
            }
            if parts.is_empty() {
                continue;
            }
            let body = truncate_chars(&format!("[{role}] {}", parts.join("\n")), MAX_BODY_CHARS);
            out.push(CatalogDoc {
                doc_id: format!("{launcher}:{session_id}:turn-{idx}"),
                repo_anchor: repo_anchor.clone(),
                worktree_path: worktree_path.clone(),
                launcher: launcher.to_string(),
                source_kind: "turn".to_string(),
                session_id: session_id.to_string(),
                file_path,
                checkpoint_ref: None,
                timestamp: ts.to_string(),
                body,
            });
        }
        return;
    }

    let mut parts = Vec::new();
    let mut file_path = first_str(obj, &["file_path", "path"]).map(ToOwned::to_owned);
    for field in ["prompt", "content", "text", "message", "output", "summary"] {
        if let Some(v) = obj.get(field) {
            extract_text_from_value(v, &mut parts, &mut file_path);
        }
    }
    if !parts.is_empty() {
        out.push(CatalogDoc {
            doc_id: format!("{launcher}:{session_id}:0"),
            repo_anchor,
            worktree_path,
            launcher: launcher.to_string(),
            source_kind: "turn".to_string(),
            session_id: session_id.to_string(),
            file_path,
            checkpoint_ref: None,
            timestamp: first_str(obj, &["timestamp", "ts_utc"])
                .unwrap_or(fallback_ts)
                .to_string(),
            body: truncate_chars(&parts.join("\n"), MAX_BODY_CHARS),
        });
    }
}

// ── 5. Antigravity (agy) Adapter ─────────────────────────────────────────────

pub struct AntigravityCatalogAdapter;

fn load_agy_workspace_map() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(cfg) = crate::tool_config::default_config_dir() else {
        return map;
    };
    let dir = agy_workspaces_dir(&cfg);
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let session = first_str(&obj, &["session_id", "sessionId"])
            .map(ToOwned::to_owned)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
            });
        let cwd = first_str(&obj, &["cwd", "workspace", "repo_path", "path"]);
        if let (Some(sess), Some(dir_str)) = (session, cwd) {
            map.insert(sess.to_ascii_lowercase(), dir_str.to_string());
        }
    }
    map
}

impl SearchCatalogAdapter for AntigravityCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "agy"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        antigravity_homes()
            .into_iter()
            .filter(|p| p.exists())
            .collect()
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        let workspace_map = load_agy_workspace_map();
        let mut docs = Vec::new();
        for root in roots {
            // 1) Conversations JSONL/JSON files.
            let conv_dir = root.join("conversations");
            if conv_dir.exists() {
                for mut doc in
                    collect_generic_structured_turns(self.launcher(), &[conv_dir], cursors)
                {
                    if doc.repo_anchor.is_empty() {
                        if let Some(mapped) =
                            workspace_map.get(&doc.session_id.to_ascii_lowercase())
                        {
                            let (anchor, wt) = anchor_and_worktree(mapped);
                            doc.repo_anchor = anchor;
                            doc.worktree_path = wt;
                        }
                    }
                    docs.push(doc);
                }
            }

            // 2) Brain artifacts (`<agy_home>/brain/<uuid>/*.{md,json,jsonl}`).
            let brain_dir = root.join("brain");
            if brain_dir.exists() {
                for path in walk_files(&brain_dir, &["md", "jsonl", "json"]) {
                    let rel = path.strip_prefix(&brain_dir).unwrap_or(&path);
                    let session_id = rel
                        .components()
                        .next()
                        .and_then(|c| c.as_os_str().to_str())
                        .unwrap_or("agy-session")
                        .to_string();
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let fallback_ts = file_mtime_iso(&path);
                    let mapped_cwd = workspace_map
                        .get(&session_id.to_ascii_lowercase())
                        .cloned()
                        .unwrap_or_default();

                    if ext == "md" {
                        let Some((offset, bytes)) = read_new_bytes(self.launcher(), &path, cursors)
                        else {
                            continue;
                        };
                        let text = String::from_utf8_lossy(&bytes);
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let (repo_anchor, worktree_path) = anchor_and_worktree(&mapped_cwd);
                        let artifact_name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("artifact.md");
                        docs.push(CatalogDoc {
                            doc_id: format!("agy:{session_id}:{artifact_name}:{offset}"),
                            repo_anchor,
                            worktree_path,
                            launcher: self.launcher().to_string(),
                            source_kind: "turn".to_string(),
                            session_id,
                            file_path: None,
                            checkpoint_ref: None,
                            timestamp: fallback_ts,
                            body: truncate_chars(trimmed, MAX_BODY_CHARS),
                        });
                    } else if ext == "jsonl" {
                        let (lines, _) = read_new_lines(self.launcher(), &path, cursors);
                        for (offset, line) in lines {
                            let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line)
                            else {
                                continue;
                            };
                            let cwd = first_str(&obj, &["cwd", "workspace", "repo_path"])
                                .unwrap_or(&mapped_cwd);
                            let ts =
                                first_str(&obj, &["timestamp", "ts_utc"]).unwrap_or(&fallback_ts);
                            let role = first_str(&obj, &["role", "kind", "type"]).unwrap_or("turn");
                            let mut parts = Vec::new();
                            let mut file_path =
                                first_str(&obj, &["file_path", "path"]).map(ToOwned::to_owned);
                            for field in ["prompt", "content", "text", "message", "output"] {
                                if let Some(v) = obj.get(field) {
                                    extract_text_from_value(v, &mut parts, &mut file_path);
                                }
                            }
                            if parts.is_empty() {
                                continue;
                            }
                            let (repo_anchor, worktree_path) = anchor_and_worktree(cwd);
                            docs.push(CatalogDoc {
                                doc_id: format!("agy:{session_id}:{offset}"),
                                repo_anchor,
                                worktree_path,
                                launcher: self.launcher().to_string(),
                                source_kind: "turn".to_string(),
                                session_id: session_id.clone(),
                                file_path,
                                checkpoint_ref: None,
                                timestamp: ts.to_string(),
                                body: truncate_chars(
                                    &format!("[{role}] {}", parts.join("\n")),
                                    MAX_BODY_CHARS,
                                ),
                            });
                        }
                    } else if ext == "json" {
                        let Some((offset, bytes)) = read_new_bytes(self.launcher(), &path, cursors)
                        else {
                            continue;
                        };
                        if offset > 0 {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                            let before = docs.len();
                            extract_json_session_turns(
                                self.launcher(),
                                &session_id,
                                &fallback_ts,
                                &val,
                                &mut docs,
                            );
                            if !mapped_cwd.is_empty() {
                                let (anchor, wt) = anchor_and_worktree(&mapped_cwd);
                                for doc in &mut docs[before..] {
                                    if doc.repo_anchor.is_empty() {
                                        doc.repo_anchor = anchor.clone();
                                        doc.worktree_path = wt.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        docs
    }
}

// ── 6. Hosted PTY Adapter (`shell` + fallback PTY output) ────────────────────

pub struct HostedPtyCatalogAdapter;

#[derive(Debug, Clone)]
struct PtySessionMeta {
    repo_path: String,
    cwd: String,
    launcher: String,
}

fn load_pty_session_metadata() -> HashMap<String, PtySessionMeta> {
    let mut map = HashMap::new();
    let mut candidates = Vec::new();
    if let Some(cfg) = crate::tool_config::default_config_dir() {
        candidates.push(cfg.join(SESSION_LEDGER_FILE));
    }
    if let Some(legacy) = crate::tool_config::legacy_config_dir() {
        candidates.push(legacy.join(SESSION_LEDGER_FILE));
    }
    for path in candidates {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().flatten() {
            let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(term_id) = first_str(&obj, &["terminal_id", "row_id"]) else {
                continue;
            };
            let repo_path = first_str(&obj, &["repo_path"]).unwrap_or("").to_string();
            let cwd = first_str(&obj, &["cwd"]).unwrap_or(&repo_path).to_string();
            let launcher = first_str(&obj, &["launcher"])
                .unwrap_or("shell")
                .to_string();
            map.insert(
                term_id.to_string(),
                PtySessionMeta {
                    repo_path,
                    cwd,
                    launcher,
                },
            );
        }
    }
    map
}

/// Strips ANSI CSI/OSC escape sequences and carriage returns from raw PTY bytes.
pub fn strip_ansi_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    // CSI sequence: ESC [ ... final byte 0x40..=0x7E
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC sequence: ESC ] ... BEL or ST (ESC \)
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if ch == '\r' {
            continue;
        } else if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

impl SearchCatalogAdapter for HostedPtyCatalogAdapter {
    fn launcher(&self) -> &'static str {
        "shell"
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(dir) = host::default_dir() {
            let p = dir.join("transcripts");
            if p.exists() {
                roots.push(p);
            }
        }
        if let Some(dir) = host::legacy_dir() {
            let p = dir.join("transcripts");
            if p.exists() && !roots.contains(&p) {
                roots.push(p);
            }
        }
        roots
    }

    fn collect_from_roots(
        &self,
        roots: &[PathBuf],
        cursors: &mut dyn AdapterCursorStore,
    ) -> Vec<CatalogDoc> {
        let session_meta = load_pty_session_metadata();
        let mut docs = Vec::new();
        for root in roots {
            for path in walk_files(root, &["log"]) {
                let Some((offset, bytes)) = read_new_bytes(self.launcher(), &path, cursors) else {
                    continue;
                };
                let raw_text = String::from_utf8_lossy(&bytes);
                let cleaned = strip_ansi_escapes(&raw_text)
                    .replace("[gitpulse: transcript continues]", "")
                    .replace("[gitpulse: transcript ends]", "");
                let trimmed = cleaned.trim();
                if trimmed.is_empty() {
                    continue;
                }

                let session_id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("pty-session")
                    .to_string();
                let meta = session_meta.get(&session_id);
                let (repo_anchor, worktree_path) = if let Some(m) = meta {
                    let target = if !m.cwd.is_empty() {
                        &m.cwd
                    } else {
                        &m.repo_path
                    };
                    anchor_and_worktree(target)
                } else {
                    // Optional sibling `.cwd` sidecar for tests or standalone hosts.
                    let sidecar_cwd = fs::read_to_string(path.with_extension("cwd"))
                        .ok()
                        .unwrap_or_default();
                    anchor_and_worktree(&sidecar_cwd)
                };
                let launcher = meta
                    .map(|m| m.launcher.clone())
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| self.launcher().to_string());
                let timestamp = file_mtime_iso(&path);

                // Split into bounded chunks so large PTY sessions stay searchable and readable.
                let chars: Vec<char> = trimmed.chars().collect();
                for (chunk_idx, chunk) in chars.chunks(PTY_CHUNK_CHARS).enumerate() {
                    let body: String = chunk.iter().collect();
                    if body.trim().is_empty() {
                        continue;
                    }
                    docs.push(CatalogDoc {
                        doc_id: format!("pty:{session_id}:{offset}:{chunk_idx}"),
                        repo_anchor: repo_anchor.clone(),
                        worktree_path: worktree_path.clone(),
                        launcher: launcher.clone(),
                        source_kind: "pty".to_string(),
                        session_id: session_id.clone(),
                        file_path: None,
                        checkpoint_ref: None,
                        timestamp: timestamp.clone(),
                        body,
                    });
                }
            }
        }
        docs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MemCursors(HashMap<String, String>);

    impl AdapterCursorStore for MemCursors {
        fn get_cursor(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_cursor(&mut self, key: &str, value: &str) {
            self.0.insert(key.to_string(), value.to_string());
        }
    }

    #[test]
    fn registers_all_six_launchers() {
        let launchers: Vec<&str> = all_adapters().iter().map(|a| a.launcher()).collect();
        assert_eq!(
            launchers,
            vec!["claude", "codex", "manvi", "grok", "agy", "shell"]
        );
    }

    #[test]
    fn strip_ansi_removes_csi_and_osc_sequences() {
        let input = "\x1b]0;my-shell\x07\x1b[32mcargo test\x1b[0m\r\nok 12 passed\r\n";
        assert_eq!(strip_ansi_escapes(input), "cargo test\nok 12 passed\n");
    }

    #[test]
    fn all_six_adapters_extract_docs_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let repo_canon = fs::canonicalize(&repo).unwrap();
        let repo_str = repo_canon.to_string_lossy().into_owned();

        let mut cursors = MemCursors::default();

        // 1. Claude
        let claude_root = dir.path().join("claude");
        fs::create_dir_all(&claude_root).unwrap();
        fs::write(
            claude_root.join("sess-c1.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"sessionId\":\"sess-c1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:00:00Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Investigating auth.rs token expiry\"}},{{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{{\"file_path\":\"src/auth.rs\"}}}}]}}}}\n"
            ),
        )
        .unwrap();
        let c_docs = ClaudeCatalogAdapter.collect_from_roots(&[claude_root.clone()], &mut cursors);
        assert_eq!(c_docs.len(), 1);
        assert_eq!(c_docs[0].launcher, "claude");
        assert_eq!(c_docs[0].repo_anchor, repo_str);
        assert_eq!(c_docs[0].file_path.as_deref(), Some("src/auth.rs"));
        assert!(c_docs[0].body.contains("Investigating auth.rs"));
        // Second pass with no changes produces 0 docs (incremental).
        assert!(ClaudeCatalogAdapter
            .collect_from_roots(&[claude_root], &mut cursors)
            .is_empty());

        // 2. Codex
        let codex_root = dir.path().join("codex");
        fs::create_dir_all(&codex_root).unwrap();
        fs::write(
            codex_root.join("rollout-1.jsonl"),
            format!(
                "{{\"type\":\"session_meta\",\"timestamp\":\"2026-12-01T10:01:00Z\",\"payload\":{{\"id\":\"codex-1\",\"cwd\":{repo_str:?}}}}}\n\
                 {{\"type\":\"response_item\",\"timestamp\":\"2026-12-01T10:01:05Z\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"Updated retry backoff in client.rs\"}}]}}}}\n"
            ),
        )
        .unwrap();
        let x_docs = CodexCatalogAdapter.collect_from_roots(&[codex_root], &mut cursors);
        assert_eq!(x_docs.len(), 1);
        assert_eq!(x_docs[0].launcher, "codex");
        assert_eq!(x_docs[0].session_id, "codex-1");
        assert!(x_docs[0].body.contains("retry backoff"));

        // 3. Manvi
        let manvi_root = dir.path().join("manvi");
        fs::create_dir_all(&manvi_root).unwrap();
        fs::write(
            manvi_root.join("run-m1.jsonl"),
            format!(
                "{{\"session_id\":\"manvi-1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:02:00Z\",\"role\":\"assistant\",\"content\":\"Policy gate verified migrations/001.sql\",\"file_path\":\"migrations/001.sql\"}}\n"
            ),
        )
        .unwrap();
        let m_docs = ManviCatalogAdapter.collect_from_roots(&[manvi_root], &mut cursors);
        assert_eq!(m_docs.len(), 1);
        assert_eq!(m_docs[0].launcher, "manvi");
        assert_eq!(m_docs[0].file_path.as_deref(), Some("migrations/001.sql"));

        // 4. Grok
        let grok_root = dir.path().join("grok");
        fs::create_dir_all(&grok_root).unwrap();
        fs::write(
            grok_root.join("grok-1.jsonl"),
            format!(
                "{{\"session_id\":\"grok-1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:03:00Z\",\"role\":\"user\",\"prompt\":\"Explain websocket reconnect loop\"}}\n"
            ),
        )
        .unwrap();
        let g_docs = GrokCatalogAdapter.collect_from_roots(&[grok_root], &mut cursors);
        assert_eq!(g_docs.len(), 1);
        assert_eq!(g_docs[0].launcher, "grok");
        assert!(g_docs[0].body.contains("websocket reconnect"));

        // 5. Antigravity (agy)
        let agy_root = dir.path().join("agy");
        fs::create_dir_all(agy_root.join("conversations")).unwrap();
        fs::write(
            agy_root.join("conversations").join("agy-1.jsonl"),
            format!(
                "{{\"session_id\":\"agy-1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:04:00Z\",\"role\":\"assistant\",\"text\":\"Refactored graph lane solver\"}}\n"
            ),
        )
        .unwrap();
        let a_docs = AntigravityCatalogAdapter.collect_from_roots(&[agy_root], &mut cursors);
        assert_eq!(a_docs.len(), 1);
        assert_eq!(a_docs[0].launcher, "agy");
        assert!(a_docs[0].body.contains("graph lane solver"));

        // 6. Hosted PTY (shell)
        let pty_root = dir.path().join("pty");
        fs::create_dir_all(&pty_root).unwrap();
        fs::write(pty_root.join("term-1.cwd"), &repo_str).unwrap();
        fs::write(
            pty_root.join("term-1.log"),
            "\x1b[32m$ cargo test --lib\x1b[0m\r\ntest result: ok. 42 passed\r\n",
        )
        .unwrap();
        let p_docs = HostedPtyCatalogAdapter.collect_from_roots(&[pty_root], &mut cursors);
        assert_eq!(p_docs.len(), 1);
        assert_eq!(p_docs[0].launcher, "shell");
        assert_eq!(p_docs[0].source_kind, "pty");
        assert_eq!(p_docs[0].repo_anchor, repo_str);
        assert!(p_docs[0].body.contains("cargo test --lib"));
    }
}
