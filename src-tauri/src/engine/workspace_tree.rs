//! Arena-backed workspace file tree index and viewport service.
//!
//! Streams `git ls-files -z --cached --others --exclude-standard` directly into
//! a compact prefix-tree arena with no `MAX_REPO_FILES` ceiling and no full-list
//! IPC serialization. Filtering (`fileQuery.ts` grammar), sorting (`name-asc`,
//! `name-desc`, `status`, `churn`), collapse state, and `available_exts` all
//! execute natively in Rust; the frontend fetches only the visible viewport slice.

use crate::procguard::LockedSpawn;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

use crate::engine::folder_browse;
use crate::engine::git_cli::{git_command, sandbox_join, validate_repo_git_safe};
use crate::engine::regex_safety::{has_unbounded_nesting, natural_cmp};
use crate::ipc_error::CommandError;

const MAX_PATTERN_CHARS: usize = 200;
const MAX_PATH_CHARS: usize = 4096;
const DEFAULT_FILTER_BUDGET: Duration = Duration::from_millis(500);

/// Minimal status metadata passed from the frontend status store so `is:*`,
/// `status`, and `churn` sorting match `FileTreePanel.svelte` exactly.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct TreeFileStatusInput {
    pub path: String,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TreeWindowRequest {
    pub repo_path: String,
    #[serde(default)]
    pub folder_mode: bool,
    #[serde(default)]
    pub force_reload: bool,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub status_filter: String,
    #[serde(default)]
    pub selected_ext: Option<String>,
    #[serde(default)]
    pub sort_order: String,
    #[serde(default)]
    pub statuses: Vec<TreeFileStatusInput>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: usize,
    #[serde(default)]
    pub cancel_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TreeRowDto {
    pub kind: String,
    pub key: String,
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeWindowResponse {
    pub rows: Vec<TreeRowDto>,
    pub total_rows: usize,
    pub total_files: usize,
    pub available_exts: Vec<String>,
    pub all_collapsed: bool,
    pub query_error: Option<String>,
    pub truncated: bool,
    pub folder_truncated: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TreeToggleAction {
    Toggle,
    ExpandAll,
    CollapseAll,
    RevealPath,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFileQueryResult {
    pub files: Vec<String>,
    pub total_files: usize,
    pub truncated: bool,
    pub query_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileStatusScope {
    All,
    Staged,
    Unstaged,
    Untracked,
    Conflict,
    Modified,
}

impl FileStatusScope {
    fn from_pill(raw: &str) -> Self {
        match raw {
            "staged" => Self::Staged,
            "unstaged" => Self::Unstaged,
            "untracked" => Self::Untracked,
            "conflict" | "conflicted" => Self::Conflict,
            "modified" | "changed" => Self::Modified,
            _ => Self::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SortOrder {
    NameAsc,
    NameDesc,
    Status,
    Churn,
}

impl SortOrder {
    fn parse(raw: &str) -> Self {
        match raw {
            "name-desc" => Self::NameDesc,
            "status" => Self::Status,
            "churn" => Self::Churn,
            _ => Self::NameAsc,
        }
    }
}

#[derive(Debug, Clone)]
enum ParsedQueryKind {
    All,
    Substring(String),
    Fuzzy(String),
    Glob(regex::Regex),
    Regex(regex::Regex),
}

#[derive(Debug, Clone)]
struct ParsedFileQuery {
    kind: ParsedQueryKind,
    status: FileStatusScope,
    ext: Option<String>,
    error: Option<String>,
}

impl ParsedFileQuery {
    fn is_text_filtering(&self) -> bool {
        !matches!(self.kind, ParsedQueryKind::All) || self.error.is_some()
    }
}

#[derive(Debug)]
struct TreeNode {
    name: String,
    path: String,
    is_dir: bool,
    /// Indices into `TreeArena::nodes`, sorted once by `(natural_cmp(name), is_file)`.
    children: Vec<usize>,
}

#[derive(Debug)]
struct TreeArena {
    /// Node 0 is always the synthetic root directory.
    nodes: Vec<TreeNode>,
    /// Total file count indexed in this arena.
    file_count: usize,
    /// Top 8 extensions with count >= 2, sorted descending by count.
    available_exts: Vec<String>,
    /// True if a browse-folder listing hit its entry cap.
    folder_truncated: bool,
}

impl TreeArena {
    fn from_paths<I, S>(paths: I, folder_truncated: bool) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut nodes = vec![TreeNode {
            name: String::new(),
            path: String::new(),
            is_dir: true,
            children: Vec::new(),
        }];
        let mut child_maps: Vec<HashMap<String, usize>> = vec![HashMap::new()];
        let mut ext_counts: HashMap<String, usize> = HashMap::new();
        let mut file_count: usize = 0;

        for raw in paths {
            let Some(clean) = sanitize_single_entry(raw.as_ref()) else {
                continue;
            };
            let mut cursor: usize = 0;
            let mut segments = clean.split('/').peekable();
            let mut prefix_len = 0usize;
            while let Some(seg) = segments.next() {
                let is_last = segments.peek().is_none();
                let seg_end = if prefix_len == 0 {
                    seg.len()
                } else {
                    prefix_len + 1 + seg.len()
                };
                let full_path = &clean[..seg_end];
                prefix_len = seg_end;

                if let Some(&existing_idx) = child_maps[cursor].get(seg) {
                    if !is_last && !nodes[existing_idx].is_dir {
                        // Directory wins over an earlier file claim at the same name,
                        // matching `fileTree.ts::buildFileTree`.
                        nodes[existing_idx].is_dir = true;
                        file_count = file_count.saturating_sub(1);
                    }
                    cursor = existing_idx;
                    continue;
                }

                let next_idx = nodes.len();
                let is_dir = !is_last;
                nodes.push(TreeNode {
                    name: seg.to_string(),
                    path: full_path.to_string(),
                    is_dir,
                    children: Vec::new(),
                });
                child_maps.push(HashMap::new());
                nodes[cursor].children.push(next_idx);
                child_maps[cursor].insert(seg.to_string(), next_idx);

                if !is_dir {
                    file_count += 1;
                    record_ext(&mut ext_counts, clean);
                }
                cursor = next_idx;
            }
        }

        // Drop temporary hash maps before sorting to free memory early.
        drop(child_maps);

        // Sort each directory's children once in natural numeric-aware order,
        // placing directories before files on equal names (matching `flattenFileTree`).
        let mut stack = vec![0usize];
        while let Some(dir_idx) = stack.pop() {
            let mut children = std::mem::take(&mut nodes[dir_idx].children);
            children.sort_by(|&a, &b| {
                let na = &nodes[a];
                let nb = &nodes[b];
                natural_cmp(&na.name, &nb.name).then_with(|| {
                    let oa = if na.is_dir { 0u8 } else { 1u8 };
                    let ob = if nb.is_dir { 0u8 } else { 1u8 };
                    oa.cmp(&ob)
                })
            });
            for &child in &children {
                if nodes[child].is_dir {
                    stack.push(child);
                }
            }
            nodes[dir_idx].children = children;
        }

        let mut ext_vec: Vec<(String, usize)> = ext_counts
            .into_iter()
            .filter(|(_, count)| *count >= 2)
            .collect();
        ext_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let available_exts: Vec<String> = ext_vec.into_iter().take(8).map(|(ext, _)| ext).collect();

        Self {
            nodes,
            file_count,
            available_exts,
            folder_truncated,
        }
    }

    fn all_dir_paths(&self) -> Vec<String> {
        self.nodes
            .iter()
            .skip(1)
            .filter(|n| n.is_dir)
            .map(|n| n.path.clone())
            .collect()
    }
}

fn record_ext(counts: &mut HashMap<String, usize>, path: &str) {
    if let Some(dot) = path.rfind('.') {
        if dot > 0 && dot < path.len() - 1 {
            let ext = path[dot..].to_lowercase();
            *counts.entry(ext).or_insert(0) += 1;
        }
    }
}

/// Validates one repo-relative path using the exact boundary rules of
/// `git_reader::sanitize_repo_file_entries`.
pub(crate) fn sanitize_single_entry(raw: &str) -> Option<&str> {
    let entry = raw.strip_suffix('/').unwrap_or(raw);
    if entry.is_empty()
        || entry
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !Path::new(entry)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        || sandbox_join(Path::new("."), entry).is_err()
    {
        return None;
    }
    Some(entry)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MaterializedKey {
    query: String,
    status_filter: String,
    selected_ext: Option<String>,
    sort_order: SortOrder,
    status_fingerprint: u64,
    collapse_version: u64,
}

struct CachedMaterialization {
    key: MaterializedKey,
    rows: Vec<TreeRowDto>,
    all_collapsed: bool,
    query_error: Option<String>,
    truncated: bool,
}

struct RepoTreeSession {
    arena: TreeArena,
    collapsed: HashSet<String>,
    collapse_version: u64,
    folder_mode: bool,
    cached: Option<CachedMaterialization>,
}

/// Stateful native tree index, filter, sort, and viewport service.
pub struct WorkspaceTreeService {
    sessions: Mutex<HashMap<String, RepoTreeSession>>,
}

impl Default for WorkspaceTreeService {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceTreeService {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Loads or reuses the indexed arena for `repo_path` and returns the
    /// requested visible viewport slice.
    pub fn get_tree_window(
        &self,
        req: &TreeWindowRequest,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<TreeWindowResponse, CommandError> {
        let key = normalize_session_key(&req.repo_path);
        let need_load = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            req.force_reload
                || !guard
                    .get(&key)
                    .is_some_and(|s| s.folder_mode == req.folder_mode)
        };

        if need_load {
            let arena = if req.folder_mode {
                load_folder_arena(&req.repo_path)?
            } else {
                load_git_repo_arena(&req.repo_path, is_cancelled)?
            };
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev_collapsed = guard
                .get(&key)
                .filter(|s| s.folder_mode == req.folder_mode)
                .map(|s| s.collapsed.clone())
                .unwrap_or_default();
            guard.insert(
                key.clone(),
                RepoTreeSession {
                    arena,
                    collapsed: prev_collapsed,
                    collapse_version: 1,
                    folder_mode: req.folder_mode,
                    cached: None,
                },
            );
        }

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard
            .get_mut(&key)
            .ok_or_else(|| CommandError::from("Workspace tree session was evicted during load"))?;

        let sort_order = SortOrder::parse(&req.sort_order);
        let status_fp = fingerprint_statuses(&req.statuses);
        let mat_key = MaterializedKey {
            query: req.query.clone(),
            status_filter: req.status_filter.clone(),
            selected_ext: req.selected_ext.clone(),
            sort_order,
            status_fingerprint: status_fp,
            collapse_version: session.collapse_version,
        };

        let cache_hit = session.cached.as_ref().is_some_and(|c| c.key == mat_key);

        if !cache_hit {
            let computed = materialize_rows(
                &session.arena,
                &session.collapsed,
                &req.query,
                &req.status_filter,
                req.selected_ext.as_deref(),
                sort_order,
                &req.statuses,
                is_cancelled,
            );
            session.cached = Some(CachedMaterialization {
                key: mat_key,
                rows: computed.rows,
                all_collapsed: computed.all_collapsed,
                query_error: computed.query_error,
                truncated: computed.truncated,
            });
        }

        let cached = session.cached.as_ref().unwrap();
        let total_rows = cached.rows.len();
        let start = req.offset.min(total_rows);
        let limit = if req.limit == 0 {
            80
        } else {
            req.limit.min(2000)
        };
        let end = start.saturating_add(limit).min(total_rows);

        Ok(TreeWindowResponse {
            rows: cached.rows[start..end].to_vec(),
            total_rows,
            total_files: session.arena.file_count,
            available_exts: session.arena.available_exts.clone(),
            all_collapsed: cached.all_collapsed,
            query_error: cached.query_error.clone(),
            truncated: cached.truncated,
            folder_truncated: session.arena.folder_truncated,
        })
    }

    /// Mutates directory collapse state for `repo_path`.
    pub fn toggle_dir(
        &self,
        repo_path: &str,
        action: TreeToggleAction,
        dir_path: Option<&str>,
    ) -> Result<bool, CommandError> {
        let key = normalize_session_key(repo_path);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = guard.get_mut(&key) else {
            return Ok(false);
        };

        match action {
            TreeToggleAction::Toggle => {
                if let Some(path) = dir_path {
                    if !session.collapsed.remove(path) {
                        session.collapsed.insert(path.to_string());
                    }
                }
            }
            TreeToggleAction::ExpandAll => {
                session.collapsed.clear();
            }
            TreeToggleAction::CollapseAll => {
                session.collapsed = session.arena.all_dir_paths().into_iter().collect();
            }
            TreeToggleAction::RevealPath => {
                if let Some(path) = dir_path {
                    let mut cursor = path;
                    while let Some(slash) = cursor.rfind('/') {
                        let ancestor = &cursor[..slash];
                        session.collapsed.remove(ancestor);
                        cursor = ancestor;
                    }
                    session.collapsed.remove(path);
                }
            }
        }
        session.collapse_version = session.collapse_version.wrapping_add(1);
        session.cached = None;
        Ok(true)
    }

    /// Queries matching file paths for the command palette and `@` mention pickers
    /// without transferring the full repository path list over IPC.
    pub fn query_files(
        &self,
        repo_path: &str,
        query: &str,
        limit: usize,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<WorkspaceFileQueryResult, CommandError> {
        let key = normalize_session_key(repo_path);
        let need_load = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !guard.contains_key(&key)
        };

        if need_load {
            let arena = load_git_repo_arena(repo_path, is_cancelled)?;
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                key.clone(),
                RepoTreeSession {
                    arena,
                    collapsed: HashSet::new(),
                    collapse_version: 1,
                    folder_mode: false,
                    cached: None,
                },
            );
        }

        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard
            .get(&key)
            .ok_or_else(|| CommandError::from("Workspace tree session unavailable"))?;

        let cap = if limit == 0 { 200 } else { limit.min(5000) };
        let parsed = parse_file_query(query);
        if let Some(err) = parsed.error {
            return Ok(WorkspaceFileQueryResult {
                files: Vec::new(),
                total_files: session.arena.file_count,
                truncated: false,
                query_error: Some(err),
            });
        }

        let deadline = Instant::now() + DEFAULT_FILTER_BUDGET;
        let mut out = Vec::with_capacity(cap.min(256));
        let mut truncated = false;
        let mut scanned = 0usize;

        // Walk in pre-sorted arena order so results are deterministic.
        let mut stack = vec![0usize];
        while let Some(idx) = stack.pop() {
            scanned += 1;
            if (scanned & 0xff) == 0 && (is_cancelled() || Instant::now() > deadline) {
                truncated = true;
                break;
            }
            let node = &session.arena.nodes[idx];
            if node.is_dir {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            } else if matches_parsed_query(&node.path, &parsed) {
                if out.len() >= cap {
                    truncated = true;
                    break;
                }
                out.push(node.path.clone());
            }
        }

        Ok(WorkspaceFileQueryResult {
            files: out,
            total_files: session.arena.file_count,
            truncated,
            query_error: None,
        })
    }

    /// Evicts a repository's tree arena and cached row tables from memory.
    pub fn evict_repo(&self, repo_path: &str) -> bool {
        let key = normalize_session_key(repo_path);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&key).is_some()
    }

    /// Test helper: inserts a synthetic path list directly into the arena.
    #[cfg(test)]
    pub(crate) fn seed_for_test<I, S>(&self, repo_path: &str, paths: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let key = normalize_session_key(repo_path);
        let arena = TreeArena::from_paths(paths, false);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            key,
            RepoTreeSession {
                arena,
                collapsed: HashSet::new(),
                collapse_version: 1,
                folder_mode: false,
                cached: None,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn has_session(&self, repo_path: &str) -> bool {
        let key = normalize_session_key(repo_path);
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(&key)
    }
}

pub fn global_workspace_tree_service() -> &'static WorkspaceTreeService {
    static SERVICE: OnceLock<WorkspaceTreeService> = OnceLock::new();
    SERVICE.get_or_init(WorkspaceTreeService::new)
}

fn normalize_session_key(repo_path: &str) -> String {
    repo_path.trim_end_matches(['/', '\\']).to_string()
}

/// Streams `git ls-files -z --cached --others --exclude-standard` into a
/// `TreeArena` without buffering the full stdout string or enforcing
/// `MAX_REPO_FILES`.
fn load_git_repo_arena(
    repo_path: &str,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<TreeArena, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let mut cmd = git_command(
        Some(&repo),
        &[
            "-c",
            "core.quotepath=off",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    );
    let mut child = cmd
        .spawn_locked()
        .map_err(|e| CommandError::from(format!("Failed to spawn git ls-files: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CommandError::from("git ls-files stdout unavailable"))?;

    let mut nodes = vec![TreeNode {
        name: String::new(),
        path: String::new(),
        is_dir: true,
        children: Vec::new(),
    }];
    let mut child_maps: Vec<HashMap<String, usize>> = vec![HashMap::new()];
    let mut ext_counts: HashMap<String, usize> = HashMap::new();
    let mut file_count: usize = 0;

    let mut reader = BufReader::with_capacity(64 * 1024, stdout);
    let mut buf = Vec::with_capacity(512);
    let mut count = 0usize;

    loop {
        buf.clear();
        let n = reader
            .read_until(0, &mut buf)
            .map_err(|e| CommandError::from(format!("Failed reading git ls-files output: {e}")))?;
        if n == 0 {
            break;
        }
        if buf.last() == Some(&0) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        count += 1;
        if (count & 0x3ff) == 0 && is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Workspace tree indexing cancelled".into());
        }
        let raw = String::from_utf8_lossy(&buf);
        let Some(clean) = sanitize_single_entry(&raw) else {
            continue;
        };

        let mut cursor: usize = 0;
        let mut segments = clean.split('/').peekable();
        let mut prefix_len = 0usize;
        while let Some(seg) = segments.next() {
            let is_last = segments.peek().is_none();
            let seg_end = if prefix_len == 0 {
                seg.len()
            } else {
                prefix_len + 1 + seg.len()
            };
            let full_path = &clean[..seg_end];
            prefix_len = seg_end;

            if let Some(&existing_idx) = child_maps[cursor].get(seg) {
                if !is_last && !nodes[existing_idx].is_dir {
                    nodes[existing_idx].is_dir = true;
                    file_count = file_count.saturating_sub(1);
                }
                cursor = existing_idx;
                continue;
            }

            let next_idx = nodes.len();
            let is_dir = !is_last;
            nodes.push(TreeNode {
                name: seg.to_string(),
                path: full_path.to_string(),
                is_dir,
                children: Vec::new(),
            });
            child_maps.push(HashMap::new());
            nodes[cursor].children.push(next_idx);
            child_maps[cursor].insert(seg.to_string(), next_idx);

            if !is_dir {
                file_count += 1;
                record_ext(&mut ext_counts, clean);
            }
            cursor = next_idx;
        }
    }

    let status = child
        .wait()
        .map_err(|e| CommandError::from(format!("Failed waiting on git ls-files: {e}")))?;
    if !status.success() {
        return Err(format!("git ls-files exited with status {status}").into());
    }

    drop(child_maps);

    let mut stack = vec![0usize];
    while let Some(dir_idx) = stack.pop() {
        let mut children = std::mem::take(&mut nodes[dir_idx].children);
        children.sort_by(|&a, &b| {
            let na = &nodes[a];
            let nb = &nodes[b];
            natural_cmp(&na.name, &nb.name).then_with(|| {
                let oa = if na.is_dir { 0u8 } else { 1u8 };
                let ob = if nb.is_dir { 0u8 } else { 1u8 };
                oa.cmp(&ob)
            })
        });
        for &child in &children {
            if nodes[child].is_dir {
                stack.push(child);
            }
        }
        nodes[dir_idx].children = children;
    }

    let mut ext_vec: Vec<(String, usize)> = ext_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    ext_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let available_exts: Vec<String> = ext_vec.into_iter().take(8).map(|(ext, _)| ext).collect();

    Ok(TreeArena {
        nodes,
        file_count,
        available_exts,
        folder_truncated: false,
    })
}

fn load_folder_arena(folder_path: &str) -> Result<TreeArena, CommandError> {
    // `list_folder_files` validates and registers the folder root under the
    // exact trust boundary of `folder_browse.rs`.
    let listing = folder_browse::list_folder_files(folder_path)?;
    Ok(TreeArena::from_paths(listing.files, listing.truncated))
}

struct MaterializedResult {
    rows: Vec<TreeRowDto>,
    all_collapsed: bool,
    query_error: Option<String>,
    truncated: bool,
}

#[allow(clippy::too_many_arguments)]
fn materialize_rows(
    arena: &TreeArena,
    collapsed: &HashSet<String>,
    raw_query: &str,
    status_filter: &str,
    selected_ext: Option<&str>,
    sort_order: SortOrder,
    statuses: &[TreeFileStatusInput],
    is_cancelled: &dyn Fn() -> bool,
) -> MaterializedResult {
    let parsed = parse_file_query(raw_query);
    if let Some(err) = parsed.error {
        return MaterializedResult {
            rows: Vec::new(),
            all_collapsed: false,
            query_error: Some(err),
            truncated: false,
        };
    }

    let status_map: HashMap<&str, &TreeFileStatusInput> =
        statuses.iter().map(|s| (s.path.as_str(), s)).collect();

    let pill_scope = FileStatusScope::from_pill(status_filter);
    let effective_scope = if parsed.status != FileStatusScope::All {
        parsed.status
    } else {
        pill_scope
    };
    let effective_ext: Option<String> = selected_ext
        .map(|e| {
            let trimmed = e.trim().to_lowercase();
            if trimmed.starts_with('.') {
                trimmed
            } else {
                format!(".{trimmed}")
            }
        })
        .or_else(|| parsed.ext.clone());

    let is_filtering = parsed.is_text_filtering()
        || effective_scope != FileStatusScope::All
        || effective_ext.is_some();

    let deadline = Instant::now() + DEFAULT_FILTER_BUDGET;
    let mut truncated = false;

    // Fast path: unfiltered hierarchical `name-asc` walks the pre-sorted arena directly!
    if !is_filtering && sort_order == SortOrder::NameAsc {
        let mut rows = Vec::with_capacity(arena.nodes.len().min(4096));
        let mut any_dir = false;
        let mut all_dirs_collapsed = true;

        // Iterative DFS: stack holds `(node_idx, depth)`.
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for &child in arena.nodes[0].children.iter().rev() {
            stack.push((child, 0));
        }
        while let Some((idx, depth)) = stack.pop() {
            let node = &arena.nodes[idx];
            if node.is_dir {
                any_dir = true;
                let is_col = collapsed.contains(&node.path);
                if !is_col {
                    all_dirs_collapsed = false;
                }
                rows.push(TreeRowDto {
                    kind: "dir".to_string(),
                    key: format!("d:{}", node.path),
                    path: node.path.clone(),
                    name: node.name.clone(),
                    depth,
                    collapsed: is_col,
                });
                if !is_col {
                    for &child in node.children.iter().rev() {
                        stack.push((child, depth + 1));
                    }
                }
            } else {
                rows.push(TreeRowDto {
                    kind: "file".to_string(),
                    key: format!("f:{}", node.path),
                    path: node.path.clone(),
                    name: node.name.clone(),
                    depth,
                    collapsed: false,
                });
            }
        }

        return MaterializedResult {
            rows,
            all_collapsed: any_dir && all_dirs_collapsed,
            query_error: None,
            truncated: false,
        };
    }

    // Collect matching file paths in pre-sorted arena order.
    let mut matched_files: Vec<&TreeNode> = Vec::new();
    let mut scanned = 0usize;
    let mut stack = vec![0usize];
    while let Some(idx) = stack.pop() {
        scanned += 1;
        if (scanned & 0xff) == 0 && (is_cancelled() || Instant::now() > deadline) {
            truncated = true;
            break;
        }
        let node = &arena.nodes[idx];
        if node.is_dir {
            for &child in node.children.iter().rev() {
                stack.push(child);
            }
        } else {
            if let Some(ext) = effective_ext.as_deref() {
                if !node.path.to_lowercase().ends_with(ext) {
                    continue;
                }
            }
            if effective_scope != FileStatusScope::All
                && !status_matches_scope(
                    status_map.get(node.path.as_str()).copied(),
                    effective_scope,
                )
            {
                continue;
            }
            if !matches_parsed_query(&node.path, &parsed) {
                continue;
            }
            matched_files.push(node);
        }
    }

    // Flat sorts (`name-desc`, `status`, `churn`) omit directory rows and set depth = 0.
    if sort_order != SortOrder::NameAsc {
        let mut rows: Vec<TreeRowDto> = matched_files
            .into_iter()
            .map(|n| TreeRowDto {
                kind: "file".to_string(),
                key: format!("f:{}", n.path),
                path: n.path.clone(),
                name: n.name.clone(),
                depth: 0,
                collapsed: false,
            })
            .collect();

        match sort_order {
            SortOrder::NameDesc => rows.reverse(),
            SortOrder::Status => {
                rows.sort_by(|a, b| {
                    let sa = status_map
                        .get(a.path.as_str())
                        .map(|s| s.status_code.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("zz");
                    let sb = status_map
                        .get(b.path.as_str())
                        .map(|s| s.status_code.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("zz");
                    sa.cmp(sb)
                });
            }
            SortOrder::Churn => {
                rows.sort_by(|a, b| {
                    let cha = status_map
                        .get(a.path.as_str())
                        .map(|s| s.additions.saturating_add(s.deletions))
                        .unwrap_or(0);
                    let chb = status_map
                        .get(b.path.as_str())
                        .map(|s| s.additions.saturating_add(s.deletions))
                        .unwrap_or(0);
                    chb.cmp(&cha)
                });
            }
            SortOrder::NameAsc => unreachable!(),
        }

        return MaterializedResult {
            rows,
            all_collapsed: false,
            query_error: None,
            truncated,
        };
    }

    // Filtered `name-asc`: build compact sub-arena from matched files and flatten expanded.
    let sub_arena = TreeArena::from_paths(matched_files.iter().map(|n| n.path.as_str()), false);
    let mut rows = Vec::with_capacity(sub_arena.nodes.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for &child in sub_arena.nodes[0].children.iter().rev() {
        stack.push((child, 0));
    }
    while let Some((idx, depth)) = stack.pop() {
        let node = &sub_arena.nodes[idx];
        if node.is_dir {
            rows.push(TreeRowDto {
                kind: "dir".to_string(),
                key: format!("d:{}", node.path),
                path: node.path.clone(),
                name: node.name.clone(),
                depth,
                collapsed: false,
            });
            for &child in node.children.iter().rev() {
                stack.push((child, depth + 1));
            }
        } else {
            rows.push(TreeRowDto {
                kind: "file".to_string(),
                key: format!("f:{}", node.path),
                path: node.path.clone(),
                name: node.name.clone(),
                depth,
                collapsed: false,
            });
        }
    }

    MaterializedResult {
        rows,
        all_collapsed: false,
        query_error: None,
        truncated,
    }
}

fn is_untracked_status_code(code: &str) -> bool {
    let compact: String = code.chars().filter(|&c| c != ' ').collect();
    compact == "?" || compact == "??"
}

fn has_unstaged_changes(status: &TreeFileStatusInput) -> bool {
    let bytes = status.status_code.as_bytes();
    !status.is_staged || (bytes.len() == 2 && bytes[1] != b' ' && bytes[1] != b'?')
}

fn status_matches_scope(status: Option<&TreeFileStatusInput>, scope: FileStatusScope) -> bool {
    if scope == FileStatusScope::All {
        return true;
    }
    let Some(st) = status else {
        return false;
    };
    let is_conflict = st.is_conflicted;
    let is_untracked = !is_conflict && is_untracked_status_code(&st.status_code);
    let is_staged = !is_conflict && !is_untracked && st.is_staged;

    match scope {
        FileStatusScope::All => true,
        FileStatusScope::Staged => is_staged,
        FileStatusScope::Untracked => is_untracked,
        FileStatusScope::Conflict => is_conflict,
        FileStatusScope::Unstaged | FileStatusScope::Modified => {
            !is_conflict && !is_untracked && has_unstaged_changes(st)
        }
    }
}

fn parse_file_query(raw: &str) -> ParsedFileQuery {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedFileQuery {
            kind: ParsedQueryKind::All,
            status: FileStatusScope::All,
            ext: None,
            error: None,
        };
    }
    if trimmed.len() > MAX_PATH_CHARS {
        return ParsedFileQuery {
            kind: ParsedQueryKind::All,
            status: FileStatusScope::All,
            ext: None,
            error: Some(format!("Filter is longer than {MAX_PATH_CHARS} characters")),
        };
    }

    let mut status = FileStatusScope::All;
    let mut ext: Option<String> = None;
    let mut rest: Vec<&str> = Vec::new();

    for token in trimmed.split_whitespace() {
        let folded = token.to_lowercase();
        match folded.as_str() {
            "is:staged" => {
                status = FileStatusScope::Staged;
                continue;
            }
            "is:unstaged" => {
                status = FileStatusScope::Unstaged;
                continue;
            }
            "is:untracked" => {
                status = FileStatusScope::Untracked;
                continue;
            }
            "is:conflict" | "is:conflicted" => {
                status = FileStatusScope::Conflict;
                continue;
            }
            "is:modified" | "is:changed" => {
                status = FileStatusScope::Modified;
                continue;
            }
            _ => {}
        }
        if let Some(after) = folded.strip_prefix("ext:") {
            let value = after.trim_start_matches('.');
            if !value.is_empty() {
                ext = Some(format!(".{value}"));
            }
            continue;
        }
        rest.push(token);
    }

    let pattern = rest.join(" ");
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return ParsedFileQuery {
            kind: ParsedQueryKind::All,
            status,
            ext,
            error: None,
        };
    }

    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return ParsedFileQuery {
            kind: ParsedQueryKind::All,
            status,
            ext,
            error: Some(format!(
                "Filter is longer than {MAX_PATTERN_CHARS} characters"
            )),
        };
    }

    if let Some((body, flags)) = parse_regex_literal(pattern) {
        if body.is_empty() {
            return ParsedFileQuery {
                kind: ParsedQueryKind::All,
                status,
                ext,
                error: Some("Empty regular expression".to_string()),
            };
        }
        if has_unbounded_nesting(body) {
            return ParsedFileQuery {
                kind: ParsedQueryKind::All,
                status,
                ext,
                error: Some(
                    "Pattern can backtrack exponentially — remove the nested repeat".to_string(),
                ),
            };
        }
        let mut builder = RegexBuilder::new(body);
        builder.case_insensitive(flags.contains('i'));
        builder.multi_line(flags.contains('m'));
        builder.dot_matches_new_line(flags.contains('s'));
        return match builder.build() {
            Ok(re) => ParsedFileQuery {
                kind: ParsedQueryKind::Regex(re),
                status,
                ext,
                error: None,
            },
            Err(_) => ParsedFileQuery {
                kind: ParsedQueryKind::All,
                status,
                ext,
                error: Some("Invalid regular expression".to_string()),
            },
        };
    }

    if let Some(after_tilde) = pattern.strip_prefix('~') {
        return ParsedFileQuery {
            kind: ParsedQueryKind::Fuzzy(after_tilde.trim().to_lowercase()),
            status,
            ext,
            error: None,
        };
    }

    if pattern.contains('*') || pattern.contains('?') {
        return match glob_to_regex(pattern) {
            Ok(re) => ParsedFileQuery {
                kind: ParsedQueryKind::Glob(re),
                status,
                ext,
                error: None,
            },
            Err(err) => ParsedFileQuery {
                kind: ParsedQueryKind::All,
                status,
                ext,
                error: Some(err),
            },
        };
    }

    ParsedFileQuery {
        kind: ParsedQueryKind::Substring(pattern.to_lowercase()),
        status,
        ext,
        error: None,
    }
}

fn parse_regex_literal(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'/' {
        return None;
    }
    let mut escaped = false;
    let mut in_class = false;
    let mut close_idx = None;
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            continue;
        }
        if b == b'/' && !in_class {
            close_idx = Some(i);
            break;
        }
    }
    let close = close_idx?;
    let body = &input[1..close];
    let flags = &input[close + 1..];
    if !flags.bytes().all(|b| matches!(b, b'i' | b'm' | b's')) {
        return None;
    }
    Some((body, flags))
}

fn glob_to_regex(glob: &str) -> Result<regex::Regex, String> {
    if glob.is_empty() || glob.chars().count() > MAX_PATTERN_CHARS {
        return Err("Invalid glob".to_string());
    }
    let chars: Vec<char> = glob.chars().collect();
    let mut source = String::with_capacity(glob.len() * 2 + 2);
    source.push('^');
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '*' && chars.get(i + 1) == Some(&'*') {
            source.push_str(".*");
            i += 2;
            if chars.get(i) == Some(&'/') {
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
        .case_insensitive(true)
        .build()
        .map_err(|_| "Invalid glob".to_string())
}

fn fuzzy_match_folded(needle: &str, folded_text: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if folded_text.contains(needle) {
        return true;
    }
    let mut n_chars = needle.chars();
    let mut target = match n_chars.next() {
        Some(c) => c,
        None => return true,
    };
    for ch in folded_text.chars() {
        if ch == target {
            match n_chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

fn matches_parsed_query(path: &str, query: &ParsedFileQuery) -> bool {
    if query.error.is_some() {
        return false;
    }
    let base = match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    };
    match &query.kind {
        ParsedQueryKind::All => true,
        ParsedQueryKind::Substring(needle) => {
            let lower = path.to_lowercase();
            lower.contains(needle.as_str())
        }
        ParsedQueryKind::Fuzzy(needle) => {
            let lower = path.to_lowercase();
            fuzzy_match_folded(needle, &lower)
        }
        ParsedQueryKind::Glob(re) => re.is_match(path) || re.is_match(base),
        ParsedQueryKind::Regex(re) => re.is_match(path),
    }
}

fn fingerprint_statuses(statuses: &[TreeFileStatusInput]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    statuses.len().hash(&mut hasher);
    for s in statuses {
        s.path.hash(&mut hasher);
        s.status_code.hash(&mut hasher);
        s.is_staged.hash(&mut hasher);
        s.is_conflicted.hash(&mut hasher);
        s.additions.hash(&mut hasher);
        s.deletions.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_for(repo: &str) -> TreeWindowRequest {
        TreeWindowRequest {
            repo_path: repo.to_string(),
            folder_mode: false,
            force_reload: false,
            query: String::new(),
            status_filter: "all".to_string(),
            selected_ext: None,
            sort_order: "name-asc".to_string(),
            statuses: Vec::new(),
            offset: 0,
            limit: 50,
            cancel_token: None,
        }
    }

    #[test]
    fn builds_and_windows_500k_file_monorepo_without_ceiling() {
        let svc = WorkspaceTreeService::new();
        let paths = (0..500_000usize)
            .map(|i| format!("pkg{:03}/sub{:02}/file_{i}.ts", i / 1000, (i / 100) % 10));
        svc.seed_for_test("/virtual/monorepo", paths);

        let win = svc
            .get_tree_window(&req_for("/virtual/monorepo"), &|| false)
            .expect("window should succeed");
        assert_eq!(win.total_files, 500_000);
        assert!(win.total_rows > 500_000);
        assert_eq!(win.rows.len(), 50);
        assert_eq!(win.available_exts, vec![".ts".to_string()]);
        assert!(svc.evict_repo("/virtual/monorepo"));
        assert!(!svc.has_session("/virtual/monorepo"));
    }

    #[test]
    fn natural_sorting_collapse_toggle_and_sorts_match_frontend_contract() {
        let svc = WorkspaceTreeService::new();
        svc.seed_for_test(
            "/virtual/sort",
            vec![
                "src/file10.ts",
                "src/file2.ts",
                "src/file1.ts",
                "README.md",
                "docs/guide.md",
                "docs/api.md",
            ],
        );

        let win = svc
            .get_tree_window(&req_for("/virtual/sort"), &|| false)
            .unwrap();
        let keys: Vec<&str> = win.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "d:docs",
                "f:docs/api.md",
                "f:docs/guide.md",
                "f:README.md",
                "d:src",
                "f:src/file1.ts",
                "f:src/file2.ts",
                "f:src/file10.ts",
            ]
        );

        // Collapse `src` -> hides its 3 files
        svc.toggle_dir("/virtual/sort", TreeToggleAction::Toggle, Some("src"))
            .unwrap();
        let collapsed_win = svc
            .get_tree_window(&req_for("/virtual/sort"), &|| false)
            .unwrap();
        let collapsed_keys: Vec<&str> = collapsed_win.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            collapsed_keys,
            vec![
                "d:docs",
                "f:docs/api.md",
                "f:docs/guide.md",
                "f:README.md",
                "d:src"
            ]
        );

        // Churn sort: flat file list sorted descending by additions + deletions
        let mut churn_req = req_for("/virtual/sort");
        churn_req.sort_order = "churn".to_string();
        churn_req.statuses = vec![
            TreeFileStatusInput {
                path: "src/file2.ts".to_string(),
                status_code: " M".to_string(),
                is_staged: false,
                is_conflicted: false,
                additions: 120,
                deletions: 30,
            },
            TreeFileStatusInput {
                path: "README.md".to_string(),
                status_code: "M ".to_string(),
                is_staged: true,
                is_conflicted: false,
                additions: 10,
                deletions: 5,
            },
        ];
        let churn_win = svc.get_tree_window(&churn_req, &|| false).unwrap();
        assert_eq!(churn_win.rows[0].path, "src/file2.ts");
        assert_eq!(churn_win.rows[1].path, "README.md");
        assert!(churn_win
            .rows
            .iter()
            .all(|r| r.kind == "file" && r.depth == 0));
    }

    #[test]
    fn filter_syntax_supports_glob_regex_safety_fuzzy_ext_and_status() {
        let svc = WorkspaceTreeService::new();
        svc.seed_for_test(
            "/virtual/filter",
            vec![
                "src/app/main.rs",
                "src/app/utils.ts",
                "src/components/Button.svelte",
                "tests/button.test.ts",
            ],
        );

        // Glob
        let mut req = req_for("/virtual/filter");
        req.query = "*.svelte".to_string();
        let res = svc.get_tree_window(&req, &|| false).unwrap();
        assert!(res
            .rows
            .iter()
            .any(|r| r.path == "src/components/Button.svelte"));
        assert!(!res.rows.iter().any(|r| r.path == "src/app/main.rs"));

        // Exponential backtracking regex rejected
        req.query = "/(a+)+$/".to_string();
        let bad = svc.get_tree_window(&req, &|| false).unwrap();
        assert!(bad.query_error.is_some());
        assert_eq!(bad.total_rows, 0);

        // Fuzzy + ext token
        req.query = "ext:ts ~btntst".to_string();
        let fuzzy = svc.get_tree_window(&req, &|| false).unwrap();
        assert!(fuzzy.query_error.is_none());
        assert!(fuzzy.rows.iter().any(|r| r.path == "tests/button.test.ts"));
        assert!(!fuzzy.rows.iter().any(|r| r.path == "src/app/utils.ts"));
    }

    #[test]
    fn sanitize_single_entry_rejects_traversal_and_absolute_paths() {
        assert_eq!(sanitize_single_entry("src/main.rs"), Some("src/main.rs"));
        assert_eq!(sanitize_single_entry("src/dir/"), Some("src/dir"));
        assert_eq!(sanitize_single_entry("../secret"), None);
        assert_eq!(sanitize_single_entry("/etc/passwd"), None);
        assert_eq!(sanitize_single_entry("a//b"), None);
        assert_eq!(sanitize_single_entry("a/./b"), None);
        assert_eq!(sanitize_single_entry(""), None);
    }
}
