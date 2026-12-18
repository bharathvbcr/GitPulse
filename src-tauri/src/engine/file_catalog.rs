//! Bounded per-repository prefix-indexed file catalog with directory-slice reads
//! and server-side ranked file search.
//!
//! Replaces full-inventory IPC transfers (`cmd_list_repo_files`, which hard-failed
//! above 200,000 files and decoded huge string arrays on the webview main thread)
//! with a compact Rust-side catalog:
//!
//! - Streams `git ls-files -z --cached --others --exclude-standard` via
//!   [`git_cli::git_observed`] with `drains_stdout() == true`, avoiding an
//!   intermediate 64 MiB stdout buffer.
//! - Stores all paths in a single contiguous UTF-8 arena (`arena` + `offsets`)
//!   and a pre-lowercased arena (`lower_arena` + `lower_offsets`) with zero
//!   per-path heap allocations.
//! - Precomputes a prefix directory index (`dirs`) so `list_repo_dir` answers
//!   immediate children + recursive file counts in O(1) lookup + O(limit) slice.
//! - Runs ranked substring/prefix/fuzzy search in Rust (`search_repo_files`),
//!   preserving basename preference and `priority_paths` (touched-file) boosting.
//! - Bounds memory with a 4-repository LRU cache, a 1,000,000-entry safety
//!   ceiling (reporting `truncated: true` explicitly), and `trim_idle()` for
//!   idle memory shedding.

use crate::engine::git_cli::{self, validate_repo_git_safe};
use crate::engine::process::{
    OutputStream, ProcessObserver, DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Safety ceiling on indexed entries per repository. Repositories above this
/// cap are indexed up to the ceiling and explicitly marked `truncated: true`.
pub const MAX_CATALOG_FILES: usize = 1_000_000;

/// Maximum repositories held in the in-process catalog LRU at once.
pub const MAX_CATALOG_REPOS: usize = 4;

/// Default page size for `list_repo_dir`.
pub const DEFAULT_DIR_LIMIT: usize = 200;

/// Maximum page size for `list_repo_dir` (keeps every IPC payload bounded).
pub const MAX_DIR_LIMIT: usize = 500;

/// Default result window for `search_repo_files`.
pub const DEFAULT_SEARCH_LIMIT: usize = 100;

/// Maximum result window for `search_repo_files` (keeps every IPC payload bounded).
pub const MAX_SEARCH_LIMIT: usize = 500;

/// Upper bound on how long a cached catalog is reused without rebuilding,
/// ensuring untracked working-tree changes eventually refresh even when HEAD
/// and `.git/index` are unchanged.
pub const CATALOG_TTL: Duration = Duration::from_secs(60);

/// One immediate child (subdirectory or file) returned by `cmd_list_repo_dir`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoDirEntry {
    /// Final path segment (display name).
    pub name: String,
    /// Repository-relative path (no leading or trailing slash).
    pub path: String,
    /// `"dir"` or `"file"`.
    pub kind: String,
    /// Recursive file count under this directory, or `1` for a file.
    pub entry_count: usize,
}

/// Paginated immediate children of a repository directory prefix.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoDirListing {
    /// Normalized directory prefix (`""` for repository root).
    pub prefix: String,
    /// Slice of immediate children for this page.
    pub entries: Vec<RepoDirEntry>,
    /// Total immediate children in this directory.
    pub total_entries: usize,
    /// Next cursor offset if more children remain in this directory.
    pub next_cursor: Option<usize>,
    /// Total indexed files in the repository catalog.
    pub total_files: usize,
    /// `true` when the repository catalog hit its safety ceiling (`MAX_CATALOG_FILES`).
    pub truncated: bool,
}

