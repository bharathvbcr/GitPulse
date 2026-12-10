//! Cached repository path index for lazy directory browsing and off-thread
//! file search on large repositories (including monorepos with >200,000 files).
//!
//! # Why this exists
//!
//! [`GitReader::list_repo_files`] ships the entire repository path list over
//! IPC in one `Vec<String>` and rejects repositories above `MAX_REPO_FILES`
//! (200,000). For larger repositories — or any caller that wants directory-by-
//! directory browsing or off-thread search — this module streams
//! `git ls-files -z --cached --others --exclude-standard` into an in-memory
//! directory and path index in Rust, keeps at most [`MAX_INDEXED_REPOS`]
//! repositories cached in an LRU table, and answers:
//!
//! - [`list_repo_dir`]: sorted direct child directories and files for one
//!   folder path, plus repository file count and top extension chips.
//! - [`search_repo_files`]: cancellable, bounded search supporting substring,
//!   glob, regex, fuzzy, status, and extension filters with an explicit
//!   `truncated` flag (matching [`crate::engine::budget`]).

use crate::engine::git_cli::{resolve_git_dir, stream_git_nul_entries, validate_repo_git_safe};
use crate::engine::git_reader::{is_safe_repo_relative_path, FileStatus, GitReader};
use crate::ipc_error::CommandError;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// Maximum number of repositories held in the process-wide path index cache.
const MAX_INDEXED_REPOS: usize = 4;

/// Default and maximum number of matching paths returned by [`search_repo_files`].
pub const DEFAULT_SEARCH_LIMIT: usize = 2_000;
pub const MAX_SEARCH_LIMIT: usize = 10_000;

/// Wall-clock ceiling for a single backend file-path search pass.
const SEARCH_WALL_BUDGET: Duration = Duration::from_secs(5);

/// Maximum compiled regex size (bytes) accepted by [`search_repo_files`].
const MAX_REGEX_SIZE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum pattern length accepted by [`search_repo_files`].
const MAX_PATTERN_CHARS: usize = 512;

/// Number of top extension chips returned to the explorer filter shelf.
const TOP_EXTENSION_LIMIT: usize = 8;

/// One extension count for the explorer filter shelf (e.g. `.ts`, count 420).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionCount {
    pub ext: String,
    pub count: usize,
}

/// One direct child directory entry in a [`RepoDirListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoDirEntry {
    /// Final segment name (never empty).
    pub name: String,
    /// Repo-relative path with no trailing slash.
    pub path: String,
}

/// Direct children of one directory inside a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoDirListing {
    /// Requested directory path (`""` for repository root).
    pub dir_path: String,
    /// Sorted direct child directories.
    pub dirs: Vec<RepoDirEntry>,
    /// Sorted direct child file paths (repo-relative).
    pub files: Vec<String>,
    /// Total indexed files across the entire repository.
    pub total_files: usize,
    /// Top extensions across the repository (count >= 2, descending by count).
    pub top_extensions: Vec<ExtensionCount>,
}

/// Filter mode for [`RepoFileSearchRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepoFileSearchMode {
    #[default]
    All,
    Substring,
    Glob,
    Regex,
    Fuzzy,
}

/// Request payload for `cmd_search_repo_files`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoFileSearchRequest {
    /// Pattern string (meaning depends on `mode`).
    #[serde(default)]
    pub query: String,
    /// Query matching mode.
    #[serde(default)]
    pub mode: RepoFileSearchMode,
    /// Regex flags (subset of `ims`), only used when `mode == Regex`.
    #[serde(default)]
    pub regex_flags: Option<String>,
    /// Optional status scope (`all`, `staged`, `unstaged`, `untracked`, `conflict`, `modified`).
    #[serde(default)]
    pub status: Option<String>,
    /// Optional pre-resolved status-matching paths from the frontend's current
    /// working-tree status snapshot. When present and `status` is active, only
    /// paths in this set can match.
    #[serde(default)]
    pub status_paths: Option<Vec<String>>,
    /// Optional lowercase extension filter (e.g. `.ts` or `ts`).
    #[serde(default)]
    pub ext: Option<String>,
    /// Maximum number of matching paths to return (clamped to [`MAX_SEARCH_LIMIT`]).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Optional frontend cache invalidation key (`HEAD`, `contentRevisions`, `statusPathKey`).
    #[serde(default)]
    pub cache_key: Option<String>,
    /// Force rebuilding the cached repository path index before searching.
    #[serde(default)]
    pub force: Option<bool>,
}

