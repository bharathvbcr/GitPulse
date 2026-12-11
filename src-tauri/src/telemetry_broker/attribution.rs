//! Unified diff parsing and cross-platform worktree file-change attribution.
//!
//! Parses unified patches (`mavi_codex_diff`, `git diff`, worktree patches) into
//! [`BrokerFileDiff`] / [`BrokerHunk`] streams with bounded line budgets so a
//! large patch never stalls the broker or triggers host-load admission control.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Maximum hunks kept per file diff to bound memory and IPC payload size.
pub const MAX_HUNKS_PER_FILE: usize = 32;
/// Maximum lines kept per hunk.
pub const MAX_LINES_PER_HUNK: usize = 200;
/// Maximum files parsed from a single unified diff payload.
pub const MAX_FILES_PER_DIFF: usize = 64;
/// Maximum attribution window (ms) when correlating a worktree file write to
/// an active session without an explicit PID.
pub const ATTRIBUTION_WINDOW_MS: u64 = 15_000;

/// One unified diff hunk matching Mavi's `MaviHunk` wire shape (`camelCase`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    /// Each line starts with `" "`, `"-"`, or `"+"`.
    pub lines: Vec<String>,
}

/// Aggregated diff for one modified file attributed to an agent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerFileDiff {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub binary: bool,
    pub hunks: Vec<BrokerHunk>,
    /// Unix ms when this file change was last observed.
    pub updated_at_ms: u64,
    /// `"transcript"`, `"mavi"`, `"socket"`, or `"watcher"`.
    pub source: String,
}

/// Parses a single-file or multi-file unified diff into per-file [`BrokerFileDiff`] entries.
///
/// Handles `diff --git a/... b/...`, `+++ b/...` headers, and bare hunk blocks
/// (when `fallback_files` supplies the path, e.g. from `mavi_codex_diff`).
pub fn parse_unified_diff(
    diff: &str,
    fallback_files: &[String],
    now_ms: u64,
    source: &str,
) -> Vec<BrokerFileDiff> {
    let mut by_file: Vec<BrokerFileDiff> = Vec::new();
    let mut index_by_path: HashMap<String, usize> = HashMap::new();
    let mut current_path: Option<String> = None;
    let mut current_hunk: Option<BrokerHunk> = None;

    let flush_hunk = |by_file: &mut Vec<BrokerFileDiff>,
                      index_by_path: &mut HashMap<String, usize>,
                      path_opt: &Option<String>,
                      hunk_opt: &mut Option<BrokerHunk>| {
        let Some(hunk) = hunk_opt.take() else {
            return;
        };
        let path = path_opt
            .clone()
            .or_else(|| fallback_files.first().cloned())
            .unwrap_or_else(|| "unknown".to_owned());
        let entry = ensure_file_entry(by_file, index_by_path, &path, now_ms, source);
        let Some(entry) = entry else {
            return;
        };
        if entry.hunks.len() < MAX_HUNKS_PER_FILE {
            for line in &hunk.lines {
                if line.starts_with('+') {
                    entry.added = entry.added.saturating_add(1);
                } else if line.starts_with('-') {
                    entry.removed = entry.removed.saturating_add(1);
                }
            }
            entry.hunks.push(hunk);
        }
    };

    for raw_line in diff.lines() {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            flush_hunk(
                &mut by_file,
                &mut index_by_path,
                &current_path,
                &mut current_hunk,
            );
            if let Some(path) = parse_diff_git_path(rest) {
                current_path = Some(path.clone());
                let _ = ensure_file_entry(&mut by_file, &mut index_by_path, &path, now_ms, source);
            }
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            if let Some(path) = parse_plus_header_path(rest) {
                if current_hunk.is_none() {
                    current_path = Some(path.clone());
                    let _ =
                        ensure_file_entry(&mut by_file, &mut index_by_path, &path, now_ms, source);
                }
            }
            continue;
        }
        if raw_line.starts_with("--- ") {
            continue;
        }
        if raw_line.starts_with("Binary files ") {
            let path = current_path
                .clone()
                .or_else(|| fallback_files.first().cloned())
                .unwrap_or_else(|| "unknown".to_owned());
            if let Some(entry) =
                ensure_file_entry(&mut by_file, &mut index_by_path, &path, now_ms, source)
            {
                entry.binary = true;
            }
            continue;
        }
        if let Some(hunk) = parse_hunk_header(raw_line) {
            flush_hunk(
                &mut by_file,
                &mut index_by_path,
                &current_path,
                &mut current_hunk,
            );
            current_hunk = Some(hunk);
            continue;
        }
        if let Some(ref mut hunk) = current_hunk {
            if raw_line.starts_with('+') || raw_line.starts_with('-') || raw_line.starts_with(' ') {
                if hunk.lines.len() < MAX_LINES_PER_HUNK {
                    hunk.lines.push(raw_line.to_owned());
                }
            }
        }
    }

    flush_hunk(
        &mut by_file,
        &mut index_by_path,
        &current_path,
        &mut current_hunk,
    );

    // Ensure any explicitly named fallback files appear even if the diff had no hunks.
    for path in fallback_files {
        let normalized = normalize_rel_path(path);
        if !normalized.is_empty() {
            let _ = ensure_file_entry(
                &mut by_file,
                &mut index_by_path,
                &normalized,
                now_ms,
                source,
            );
        }
    }

    by_file
}