/// Ranked server-side file search response returned by `cmd_search_repo_files`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoFileSearchResult {
    /// Top ranked matching repository-relative paths (bounded by `limit`).
    pub files: Vec<String>,
    /// Total number of catalog entries that matched the query.
    pub total_matches: usize,
    /// `true` when either more matches exist than `files.len()` or the catalog
    /// itself hit its safety ceiling.
    pub truncated: bool,
    /// `true` specifically when the underlying catalog hit `MAX_CATALOG_FILES`.
    pub catalog_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexFileIdentity {
    inode: u64,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogStamp {
    head_oid: Option<String>,
    index_identity: Option<IndexFileIdentity>,
}

#[derive(Debug, Clone)]
struct DirChild {
    is_dir: bool,
    /// For files: index into `RepoFileCatalog`'s arena. For dirs: `u32::MAX`.
    path_idx: u32,
    /// For dirs: repo-relative directory path (e.g. `"src/lib"`). Empty for files.
    dir_path: String,
    /// Recursive file count for dirs, `1` for files.
    entry_count: usize,
}

/// Compact prefix-indexed catalog for one repository snapshot.
#[derive(Debug)]
pub struct RepoFileCatalog {
    arena: String,
    offsets: Vec<u32>,
    lower_arena: String,
    lower_offsets: Vec<u32>,
    dirs: HashMap<String, Vec<DirChild>>,
    truncated: bool,
}

impl RepoFileCatalog {
    /// Number of indexed file paths in this catalog.
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    #[inline]
    fn path_at(&self, idx: usize) -> &str {
        let start = self.offsets[idx] as usize;
        let end = self.offsets[idx + 1] as usize;
        &self.arena[start..end]
    }

    #[inline]
    fn lower_path_at(&self, idx: usize) -> &str {
        let start = self.lower_offsets[idx] as usize;
        let end = self.lower_offsets[idx + 1] as usize;
        &self.lower_arena[start..end]
    }

    /// Builds a compact prefix-indexed catalog from raw (possibly unsorted or
    /// duplicated) sanitized paths.
    pub fn from_paths(mut paths: Vec<String>, truncated: bool) -> Self {
        paths.sort();
        paths.dedup();

        let count = paths.len();
        let total_bytes: usize = paths.iter().map(String::len).sum();
        let mut arena = String::with_capacity(total_bytes);
        let mut offsets = Vec::with_capacity(count + 1);
        let mut lower_arena = String::with_capacity(total_bytes);
        let mut lower_offsets = Vec::with_capacity(count + 1);
        offsets.push(0);
        lower_offsets.push(0);

        let mut dir_counts: HashMap<String, usize> = HashMap::new();
        let mut dir_subdirs: HashMap<String, Vec<String>> = HashMap::new();
        let mut dir_files: HashMap<String, Vec<u32>> = HashMap::new();

        for (idx, path) in paths.into_iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            // Guard against u32 byte-offset overflow on pathological inputs.
            if arena.len().saturating_add(path.len()) > u32::MAX as usize {
                break;
            }
            let lower = path.to_lowercase();
            if lower_arena.len().saturating_add(lower.len()) > u32::MAX as usize {
                break;
            }

            let parent = parent_prefix(&path);
            dir_files
                .entry(parent.to_string())
                .or_default()
                .push(idx_u32);

            let mut cur = parent;
            while !cur.is_empty() {
                if let Some(count_ref) = dir_counts.get_mut(cur) {
                    *count_ref += 1;
                } else {
                    let cur_owned = cur.to_string();
                    let cur_parent = parent_prefix(cur).to_string();
                    dir_counts.insert(cur_owned.clone(), 1);
                    dir_subdirs.entry(cur_parent).or_default().push(cur_owned);
                }
                cur = parent_prefix(cur);
            }

            arena.push_str(&path);
            offsets.push(arena.len() as u32);
            lower_arena.push_str(&lower);
            lower_offsets.push(lower_arena.len() as u32);
        }

        let mut all_dir_keys: Vec<String> = Vec::with_capacity(dir_files.len() + dir_subdirs.len());
        for key in dir_files.keys() {
            all_dir_keys.push(key.clone());
        }
        for key in dir_subdirs.keys() {
            if !dir_files.contains_key(key) {
                all_dir_keys.push(key.clone());
            }
        }

        let mut dirs: HashMap<String, Vec<DirChild>> = HashMap::with_capacity(all_dir_keys.len());
        for dir_key in all_dir_keys {
            let subdirs = dir_subdirs.remove(&dir_key).unwrap_or_default();
            let files = dir_files.remove(&dir_key).unwrap_or_default();
            let mut children: Vec<DirChild> = Vec::with_capacity(subdirs.len() + files.len());

            let mut dir_items: Vec<DirChild> = subdirs
                .into_iter()
                .map(|sub| {
                    let entry_count = dir_counts.get(&sub).copied().unwrap_or(0);
                    DirChild {
                        is_dir: true,
                        path_idx: u32::MAX,
                        dir_path: sub,
                        entry_count,
                    }
                })
                .collect();
            dir_items.sort_by(|a, b| {
                cmp_ascii_ci(basename(&a.dir_path), basename(&b.dir_path))
                    .then_with(|| a.dir_path.cmp(&b.dir_path))
            });

            let mut file_items: Vec<DirChild> = files
                .into_iter()
                .map(|path_idx| DirChild {
                    is_dir: false,
                    path_idx,
                    dir_path: String::new(),
                    entry_count: 1,
                })
                .collect();
            file_items.sort_by(|a, b| {
                let pa = &arena[offsets[a.path_idx as usize] as usize
                    ..offsets[a.path_idx as usize + 1] as usize];
                let pb = &arena[offsets[b.path_idx as usize] as usize
                    ..offsets[b.path_idx as usize + 1] as usize];
                cmp_ascii_ci(basename(pa), basename(pb)).then_with(|| pa.cmp(pb))
            });

            children.extend(dir_items);
            children.extend(file_items);
            dirs.insert(dir_key, children);
        }

        Self {
            arena,
            offsets,
            lower_arena,
            lower_offsets,
            dirs,
            truncated,
        }
    }

    /// Returns paginated immediate children of `prefix`.
    pub fn list_dir(&self, raw_prefix: &str, cursor: usize, limit: usize) -> RepoDirListing {
        let prefix = normalize_prefix(raw_prefix);
        let limit = limit.clamp(1, MAX_DIR_LIMIT);
        let Some(children) = self.dirs.get(&prefix) else {
            return RepoDirListing {
                prefix,
                entries: Vec::new(),
                total_entries: 0,
                next_cursor: None,
                total_files: self.len(),
                truncated: self.truncated,
            };
        };

        let total_entries = children.len();
        let start = cursor.min(total_entries);
        let end = start.saturating_add(limit).min(total_entries);
        let entries = children[start..end]
            .iter()
            .map(|child| {
                if child.is_dir {
                    RepoDirEntry {
                        name: basename(&child.dir_path).to_string(),
                        path: child.dir_path.clone(),
                        kind: "dir".to_string(),
                        entry_count: child.entry_count,
                    }
                } else {
                    let path = self.path_at(child.path_idx as usize);
                    RepoDirEntry {
                        name: basename(path).to_string(),
                        path: path.to_string(),
                        kind: "file".to_string(),
                        entry_count: 1,
                    }
                }
            })
            .collect();

        let next_cursor = (end < total_entries).then_some(end);
        RepoDirListing {
            prefix,
            entries,
            total_entries,
            next_cursor,
            total_files: self.len(),
            truncated: self.truncated,
        }
    }

    /// Runs ranked path search against the catalog, preserving basename
    /// preference and `priority_paths` (touched-file) boosting.
    pub fn search(
        &self,
        raw_query: &str,
        limit: usize,
        priority_paths: &[String],
    ) -> RepoFileSearchResult {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let total_files = self.len();
        if total_files == 0 {
            return RepoFileSearchResult {
                files: Vec::new(),
                total_matches: 0,
                truncated: self.truncated,
                catalog_truncated: self.truncated,
            };
        }

        let mut priority_order: HashMap<&str, usize> = HashMap::new();
        for (i, p) in priority_paths.iter().enumerate() {
            priority_order.entry(p.as_str()).or_insert(i);
        }

        let query = raw_query.trim().to_lowercase();
        if query.is_empty() {
            let mut files: Vec<String> = Vec::with_capacity(limit.min(total_files));
            let mut seen_priority: HashMap<&str, ()> = HashMap::new();
            for p in priority_paths {
                if files.len() >= limit {
                    break;
                }
                if seen_priority.contains_key(p.as_str()) {
                    continue;
                }
                if self.contains_path(p) {
                    seen_priority.insert(p.as_str(), ());
                    files.push(p.clone());
                }
            }
            for i in 0..total_files {
                if files.len() >= limit {
                    break;
                }
                let path = self.path_at(i);
                if !seen_priority.contains_key(path) {
                    files.push(path.to_string());
                }
            }
            let truncated = self.truncated || total_files > files.len();
            return RepoFileSearchResult {
                files,
                total_matches: total_files,
                truncated,
                catalog_truncated: self.truncated,
            };
        }

        let tokens: Vec<&str> = query.split_whitespace().collect();
        let mut heap: BinaryHeap<ScoredMatch> = BinaryHeap::with_capacity(limit + 1);
        let mut total_matches = 0usize;

        for idx in 0..total_files {
            let lower_path = self.lower_path_at(idx);
            let lower_base = basename(lower_path);

            let tier = if tokens.len() == 1 {
                score_single_token(tokens[0], lower_base, lower_path)
            } else {
                score_multi_token(&tokens, lower_base, lower_path)
            };

            let Some(tier) = tier else {
                continue;
            };
            total_matches += 1;

            let path = self.path_at(idx);
            let priority_rank = priority_order.get(path).copied();
            let candidate = ScoredMatch {
                is_regular: priority_rank.is_none(),
                tier,
                priority_rank: priority_rank.unwrap_or(usize::MAX),
                path_len: path.len(),
                idx,
            };

            if heap.len() < limit {
                heap.push(candidate);
            } else if let Some(worst) = heap.peek() {
                // Max-heap: `worst` is the largest (least-good) item currently kept.
                if candidate < *worst {
                    heap.pop();
                    heap.push(candidate);
                }
            }
        }

        let mut best: Vec<ScoredMatch> = heap.into_vec();
        best.sort();
        let files: Vec<String> = best
            .into_iter()
            .map(|m| self.path_at(m.idx).to_string())
            .collect();
        let truncated = self.truncated || total_matches > files.len();
        RepoFileSearchResult {
            files,
            total_matches,
            truncated,
            catalog_truncated: self.truncated,
        }
    }

    fn contains_path(&self, target: &str) -> bool {
        let mut lo = 0usize;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.path_at(mid).cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return true,
            }
        }
        false
    }
}