/// Bounded response payload for `cmd_search_repo_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoFileSearchResult {
    /// Matching repo-relative paths, bounded by `limit`.
    pub paths: Vec<String>,
    /// Total indexed files in the repository.
    pub total_files: usize,
    /// Number of matches returned in `paths`.
    pub matched_count: usize,
    /// True when results were cut by `limit`, wall-clock budget, or cancellation.
    pub truncated: bool,
    /// Human-readable reason when `truncated` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation_reason: Option<String>,
    /// True when the search was cancelled via `cmd_codeintel_cancel`.
    pub cancelled: bool,
    /// Top extensions across the repository (for filter chips without a full scan).
    pub top_extensions: Vec<ExtensionCount>,
    /// Validation error (e.g. invalid regex or glob), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct DirChildren {
    dirs: Vec<RepoDirEntry>,
    files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileMetaStamp {
    len: u64,
    modified: Option<SystemTime>,
}

/// Lightweight fingerprint of repository state that invalidates the cached path
/// index whenever HEAD, the Git index, or the caller's revision/status key changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoIndexStamp {
    head_contents: Option<String>,
    head_ref_meta: Option<FileMetaStamp>,
    index_meta: Option<FileMetaStamp>,
    caller_key: Option<String>,
}

#[derive(Debug)]
struct RepoPathIndex {
    stamp: RepoIndexStamp,
    paths: Vec<String>,
    dirs: HashMap<String, DirChildren>,
    top_extensions: Vec<ExtensionCount>,
}

struct IndexCache {
    order: VecDeque<PathBuf>,
    entries: HashMap<PathBuf, Arc<RepoPathIndex>>,
}

impl IndexCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, repo: &Path, stamp: &RepoIndexStamp) -> Option<Arc<RepoPathIndex>> {
        let entry = self.entries.get(repo)?;
        if &entry.stamp != stamp {
            return None;
        }
        let cloned = Arc::clone(entry);
        self.touch(repo);
        Some(cloned)
    }

    fn insert(&mut self, repo: PathBuf, index: Arc<RepoPathIndex>) {
        self.entries.insert(repo.clone(), index);
        self.touch(&repo);
        while self.order.len() > MAX_INDEXED_REPOS {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            }
        }
    }

    fn invalidate(&mut self, repo: Option<&Path>) {
        match repo {
            Some(path) => {
                self.entries.remove(path);
                self.order.retain(|p| p != path);
            }
            None => {
                self.entries.clear();
                self.order.clear();
            }
        }
    }

    fn touch(&mut self, repo: &Path) {
        self.order.retain(|p| p != repo);
        self.order.push_back(repo.to_path_buf());
    }
}

fn cache() -> &'static Mutex<IndexCache> {
    static CACHE: OnceLock<Mutex<IndexCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(IndexCache::new()))
}

fn file_meta_stamp(path: &Path) -> Option<FileMetaStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileMetaStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn compute_stamp(repo: &Path, caller_key: Option<&str>) -> RepoIndexStamp {
    let git_dir = resolve_git_dir(repo).ok();
    let head_contents = git_dir
        .as_ref()
        .and_then(|dir| std::fs::read_to_string(dir.join("HEAD")).ok())
        .map(|s| s.trim().to_string());
    let head_ref_meta = git_dir.as_ref().and_then(|dir| {
        let target = head_contents.as_deref()?.strip_prefix("ref: ")?.trim();
        let ref_path = dir.join(target);
        file_meta_stamp(&ref_path).or_else(|| file_meta_stamp(&dir.join("packed-refs")))
    });
    let index_meta = git_dir
        .as_ref()
        .and_then(|dir| file_meta_stamp(&dir.join("index")));
    RepoIndexStamp {
        head_contents,
        head_ref_meta,
        index_meta,
        caller_key: caller_key.map(String::from),
    }
}

/// Invalidates one repository's cached path index, or all cached indexes when
/// `repo_path` is `None`.
pub fn invalidate_repo_index(repo_path: Option<&Path>) {
    let mut guard = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.invalidate(repo_path);
}

