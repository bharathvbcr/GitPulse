//! Native Rust document buffer and line-offset viewport service.
//!
//! Indexes line-start byte offsets for opened files without truncating at
//! `MAX_RENDER_LINES` (80,000) or requiring whole-file IPC serialization at
//! `MAX_FILE_BYTES` (8 MiB). Serves visible line slices via `get_lines`,
//! executes full-file literal/regex search natively via `search`, and releases
//! handles on `close_document` or repository eviction.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use regex::RegexBuilder;
use serde::Serialize;

use crate::engine::budget::MAX_FILE_BYTES;
use crate::engine::folder_browse;
use crate::engine::git_cli::{
    is_sandbox_symlink_escape, sandbox_join, sandbox_join_canonical, sandbox_join_entry,
    validate_repo_git_safe,
};
use crate::engine::regex_safety::has_unbounded_nesting;
use crate::engine::text_shape::{invalid_utf8_bytes, line_ending, LineEnding};
use crate::ipc_error::CommandError;

/// Safe working-memory ceiling for browser `<textarea>` inline editing.
pub const MAX_INLINE_EDIT_BYTES: u64 = MAX_FILE_BYTES;
const DEFAULT_MAX_SEARCH_MATCHES: usize = 5_000;
const INDEX_CHUNK_BYTES: usize = 64 * 1024;
const MAX_LINES_PER_REQUEST: usize = 2_000;
/// Cap on a single line's byte length returned over IPC to prevent a 100 MiB
/// minified single-line file from exploding one viewport frame.
const MAX_SINGLE_LINE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct OpenDocumentResponse {
    pub handle_id: u64,
    pub path: String,
    pub line_count: usize,
    pub byte_size: u64,
    pub is_binary: bool,
    pub eol: Option<LineEnding>,
    pub invalid_utf8_bytes: usize,
    pub disk_base: Option<String>,
    pub editable: bool,
    pub edit_blocked_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentLinesResponse {
    pub start_line: usize,
    pub total_lines: usize,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DocumentSearchMatch {
    pub line_index: usize,
    pub col_start: usize,
    pub length: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentSearchResponse {
    pub matches: Vec<DocumentSearchMatch>,
    pub truncated: bool,
    pub invalid: bool,
    pub reason: Option<String>,
}

enum DocumentBacking {
    DiskFile(PathBuf),
    InMemory(Vec<u8>),
}

struct DocumentSession {
    repo_key: String,
    rel_path: String,
    folder_mode: bool,
    backing: DocumentBacking,
    /// Byte offset of the start of each line (`line_offsets.len() == line_count`).
    line_offsets: Vec<u64>,
    byte_size: u64,
    is_binary: bool,
    eol: Option<LineEnding>,
    invalid_utf8: usize,
    disk_base: Option<String>,
}

struct IndexedStats {
    line_offsets: Vec<u64>,
    byte_size: u64,
    is_binary: bool,
    eol: Option<LineEnding>,
    invalid_utf8: usize,
    disk_base: Option<String>,
}

pub struct DocumentBufferService {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<u64, DocumentSession>>,
}

impl Default for DocumentBufferService {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentBufferService {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Opens a repository or registered-folder file, indexing all line offsets
    /// without truncating at `MAX_RENDER_LINES` or rejecting files past
    /// `MAX_FILE_BYTES`.
    pub fn open_document(
        &self,
        repo_path: &str,
        file_path: &str,
        folder_mode: bool,
    ) -> Result<OpenDocumentResponse, CommandError> {
        let (backing, compute_base) = if folder_mode {
            let root = folder_browse::require_registered_folder(repo_path)?;
            let dest = sandbox_join_canonical(&root, file_path)?;
            if !dest.is_file() {
                return Err(format!("File not found: {file_path}").into());
            }
            (DocumentBacking::DiskFile(dest), false)
        } else {
            let repo = validate_repo_git_safe(repo_path)?;
            sandbox_join(&repo, file_path)?;
            match sandbox_join_canonical(&repo, file_path) {
                Ok(dest) if dest.is_file() => (DocumentBacking::DiskFile(dest), true),
                Ok(_) => {
                    return Err(format!("File not found in working tree: {file_path}").into());
                }
                Err(err) if is_sandbox_symlink_escape(&err) => {
                    let entry = sandbox_join_entry(&repo, file_path)?;
                    let bytes = std::fs::read_link(&entry)
                        .map_err(|e| format!("Cannot read symlink '{file_path}': {e}"))?
                        .into_os_string()
                        .into_encoded_bytes();
                    (DocumentBacking::InMemory(bytes), false)
                }
                Err(err) => return Err(err.into()),
            }
        };

        let stats = index_backing(&backing, compute_base)?;
        let line_count = stats.line_offsets.len();
        let (editable, edit_blocked_reason) = evaluate_editability(
            folder_mode,
            stats.is_binary,
            stats.invalid_utf8,
            stats.eol,
            stats.byte_size,
        );

        let handle_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session = DocumentSession {
            repo_key: normalize_repo_key(repo_path),
            rel_path: file_path.to_string(),
            folder_mode,
            backing,
            line_offsets: stats.line_offsets,
            byte_size: stats.byte_size,
            is_binary: stats.is_binary,
            eol: stats.eol,
            invalid_utf8: stats.invalid_utf8,
            disk_base: stats.disk_base.clone(),
        };

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(handle_id, session);

        Ok(OpenDocumentResponse {
            handle_id,
            path: file_path.to_string(),
            line_count,
            byte_size: stats.byte_size,
            is_binary: stats.is_binary,
            eol: stats.eol,
            invalid_utf8_bytes: stats.invalid_utf8,
            disk_base: stats.disk_base,
            editable,
            edit_blocked_reason,
        })
    }

    /// Reads a viewport slice of lines `[start_line .. start_line + count]`
    /// directly from the indexed backing store.
    pub fn get_lines(
        &self,
        handle_id: u64,
        start_line: usize,
        count: usize,
    ) -> Result<DocumentLinesResponse, CommandError> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard.get(&handle_id).ok_or_else(|| {
            CommandError::from(format!("Document handle {handle_id} is not open"))
        })?;

        let total_lines = session.line_offsets.len();
        if start_line >= total_lines || count == 0 {
            return Ok(DocumentLinesResponse {
                start_line: start_line.min(total_lines),
                total_lines,
                lines: Vec::new(),
            });
        }

        let capped_count = count.min(MAX_LINES_PER_REQUEST);
        let end_line = start_line.saturating_add(capped_count).min(total_lines);
        let start_byte = session.line_offsets[start_line];
        let end_byte = if end_line < total_lines {
            session.line_offsets[end_line]
        } else {
            session.byte_size
        };

        let mut lines = Vec::with_capacity(end_line - start_line);
        let raw_slice = read_byte_range(&session.backing, start_byte, end_byte)?;

        for line_idx in start_line..end_line {
            let line_start = (session.line_offsets[line_idx] - start_byte) as usize;
            let line_end_abs = if line_idx + 1 < total_lines {
                session.line_offsets[line_idx + 1]
            } else {
                session.byte_size
            };
            let mut line_end = ((line_end_abs - start_byte) as usize).min(raw_slice.len());
            if line_end > line_start && raw_slice[line_end - 1] == b'\n' {
                line_end -= 1;
                if line_end > line_start && raw_slice[line_end - 1] == b'\r' {
                    line_end -= 1;
                }
            }
            let capped_end = line_end.min(line_start + MAX_SINGLE_LINE_BYTES);
            let text = String::from_utf8_lossy(&raw_slice[line_start..capped_end]).into_owned();
            lines.push(text);
        }

        Ok(DocumentLinesResponse {
            start_line,
            total_lines,
            lines,
        })
    }

    /// Searches across every line of an open document (including past line
    /// 80,000), returning UTF-16 match positions for jump navigation and
    /// inline highlighting.
    pub fn search(
        &self,
        handle_id: u64,
        query: &str,
        case_sensitive: bool,
        is_regex: bool,
        max_matches: Option<usize>,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<DocumentSearchResponse, CommandError> {
        if query.trim().is_empty() {
            return Ok(DocumentSearchResponse {
                matches: Vec::new(),
                truncated: false,
                invalid: false,
                reason: None,
            });
        }

        if is_regex && has_unbounded_nesting(query) {
            return Ok(DocumentSearchResponse {
                matches: Vec::new(),
                truncated: false,
                invalid: true,
                reason: Some("unbounded".to_string()),
            });
        }

        let pattern = if is_regex {
            query.to_string()
        } else {
            regex::escape(query)
        };
        let matcher = match RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(re) => re,
            Err(_) => {
                return Ok(DocumentSearchResponse {
                    matches: Vec::new(),
                    truncated: false,
                    invalid: true,
                    reason: Some("syntax".to_string()),
                });
            }
        };

        // Snapshot backing info so we don't hold the global mutex during a long scan.
        let (backing_clone, line_offsets, byte_size) = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = guard.get(&handle_id).ok_or_else(|| {
                CommandError::from(format!("Document handle {handle_id} is not open"))
            })?;
            let backing = match &session.backing {
                DocumentBacking::DiskFile(p) => DocumentBacking::DiskFile(p.clone()),
                DocumentBacking::InMemory(b) => DocumentBacking::InMemory(b.clone()),
            };
            (backing, session.line_offsets.clone(), session.byte_size)
        };

        let cap = max_matches
            .unwrap_or(DEFAULT_MAX_SEARCH_MATCHES)
            .clamp(1, 50_000);
        let mut matches = Vec::new();
        let mut truncated = false;
        let total_lines = line_offsets.len();

        match backing_clone {
            DocumentBacking::DiskFile(path) => {
                let mut file = File::open(&path).map_err(|e| {
                    CommandError::from(format!("Cannot open document for search: {e}"))
                })?;
                let mut reader = BufReader::with_capacity(INDEX_CHUNK_BYTES, &mut file);
                let mut buf = Vec::with_capacity(1024);

                for line_idx in 0..total_lines {
                    if (line_idx & 0xff) == 0 && is_cancelled() {
                        truncated = true;
                        break;
                    }
                    let start = line_offsets[line_idx];
                    let end = if line_idx + 1 < total_lines {
                        line_offsets[line_idx + 1]
                    } else {
                        byte_size
                    };
                    let len = (end - start) as usize;
                    buf.resize(len, 0);
                    reader.read_exact(&mut buf).map_err(|e| {
                        CommandError::from(format!("Read error during search: {e}"))
                    })?;

                    let trimmed = strip_line_ending(&buf);
                    let line_str = String::from_utf8_lossy(trimmed);
                    if collect_line_matches(&matcher, &line_str, line_idx, cap, &mut matches) {
                        truncated = true;
                        break;
                    }
                }
            }
            DocumentBacking::InMemory(bytes) => {
                for line_idx in 0..total_lines {
                    if (line_idx & 0xff) == 0 && is_cancelled() {
                        truncated = true;
                        break;
                    }
                    let start = line_offsets[line_idx] as usize;
                    let end = if line_idx + 1 < total_lines {
                        line_offsets[line_idx + 1] as usize
                    } else {
                        bytes.len()
                    };
                    let trimmed = strip_line_ending(&bytes[start..end.min(bytes.len())]);
                    let line_str = String::from_utf8_lossy(trimmed);
                    if collect_line_matches(&matcher, &line_str, line_idx, cap, &mut matches) {
                        truncated = true;
                        break;
                    }
                }
            }
        }

        Ok(DocumentSearchResponse {
            matches,
            truncated,
            invalid: false,
            reason: None,
        })
    }

    /// Releases an open document handle from memory.
    pub fn close_document(&self, handle_id: u64) -> bool {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&handle_id).is_some()
    }

    /// Releases all open document handles associated with `repo_path`.
    pub fn close_repo_documents(&self, repo_path: &str) -> usize {
        let key = normalize_repo_key(repo_path);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|_, session| session.repo_key != key);
        before - guard.len()
    }

    /// Re-indexes any open document handle for `(repo_path, file_path)` after
    /// an inline save writes new content to disk.
    pub fn refresh_path(&self, repo_path: &str, file_path: &str) {
        let key = normalize_repo_key(repo_path);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for session in guard.values_mut() {
            if session.repo_key == key && session.rel_path == file_path {
                if let Ok(stats) = index_backing(&session.backing, !session.folder_mode) {
                    session.line_offsets = stats.line_offsets;
                    session.byte_size = stats.byte_size;
                    session.is_binary = stats.is_binary;
                    session.eol = stats.eol;
                    session.invalid_utf8 = stats.invalid_utf8;
                    session.disk_base = stats.disk_base;
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn open_count(&self) -> usize {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    #[cfg(test)]
    pub(crate) fn open_path_for_test(
        &self,
        repo_path: &str,
        path: &Path,
    ) -> Result<OpenDocumentResponse, CommandError> {
        let backing = DocumentBacking::DiskFile(path.to_path_buf());
        let stats = index_backing(&backing, true)?;
        let line_count = stats.line_offsets.len();
        let (editable, edit_blocked_reason) = evaluate_editability(
            false,
            stats.is_binary,
            stats.invalid_utf8,
            stats.eol,
            stats.byte_size,
        );
        let handle_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session = DocumentSession {
            repo_key: normalize_repo_key(repo_path),
            rel_path: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            folder_mode: false,
            backing,
            line_offsets: stats.line_offsets,
            byte_size: stats.byte_size,
            is_binary: stats.is_binary,
            eol: stats.eol,
            invalid_utf8: stats.invalid_utf8,
            disk_base: stats.disk_base.clone(),
        };
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(handle_id, session);
        Ok(OpenDocumentResponse {
            handle_id,
            path: path.to_string_lossy().into_owned(),
            line_count,
            byte_size: stats.byte_size,
            is_binary: stats.is_binary,
            eol: stats.eol,
            invalid_utf8_bytes: stats.invalid_utf8,
            disk_base: stats.disk_base,
            editable,
            edit_blocked_reason,
        })
    }
}

pub fn global_document_buffer_service() -> &'static DocumentBufferService {
    static SERVICE: OnceLock<DocumentBufferService> = OnceLock::new();
    SERVICE.get_or_init(DocumentBufferService::new)
}

fn normalize_repo_key(repo_path: &str) -> String {
    repo_path.trim_end_matches(['/', '\\']).to_string()
}

fn evaluate_editability(
    folder_mode: bool,
    is_binary: bool,
    invalid_utf8: usize,
    eol: Option<LineEnding>,
    byte_size: u64,
) -> (bool, Option<String>) {
    if folder_mode {
        return (false, Some("Read-only folder mode.".to_string()));
    }
    if is_binary {
        return (
            false,
            Some("Binary files cannot be edited inline.".to_string()),
        );
    }
    if invalid_utf8 > 0 {
        let noun = if invalid_utf8 == 1 { "byte" } else { "bytes" };
        let verb = if invalid_utf8 == 1 { "is" } else { "are" };
        return (
            false,
            Some(format!(
                "{invalid_utf8} {noun} in this file {verb} not valid UTF-8 and show as \u{FFFD}. Editing is off because saving would replace them permanently."
            )),
        );
    }
    if eol == Some(LineEnding::Mixed) {
        return (
            false,
            Some(
                "This file mixes line endings. Editing is off because saving would rewrite every one of them."
                    .to_string(),
            ),
        );
    }
    if byte_size > MAX_INLINE_EDIT_BYTES {
        let mb = MAX_INLINE_EDIT_BYTES / (1024 * 1024);
        return (
            false,
            Some(format!(
                "Files larger than {mb} MiB open in read-only viewport mode to keep the editor responsive."
            )),
        );
    }
    (true, None)
}

fn index_backing(
    backing: &DocumentBacking,
    compute_base: bool,
) -> Result<IndexedStats, CommandError> {
    match backing {
        DocumentBacking::DiskFile(path) => index_disk_file(path, compute_base),
        DocumentBacking::InMemory(bytes) => Ok(index_bytes(bytes, compute_base)),
    }
}

fn index_bytes(bytes: &[u8], compute_base: bool) -> IndexedStats {
    let byte_size = bytes.len() as u64;
    let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
    let mut line_offsets = vec![0u64];
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            line_offsets.push((idx + 1) as u64);
        }
    }
    let eol = (!is_binary).then(|| line_ending(bytes));
    let invalid_utf8 = if is_binary {
        0
    } else {
        invalid_utf8_bytes(bytes)
    };
    let disk_base = (compute_base && byte_size <= MAX_INLINE_EDIT_BYTES)
        .then(|| crate::diff::content_token(Some(bytes)));
    IndexedStats {
        line_offsets,
        byte_size,
        is_binary,
        eol,
        invalid_utf8,
        disk_base,
    }
}

fn index_disk_file(path: &Path, compute_base: bool) -> Result<IndexedStats, CommandError> {
    let mut file = File::open(path)
        .map_err(|e| CommandError::from(format!("Cannot open '{}': {e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| CommandError::from(format!("Cannot inspect '{}': {e}", path.display())))?;
    let byte_size = meta.len();

    // Small/editable files fit well within MAX_INLINE_EDIT_BYTES: read once to
    // compute line offsets, UTF-8 validity, EOL, and disk_base in one pass.
    if byte_size <= MAX_INLINE_EDIT_BYTES {
        let mut bytes = Vec::with_capacity(byte_size as usize);
        file.read_to_end(&mut bytes)
            .map_err(|e| CommandError::from(format!("Cannot read '{}': {e}", path.display())))?;
        return Ok(index_bytes(&bytes, compute_base));
    }

    // Large file (> 8 MiB): stream in 64 KiB chunks so peak RAM stays tiny and
    // we only retain `Vec<u64>` line offsets.
    let mut line_offsets = Vec::with_capacity((byte_size / 40).min(1_000_000) as usize);
    line_offsets.push(0u64);

    let mut chunk = vec![0u8; INDEX_CHUNK_BYTES];
    let mut offset: u64 = 0;
    let mut is_binary = false;
    let mut lf = 0usize;
    let mut crlf = 0usize;
    let mut lone_cr = 0usize;
    let mut prev_was_cr = false;

    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|e| CommandError::from(format!("Cannot read '{}': {e}", path.display())))?;
        if n == 0 {
            break;
        }
        let slice = &chunk[..n];
        if offset < 8192 {
            let probe_len = (8192 - offset as usize).min(n);
            if slice[..probe_len].contains(&0) {
                is_binary = true;
            }
        }
        for (i, &b) in slice.iter().enumerate() {
            if prev_was_cr {
                if b == b'\n' {
                    crlf += 1;
                    line_offsets.push(offset + i as u64 + 1);
                    prev_was_cr = false;
                    continue;
                } else {
                    lone_cr += 1;
                    prev_was_cr = false;
                }
            }
            match b {
                b'\r' => prev_was_cr = true,
                b'\n' => {
                    lf += 1;
                    line_offsets.push(offset + i as u64 + 1);
                }
                _ => {}
            }
        }
        offset += n as u64;
    }
    if prev_was_cr {
        lone_cr += 1;
    }

    let eol = (!is_binary).then_some(match (lf, crlf, lone_cr) {
        (_, 0, 0) => LineEnding::Lf,
        (0, _, 0) => LineEnding::Crlf,
        _ => LineEnding::Mixed,
    });

    Ok(IndexedStats {
        line_offsets,
        byte_size: offset,
        is_binary,
        eol,
        invalid_utf8: 0,
        disk_base: None,
    })
}

fn read_byte_range(
    backing: &DocumentBacking,
    start: u64,
    end: u64,
) -> Result<Vec<u8>, CommandError> {
    if end <= start {
        return Ok(Vec::new());
    }
    let len = (end - start) as usize;
    match backing {
        DocumentBacking::DiskFile(path) => {
            let mut file = File::open(path)
                .map_err(|e| CommandError::from(format!("Cannot open document: {e}")))?;
            file.seek(SeekFrom::Start(start))
                .map_err(|e| CommandError::from(format!("Cannot seek document: {e}")))?;
            let mut buf = vec![0u8; len];
            file.read_exact(&mut buf)
                .map_err(|e| CommandError::from(format!("Cannot read document slice: {e}")))?;
            Ok(buf)
        }
        DocumentBacking::InMemory(bytes) => {
            let s = (start as usize).min(bytes.len());
            let e = (end as usize).min(bytes.len());
            Ok(bytes[s..e].to_vec())
        }
    }
}

fn strip_line_ending(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    if end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
        if end > 0 && bytes[end - 1] == b'\r' {
            end -= 1;
        }
    }
    &bytes[..end]
}

/// Collects matches in `line` (converting byte spans to UTF-16 offsets for JS),
/// returning `true` if `cap` was reached.
fn collect_line_matches(
    matcher: &regex::Regex,
    line: &str,
    line_index: usize,
    cap: usize,
    out: &mut Vec<DocumentSearchMatch>,
) -> bool {
    let mut byte_cursor = 0usize;
    let mut utf16_cursor = 0usize;

    for m in matcher.find_iter(line) {
        if out.len() >= cap {
            return true;
        }
        let start_b = m.start();
        let end_b = m.end();
        if start_b > byte_cursor {
            utf16_cursor += line[byte_cursor..start_b].encode_utf16().count();
        }
        let match_utf16_len = line[start_b..end_b].encode_utf16().count();
        out.push(DocumentSearchMatch {
            line_index,
            col_start: utf16_cursor,
            length: match_utf16_len,
        });
        utf16_cursor += match_utf16_len;
        byte_cursor = end_b;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn opens_250k_line_file_beyond_8mib_and_searches_past_line_80000() {
        let mut tmp = NamedTempFile::new().expect("temp file");
        for i in 0..250_000usize {
            if i == 195_432 {
                writeln!(
                    tmp,
                    "line {i}: NEEDLE_DEEP_MATCH_42 payload padding 0123456789abcdef"
                )
                .unwrap();
            } else {
                writeln!(
                    tmp,
                    "line {i}: ordinary log record payload padding 0123456789abcdef"
                )
                .unwrap();
            }
        }
        tmp.flush().unwrap();

        let svc = DocumentBufferService::new();
        let opened = svc
            .open_path_for_test("/virtual/repo", tmp.path())
            .expect("open 250k line file");
        assert!(opened.byte_size > MAX_FILE_BYTES);
        assert!(opened.line_count >= 250_000);
        assert!(!opened.is_binary);
        assert!(!opened.editable);
        assert!(opened.edit_blocked_reason.is_some());

        // Viewport slice past line 80,000
        let slice = svc.get_lines(opened.handle_id, 195_430, 5).unwrap();
        assert_eq!(slice.lines.len(), 5);
        assert!(slice.lines[2].contains("NEEDLE_DEEP_MATCH_42"));

        // Native search finds the match past line 80,000
        let search = svc
            .search(
                opened.handle_id,
                "NEEDLE_DEEP_MATCH_42",
                true,
                false,
                None,
                &|| false,
            )
            .unwrap();
        assert!(!search.invalid);
        assert!(!search.truncated);
        assert_eq!(search.matches.len(), 1);
        assert_eq!(search.matches[0].line_index, 195_432);

        // Exponential regex rejected cleanly
        let bad = svc
            .search(opened.handle_id, "(a+)+$", false, true, None, &|| false)
            .unwrap();
        assert!(bad.invalid);
        assert_eq!(bad.reason.as_deref(), Some("unbounded"));

        // Close releases handle
        assert!(svc.close_document(opened.handle_id));
        assert_eq!(svc.open_count(), 0);
    }

    #[test]
    fn close_repo_documents_evicts_only_matching_repo_handles() {
        let mut a = NamedTempFile::new().unwrap();
        writeln!(a, "alpha\nbeta").unwrap();
        let mut b = NamedTempFile::new().unwrap();
        writeln!(b, "gamma\ndelta").unwrap();

        let svc = DocumentBufferService::new();
        let doc_a = svc.open_path_for_test("/repo/a", a.path()).unwrap();
        let doc_b = svc.open_path_for_test("/repo/b", b.path()).unwrap();
        assert_eq!(svc.open_count(), 2);

        let closed = svc.close_repo_documents("/repo/a");
        assert_eq!(closed, 1);
        assert!(svc.get_lines(doc_a.handle_id, 0, 1).is_err());
        assert!(svc.get_lines(doc_b.handle_id, 0, 1).is_ok());
    }
}
