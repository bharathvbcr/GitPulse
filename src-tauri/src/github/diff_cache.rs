//! Streaming pull-request diff indexer and bounded LRU cache.
//!
//! Large pull requests can exceed both the legacy 512 KB inline preview cap and
//! GitHub REST pagination limits (>3,000 files). Rather than buffering an entire
//! diff string into the WebView or truncating files past 512 KB, this module
//! streams `gh pr diff` output once, records per-file byte offsets and line
//! checkpoints, spills oversized diffs to a temporary file cleaned up on drop,
//! and serves bounded (<256 KB) line slices per file on demand.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::{PullRequestDiff, MAX_PR_DIFF_BYTES};

/// Default total byte budget across all cached PR diff indexes (128 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Diffs larger than this threshold spill to a temporary file instead of staying
/// resident in heap memory, keeping RSS bounded for multi-megabyte PRs.
pub const SPILL_THRESHOLD_BYTES: usize = 4 * 1024 * 1024;

/// Maximum raw patch bytes returned in a single IPC chunk response.
/// Kept below 256 KiB so JSON serialization across the Tauri bridge never stalls
/// the WebView.
pub const MAX_CHUNK_BYTES: usize = 240 * 1024;

/// Default maximum lines per chunk when the caller passes 0.
pub const DEFAULT_CHUNK_LINES: usize = 400;

/// Record a byte offset every N lines within a file so seeking to an arbitrary
/// `start_line` requires scanning at most `LINE_CHECKPOINT_STRIDE - 1` lines.
const LINE_CHECKPOINT_STRIDE: usize = 64;

static SPILL_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Cache key uniquely identifying one pull request snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrDiffCacheKey {
    pub repo_path: String,
    pub number: u64,
    pub head_oid: String,
}

impl PrDiffCacheKey {
    pub fn new(repo_path: impl Into<String>, number: u64, head_oid: impl Into<String>) -> Self {
        Self {
            repo_path: repo_path.into(),
            number,
            head_oid: head_oid.into(),
        }
    }
}

/// Summary metadata for one file in a pull request diff manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDiffFileManifestEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub line_count: usize,
    pub byte_len: usize,
    pub binary: bool,
}

/// Complete file manifest for a pull request diff, returned without truncating
/// files past 512 KB.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDiffManifest {
    pub number: u64,
    pub head_oid: String,
    pub total_bytes: usize,
    pub total_files: usize,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub files: Vec<PrDiffFileManifestEntry>,
}

/// One bounded slice of lines for a single file within a cached PR diff.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDiffFileChunk {
    pub number: u64,
    pub head_oid: String,
    pub file_path: String,
    pub start_line: usize,
    pub line_count: usize,
    pub total_lines: usize,
    pub has_more: bool,
    pub next_start_line: usize,
    pub patch: String,
    pub byte_len: usize,
}

/// Backing storage for the raw diff bytes: in-memory for small PRs, or a
/// temporary spill file automatically unlinked when dropped.
#[derive(Debug)]
enum DiffStorage {
    Memory(Vec<u8>),
    SpillFile { path: PathBuf, len: usize },
}

impl DiffStorage {
    fn len(&self) -> usize {
        match self {
            Self::Memory(buf) => buf.len(),
            Self::SpillFile { len, .. } => *len,
        }
    }

    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        if len == 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::Memory(buf) => {
                let start = usize::try_from(offset).unwrap_or(buf.len()).min(buf.len());
                let end = start.saturating_add(len).min(buf.len());
                Ok(buf[start..end].to_vec())
            }
            Self::SpillFile { path, .. } => {
                let mut file = File::open(path)
                    .map_err(|e| format!("Failed to open PR diff spill file: {e}"))?;
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("Failed to seek PR diff spill file: {e}"))?;
                let mut out = vec![0u8; len];
                let mut read_total = 0;
                while read_total < len {
                    let n = file
                        .read(&mut out[read_total..])
                        .map_err(|e| format!("Failed to read PR diff spill file: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    read_total += n;
                }
                out.truncate(read_total);
                Ok(out)
            }
        }
    }
}

impl Drop for DiffStorage {
    fn drop(&mut self) {
        if let Self::SpillFile { path, .. } = self {
            let _ = fs::remove_file(path);
        }
    }
}