/// Builds a [`RepoPathIndex`] from an iterator of raw repo-relative path strings.
///
/// Every entry passes through [`is_safe_repo_relative_path`] so traversal paths
/// and `.git` metadata entries are rejected identically to
/// `sanitize_repo_file_entries`.
fn build_index_from_paths<I>(paths_iter: I, stamp: RepoIndexStamp) -> RepoPathIndex
where
    I: IntoIterator<Item = String>,
{
    let mut unique = HashSet::new();
    for raw in paths_iter {
        let trimmed = raw.trim_end_matches('/');
        if !is_safe_repo_relative_path(trimmed) {
            continue;
        }
        if trimmed.len() == raw.len() {
            unique.insert(raw);
        } else {
            unique.insert(trimmed.to_string());
        }
    }

    let mut paths: Vec<String> = unique.into_iter().collect();
    paths.sort_unstable();

    let mut dir_sets: HashMap<String, (HashSet<String>, Vec<String>)> = HashMap::new();
    dir_sets.entry(String::new()).or_default();

    let mut ext_counts: HashMap<String, usize> = HashMap::new();

    for path in &paths {
        // Count file extension (matching FileTreePanel.svelte's `availableExts`).
        let base_start = path.rfind('/').map_or(0, |idx| idx + 1);
        let base = &path[base_start..];
        if let Some(dot) = base.rfind('.') {
            if dot > 0 && dot < base.len() - 1 {
                let ext = base[dot..].to_ascii_lowercase();
                *ext_counts.entry(ext).or_insert(0) += 1;
            }
        }

        // Register direct file under its parent directory and ensure every
        // ancestor directory is registered in its parent's child-dir set.
        if let Some(slash) = path.rfind('/') {
            let parent = &path[..slash];
            dir_sets
                .entry(parent.to_string())
                .or_default()
                .1
                .push(path.clone());

            let mut cur = parent;
            loop {
                let (grandparent, child_name) = match cur.rfind('/') {
                    Some(idx) => (&cur[..idx], &cur[idx + 1..]),
                    None => ("", cur),
                };
                let inserted = dir_sets
                    .entry(grandparent.to_string())
                    .or_default()
                    .0
                    .insert(child_name.to_string());
                if !inserted || grandparent.is_empty() {
                    break;
                }
                cur = grandparent;
            }
        } else {
            dir_sets
                .entry(String::new())
                .or_default()
                .1
                .push(path.clone());
        }
    }

    let mut dirs = HashMap::with_capacity(dir_sets.len());
    for (dir_path, (child_dir_names, mut child_files)) in dir_sets {
        let mut sorted_names: Vec<String> = child_dir_names.into_iter().collect();
        sorted_names.sort_by(|a, b| compare_names_ci(a, b));
        let child_dirs = sorted_names
            .into_iter()
            .map(|name| {
                let full_path = if dir_path.is_empty() {
                    name.clone()
                } else {
                    format!("{dir_path}/{name}")
                };
                RepoDirEntry {
                    name,
                    path: full_path,
                }
            })
            .collect();
        child_files.sort_by(|a, b| {
            let name_a = a.rsplit('/').next().unwrap_or(a);
            let name_b = b.rsplit('/').next().unwrap_or(b);
            compare_names_ci(name_a, name_b).then_with(|| a.cmp(b))
        });
        dirs.insert(
            dir_path,
            DirChildren {
                dirs: child_dirs,
                files: child_files,
            },
        );
    }

    let mut top_extensions: Vec<ExtensionCount> = ext_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .map(|(ext, count)| ExtensionCount { ext, count })
        .collect();
    top_extensions.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.ext.cmp(&b.ext)));
    top_extensions.truncate(TOP_EXTENSION_LIMIT);

    RepoPathIndex {
        stamp,
        paths,
        dirs,
        top_extensions,
    }
}

fn compare_names_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

fn load_or_build_index(
    repo: &Path,
    caller_key: Option<&str>,
    force: bool,
) -> Result<Arc<RepoPathIndex>, CommandError> {
    let stamp = compute_stamp(repo, caller_key);
    if !force {
        let mut guard = cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(hit) = guard.get(repo, &stamp) {
            return Ok(hit);
        }
    }

    let mut streamed: Vec<String> = Vec::new();
    stream_git_nul_entries(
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
        |entry| {
            let trimmed = entry.trim_end_matches('/');
            if is_safe_repo_relative_path(trimmed) {
                streamed.push(trimmed.to_string());
            }
        },
    )?;

    let built = Arc::new(build_index_from_paths(streamed, stamp));
    let mut guard = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(repo.to_path_buf(), Arc::clone(&built));
    Ok(built)
}