/// Ordered so smaller values are BETTER matches. `BinaryHeap` (max-heap) keeps
/// the worst of the top-K at the root so better items replace it in O(log K).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScoredMatch {
    is_regular: bool,
    tier: u8,
    priority_rank: usize,
    path_len: usize,
    idx: usize,
}

impl Ord for ScoredMatch {
    fn cmp(&self, other: &Self) -> Ordering {
        (
            self.is_regular,
            self.tier,
            self.priority_rank,
            self.path_len,
            self.idx,
        )
            .cmp(&(
                other.is_regular,
                other.tier,
                other.priority_rank,
                other.path_len,
                other.idx,
            ))
    }
}

impl PartialOrd for ScoredMatch {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[inline]
fn score_single_token(needle: &str, lower_base: &str, lower_path: &str) -> Option<u8> {
    if lower_base == needle {
        Some(0)
    } else if lower_base.starts_with(needle) {
        Some(1)
    } else if lower_base.contains(needle) {
        Some(2)
    } else if lower_path.starts_with(needle) {
        Some(3)
    } else if lower_path.contains(needle) {
        Some(4)
    } else if is_subsequence(needle, lower_base) {
        Some(5)
    } else if is_subsequence(needle, lower_path) {
        Some(6)
    } else {
        None
    }
}

fn score_multi_token(tokens: &[&str], lower_base: &str, lower_path: &str) -> Option<u8> {
    let mut all_in_base = true;
    let mut all_substr = true;
    for &tok in tokens {
        if lower_base.contains(tok) {
            continue;
        }
        all_in_base = false;
        if lower_path.contains(tok) {
            continue;
        }
        all_substr = false;
        if !is_subsequence(tok, lower_path) {
            return None;
        }
    }
    if all_in_base {
        Some(1)
    } else if all_substr {
        Some(3)
    } else {
        Some(6)
    }
}

#[inline]
fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let nb = needle.as_bytes();
    let hb = haystack.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    let mut ni = 0usize;
    for &b in hb {
        if b == nb[ni] {
            ni += 1;
            if ni == nb.len() {
                return true;
            }
        }
    }
    false
}