/// Internal per-file byte index stored inside [`IndexedPrDiff`].
#[derive(Debug, Clone)]
struct IndexedFileRecord {
    entry: PrDiffFileManifestEntry,
    byte_offset: u64,
    byte_len: usize,
    /// Byte offsets relative to `byte_offset` at lines 0, 64, 128, ...
    line_checkpoints: Vec<usize>,
}

/// One indexed pull request diff backed by memory or a spill file.
#[derive(Debug)]
pub struct IndexedPrDiff {
    pub number: u64,
    pub head_oid: String,
    storage: DiffStorage,
    files: Vec<IndexedFileRecord>,
    by_path: HashMap<String, usize>,
    total_additions: usize,
    total_deletions: usize,
}

impl IndexedPrDiff {
    /// Total raw diff bytes stored in this entry.
    pub fn total_bytes(&self) -> usize {
        self.storage.len()
    }

    /// True if this diff spilled to a temporary file on disk.
    pub fn is_spilled(&self) -> bool {
        matches!(self.storage, DiffStorage::SpillFile { .. })
    }

    /// Builds the full file manifest without truncating any files.
    pub fn manifest(&self) -> PrDiffManifest {
        PrDiffManifest {
            number: self.number,
            head_oid: self.head_oid.clone(),
            total_bytes: self.total_bytes(),
            total_files: self.files.len(),
            total_additions: self.total_additions,
            total_deletions: self.total_deletions,
            files: self.files.iter().map(|f| f.entry.clone()).collect(),
        }
    }