/// Lists direct child directories and files for `dir_path` (`""` for root)
/// from the cached repository path index.
pub fn list_repo_dir(
    repo_path: &str,
    dir_path: &str,
    cache_key: Option<&str>,
    force: bool,
) -> Result<RepoDirListing, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let clean_dir = dir_path.trim().trim_matches('/');
    if !clean_dir.is_empty() && !is_safe_repo_relative_path(clean_dir) {
        return Err(CommandError::from(format!(
            "Invalid directory path: {dir_path}"
        )));
    }
    let index = load_or_build_index(&repo, cache_key, force)?;
    let children = index.dirs.get(clean_dir);
    Ok(RepoDirListing {
        dir_path: clean_dir.to_string(),
        dirs: children.map(|c| c.dirs.clone()).unwrap_or_default(),
        files: children.map(|c| c.files.clone()).unwrap_or_default(),
        total_files: index.paths.len(),
        top_extensions: index.top_extensions.clone(),
    })
}

/// Converts a glob pattern (`*` single-segment, `**` multi-segment, `?` single char)
/// into a case-insensitive Rust regex, mirroring `globToRegExp` in `fileQuery.ts`.
fn compile_glob(glob: &str) -> Result<regex::Regex, String> {
    if glob.is_empty() || glob.chars().count() > MAX_PATTERN_CHARS {
        return Err("Invalid glob".to_string());
    }
    let chars: Vec<char> = glob.chars().collect();
    let mut source = String::from("(?i)^");
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            source.push_str(".*");
            i += 2;
            if i < chars.len() && chars[i] == '/' {
                i += 1;
            }
            continue;
        }
        if ch == '*' {
            source.push_str("[^/]*");
            i += 1;
            continue;
        }
        if ch == '?' {
            source.push_str("[^/]");
            i += 1;
            continue;
        }
        if matches!(
            ch,
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            source.push('\\');
        }
        source.push(ch);
        i += 1;
    }
    source.push('$');
    RegexBuilder::new(&source)
        .size_limit(MAX_REGEX_SIZE_BYTES)
        .build()
        .map_err(|_| "Invalid glob".to_string())
}

fn compile_user_regex(body: &str, flags: Option<&str>) -> Result<regex::Regex, String> {
    if body.is_empty() {
        return Err("Empty regular expression".to_string());
    }
    if body.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!(
            "Filter is longer than {MAX_PATTERN_CHARS} characters"
        ));
    }
    let mut builder = RegexBuilder::new(body);
    builder.size_limit(MAX_REGEX_SIZE_BYTES);
    if let Some(f) = flags {
        for ch in f.chars() {
            match ch {
                'i' => {
                    builder.case_insensitive(true);
                }
                'm' => {
                    builder.multi_line(true);
                }
                's' => {
                    builder.dot_matches_new_line(true);
                }
                _ => {}
            }
        }
    }
    builder
        .build()
        .map_err(|_| "Invalid regular expression".to_string())
}