fn ensure_file_entry<'a>(
    by_file: &'a mut Vec<BrokerFileDiff>,
    index_by_path: &mut HashMap<String, usize>,
    path: &str,
    now_ms: u64,
    source: &str,
) -> Option<&'a mut BrokerFileDiff> {
    let key = normalize_rel_path(path);
    if key.is_empty() {
        return None;
    }
    if let Some(&idx) = index_by_path.get(&key) {
        return by_file.get_mut(idx);
    }
    if by_file.len() >= MAX_FILES_PER_DIFF {
        return None;
    }
    let idx = by_file.len();
    by_file.push(BrokerFileDiff {
        path: key.clone(),
        added: 0,
        removed: 0,
        binary: false,
        hunks: Vec::new(),
        updated_at_ms: now_ms,
        source: source.to_owned(),
    });
    index_by_path.insert(key, idx);
    by_file.get_mut(idx)
}

fn parse_diff_git_path(rest: &str) -> Option<String> {
    // Format: `a/foo/bar b/foo/bar` (or quoted `"a/..." "b/..."`).
    let b_part = rest.rsplit_once(" b/")?.1.trim();
    let trimmed = b_part.trim_matches('"');
    (!trimmed.is_empty()).then(|| normalize_rel_path(trimmed))
}

fn parse_plus_header_path(rest: &str) -> Option<String> {
    let trimmed = rest
        .split('\t')
        .next()
        .unwrap_or(rest)
        .trim()
        .trim_matches('"');
    if trimmed == "/dev/null" || trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_prefix("b/").unwrap_or(trimmed);
    Some(normalize_rel_path(stripped))
}

fn parse_hunk_header(line: &str) -> Option<BrokerHunk> {
    let rest = line.strip_prefix("@@ -")?;
    let (range_part, _) = rest.split_once(" @@")?;
    let (old_part, new_part) = range_part.split_once(" +")?;
    let (old_start, old_lines) = parse_range(old_part)?;
    let (new_start, new_lines) = parse_range(new_part)?;
    Some(BrokerHunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

fn parse_range(part: &str) -> Option<(u32, u32)> {
    if let Some((start, count)) = part.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        Some((part.parse().ok()?, 1))
    }
}

/// Normalizes a file path to `/`-separated relative form when possible.
pub fn normalize_rel_path(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    s.trim_start_matches("./").to_owned()
}

/// Normalizes a worktree or repository path for cross-platform comparison.
pub fn comparable_worktree_key(path: &str) -> String {
    let trimmed = path.trim().replace('\\', "/");
    let stripped = trimmed.trim_end_matches('/');
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_owned()
    }
}

/// Returns `true` when `child` is equal to or nested inside `parent` worktree.
pub fn worktree_contains(parent: &str, child: &str) -> bool {
    let p = comparable_worktree_key(parent);
    let c = comparable_worktree_key(child);
    if p.is_empty() || c.is_empty() {
        return false;
    }
    if c == p {
        return true;
    }
    c.starts_with(&p) && c.as_bytes().get(p.len()) == Some(&b'/')
}

/// Makes `file_path` relative to `worktree_root` when it lies inside it.
pub fn relative_to_worktree(worktree_root: &str, file_path: &str) -> String {
    let root = Path::new(worktree_root);
    let target = Path::new(file_path);
    if let Ok(rel) = target.strip_prefix(root) {
        return normalize_rel_path(&rel.to_string_lossy());
    }
    normalize_rel_path(file_path)
}

/// Candidate session metadata used to attribute an unkeyed worktree file write.
#[derive(Debug, Clone)]
pub struct AttributionCandidate {
    pub key: String,
    pub pid: Option<u32>,
    pub worktree_path: String,
    pub updated_at_ms: u64,
    pub active: bool,
}

/// Selects the best session key to attribute a file write in `worktree_path`.
///
/// Priority:
/// 1. Exact PID match when `writer_pid` is known.
/// 2. Single active session inside `worktree_path` updated within [`ATTRIBUTION_WINDOW_MS`].
/// 3. Most recently active session inside `worktree_path` within [`ATTRIBUTION_WINDOW_MS`].
pub fn attribute_worktree_write(
    candidates: &[AttributionCandidate],
    worktree_path: &str,
    writer_pid: Option<u32>,
    event_ms: u64,
) -> Option<String> {
    if let Some(pid) = writer_pid {
        if let Some(found) = candidates.iter().find(|c| c.pid == Some(pid)) {
            return Some(found.key.clone());
        }
    }

    let mut matching: Vec<&AttributionCandidate> = candidates
        .iter()
        .filter(|c| {
            worktree_contains(&c.worktree_path, worktree_path)
                || worktree_contains(worktree_path, &c.worktree_path)
        })
        .collect();

    if matching.is_empty() {
        return None;
    }

    // Prefer active sessions inside the attribution time window.
    let mut recent_active: Vec<&AttributionCandidate> = matching
        .iter()
        .copied()
        .filter(|c| c.active && event_ms.saturating_sub(c.updated_at_ms) <= ATTRIBUTION_WINDOW_MS)
        .collect();
    if !recent_active.is_empty() {
        recent_active.sort_by_key(|c| std::cmp::Reverse(c.updated_at_ms));
        return Some(recent_active[0].key.clone());
    }

    // Fall back to the single session in that worktree if unambiguous.
    if matching.len() == 1 {
        return Some(matching[0].key.clone());
    }

    matching.sort_by_key(|c| std::cmp::Reverse(c.updated_at_ms));
    matching
        .first()
        .filter(|c| event_ms.saturating_sub(c.updated_at_ms) <= ATTRIBUTION_WINDOW_MS * 4)
        .map(|c| c.key.clone())
}