    /// Reads a bounded line slice for `file_path` starting at `start_line`
    /// (0-indexed line within that file's diff section).
    ///
    /// Guarantees the returned patch payload never exceeds [`MAX_CHUNK_BYTES`]
    /// while always making forward progress by at least one line when
    /// `start_line < total_lines`.
    pub fn read_file_chunk(
        &self,
        file_path: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<PrDiffFileChunk, String> {
        let Some(&idx) = self.by_path.get(file_path) else {
            return Err(format!(
                "File '{file_path}' not found in PR #{} diff",
                self.number
            ));
        };
        let record = &self.files[idx];
        let total_lines = record.entry.line_count;
        let requested_lines = if max_lines == 0 {
            DEFAULT_CHUNK_LINES
        } else {
            max_lines
        };

        if start_line >= total_lines || record.byte_len == 0 {
            return Ok(PrDiffFileChunk {
                number: self.number,
                head_oid: self.head_oid.clone(),
                file_path: record.entry.path.clone(),
                start_line: start_line.min(total_lines),
                line_count: 0,
                total_lines,
                has_more: false,
                next_start_line: total_lines,
                patch: String::new(),
                byte_len: 0,
            });
        }

        // Jump to the nearest checkpoint at or before `start_line`.
        let cp_idx = (start_line / LINE_CHECKPOINT_STRIDE)
            .min(record.line_checkpoints.len().saturating_sub(1));
        let cp_line = cp_idx * LINE_CHECKPOINT_STRIDE;
        let cp_rel_offset = record.line_checkpoints.get(cp_idx).copied().unwrap_or(0);
        let read_start = record.byte_offset + cp_rel_offset as u64;
        let remaining_in_file = record.byte_len.saturating_sub(cp_rel_offset);

        // Bound the raw read window to avoid reading a whole 50 MB file into memory
        // when only a 240 KB slice is needed. We allow extra headroom for the up-to-63
        // lines skipped from the checkpoint.
        let read_cap = remaining_in_file.min(MAX_CHUNK_BYTES.saturating_mul(2).max(512 * 1024));
        let raw_window = self.storage.read_range(read_start, read_cap)?;

        let mut cursor = 0usize;
        let mut current_line = cp_line;

        // Skip lines between checkpoint and `start_line`.
        while current_line < start_line && cursor < raw_window.len() {
            if let Some(nl) = raw_window[cursor..].iter().position(|&b| b == b'\n') {
                cursor += nl + 1;
                current_line += 1;
            } else {
                cursor = raw_window.len();
                current_line += 1;
                break;
            }
        }

        // If the checkpoint-to-start_line lines exceeded our initial read window
        // (e.g. giant minified lines), fall back to reading from `cp_rel_offset`
        // to the end of the file.
        let owned_full;
        let slice: &[u8] = if current_line < start_line && read_cap < remaining_in_file {
            owned_full = self.storage.read_range(read_start, remaining_in_file)?;
            cursor = 0;
            current_line = cp_line;
            while current_line < start_line && cursor < owned_full.len() {
                if let Some(nl) = owned_full[cursor..].iter().position(|&b| b == b'\n') {
                    cursor += nl + 1;
                    current_line += 1;
                } else {
                    cursor = owned_full.len();
                    break;
                }
            }
            &owned_full[cursor..]
        } else {
            &raw_window[cursor..]
        };

        // Collect up to `requested_lines` while staying within `MAX_CHUNK_BYTES`.
        let mut out = String::new();
        let mut pos = 0usize;
        let mut emitted = 0usize;

        while emitted < requested_lines && pos < slice.len() && start_line + emitted < total_lines {
            let line_end = match slice[pos..].iter().position(|&b| b == b'\n') {
                Some(nl) => pos + nl + 1,
                None => slice.len(),
            };
            let line_bytes = &slice[pos..line_end];
            let line_str = String::from_utf8_lossy(line_bytes);

            if emitted > 0 && out.len() + line_str.len() > MAX_CHUNK_BYTES {
                break;
            }

            if emitted == 0 && line_str.len() > MAX_CHUNK_BYTES {
                // Single oversized line (e.g. minified bundle): truncate on a UTF-8
                // boundary so the IPC chunk stays strictly under 256 KB while
                // advancing `next_start_line` by 1.
                let mut cut = MAX_CHUNK_BYTES.saturating_sub(32);
                while cut > 0 && !line_str.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.push_str(&line_str[..cut]);
                out.push_str("… [line truncated]\n");
                emitted += 1;
                break;
            }

            out.push_str(&line_str);
            pos = line_end;
            emitted += 1;
        }

        let next_start_line = (start_line + emitted).min(total_lines);
        let has_more = next_start_line < total_lines;
        let byte_len = out.len();

        Ok(PrDiffFileChunk {
            number: self.number,
            head_oid: self.head_oid.clone(),
            file_path: record.entry.path.clone(),
            start_line,
            line_count: emitted,
            total_lines,
            has_more,
            next_start_line,
            patch: out,
            byte_len,
        })
    }

    /// Builds a legacy [`PullRequestDiff`] (capped at [`MAX_PR_DIFF_BYTES`]) for
    /// backwards compatibility with `cmd_github_pr_diff`.
    pub fn read_legacy_diff(&self) -> Result<PullRequestDiff, String> {
        let total_bytes = self.total_bytes();
        let read_len = total_bytes.min(MAX_PR_DIFF_BYTES);
        let bytes = self.storage.read_range(0, read_len)?;
        let raw = String::from_utf8_lossy(&bytes);
        if total_bytes <= MAX_PR_DIFF_BYTES {
            return Ok(PullRequestDiff {
                number: self.number,
                patch: raw.into_owned(),
                truncated: false,
                total_bytes,
            });
        }
        let mut end = raw.len().min(MAX_PR_DIFF_BYTES);
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
        Ok(PullRequestDiff {
            number: self.number,
            patch: raw[..line_cut].to_string(),
            truncated: true,
            total_bytes,
        })
    }
}

/// Sink that buffers diff bytes in memory up to `spill_threshold`, then spills
/// transparently into a temporary file.
struct StorageWriter {
    spill_threshold: usize,
    mem: Vec<u8>,
    file: Option<(PathBuf, File)>,
    written: usize,
}

impl StorageWriter {
    fn new(spill_threshold: usize) -> Self {
        Self {
            spill_threshold,
            mem: Vec::new(),
            file: None,
            written: 0,
        }
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        if self.file.is_none() && self.written.saturating_add(data.len()) > self.spill_threshold {
            self.spill_to_disk()?;
        }
        if let Some((_, ref mut file)) = self.file {
            file.write_all(data)
                .map_err(|e| format!("Failed writing PR diff spill file: {e}"))?;
        } else {
            self.mem.extend_from_slice(data);
        }
        self.written = self.written.saturating_add(data.len());
        Ok(())
    }