#[inline]
fn parent_prefix(path: &str) -> &str {
    match path.rfind('/') {
        Some(pos) => &path[..pos],
        None => "",
    }
}

#[inline]
fn basename(path: &str) -> &str {
    match path.rfind('/') {
        Some(pos) => &path[pos + 1..],
        None => path,
    }
}

#[inline]
fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    for (ba, bb) in a.bytes().zip(b.bytes()) {
        let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn normalize_prefix(raw: &str) -> String {
    raw.replace('\\', "/").trim_matches('/').to_string()
}

fn is_safe_repo_entry(entry: &str) -> bool {
    if entry.is_empty()
        || entry
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !Path::new(entry)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return false;
    }
    git_cli::sandbox_join(Path::new("."), entry).is_ok()
}

/// Streams NUL-separated `git ls-files -z` records directly into a path list,
/// stopping cleanly at `max_files` without buffering the full stdout stream.
struct LsFilesObserver {
    max_files: usize,
    pending: Vec<u8>,
    paths: Vec<String>,
    truncated: bool,
}

impl LsFilesObserver {
    fn new(max_files: usize) -> Self {
        Self {
            max_files,
            pending: Vec::with_capacity(4096),
            paths: Vec::new(),
            truncated: false,
        }
    }

    fn ingest_record(&mut self, record: &[u8]) {
        if self.truncated || record.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(record);
        let entry = text.trim_end_matches('/');
        if !is_safe_repo_entry(entry) {
            return;
        }
        if self.paths.last().map(String::as_str) == Some(entry) {
            return;
        }
        if self.paths.len() >= self.max_files {
            self.truncated = true;
            return;
        }
        self.paths.push(entry.to_string());
    }