fn fuzzy_match_folded(needle_lower: &str, path: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let folded = path.to_lowercase();
    if folded.contains(needle_lower) {
        return true;
    }
    let mut needle_chars = needle_lower.chars();
    let mut target = match needle_chars.next() {
        Some(ch) => ch,
        None => return true,
    };
    for ch in folded.chars() {
        if ch == target {
            match needle_chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

fn status_matches_scope(status: &FileStatus, scope: &str) -> bool {
    let compact: String = status
        .status_code
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let is_untracked = compact == "?" || compact == "??";
    let has_unstaged = !status.is_staged
        || (status.status_code.len() == 2
            && status.status_code.as_bytes()[1] != b' '
            && status.status_code.as_bytes()[1] != b'?');

    match scope {
        "all" => true,
        "staged" => !status.is_conflicted && !is_untracked && status.is_staged,
        "unstaged" | "modified" => !status.is_conflicted && !is_untracked && has_unstaged,
        "untracked" => !status.is_conflicted && is_untracked,
        "conflict" | "conflicted" => status.is_conflicted,
        _ => true,
    }
}

enum CompiledMatcher {
    All,
    Substring(String),
    Fuzzy(String),
    Glob(regex::Regex),
    Regex(regex::Regex),
}

impl CompiledMatcher {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::All => true,
            Self::Substring(needle) => {
                if needle.is_empty() {
                    return true;
                }
                path.to_lowercase().contains(needle)
            }
            Self::Fuzzy(needle) => fuzzy_match_folded(needle, path),
            Self::Glob(re) => {
                let base = path.rsplit('/').next().unwrap_or(path);
                re.is_match(path) || re.is_match(base)
            }
            Self::Regex(re) => re.is_match(path),
        }
    }
}

fn normalize_ext(ext: Option<&str>) -> Option<String> {
    let raw = ext?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with('.') {
        Some(lower)
    } else {
        Some(format!(".{lower}"))
    }
}

fn execute_search_over_index(
    index: &RepoPathIndex,
    request: &RepoFileSearchRequest,
    allowed_status_paths: Option<&HashSet<String>>,
    is_cancelled: &dyn Fn() -> bool,
) -> RepoFileSearchResult {
    let total_files = index.paths.len();
    let top_extensions = index.top_extensions.clone();
    let limit = request
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    let matcher = match request.mode {
        RepoFileSearchMode::All => Ok(CompiledMatcher::All),
        RepoFileSearchMode::Substring => Ok(CompiledMatcher::Substring(
            request.query.trim().to_lowercase(),
        )),
        RepoFileSearchMode::Fuzzy => {
            Ok(CompiledMatcher::Fuzzy(request.query.trim().to_lowercase()))
        }
        RepoFileSearchMode::Glob => compile_glob(request.query.trim()).map(CompiledMatcher::Glob),
        RepoFileSearchMode::Regex => {
            compile_user_regex(request.query.trim(), request.regex_flags.as_deref())
                .map(CompiledMatcher::Regex)
        }
    };

    let matcher = match matcher {
        Ok(m) => m,
        Err(err) => {
            return RepoFileSearchResult {
                paths: Vec::new(),
                total_files,
                matched_count: 0,
                truncated: false,
                truncation_reason: None,
                cancelled: false,
                top_extensions,
                error: Some(err),
            };
        }
    };

    let ext_filter = normalize_ext(request.ext.as_deref());
    let deadline = Instant::now() + SEARCH_WALL_BUDGET;
    let mut matches = Vec::with_capacity(limit.min(256));
    let mut truncated = false;
    let mut truncation_reason: Option<String> = None;
    let mut cancelled = false;

    for (idx, path) in index.paths.iter().enumerate() {
        if (idx & 0xff) == 0 && idx > 0 {
            if is_cancelled() {
                cancelled = true;
                truncated = true;
                truncation_reason = Some("Search cancelled".to_string());
                break;
            }
            if Instant::now() > deadline {
                truncated = true;
                truncation_reason =
                    Some("Search stopped at its time budget — narrow the pattern.".to_string());
                break;
            }
        }

        if let Some(allowed) = allowed_status_paths {
            if !allowed.contains(path) {
                continue;
            }
        }

        if let Some(ref ext) = ext_filter {
            if !path.to_ascii_lowercase().ends_with(ext) {
                continue;
            }
        }

        if !matcher.matches(path) {
            continue;
        }

        if matches.len() >= limit {
            truncated = true;
            truncation_reason = Some(format!(
                "Showing the first {limit} matches. Refine your filter to narrow results."
            ));
            break;
        }
        matches.push(path.clone());
    }

    let matched_count = matches.len();
    RepoFileSearchResult {
        paths: matches,
        total_files,
        matched_count,
        truncated,
        truncation_reason,
        cancelled,
        top_extensions,
        error: None,
    }
}

/// Evaluates substring, glob, regex, fuzzy, status, and extension filters over
/// the cached repository path index, respecting cancellation and match caps.
pub fn search_repo_files(
    repo_path: &str,
    request: &RepoFileSearchRequest,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<RepoFileSearchResult, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let index = load_or_build_index(
        &repo,
        request.cache_key.as_deref(),
        request.force.unwrap_or(false),
    )?;

    let status_scope = request
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all");

    let allowed_status_paths: Option<HashSet<String>> = if let Some(scope) = status_scope {
        if let Some(ref provided) = request.status_paths {
            Some(provided.iter().cloned().collect())
        } else {
            let statuses = GitReader::get_status(repo_path)?;
            Some(
                statuses
                    .into_iter()
                    .filter(|s| status_matches_scope(s, scope))
                    .map(|s| s.path)
                    .collect(),
            )
        }
    } else {
        None
    };

    Ok(execute_search_over_index(
        &index,
        request,
        allowed_status_paths.as_ref(),
        is_cancelled,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn synthetic_stamp() -> RepoIndexStamp {
        RepoIndexStamp {
            head_contents: Some("ref: refs/heads/main".to_string()),
            head_ref_meta: None,
            index_meta: None,
            caller_key: None,
        }
    }

    #[test]
    fn rejects_traversal_and_git_metadata_paths() {
        let index = build_index_from_paths(
            vec![
                "../escape.txt".into(),
                "/etc/passwd".into(),
                "a/./b.txt".into(),
                "a/../c.txt".into(),
                ".git/config".into(),
                "src/main.rs".into(),
                "README.md".into(),
            ],
            synthetic_stamp(),
        );
        assert_eq!(index.paths, vec!["README.md", "src/main.rs"]);
        let root = index.dirs.get("").expect("root dir");
        assert_eq!(root.dirs.len(), 1);
        assert_eq!(root.dirs[0].path, "src");
        assert_eq!(root.files, vec!["README.md"]);
    }

    #[test]
    fn handles_over_200k_files_without_rejection_and_lists_dirs_sorted() {
        let mut paths = Vec::with_capacity(250_000);
        for d in 0..250 {
            for f in 0..1000 {
                paths.push(format!("pkg_{d:03}/file_{f:04}.ts"));
            }
        }
        let index = build_index_from_paths(paths, synthetic_stamp());
        assert_eq!(index.paths.len(), 250_000);
        let root = index.dirs.get("").expect("root");
        assert_eq!(root.dirs.len(), 250);
        assert_eq!(root.dirs[0].path, "pkg_000");
        assert_eq!(root.dirs[249].path, "pkg_249");
        let pkg0 = index.dirs.get("pkg_000").expect("pkg_000");
        assert_eq!(pkg0.files.len(), 1000);
        assert_eq!(index.top_extensions[0].ext, ".ts");
        assert_eq!(index.top_extensions[0].count, 250_000);
    }

    #[test]
    fn search_supports_substring_glob_regex_fuzzy_ext_status_and_truncation() {
        let index = build_index_from_paths(
            vec![
                "src/app/main.ts".into(),
                "src/app/utils.ts".into(),
                "src/lib/reader.rs".into(),
                "docs/guide.md".into(),
                "README.md".into(),
            ],
            synthetic_stamp(),
        );

        let sub = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                query: "app".into(),
                mode: RepoFileSearchMode::Substring,
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(sub.paths, vec!["src/app/main.ts", "src/app/utils.ts"]);
        assert!(!sub.truncated);

        let glob = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                query: "*.rs".into(),
                mode: RepoFileSearchMode::Glob,
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(glob.paths, vec!["src/lib/reader.rs"]);

        let regex = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                query: r"^src/.+\.ts$".into(),
                mode: RepoFileSearchMode::Regex,
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(regex.paths, vec!["src/app/main.ts", "src/app/utils.ts"]);

        let fuzzy = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                query: "srd".into(),
                mode: RepoFileSearchMode::Fuzzy,
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(fuzzy.paths, vec!["src/lib/reader.rs"]);

        let ext = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                mode: RepoFileSearchMode::All,
                ext: Some("md".into()),
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(ext.paths, vec!["README.md", "docs/guide.md"]);

        let allowed: HashSet<String> = ["src/app/main.ts".to_string()].into_iter().collect();
        let status = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                mode: RepoFileSearchMode::All,
                ..Default::default()
            },
            Some(&allowed),
            &|| false,
        );
        assert_eq!(status.paths, vec!["src/app/main.ts"]);

        let capped = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                mode: RepoFileSearchMode::All,
                limit: Some(2),
                ..Default::default()
            },
            None,
            &|| false,
        );
        assert_eq!(capped.paths.len(), 2);
        assert!(capped.truncated);
        assert!(capped.truncation_reason.is_some());
    }

    #[test]
    fn search_stops_when_cancelled() {
        let paths: Vec<String> = (0..1_000).map(|i| format!("dir/file_{i}.ts")).collect();
        let index = build_index_from_paths(paths, synthetic_stamp());
        let cancelled = AtomicBool::new(true);
        let result = execute_search_over_index(
            &index,
            &RepoFileSearchRequest {
                mode: RepoFileSearchMode::All,
                ..Default::default()
            },
            None,
            &|| cancelled.load(Ordering::Relaxed),
        );
        assert!(result.cancelled);
        assert!(result.truncated);
        assert!(result.paths.len() < 1_000);
    }
}