    fn spill_to_disk(&mut self) -> Result<(), String> {
        let dir = std::env::temp_dir().join("gitpulse-pr-diff-cache");
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create PR diff spill directory: {e}"))?;
        let seq = SPILL_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("pr-diff-{}-{seq}.patch", std::process::id()));
        let mut file =
            File::create(&path).map_err(|e| format!("Failed to create PR diff spill file: {e}"))?;
        if !self.mem.is_empty() {
            file.write_all(&self.mem)
                .map_err(|e| format!("Failed to flush PR diff buffer to spill file: {e}"))?;
            self.mem.clear();
            self.mem.shrink_to_fit();
        }
        self.file = Some((path, file));
        Ok(())
    }

    fn finish(self) -> Result<DiffStorage, String> {
        if let Some((path, mut file)) = self.file {
            file.flush()
                .map_err(|e| format!("Failed to flush PR diff spill file: {e}"))?;
            Ok(DiffStorage::SpillFile {
                path,
                len: self.written,
            })
        } else {
            Ok(DiffStorage::Memory(self.mem))
        }
    }
}

/// Unquotes a git C-escaped path (e.g. `"dir/file with spaces.ts"`).
fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('"') || !trimmed.ends_with('"') || trimmed.len() < 2 {
        return trimmed.to_string();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let bytes_in = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes_in.len());
    let mut i = 0;
    while i < bytes_in.len() {
        if bytes_in[i] == b'\\' && i + 1 < bytes_in.len() {
            if i + 3 < bytes_in.len()
                && (b'0'..=b'7').contains(&bytes_in[i + 1])
                && (b'0'..=b'7').contains(&bytes_in[i + 2])
                && (b'0'..=b'7').contains(&bytes_in[i + 3])
            {
                let oct = ((bytes_in[i + 1] - b'0') << 6)
                    | ((bytes_in[i + 2] - b'0') << 3)
                    | (bytes_in[i + 3] - b'0');
                out.push(oct);
                i += 4;
                continue;
            }
            let escaped = match bytes_in[i + 1] {
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                b'a' => Some(0x07),
                b'b' => Some(0x08),
                b'f' => Some(0x0c),
                b'n' => Some(b'\n'),
                b'r' => Some(b'\r'),
                b't' => Some(b'\t'),
                b'v' => Some(0x0b),
                _ => None,
            };
            if let Some(b) = escaped {
                out.push(b);
                i += 2;
                continue;
            }
        }
        out.push(bytes_in[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_diff_prefix(raw: &str, prefix: &str) -> String {
    let clean = unquote_git_path(raw);
    if clean == "/dev/null" {
        return clean;
    }
    clean
        .strip_prefix(prefix)
        .map(str::to_string)
        .unwrap_or(clean)
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(after_quote) = rest.strip_prefix('"') {
        if let Some(first_end) = after_quote.find("\" ") {
            let split_at = 1 + first_end;
            let a_part = &rest[..=split_at];
            let b_part = rest[split_at + 2..].trim();
            return Some((
                strip_diff_prefix(a_part, "a/"),
                strip_diff_prefix(b_part, "b/"),
            ));
        }
    }
    if let Some(b_marker) = rest.find(" b/") {
        if b_marker > 0 {
            return Some((
                strip_diff_prefix(&rest[..b_marker], "a/"),
                strip_diff_prefix(&rest[b_marker + 1..], "b/"),
            ));
        }
    }
    let mut parts = rest.split_whitespace();
    let a = parts.next()?;
    let b = parts.next()?;
    Some((strip_diff_prefix(a, "a/"), strip_diff_prefix(b, "b/")))
}

struct ActiveFileBuilder {
    path: String,
    old_path: Option<String>,
    byte_offset: u64,
    byte_len: usize,
    line_count: usize,
    additions: usize,
    deletions: usize,
    binary: bool,
    saw_new_mode: bool,
    saw_deleted_mode: bool,
    rename_from: Option<String>,
    rename_to: Option<String>,
    in_hunk: bool,
    line_checkpoints: Vec<usize>,
}

impl ActiveFileBuilder {
    fn new(path: String, old_path: Option<String>, byte_offset: u64) -> Self {
        Self {
            path,
            old_path,
            byte_offset,
            byte_len: 0,
            line_count: 0,
            additions: 0,
            deletions: 0,
            binary: false,
            saw_new_mode: false,
            saw_deleted_mode: false,
            rename_from: None,
            rename_to: None,
            in_hunk: false,
            line_checkpoints: vec![0],
        }
    }

    fn finish(mut self) -> IndexedFileRecord {
        let status = if self.binary {
            "binary"
        } else if let (Some(from), Some(to)) = (&self.rename_from, &self.rename_to) {
            if from != to {
                self.old_path = Some(from.clone());
                self.path = to.clone();
                "renamed"
            } else {
                "modified"
            }
        } else if self.saw_deleted_mode {
            "deleted"
        } else if self.saw_new_mode {
            "added"
        } else {
            "modified"
        };

        IndexedFileRecord {
            entry: PrDiffFileManifestEntry {
                path: self.path,
                old_path: self.old_path,
                status: status.to_string(),
                additions: self.additions,
                deletions: self.deletions,
                line_count: self.line_count,
                byte_len: self.byte_len,
                binary: self.binary,
            },
            byte_offset: self.byte_offset,
            byte_len: self.byte_len,
            line_checkpoints: self.line_checkpoints,
        }
    }
}

/// Streams a raw unified diff from `reader`, writes it to memory or a spill
/// file, and indexes every file's boundaries, stats, and line checkpoints.
pub fn index_diff_stream<R: BufRead>(
    number: u64,
    head_oid: String,
    mut reader: R,
    spill_threshold: usize,
) -> Result<IndexedPrDiff, String> {
    let mut writer = StorageWriter::new(spill_threshold);
    let mut files: Vec<IndexedFileRecord> = Vec::new();
    let mut current: Option<ActiveFileBuilder> = None;
    let mut raw_line = Vec::with_capacity(512);
    let mut global_offset: u64 = 0;

    loop {
        raw_line.clear();
        let n = reader
            .read_until(b'\n', &mut raw_line)
            .map_err(|e| format!("Failed reading PR diff stream: {e}"))?;
        if n == 0 {
            break;
        }

        let line_str = String::from_utf8_lossy(&raw_line);
        let trimmed = line_str.trim_end_matches(['\r', '\n']);

        if trimmed.starts_with("diff --git ") {
            if let Some(active) = current.take() {
                files.push(active.finish());
            }
            let (old_path, new_path) =
                parse_diff_git_header(trimmed).unwrap_or_else(|| ("patch".into(), "patch".into()));
            let old_opt = if old_path != new_path {
                Some(old_path)
            } else {
                None
            };
            current = Some(ActiveFileBuilder::new(new_path, old_opt, global_offset));
        }

        if current.is_none() {
            current = Some(ActiveFileBuilder::new("patch".into(), None, global_offset));
        }

        if let Some(active) = current.as_mut() {
            if active.line_count > 0 && active.line_count % LINE_CHECKPOINT_STRIDE == 0 {
                active.line_checkpoints.push(active.byte_len);
            }
            active.line_count += 1;
            active.byte_len += n;

            if trimmed.starts_with("@@ ") {
                active.in_hunk = true;
            } else if active.in_hunk {
                if trimmed.starts_with('+') && !trimmed.starts_with("+++ ") {
                    active.additions += 1;
                } else if trimmed.starts_with('-') && !trimmed.starts_with("--- ") {
                    active.deletions += 1;
                }
            } else if trimmed.starts_with("new file mode ") {
                active.saw_new_mode = true;
            } else if trimmed.starts_with("deleted file mode ") {
                active.saw_deleted_mode = true;
            } else if let Some(rest) = trimmed.strip_prefix("rename from ") {
                active.rename_from = Some(unquote_git_path(rest));
            } else if let Some(rest) = trimmed.strip_prefix("rename to ") {
                active.rename_to = Some(unquote_git_path(rest));
            } else if trimmed == "GIT binary patch"
                || (trimmed.starts_with("Binary files ") && trimmed.ends_with(" differ"))
            {
                active.binary = true;
            } else if let Some(rest) = trimmed.strip_prefix("--- ") {
                let from_path = strip_diff_prefix(rest, "a/");
                if from_path == "/dev/null" {
                    active.saw_new_mode = true;
                } else if active.old_path.is_none() && active.path == "patch" {
                    active.old_path = Some(from_path);
                }
            } else if let Some(rest) = trimmed.strip_prefix("+++ ") {
                let to_path = strip_diff_prefix(rest, "b/");
                if to_path == "/dev/null" {
                    active.saw_deleted_mode = true;
                    if let Some(old) = active.old_path.clone() {
                        if old != "/dev/null" {
                            active.path = old;
                        }
                    }
                } else {
                    active.path = to_path;
                }
            }
        }

        writer.write_all(&raw_line)?;
        global_offset = global_offset.saturating_add(n as u64);
    }

    if let Some(active) = current.take() {
        files.push(active.finish());
    }

    let storage = writer.finish()?;
    let mut by_path = HashMap::with_capacity(files.len());
    let mut total_additions = 0usize;
    let mut total_deletions = 0usize;
    for (idx, record) in files.iter().enumerate() {
        total_additions = total_additions.saturating_add(record.entry.additions);
        total_deletions = total_deletions.saturating_add(record.entry.deletions);
        by_path.insert(record.entry.path.clone(), idx);
    }

    Ok(IndexedPrDiff {
        number,
        head_oid,
        storage,
        files,
        by_path,
        total_additions,
        total_deletions,
    })
}

/// Convenience helper for indexing an in-memory reader with the default spill
/// threshold.
pub fn index_diff_reader<R: Read>(
    number: u64,
    head_oid: String,
    reader: R,
) -> Result<IndexedPrDiff, String> {
    index_diff_stream(
        number,
        head_oid,
        BufReader::with_capacity(64 * 1024, reader),
        SPILL_THRESHOLD_BYTES,
    )
}

struct CacheEntry {
    diff: Arc<IndexedPrDiff>,
    bytes: usize,
    last_used: u64,
}

struct CacheInner {
    max_bytes: usize,
    total_bytes: usize,
    tick: u64,
    entries: HashMap<PrDiffCacheKey, CacheEntry>,
}

/// Bounded LRU cache of indexed pull request diffs, managed as Tauri state.
#[derive(Clone)]
pub struct PrDiffIndexCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl Default for PrDiffIndexCache {
    fn default() -> Self {
        Self::with_capacity_bytes(DEFAULT_MAX_CACHE_BYTES)
    }
}

impl PrDiffIndexCache {
    pub fn with_capacity_bytes(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner {
                max_bytes,
                total_bytes: 0,
                tick: 0,
                entries: HashMap::new(),
            })),
        }
    }

    /// Returns a cached PR diff index if present, refreshing its LRU timestamp.
    pub fn get(&self, key: &PrDiffCacheKey) -> Option<Arc<IndexedPrDiff>> {
        let mut guard = self.inner.lock().ok()?;
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        let entry = guard.entries.get_mut(key)?;
        entry.last_used = tick;
        Some(Arc::clone(&entry.diff))
    }

    /// Inserts an indexed PR diff, evicting stale `head_oid` entries for the
    /// same `(repo_path, number)` and evicting least-recently-used entries until
    /// within the byte budget.
    pub fn insert(&self, key: PrDiffCacheKey, diff: Arc<IndexedPrDiff>) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };

        // Evict stale revisions of the same PR so updates don't linger.
        let stale_keys: Vec<PrDiffCacheKey> = guard
            .entries
            .keys()
            .filter(|k| {
                k.repo_path == key.repo_path && k.number == key.number && k.head_oid != key.head_oid
            })
            .cloned()
            .collect();
        for stale in stale_keys {
            if let Some(removed) = guard.entries.remove(&stale) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes);
            }
        }

        if let Some(prev) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.bytes);
        }

        let bytes = diff.total_bytes();
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        guard.entries.insert(
            key.clone(),
            CacheEntry {
                diff,
                bytes,
                last_used: tick,
            },
        );
        guard.total_bytes = guard.total_bytes.saturating_add(bytes);

        // Evict LRU entries while over budget, always preserving the newly
        // inserted entry so a single oversized PR remains servable.
        while guard.total_bytes > guard.max_bytes && guard.entries.len() > 1 {
            let victim = guard
                .entries
                .iter()
                .filter(|(k, _)| *k != &key)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone());
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = guard.entries.remove(&victim_key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes);
            } else {
                break;
            }
        }
    }

    /// Evicts all cached entries for a pull request (e.g. on merge or close).
    pub fn evict_pr(&self, repo_path: &str, number: u64) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let to_remove: Vec<PrDiffCacheKey> = guard
            .entries
            .keys()
            .filter(|k| k.repo_path == repo_path && k.number == number)
            .cloned()
            .collect();
        for key in to_remove {
            if let Some(removed) = guard.entries.remove(&key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    /// Returns `(entry_count, total_bytes)` for diagnostics and unit tests.
    pub fn stats(&self) -> (usize, usize) {
        let Ok(guard) = self.inner.lock() else {
            return (0, 0);
        };
        (guard.entries.len(), guard.total_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_multi_file_diff() -> String {
        [
            "diff --git a/src/added.rs b/src/added.rs",
            "new file mode 100644",
            "--- /dev/null",
            "+++ b/src/added.rs",
            "@@ -0,0 +1,2 @@",
            "+pub fn hello() {}",
            "+pub fn world() {}",
            "diff --git a/src/old_name.ts b/src/new_name.ts",
            "similarity index 95%",
            "rename from src/old_name.ts",
            "rename to src/new_name.ts",
            "--- a/src/old_name.ts",
            "+++ b/src/new_name.ts",
            "@@ -1,2 +1,2 @@",
            "-export const a = 1;",
            "+export const a = 2;",
            " export const b = 3;",
            "diff --git a/assets/logo.png b/assets/logo.png",
            "Binary files a/assets/logo.png and b/assets/logo.png differ",
            "diff --git a/src/gone.txt b/src/gone.txt",
            "deleted file mode 100644",
            "--- a/src/gone.txt",
            "+++ /dev/null",
            "@@ -1,1 +0,0 @@",
            "-goodbye",
            "",
        ]
        .join("\n")
    }

    #[test]
    fn indexes_file_boundaries_statuses_and_line_counts() {
        let raw = sample_multi_file_diff();
        let indexed = index_diff_stream(
            42,
            "abc123".into(),
            Cursor::new(raw.as_bytes()),
            SPILL_THRESHOLD_BYTES,
        )
        .expect("index should succeed");

        let manifest = indexed.manifest();
        assert_eq!(manifest.number, 42);
        assert_eq!(manifest.head_oid, "abc123");
        assert_eq!(manifest.total_files, 4);
        assert_eq!(manifest.total_additions, 3);
        assert_eq!(manifest.total_deletions, 2);

        assert_eq!(manifest.files[0].path, "src/added.rs");
        assert_eq!(manifest.files[0].status, "added");
        assert_eq!(manifest.files[0].additions, 2);
        assert_eq!(manifest.files[0].line_count, 7);

        assert_eq!(manifest.files[1].path, "src/new_name.ts");
        assert_eq!(
            manifest.files[1].old_path.as_deref(),
            Some("src/old_name.ts")
        );
        assert_eq!(manifest.files[1].status, "renamed");
        assert_eq!(manifest.files[1].additions, 1);
        assert_eq!(manifest.files[1].deletions, 1);

        assert_eq!(manifest.files[2].path, "assets/logo.png");
        assert_eq!(manifest.files[2].status, "binary");
        assert!(manifest.files[2].binary);

        assert_eq!(manifest.files[3].path, "src/gone.txt");
        assert_eq!(manifest.files[3].status, "deleted");
        assert_eq!(manifest.files[3].deletions, 1);
    }

    #[test]
    fn streams_large_5mb_3100_file_diff_and_spills_without_truncation() {
        let mut raw = String::with_capacity(6 * 1024 * 1024);
        for idx in 0..3_100usize {
            raw.push_str(&format!(
                "diff --git a/pkg/file_{idx:04}.ts b/pkg/file_{idx:04}.ts\n\
                 --- a/pkg/file_{idx:04}.ts\n\
                 +++ b/pkg/file_{idx:04}.ts\n\
                 @@ -1,2 +1,20 @@\n"
            ));
            for line in 0..20 {
                raw.push_str(&format!(
                    "+export const value_{idx}_{line} = \"{}\";\n",
                    "x".repeat(64)
                ));
            }
        }
        assert!(raw.len() > 5 * 1024 * 1024);

        let indexed = index_diff_stream(
            9001,
            "deadbeef".into(),
            Cursor::new(raw.as_bytes()),
            256 * 1024, // force spill to disk
        )
        .expect("large diff should index cleanly");

        assert!(indexed.is_spilled());
        let manifest = indexed.manifest();
        assert_eq!(manifest.total_files, 3_100);
        assert_eq!(manifest.files[3_099].path, "pkg/file_3099.ts");

        // Read chunks from the very last file (well past 512 KB).
        let chunk1 = indexed
            .read_file_chunk("pkg/file_3099.ts", 0, 10)
            .expect("chunk 1");
        assert_eq!(chunk1.line_count, 10);
        assert!(chunk1.has_more);
        assert_eq!(chunk1.next_start_line, 10);
        assert!(chunk1.byte_len <= MAX_CHUNK_BYTES);

        let chunk2 = indexed
            .read_file_chunk("pkg/file_3099.ts", chunk1.next_start_line, 50)
            .expect("chunk 2");
        assert_eq!(chunk2.line_count, 14);
        assert!(!chunk2.has_more);
        assert!(chunk2.patch.contains("value_3099_19"));
    }

    #[test]
    fn enforces_256kb_chunk_cap_and_makes_forward_progress() {
        let mut raw = String::from(
            "diff --git a/big.js b/big.js\n--- a/big.js\n+++ b/big.js\n@@ -0,0 +1,100 @@\n",
        );
        for i in 0..100 {
            raw.push_str(&format!("+const row_{i} = \"{}\";\n", "a".repeat(5_000)));
        }
        let indexed = index_diff_stream(
            7,
            "oid".into(),
            Cursor::new(raw.as_bytes()),
            SPILL_THRESHOLD_BYTES,
        )
        .expect("index");

        let mut start = 0;
        let mut chunks = 0;
        let mut total_emitted = 0;
        loop {
            let chunk = indexed
                .read_file_chunk("big.js", start, 500)
                .expect("chunk");
            assert!(chunk.byte_len <= MAX_CHUNK_BYTES);
            assert!(chunk.line_count > 0);
            total_emitted += chunk.line_count;
            chunks += 1;
            if !chunk.has_more {
                break;
            }
            assert!(chunk.next_start_line > start);
            start = chunk.next_start_line;
        }
        assert!(chunks >= 2);
        assert_eq!(total_emitted, 104);
    }

    #[test]
    fn lru_cache_evicts_oldest_entries_and_stale_head_oids() {
        let cache = PrDiffIndexCache::with_capacity_bytes(1_000);
        let make_entry = |num: u64, oid: &str, size: usize| {
            let body = format!(
                "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -0,0 +1,1 @@\n+{}\n",
                "z".repeat(size)
            );
            Arc::new(
                index_diff_stream(num, oid.into(), Cursor::new(body.as_bytes()), 1024 * 1024)
                    .expect("index"),
            )
        };

        let k1 = PrDiffCacheKey::new("/repo", 1, "oid1");
        let k2 = PrDiffCacheKey::new("/repo", 2, "oid2");
        let k3 = PrDiffCacheKey::new("/repo", 3, "oid3");

        cache.insert(k1.clone(), make_entry(1, "oid1", 400));
        cache.insert(k2.clone(), make_entry(2, "oid2", 400));
        // Touch k1 so k2 becomes the least-recently-used entry.
        assert!(cache.get(&k1).is_some());

        // Inserting k3 pushes total past 1,000 bytes and must evict k2, keeping k1 and k3.
        cache.insert(k3.clone(), make_entry(3, "oid3", 400));
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());

        // Updating PR #1 to a new head_oid evicts the old head_oid for PR #1.
        let k1_new = PrDiffCacheKey::new("/repo", 1, "oid1-v2");
        cache.insert(k1_new.clone(), make_entry(1, "oid1-v2", 200));
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k1_new).is_some());

        // Explicit PR eviction removes all entries for that PR.
        cache.evict_pr("/repo", 1);
        assert!(cache.get(&k1_new).is_none());
    }
}