    fn finish_tail(&mut self) {
        if !self.pending.is_empty() && !self.truncated {
            let tail = std::mem::take(&mut self.pending);
            self.ingest_record(&tail);
        }
    }
}

impl ProcessObserver for LsFilesObserver {
    fn cancelled(&self) -> bool {
        self.truncated
    }

    fn drains_stdout(&self) -> bool {
        true
    }

    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        if !matches!(stream, OutputStream::Stdout) || self.truncated || bytes.is_empty() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        let mut start = 0usize;
        while let Some(rel) = self.pending[start..].iter().position(|&b| b == 0) {
            let end = start + rel;
            let record = self.pending[start..end].to_vec();
            self.ingest_record(&record);
            start = end + 1;
            if self.truncated {
                self.pending.clear();
                return;
            }
        }
        if start > 0 {
            self.pending.drain(..start);
        }
    }
}

#[cfg(unix)]
fn file_inode(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_inode(_meta: &std::fs::Metadata) -> u64 {
    0
}

fn read_index_identity(path: &Path) -> Option<IndexFileIdentity> {
    let meta = std::fs::metadata(path).ok()?;
    Some(IndexFileIdentity {
        inode: file_inode(&meta),
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn read_head_oid(private_git_dir: &Path, common_git_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(private_git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    if let Some(ref_name) = trimmed.strip_prefix("ref:") {
        let ref_rel = ref_name.trim();
        for base in [private_git_dir, common_git_dir] {
            if let Ok(oid) = std::fs::read_to_string(base.join(ref_rel)) {
                return Some(format!("{ref_rel}:{}", oid.trim()));
            }
        }
        if let Ok(packed) = std::fs::read_to_string(common_git_dir.join("packed-refs")) {
            for line in packed.lines() {
                if line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((oid, name)) = line.split_once(' ') {
                    if name.trim() == ref_rel {
                        return Some(format!("{ref_rel}:{}", oid.trim()));
                    }
                }
            }
        }
        Some(format!("unborn:{ref_rel}"))
    } else {
        Some(trimmed.to_string())
    }
}

fn read_catalog_stamp(repo: &Path) -> Option<CatalogStamp> {
    let (private_dir, common_dir) = crate::repository_trust::git_directories(repo).ok()?;
    Some(CatalogStamp {
        head_oid: read_head_oid(&private_dir, &common_dir),
        index_identity: read_index_identity(&private_dir.join("index")),
    })
}

fn build_catalog_for_repo(repo: &Path, max_files: usize) -> Result<RepoFileCatalog, CommandError> {
    let mut observer = LsFilesObserver::new(max_files);
    let run = git_cli::git_observed(
        repo,
        &[
            "-c",
            "core.quotepath=off",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        DEFAULT_TIMEOUT,
        MAX_DRAINED_OUTPUT_BYTES,
        &mut observer,
    )?;

    observer.finish_tail();

    if !observer.truncated {
        if let Some(reason) = run.incomplete {
            return Err(format!(
                "Failed to build file catalog: git ls-files output was incomplete ({})",
                reason.describe()
            )
            .into());
        }
        if !run.success {
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                "git ls-files exited with an error".to_string()
            } else {
                stderr
            };
            return Err(format!("Failed to build file catalog: {detail}").into());
        }
    }

    Ok(RepoFileCatalog::from_paths(
        observer.paths,
        observer.truncated,
    ))
}

struct CachedCatalog {
    repo: PathBuf,
    stamp: CatalogStamp,
    built_at: Instant,
    catalog: Arc<RepoFileCatalog>,
}

struct CatalogLru {
    entries: Vec<CachedCatalog>,
    capacity: usize,
}

impl CatalogLru {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    fn get(
        &mut self,
        repo: &Path,
        stamp: &CatalogStamp,
        now: Instant,
    ) -> Option<Arc<RepoFileCatalog>> {
        let pos = self.entries.iter().position(|entry| entry.repo == repo)?;
        let fresh = self.entries[pos].stamp == *stamp
            && now.saturating_duration_since(self.entries[pos].built_at) < CATALOG_TTL;
        if !fresh {
            self.entries.remove(pos);
            return None;
        }
        let entry = self.entries.remove(pos);
        let catalog = Arc::clone(&entry.catalog);
        self.entries.push(entry);
        Some(catalog)
    }

    fn put(
        &mut self,
        repo: PathBuf,
        stamp: CatalogStamp,
        catalog: Arc<RepoFileCatalog>,
        now: Instant,
    ) {
        if let Some(pos) = self.entries.iter().position(|entry| entry.repo == repo) {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push(CachedCatalog {
            repo,
            stamp,
            built_at: now,
            catalog,
        });
    }

    fn evict_repo(&mut self, repo: &Path) -> bool {
        if let Some(pos) = self.entries.iter().position(|entry| entry.repo == repo) {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }

    fn clear(&mut self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        count
    }
}

static CATALOG_CACHE: OnceLock<Mutex<CatalogLru>> = OnceLock::new();

fn catalog_cache() -> &'static Mutex<CatalogLru> {
    CATALOG_CACHE.get_or_init(|| Mutex::new(CatalogLru::new(MAX_CATALOG_REPOS)))
}

fn lock_cache() -> std::sync::MutexGuard<'static, CatalogLru> {
    catalog_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn get_or_build_catalog(
    repo_path: &str,
    force: bool,
    max_files: usize,
) -> Result<Arc<RepoFileCatalog>, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let stamp = read_catalog_stamp(&repo);
    let now = Instant::now();

    if !force {
        if let Some(ref stamp) = stamp {
            if let Some(hit) = lock_cache().get(&repo, stamp, now) {
                return Ok(hit);
            }
        }
    }

    let built = Arc::new(build_catalog_for_repo(&repo, max_files)?);

    // Re-read stamp after building so a write racing the build does not poison
    // the cache with a stale stamp.
    if let Some(ref before) = stamp {
        if read_catalog_stamp(&repo).as_ref() == Some(before) {
            lock_cache().put(repo, before.clone(), Arc::clone(&built), Instant::now());
        }
    }

    Ok(built)
}

/// Lists immediate children of `prefix` in `repo_path` from the prefix-indexed
/// catalog, paginated by `cursor` and `limit` (clamped to `1..=500`).
pub fn list_repo_dir(
    repo_path: &str,
    prefix: &str,
    cursor: Option<usize>,
    limit: Option<usize>,
    force: bool,
) -> Result<RepoDirListing, CommandError> {
    let catalog = get_or_build_catalog(repo_path, force, MAX_CATALOG_FILES)?;
    Ok(catalog.list_dir(
        prefix,
        cursor.unwrap_or(0),
        limit.unwrap_or(DEFAULT_DIR_LIMIT),
    ))
}

/// Searches repository paths server-side in Rust and returns ranked matches
/// bounded by `limit` (clamped to `1..=500`).
pub fn search_repo_files(
    repo_path: &str,
    query: &str,
    limit: Option<usize>,
    priority_paths: Option<&[String]>,
) -> Result<RepoFileSearchResult, CommandError> {
    let catalog = get_or_build_catalog(repo_path, false, MAX_CATALOG_FILES)?;
    Ok(catalog.search(
        query,
        limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
        priority_paths.unwrap_or(&[]),
    ))
}

/// Drops all cached file catalogs during idle memory trimming.
pub fn trim_idle() -> usize {
    lock_cache().clear()
}

/// Drops one repository's cached file catalog (if held).
pub fn evict_repo(repo_path: &str) -> bool {
    let Ok(canonical) = Path::new(repo_path).canonicalize() else {
        return false;
    };
    lock_cache().evict_repo(&canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn git_in(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn seed_synthetic_index(dir: &Path, count: usize) {
        git_in(dir, &["init", "-b", "main"]);
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let mut child = Command::new("git")
            .args(["update-index", "--index-info"])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_locked()
            .expect("spawn update-index");
        {
            let stdin = child.stdin.as_mut().expect("stdin pipe");
            let mut writer = std::io::BufWriter::new(stdin);
            for i in 0..count {
                let pkg = i / 1000;
                let sub = (i / 50) % 20;
                writeln!(
                    writer,
                    "100644 {oid} 0\tpackages/pkg-{pkg:03}/src/mod-{sub:02}/file-{i:06}.ts"
                )
                .unwrap();
            }
            writeln!(writer, "100644 {oid} 0\tREADME.md").unwrap();
            writeln!(
                writer,
                "100644 {oid} 0\tpackages/pkg-123/src/mod-07/needle_target.ts"
            )
            .unwrap();
        }
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn builds_250k_entry_catalog_lists_dirs_and_searches_with_ranking() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_synthetic_index(dir.path(), 250_000);
        let repo = dir.path().to_string_lossy().to_string();

        // Root listing returns immediate children only (`packages/` dir + `README.md`),
        // never shipping all 250,000 paths.
        let root = list_repo_dir(&repo, "", Some(0), Some(50), false)
            .expect("250k catalog must build without failing");
        assert!(!root.truncated);
        assert_eq!(root.total_files, 250_002);
        assert_eq!(root.total_entries, 2);
        assert_eq!(root.entries.len(), 2);
        assert_eq!(root.entries[0].kind, "dir");
        assert_eq!(root.entries[0].path, "packages");
        assert_eq!(root.entries[0].entry_count, 250_001);
        assert_eq!(root.entries[1].kind, "file");
        assert_eq!(root.entries[1].path, "README.md");

        // Expanding `packages` paginates at the requested limit (50 of 250).
        let page1 = list_repo_dir(&repo, "packages", Some(0), Some(50), false).unwrap();
        assert_eq!(page1.total_entries, 250);
        assert_eq!(page1.entries.len(), 50);
        assert_eq!(page1.next_cursor, Some(50));

        // Server-side search finds deeply nested file with basename preference.
        let hits = search_repo_files(&repo, "needle_target", Some(20), None).unwrap();
        assert!(!hits.catalog_truncated);
        assert_eq!(
            hits.files.first().map(String::as_str),
            Some("packages/pkg-123/src/mod-07/needle_target.ts")
        );

        // Priority (touched) files are boosted above non-priority matches.
        let priority = vec!["packages/pkg-200/src/mod-00/file-200000.ts".to_string()];
        let boosted = search_repo_files(&repo, "file-200", Some(10), Some(&priority)).unwrap();
        assert_eq!(
            boosted.files.first().map(String::as_str),
            Some("packages/pkg-200/src/mod-00/file-200000.ts")
        );

        // Clean up cache entry.
        assert!(evict_repo(&repo));
    }

    #[test]
    fn reports_truncation_explicitly_when_safety_cap_exceeded() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_synthetic_index(dir.path(), 50);
        let repo = dir.path().to_string_lossy().to_string();

        let catalog = get_or_build_catalog(&repo, true, 25).expect("capped build succeeds");
        assert!(catalog.is_truncated());
        assert_eq!(catalog.len(), 25);

        let dir_listing = catalog.list_dir("", 0, 50);
        assert!(dir_listing.truncated);
        let search_res = catalog.search("file", 10, &[]);
        assert!(search_res.truncated);
        assert!(search_res.catalog_truncated);
    }

    #[test]
    fn lru_evicts_oldest_repository_beyond_capacity() {
        let mut lru = CatalogLru::new(2);
        let stamp = CatalogStamp {
            head_oid: Some("abc".into()),
            index_identity: None,
        };
        let now = Instant::now();
        let cat = Arc::new(RepoFileCatalog::from_paths(vec!["a.ts".into()], false));

        lru.put(PathBuf::from("/r/1"), stamp.clone(), Arc::clone(&cat), now);
        lru.put(PathBuf::from("/r/2"), stamp.clone(), Arc::clone(&cat), now);
        // Touch /r/1 so /r/2 becomes LRU.
        assert!(lru.get(Path::new("/r/1"), &stamp, now).is_some());
        lru.put(PathBuf::from("/r/3"), stamp.clone(), Arc::clone(&cat), now);

        assert!(lru.get(Path::new("/r/2"), &stamp, now).is_none());
        assert!(lru.get(Path::new("/r/1"), &stamp, now).is_some());
        assert!(lru.get(Path::new("/r/3"), &stamp, now).is_some());
        assert_eq!(lru.clear(), 2);
    }

    #[test]
    fn rejects_non_repository_directory_loudly() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().to_string_lossy().to_string();
        let err =
            list_repo_dir(&path, "", None, None, false).expect_err("non-git dir must fail loudly");
        assert!(!err.message().is_empty());
    }
}
