//! Multi-pass tool-assisted pre-review agent with read-only context verification.
//!
//! Instead of sending a single truncated diff prompt, this orchestrator runs three
//! bounded stages:
//! 1. **Hunk partitioning & candidate scan** — splits multi-file unified diffs into
//!    bounded partitions (never silently dropping files) and collects candidate defects.
//! 2. **Read-only context verification** — verifies each candidate against actual
//!    repository files, cross-file symbol callers, git context, and related tests
//!    using a strictly sandboxed read-only tool executor. Candidates that fail
//!    verification against the real code are discarded.
//! 3. **Deduplicated report synthesis** — merges overlapping findings, sorts by
//!    severity, and emits a final report with token, tool-call, and latency stats.
//!
//! This module has no Tauri dependency so headless binaries compile cleanly.

use crate::ai::{Feature, Route};
use crate::engine::git_cli::git_text;
use crate::engine::GitReader;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Tauri event name emitted for streaming progress, partial findings, and completion.
pub const PRE_REVIEW_EVENT: &str = "pre-review-agent-event";

pub const DEFAULT_MAX_TOOL_CALLS: usize = 16;
pub const DEFAULT_MAX_TOTAL_TOKENS: i64 = 64_000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_PARTITION_BYTES: usize = 18_000;
const MAX_READ_LINES: usize = 200;
const MAX_SEARCH_MATCHES: usize = 20;
const MAX_SEARCH_FILE_BYTES: u64 = 512 * 1024;
const MAX_RELATED_TESTS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewSeverity {
    Critical,
    High,
    Medium,
    Low,
}

impl PreReviewSeverity {
    fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" | "blocker" | "p0" => Self::Critical,
            "high" | "error" | "p1" => Self::High,
            "medium" | "warning" | "warn" | "p2" => Self::Medium,
            _ => Self::Low,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewConfidence {
    Verified,
    Likely,
}

impl PreReviewConfidence {
    fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "verified" | "high" | "confirmed" => Self::Verified,
            _ => Self::Likely,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewStage {
    Partitioning,
    Scanning,
    Verifying,
    Synthesizing,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReviewRequest {
    pub repo_path: String,
    #[serde(default)]
    pub diff_text: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub head_oid: Option<String>,
    #[serde(default)]
    pub max_tool_calls: Option<usize>,
    #[serde(default)]
    pub max_total_tokens: Option<i64>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReviewStartResponse {
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationStepRecord {
    pub tool: String,
    pub summary: String,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub line_range: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReviewFinding {
    pub id: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub severity: PreReviewSeverity,
    pub confidence: PreReviewConfidence,
    pub category: String,
    pub title: String,
    pub description: String,
    pub snippet: String,
    pub evidence_summary: String,
    pub verification_trace: Vec<VerificationStepRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReviewReport {
    pub run_id: String,
    pub findings: Vec<PreReviewFinding>,
    pub files_scanned: usize,
    pub candidates_found: usize,
    pub false_positives_filtered: usize,
    pub tool_calls_used: usize,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReviewProgressEvent {
    pub run_id: String,
    pub stage: PreReviewStage,
    pub message: String,
    pub files_scanned: usize,
    pub files_total: usize,
    pub candidates_found: usize,
    pub candidates_verified: usize,
    pub tool_calls_used: usize,
    pub tool_calls_limit: usize,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub elapsed_ms: u64,
    pub false_positives_filtered: usize,
    #[serde(default)]
    pub finding: Option<PreReviewFinding>,
    #[serde(default)]
    pub report: Option<PreReviewReport>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Active run cancellation registry. Every run is cleaned up automatically via [`RunGuard`].
pub struct PreReviewRegistry {
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
    seq: AtomicU64,
}

impl PreReviewRegistry {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(1),
        }
    }

    pub fn register(&self) -> (String, Arc<AtomicBool>) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let run_id = format!("pre-review-{millis}-{seq}");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(run_id.clone(), Arc::clone(&cancel));
        (run_id, cancel)
    }

    pub fn cancel(&self, run_id: &str) -> bool {
        let guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(flag) = guard.get(run_id) {
            flag.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn finish(&self, run_id: &str) {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(run_id);
    }

    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

pub fn registry() -> &'static PreReviewRegistry {
    static REGISTRY: OnceLock<PreReviewRegistry> = OnceLock::new();
    REGISTRY.get_or_init(PreReviewRegistry::new)
}

/// RAII guard that removes a run from [`PreReviewRegistry`] when dropped.
pub struct RunGuard {
    run_id: String,
}

impl RunGuard {
    pub fn new(run_id: String) -> Self {
        Self { run_id }
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        registry().finish(&self.run_id);
    }
}

// ---------------------------------------------------------------------------
// Read-only sandboxed tool executor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRangeResult {
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolMatch {
    pub file_path: String,
    pub line: usize,
    pub snippet: String,
}

/// Strictly read-only, repository-rooted tool executor.
///
/// Rejects path traversal (`..`), absolute paths outside the repository root,
/// symlink escapes, git option injection, and enforces a hard cap on tool calls.
pub struct ReadOnlyToolExecutor {
    canonical_root: PathBuf,
    tool_calls_used: usize,
    max_tool_calls: usize,
}

impl ReadOnlyToolExecutor {
    pub fn new(repo_root: &Path, max_tool_calls: usize) -> Result<Self, String> {
        let canonical_root = fs::canonicalize(repo_root).map_err(|e| {
            format!(
                "Repository root '{}' could not be resolved: {e}",
                repo_root.display()
            )
        })?;
        if !canonical_root.is_dir() {
            return Err(format!(
                "Repository root '{}' is not a directory.",
                canonical_root.display()
            ));
        }
        Ok(Self {
            canonical_root,
            tool_calls_used: 0,
            max_tool_calls,
        })
    }

    pub fn tool_calls_used(&self) -> usize {
        self.tool_calls_used
    }

    pub fn max_tool_calls(&self) -> usize {
        self.max_tool_calls
    }

    pub fn remaining_calls(&self) -> usize {
        self.max_tool_calls.saturating_sub(self.tool_calls_used)
    }

    fn consume_call(&mut self, tool: &str) -> Result<(), String> {
        if self.tool_calls_used >= self.max_tool_calls {
            return Err(format!(
                "Tool call cap reached ({}/{}) before running '{tool}'.",
                self.tool_calls_used, self.max_tool_calls
            ));
        }
        self.tool_calls_used += 1;
        Ok(())
    }

    /// Validates and canonicalizes a repository-relative (or already-contained) path.
    pub fn resolve_safe_path(&self, raw_path: &str) -> Result<(PathBuf, String), String> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err("Path rejected by read-only sandbox: empty or contains NUL.".into());
        }
        let candidate_rel = Path::new(trimmed);
        for component in candidate_rel.components() {
            if matches!(component, Component::ParentDir) {
                return Err(format!(
                    "Path rejected by read-only sandbox (traversal '..'): {trimmed}"
                ));
            }
        }
        let joined = if candidate_rel.is_absolute() {
            candidate_rel.to_path_buf()
        } else {
            self.canonical_root.join(candidate_rel)
        };
        let canonical = fs::canonicalize(&joined).map_err(|e| {
            format!("Path '{trimmed}' could not be resolved inside repository: {e}")
        })?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(format!(
                "Path rejected by read-only sandbox (outside repository root): {trimmed}"
            ));
        }
        let relative = canonical
            .strip_prefix(&self.canonical_root)
            .map_err(|_| "Path escaped repository root.".to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        Ok((canonical, relative))
    }

    /// Read-only tool 1: `read_file_range`.
    pub fn read_file_range(
        &mut self,
        path: &str,
        start_line: usize,
        end_line: usize,
    ) -> Result<FileRangeResult, String> {
        self.consume_call("read_file_range")?;
        let (canonical, relative) = self.resolve_safe_path(path)?;
        let meta =
            fs::metadata(&canonical).map_err(|e| format!("Failed to stat '{relative}': {e}"))?;
        if !meta.is_file() {
            return Err(format!("'{relative}' is not a regular file."));
        }
        let bytes =
            fs::read(&canonical).map_err(|e| format!("Failed to read '{relative}': {e}"))?;
        if bytes.contains(&0) {
            return Err(format!("'{relative}' appears to be binary."));
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(FileRangeResult {
                file_path: relative,
                start_line: 1,
                end_line: 0,
                total_lines: 0,
                content: String::new(),
            });
        }
        let start = start_line.max(1).min(total_lines);
        let capped_end = end_line
            .max(start)
            .min(start.saturating_add(MAX_READ_LINES - 1))
            .min(total_lines);
        let mut out = String::new();
        for (idx, line) in lines[(start - 1)..capped_end].iter().enumerate() {
            let line_no = start + idx;
            out.push_str(&format!("{line_no:>5} | {line}\n"));
        }
        Ok(FileRangeResult {
            file_path: relative,
            start_line: start,
            end_line: capped_end,
            total_lines,
            content: out,
        })
    }

    /// Read-only tool 2: `search_symbol` (pure Rust, never executes a shell).
    pub fn search_symbol(
        &mut self,
        symbol: &str,
        exclude_path: Option<&str>,
    ) -> Result<Vec<SymbolMatch>, String> {
        self.consume_call("search_symbol")?;
        let needle = symbol.trim();
        if needle.len() < 2 || needle.len() > 128 {
            return Err("Symbol query must be between 2 and 128 characters.".into());
        }
        let excluded_norm = exclude_path.map(|p| p.trim().replace('\\', "/"));
        let mut matches = Vec::new();
        let mut stack = vec![self.canonical_root.clone()];

        while let Some(dir) = stack.pop() {
            if matches.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if matches.len() >= MAX_SEARCH_MATCHES {
                    break;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                // Never follow symlinks to prevent escaping repo root.
                if ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if ft.is_dir() {
                    if is_skipped_dir(&name_str) {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.len() > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let Ok(rel_path) = path.strip_prefix(&self.canonical_root) else {
                    continue;
                };
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                if excluded_norm.as_deref() == Some(rel.as_str()) {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if bytes.contains(&0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                for (idx, line) in text.lines().enumerate() {
                    if contains_identifier(line, needle) {
                        matches.push(SymbolMatch {
                            file_path: rel.clone(),
                            line: idx + 1,
                            snippet: line.trim().chars().take(200).collect(),
                        });
                        if matches.len() >= MAX_SEARCH_MATCHES {
                            break;
                        }
                    }
                }
            }
        }
        Ok(matches)
    }

    /// Read-only tool 3: `git_show_context` (read-only `git show <rev>:<path>`).
    pub fn git_show_context(
        &mut self,
        rev: &str,
        path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<FileRangeResult, String> {
        self.consume_call("git_show_context")?;
        validate_git_rev(rev)?;
        let clean_path = validate_relative_git_path(path)?;
        let spec = format!("{rev}:{clean_path}");
        let text = git_text(&self.canonical_root, &["show", &spec])
            .map_err(|e| format!("git show failed for '{spec}': {}", e.message()))?;
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(FileRangeResult {
                file_path: clean_path,
                start_line: 1,
                end_line: 0,
                total_lines: 0,
                content: String::new(),
            });
        }
        let start = start_line.unwrap_or(1).max(1).min(total_lines);
        let end = end_line
            .unwrap_or(total_lines)
            .max(start)
            .min(start.saturating_add(MAX_READ_LINES - 1))
            .min(total_lines);
        let mut out = String::new();
        for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
            out.push_str(&format!("{:>5} | {}\n", start + idx, line));
        }
        Ok(FileRangeResult {
            file_path: clean_path,
            start_line: start,
            end_line: end,
            total_lines,
            content: out,
        })
    }

    /// Read-only tool 4: `list_related_tests`.
    pub fn list_related_tests(&mut self, path: &str) -> Result<Vec<String>, String> {
        self.consume_call("list_related_tests")?;
        let clean = validate_relative_git_path(path)?;
        let stem = Path::new(&clean)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if stem.is_empty() {
            return Ok(Vec::new());
        }
        let parent_dir = Path::new(&clean)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();

        let mut results = Vec::new();
        let mut stack = vec![self.canonical_root.clone()];
        while let Some(dir) = stack.pop() {
            if results.len() >= MAX_RELATED_TESTS {
                break;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if results.len() >= MAX_RELATED_TESTS {
                    break;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if ft.is_dir() {
                    if is_skipped_dir(&name) {
                        continue;
                    }
                    stack.push(p);
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Ok(rel_path) = p.strip_prefix(&self.canonical_root) else {
                    continue;
                };
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                if rel == clean {
                    continue;
                }
                let lower_rel = rel.to_ascii_lowercase();
                let is_test = dc_glob::is_test_path(&rel)
                    || lower_rel.contains(".test.")
                    || lower_rel.contains(".spec.")
                    || lower_rel.contains("_test.");
                if !is_test {
                    continue;
                }
                let same_stem = lower_rel.contains(&stem);
                let same_dir = !parent_dir.is_empty() && rel.starts_with(&parent_dir);
                if same_stem || same_dir {
                    results.push(rel);
                }
            }
        }
        results.sort();
        Ok(results)
    }
}

fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | ".svelte-kit"
            | "build"
            | ".next"
            | "coverage"
    )
}

fn validate_git_rev(rev: &str) -> Result<(), String> {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return Err("Git revision must not be empty.".into());
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "Git revision rejected by read-only sandbox (starts with '-'): {trimmed}"
        ));
    }
    if trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!(
            "Git revision rejected by read-only sandbox: {trimmed}"
        ));
    }
    Ok(())
}

fn validate_relative_git_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.contains(':')
        || trimmed.contains('\0')
    {
        return Err(format!("Path rejected by read-only sandbox: {raw}"));
    }
    for component in Path::new(&trimmed).components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(format!(
                "Path rejected by read-only sandbox (traversal): {raw}"
            ));
        }
    }
    Ok(trimmed)
}

fn contains_identifier(line: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = line[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !line[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after_idx = abs + needle.len();
        let after_ok = after_idx >= line.len()
            || !line[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

// ---------------------------------------------------------------------------
// Diff partitioning (no silent truncation)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DiffFileSection {
    pub path: String,
    pub header: String,
    pub hunks: Vec<String>,
    pub is_binary: bool,
}

#[derive(Debug, Clone)]
pub struct DiffPartition {
    pub files: Vec<String>,
    pub patch: String,
}

/// Parses a unified diff into per-file sections with individual hunks preserved.
pub fn parse_diff_sections(diff_text: &str) -> Vec<DiffFileSection> {
    let mut sections: Vec<DiffFileSection> = Vec::new();
    let mut current: Option<DiffFileSection> = None;
    let mut current_hunk: Option<String> = None;

    let flush_hunk = |sec: &mut DiffFileSection, hunk: &mut Option<String>| {
        if let Some(h) = hunk.take() {
            if !h.is_empty() {
                sec.hunks.push(h);
            }
        }
    };

    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            if let Some(mut sec) = current.take() {
                flush_hunk(&mut sec, &mut current_hunk);
                sections.push(sec);
            }
            let path = parse_diff_git_path(line).unwrap_or_default();
            current = Some(DiffFileSection {
                path,
                header: format!("{line}\n"),
                hunks: Vec::new(),
                is_binary: false,
            });
            continue;
        }
        let Some(sec) = current.as_mut() else {
            continue;
        };
        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            sec.is_binary = true;
        }
        if let Some(rest) = line.strip_prefix("+++ b/") {
            if !rest.is_empty() && rest != "/dev/null" {
                sec.path = rest.to_string();
            }
        }
        if line.starts_with("@@ ") {
            flush_hunk(sec, &mut current_hunk);
            let mut h = String::with_capacity(256);
            h.push_str(line);
            h.push('\n');
            current_hunk = Some(h);
        } else if let Some(hunk) = current_hunk.as_mut() {
            hunk.push_str(line);
            hunk.push('\n');
        } else {
            sec.header.push_str(line);
            sec.header.push('\n');
        }
    }

    if let Some(mut sec) = current.take() {
        flush_hunk(&mut sec, &mut current_hunk);
        sections.push(sec);
    }

    sections
}

fn parse_diff_git_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("diff --git ")?;
    let (_, b_part) = rest.split_once(" b/")?;
    Some(b_part.trim().to_string())
}

/// Groups file sections and hunks into bounded partitions without silently dropping files.
pub fn partition_diff(
    sections: &[DiffFileSection],
    max_partition_bytes: usize,
) -> Vec<DiffPartition> {
    let cap = max_partition_bytes.max(1_024);
    let mut partitions: Vec<DiffPartition> = Vec::new();
    let mut cur_files: Vec<String> = Vec::new();
    let mut cur_patch = String::new();

    let flush = |partitions: &mut Vec<DiffPartition>,
                 cur_files: &mut Vec<String>,
                 cur_patch: &mut String| {
        if !cur_patch.is_empty() {
            partitions.push(DiffPartition {
                files: std::mem::take(cur_files),
                patch: std::mem::take(cur_patch),
            });
        }
    };

    for section in sections {
        if section.is_binary || section.path.is_empty() {
            continue;
        }
        let hunks: Vec<&str> = if section.hunks.is_empty() {
            vec![""]
        } else {
            section.hunks.iter().map(String::as_str).collect()
        };

        for hunk in hunks {
            let chunk_len = section.header.len() + hunk.len();
            if !cur_patch.is_empty() && cur_patch.len() + chunk_len > cap {
                flush(&mut partitions, &mut cur_files, &mut cur_patch);
            }
            if !cur_files.contains(&section.path) {
                cur_files.push(section.path.clone());
                cur_patch.push_str(&section.header);
            }
            cur_patch.push_str(hunk);
        }
    }
    flush(&mut partitions, &mut cur_files, &mut cur_patch);
    partitions
}

// ---------------------------------------------------------------------------
// Model abstraction (production Route + mockable for tests)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ModelTurnOutput {
    pub text: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

pub trait PreReviewModel: Send + Sync {
    fn complete(&self, system: &str, user: &str) -> Result<ModelTurnOutput, String>;
}

pub struct RouteModel {
    repo_path: String,
    route: Route,
}

impl RouteModel {
    pub fn new(repo_path: String, route: Route) -> Self {
        Self { repo_path, route }
    }
}

impl PreReviewModel for RouteModel {
    fn complete(&self, system: &str, user: &str) -> Result<ModelTurnOutput, String> {
        let gen = crate::ai::run_turn_for_feature(
            Feature::PreReview,
            &self.repo_path,
            self.route.clone(),
            system.to_string(),
            user.to_string(),
        )
        .map_err(|e| e.message().to_string())?;
        Ok(ModelTurnOutput {
            text: crate::ai::prompt::strip_think_tags(&gen.text),
            prompt_tokens: gen.prompt_tokens,
            completion_tokens: gen.completion_tokens,
        })
    }
}

// ---------------------------------------------------------------------------
// Candidate & verification JSON schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct RawCandidate {
    file_path: String,
    #[serde(default = "default_line_one")]
    start_line: usize,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    category: String,
    title: String,
    description: String,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    snippet: Option<String>,
}

fn default_line_one() -> usize {
    1
}

#[derive(Debug, Clone, Deserialize)]
struct RawVerification {
    verified: bool,
    #[serde(default)]
    confidence: String,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    evidence_summary: Option<String>,
}

fn scan_system_prompt() -> &'static str {
    "You are Waylode's read-only pre-review scanner. Inspect the unified diff partition \
     and identify concrete, high-signal potential defects (bugs, broken callers, null/bounds \
     errors, race conditions, security flaws, or logic regressions). Do NOT report style nits.\n\
     Respond ONLY with a JSON array (empty `[]` if none) of objects with fields:\n\
     - file_path (string, repo-relative)\n\
     - start_line (integer >= 1)\n\
     - end_line (integer >= start_line)\n\
     - severity (\"critical\" | \"high\" | \"medium\" | \"low\")\n\
     - category (string, e.g. \"correctness\", \"caller-contract\", \"security\", \"concurrency\")\n\
     - title (short string)\n\
     - description (concise explanation)\n\
     - symbol (optional string: function/type name to check callers for)\n\
     - snippet (optional short code line from the diff)"
}

fn verify_system_prompt() -> &'static str {
    "You are Waylode's read-only pre-review verifier. You are given a candidate finding \
     along with the ACTUAL repository file contents, cross-file symbol callers, and related \
     tests collected by read-only tools. Verify whether the defect is real.\n\
     If the actual file contents contradict the candidate or show it is a false positive, \
     set `verified` to false.\n\
     Respond ONLY with a JSON object:\n\
     {\n\
       \"verified\": true | false,\n\
       \"confidence\": \"verified\" | \"likely\",\n\
       \"severity\": \"critical\" | \"high\" | \"medium\" | \"low\",\n\
       \"title\": \"refined short title\",\n\
       \"description\": \"refined concrete explanation\",\n\
       \"evidence_summary\": \"specific file:line or caller evidence proving the finding\"\n\
     }"
}

fn extract_json_slice(raw: &str, open: char, close: char) -> Option<&str> {
    let trimmed = raw.trim();
    let start = trimmed.find(open)?;
    let end = trimmed.rfind(close)?;
    if end >= start {
        Some(&trimmed[start..=end])
    } else {
        None
    }
}

fn parse_candidates(raw: &str) -> Result<Vec<RawCandidate>, String> {
    let cleaned = crate::ai::prompt::strip_think_tags(raw);
    let Some(slice) = extract_json_slice(&cleaned, '[', ']') else {
        if cleaned.trim().is_empty() {
            return Ok(Vec::new());
        }
        return Err("Candidate scan reply did not contain a JSON array.".into());
    };
    serde_json::from_str::<Vec<RawCandidate>>(slice)
        .map_err(|e| format!("Failed to parse candidate JSON: {e}"))
}

fn parse_verification(raw: &str) -> Result<RawVerification, String> {
    let cleaned = crate::ai::prompt::strip_think_tags(raw);
    let Some(slice) = extract_json_slice(&cleaned, '{', '}') else {
        return Err("Verification reply did not contain a JSON object.".into());
    };
    serde_json::from_str::<RawVerification>(slice)
        .map_err(|e| format!("Failed to parse verification JSON: {e}"))
}

// ---------------------------------------------------------------------------
// Diff loader (when diff_text is not supplied directly)
// ---------------------------------------------------------------------------

fn resolve_diff_text(request: &PreReviewRequest) -> Result<String, String> {
    if let Some(ref diff) = request.diff_text {
        return Ok(diff.clone());
    }
    if let (Some(base), Some(head)) = (&request.base_oid, &request.head_oid) {
        validate_git_rev(base)?;
        validate_git_rev(head)?;
        let range = format!("{base}..{head}");
        return git_text(
            Path::new(&request.repo_path),
            &["diff", "--unified=3", &range],
        )
        .map_err(|e| format!("Failed to read diff for {range}: {}", e.message()));
    }
    if let Some(commit_id) = &request.commit_id {
        validate_git_rev(commit_id)?;
        let payload = GitReader::get_commit_diff(&request.repo_path, commit_id)
            .map_err(|e| format!("Failed to read commit diff: {}", e.message()))?;
        return Ok(payload.text);
    }
    crate::ai::working_diff(&request.repo_path).map_err(|e| e.message().to_string())
}

// ---------------------------------------------------------------------------
// Deduplication & report synthesis
// ---------------------------------------------------------------------------

/// Deduplicates verified findings with overlapping file + line ranges, merging
/// their verification traces and keeping the stronger severity and confidence.
pub fn deduplicate_findings(findings: Vec<PreReviewFinding>) -> Vec<PreReviewFinding> {
    let mut merged: Vec<PreReviewFinding> = Vec::new();
    for item in findings {
        let norm_path = item.file_path.replace('\\', "/");
        if let Some(existing) = merged.iter_mut().find(|other| {
            other.file_path.replace('\\', "/") == norm_path
                && lines_overlap(
                    other.start_line,
                    other.end_line,
                    item.start_line,
                    item.end_line,
                )
        }) {
            existing.start_line = existing.start_line.min(item.start_line);
            existing.end_line = existing.end_line.max(item.end_line);
            if item.severity < existing.severity {
                existing.severity = item.severity;
            }
            if item.confidence < existing.confidence {
                existing.confidence = item.confidence;
            }
            for step in item.verification_trace {
                if !existing.verification_trace.contains(&step) {
                    existing.verification_trace.push(step);
                }
            }
            if !item.evidence_summary.is_empty()
                && !existing.evidence_summary.contains(&item.evidence_summary)
            {
                if !existing.evidence_summary.is_empty() {
                    existing.evidence_summary.push('\n');
                }
                existing.evidence_summary.push_str(&item.evidence_summary);
            }
        } else {
            merged.push(item);
        }
    }
    merged.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.confidence.cmp(&b.confidence))
            .then_with(|| a.file_path.cmp(&b.file_path))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    merged
}

fn lines_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    let pad = 3usize;
    let a_lo = a_start.saturating_sub(pad);
    let a_hi = a_end.saturating_add(pad);
    b_start <= a_hi && b_end >= a_lo
}

// ---------------------------------------------------------------------------
// Three-stage multi-pass orchestrator
// ---------------------------------------------------------------------------

/// Runs the three-stage pre-review agent synchronously on the caller's worker thread,
/// streaming progress and partial findings via `on_event`.
pub fn run_pre_review(
    run_id: String,
    request: PreReviewRequest,
    model: &dyn PreReviewModel,
    cancel: Arc<AtomicBool>,
    mut on_event: impl FnMut(PreReviewProgressEvent),
) -> Result<PreReviewReport, String> {
    let started = Instant::now();
    let max_tool_calls = request
        .max_tool_calls
        .unwrap_or(DEFAULT_MAX_TOOL_CALLS)
        .clamp(1, 64);
    let max_total_tokens = request
        .max_total_tokens
        .unwrap_or(DEFAULT_MAX_TOTAL_TOKENS)
        .max(2_048);
    let timeout = Duration::from_secs(request.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(5));

    let mut executor = ReadOnlyToolExecutor::new(Path::new(&request.repo_path), max_tool_calls)?;
    let mut prompt_tokens: i64 = 0;
    let mut completion_tokens: i64 = 0;
    let mut false_positives_filtered: usize = 0;
    let mut warnings: Vec<String> = Vec::new();
    let mut verified_findings: Vec<PreReviewFinding> = Vec::new();

    let diff_text = resolve_diff_text(&request)?;
    let sections = parse_diff_sections(&diff_text);
    let total_files: usize = sections
        .iter()
        .filter(|s| !s.is_binary && !s.path.is_empty())
        .count();
    let partitions = partition_diff(&sections, DEFAULT_PARTITION_BYTES);

    on_event(PreReviewProgressEvent {
        run_id: run_id.clone(),
        stage: PreReviewStage::Partitioning,
        message: format!(
            "Partitioned {} file{} into {} scan chunk{}",
            total_files,
            if total_files == 1 { "" } else { "s" },
            partitions.len(),
            if partitions.len() == 1 { "" } else { "s" }
        ),
        files_scanned: 0,
        files_total: total_files,
        candidates_found: 0,
        candidates_verified: 0,
        tool_calls_used: 0,
        tool_calls_limit: max_tool_calls,
        prompt_tokens: 0,
        completion_tokens: 0,
        elapsed_ms: started.elapsed().as_millis() as u64,
        false_positives_filtered: 0,
        finding: None,
        report: None,
        error: None,
    });

    if partitions.is_empty() {
        let report = PreReviewReport {
            run_id: run_id.clone(),
            findings: Vec::new(),
            files_scanned: 0,
            candidates_found: 0,
            false_positives_filtered: 0,
            tool_calls_used: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: false,
            warnings: vec!["No textual diff hunks to review.".into()],
        };
        on_event(PreReviewProgressEvent {
            run_id,
            stage: PreReviewStage::Completed,
            message: "No textual diff hunks to review.".into(),
            files_scanned: 0,
            files_total: 0,
            candidates_found: 0,
            candidates_verified: 0,
            tool_calls_used: 0,
            tool_calls_limit: max_tool_calls,
            prompt_tokens: 0,
            completion_tokens: 0,
            elapsed_ms: report.elapsed_ms,
            false_positives_filtered: 0,
            finding: None,
            report: Some(report.clone()),
            error: None,
        });
        return Ok(report);
    }

    // Stage 1: Partitioned candidate scan.
    let mut scanned_files: HashSet<String> = HashSet::new();
    let mut candidates: Vec<RawCandidate> = Vec::new();
    let mut was_cancelled = false;

    for (idx, partition) in partitions.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            was_cancelled = true;
            break;
        }
        if started.elapsed() >= timeout {
            warnings.push(format!(
                "Pre-review timed out after {}s during candidate scan.",
                timeout.as_secs()
            ));
            break;
        }
        if prompt_tokens + completion_tokens >= max_total_tokens {
            warnings.push(format!(
                "Token budget ({max_total_tokens}) reached during candidate scan."
            ));
            break;
        }

        on_event(PreReviewProgressEvent {
            run_id: run_id.clone(),
            stage: PreReviewStage::Scanning,
            message: format!(
                "Scanning {} file{} (chunk {}/{})",
                total_files,
                if total_files == 1 { "" } else { "s" },
                idx + 1,
                partitions.len()
            ),
            files_scanned: scanned_files.len(),
            files_total: total_files,
            candidates_found: candidates.len(),
            candidates_verified: 0,
            tool_calls_used: executor.tool_calls_used(),
            tool_calls_limit: max_tool_calls,
            prompt_tokens,
            completion_tokens,
            elapsed_ms: started.elapsed().as_millis() as u64,
            false_positives_filtered,
            finding: None,
            report: None,
            error: None,
        });

        let user_prompt = format!(
            "Partition {}/{} covering files: {}\n\n```diff\n{}\n```",
            idx + 1,
            partitions.len(),
            partition.files.join(", "),
            partition.patch
        );
        match model.complete(scan_system_prompt(), &user_prompt) {
            Ok(out) => {
                prompt_tokens += out.prompt_tokens;
                completion_tokens += out.completion_tokens;
                match parse_candidates(&out.text) {
                    Ok(mut found) => candidates.append(&mut found),
                    Err(e) => warnings.push(format!("Chunk {} scan parse warning: {e}", idx + 1)),
                }
            }
            Err(e) => {
                warnings.push(format!("Chunk {} scan failed: {e}", idx + 1));
            }
        }
        for file in &partition.files {
            scanned_files.insert(file.clone());
        }
    }

    let candidates_found = candidates.len();

    // Stage 2: Read-only context verification.
    if !was_cancelled {
        for (idx, cand) in candidates.into_iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                was_cancelled = true;
                break;
            }
            if started.elapsed() >= timeout {
                warnings.push(format!(
                    "Pre-review timed out after {}s during verification.",
                    timeout.as_secs()
                ));
                break;
            }
            if prompt_tokens + completion_tokens >= max_total_tokens {
                warnings.push(format!(
                    "Token budget ({max_total_tokens}) reached during verification."
                ));
                break;
            }
            if executor.remaining_calls() == 0 {
                warnings.push(format!(
                    "Read-only tool call cap ({max_tool_calls}) reached; remaining candidates skipped."
                ));
                break;
            }

            let start_line = cand.start_line.max(1);
            let end_line = cand.end_line.unwrap_or(start_line).max(start_line);
            let mut trace: Vec<VerificationStepRecord> = Vec::new();

            on_event(PreReviewProgressEvent {
                run_id: run_id.clone(),
                stage: PreReviewStage::Verifying,
                message: format!(
                    "Verifying candidate {}/{}: {}:{}",
                    idx + 1,
                    candidates_found,
                    cand.file_path,
                    start_line
                ),
                files_scanned: scanned_files.len(),
                files_total: total_files,
                candidates_found,
                candidates_verified: verified_findings.len(),
                tool_calls_used: executor.tool_calls_used(),
                tool_calls_limit: max_tool_calls,
                prompt_tokens,
                completion_tokens,
                elapsed_ms: started.elapsed().as_millis() as u64,
                false_positives_filtered,
                finding: None,
                report: None,
                error: None,
            });

            // Tool 1: Verify target file & line range in the actual repository.
            let pad_start = start_line.saturating_sub(5).max(1);
            let pad_end = end_line.saturating_add(5);
            let file_range = match executor.read_file_range(&cand.file_path, pad_start, pad_end) {
                Ok(res) => {
                    if res.total_lines == 0 || start_line > res.total_lines {
                        false_positives_filtered += 1;
                        continue;
                    }
                    trace.push(VerificationStepRecord {
                        tool: "read_file_range".into(),
                        summary: format!(
                            "Read {}:{}-{} ({} lines total)",
                            res.file_path, res.start_line, res.end_line, res.total_lines
                        ),
                        file_path: Some(res.file_path.clone()),
                        line_range: Some(format!("{}-{}", res.start_line, res.end_line)),
                        snippet: Some(res.content.lines().take(6).collect::<Vec<_>>().join("\n")),
                    });
                    res
                }
                Err(_) => {
                    // Candidate references a non-existent or sandbox-rejected path -> discard.
                    false_positives_filtered += 1;
                    continue;
                }
            };

            // Tool 2: Cross-file caller check if a symbol is named and budget remains.
            let mut caller_context = String::new();
            if let Some(ref sym) = cand.symbol {
                let sym = sym.trim();
                if !sym.is_empty()
                    && executor.remaining_calls() > 0
                    && !cancel.load(Ordering::Acquire)
                {
                    on_event(PreReviewProgressEvent {
                        run_id: run_id.clone(),
                        stage: PreReviewStage::Verifying,
                        message: format!("Checking callers of {sym}"),
                        files_scanned: scanned_files.len(),
                        files_total: total_files,
                        candidates_found,
                        candidates_verified: verified_findings.len(),
                        tool_calls_used: executor.tool_calls_used(),
                        tool_calls_limit: max_tool_calls,
                        prompt_tokens,
                        completion_tokens,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        false_positives_filtered,
                        finding: None,
                        report: None,
                        error: None,
                    });
                    if let Ok(matches) = executor.search_symbol(sym, Some(&file_range.file_path)) {
                        let summary = if matches.is_empty() {
                            format!("No cross-file callers found for '{sym}'")
                        } else {
                            format!(
                                "Found {} cross-file reference{} for '{sym}' (e.g. {}:{})",
                                matches.len(),
                                if matches.len() == 1 { "" } else { "s" },
                                matches[0].file_path,
                                matches[0].line
                            )
                        };
                        let snippet = matches
                            .iter()
                            .take(5)
                            .map(|m| format!("{}:{} | {}", m.file_path, m.line, m.snippet))
                            .collect::<Vec<_>>()
                            .join("\n");
                        caller_context = snippet.clone();
                        trace.push(VerificationStepRecord {
                            tool: "search_symbol".into(),
                            summary,
                            file_path: matches.first().map(|m| m.file_path.clone()),
                            line_range: matches.first().map(|m| m.line.to_string()),
                            snippet: if snippet.is_empty() {
                                None
                            } else {
                                Some(snippet)
                            },
                        });
                    }
                }
            }

            // Tool 3: Discover related tests if tool budget allows.
            let mut related_tests_text = String::new();
            if executor.remaining_calls() > 0 && !cancel.load(Ordering::Acquire) {
                if let Ok(tests) = executor.list_related_tests(&file_range.file_path) {
                    if !tests.is_empty() {
                        related_tests_text = tests.join(", ");
                        trace.push(VerificationStepRecord {
                            tool: "list_related_tests".into(),
                            summary: format!(
                                "Found {} related test file{}",
                                tests.len(),
                                if tests.len() == 1 { "" } else { "s" }
                            ),
                            file_path: tests.first().cloned(),
                            line_range: None,
                            snippet: Some(related_tests_text.clone()),
                        });
                    }
                }
            }

            if cancel.load(Ordering::Acquire) {
                was_cancelled = true;
                break;
            }

            // Verification model turn against gathered read-only evidence.
            let verify_user = format!(
                "Candidate finding:\n\
                 - file_path: {}\n\
                 - lines: {}-{}\n\
                 - severity: {}\n\
                 - category: {}\n\
                 - title: {}\n\
                 - description: {}\n\n\
                 Actual file contents ({}:{}-{}):\n```\n{}\n```\n\n\
                 Cross-file symbol references:\n{}\n\n\
                 Related test files:\n{}",
                file_range.file_path,
                start_line,
                end_line.min(file_range.total_lines),
                cand.severity,
                cand.category,
                cand.title,
                cand.description,
                file_range.file_path,
                file_range.start_line,
                file_range.end_line,
                file_range.content,
                if caller_context.is_empty() {
                    "(none)"
                } else {
                    &caller_context
                },
                if related_tests_text.is_empty() {
                    "(none)"
                } else {
                    &related_tests_text
                }
            );

            match model.complete(verify_system_prompt(), &verify_user) {
                Ok(out) => {
                    prompt_tokens += out.prompt_tokens;
                    completion_tokens += out.completion_tokens;
                    match parse_verification(&out.text) {
                        Ok(verdict) if verdict.verified => {
                            let finding = PreReviewFinding {
                                id: format!("prf-{}-{}", idx + 1, start_line),
                                file_path: file_range.file_path.clone(),
                                start_line,
                                end_line: end_line.min(file_range.total_lines).max(start_line),
                                severity: verdict
                                    .severity
                                    .as_deref()
                                    .map(PreReviewSeverity::from_str_lossy)
                                    .unwrap_or_else(|| {
                                        PreReviewSeverity::from_str_lossy(&cand.severity)
                                    }),
                                confidence: PreReviewConfidence::from_str_lossy(
                                    &verdict.confidence,
                                ),
                                category: if cand.category.trim().is_empty() {
                                    "correctness".into()
                                } else {
                                    cand.category.trim().to_string()
                                },
                                title: verdict
                                    .title
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or(cand.title),
                                description: verdict
                                    .description
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or(cand.description),
                                snippet: cand.snippet.unwrap_or_else(|| {
                                    file_range
                                        .content
                                        .lines()
                                        .take(4)
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                }),
                                evidence_summary: verdict
                                    .evidence_summary
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        trace
                                            .iter()
                                            .map(|t| t.summary.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" · ")
                                    }),
                                verification_trace: trace,
                            };
                            verified_findings.push(finding.clone());
                            on_event(PreReviewProgressEvent {
                                run_id: run_id.clone(),
                                stage: PreReviewStage::Verifying,
                                message: format!(
                                    "Verified finding in {}:{}",
                                    finding.file_path, finding.start_line
                                ),
                                files_scanned: scanned_files.len(),
                                files_total: total_files,
                                candidates_found,
                                candidates_verified: verified_findings.len(),
                                tool_calls_used: executor.tool_calls_used(),
                                tool_calls_limit: max_tool_calls,
                                prompt_tokens,
                                completion_tokens,
                                elapsed_ms: started.elapsed().as_millis() as u64,
                                false_positives_filtered,
                                finding: Some(finding),
                                report: None,
                                error: None,
                            });
                        }
                        Ok(_) => {
                            false_positives_filtered += 1;
                        }
                        Err(e) => {
                            warnings.push(format!(
                                "Candidate {} verification parse warning: {e}",
                                idx + 1
                            ));
                            false_positives_filtered += 1;
                        }
                    }
                }
                Err(e) => {
                    warnings.push(format!("Candidate {} verification failed: {e}", idx + 1));
                }
            }
        }
    }

    // Stage 3: Deduplicated report synthesis.
    on_event(PreReviewProgressEvent {
        run_id: run_id.clone(),
        stage: PreReviewStage::Synthesizing,
        message: "Synthesizing deduplicated findings".into(),
        files_scanned: scanned_files.len(),
        files_total: total_files,
        candidates_found,
        candidates_verified: verified_findings.len(),
        tool_calls_used: executor.tool_calls_used(),
        tool_calls_limit: max_tool_calls,
        prompt_tokens,
        completion_tokens,
        elapsed_ms: started.elapsed().as_millis() as u64,
        false_positives_filtered,
        finding: None,
        report: None,
        error: None,
    });

    let deduped = deduplicate_findings(verified_findings);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let report = PreReviewReport {
        run_id: run_id.clone(),
        findings: deduped,
        files_scanned: scanned_files.len(),
        candidates_found,
        false_positives_filtered,
        tool_calls_used: executor.tool_calls_used(),
        prompt_tokens,
        completion_tokens,
        elapsed_ms,
        cancelled: was_cancelled,
        warnings,
    };

    let final_stage = if was_cancelled {
        PreReviewStage::Cancelled
    } else {
        PreReviewStage::Completed
    };
    let final_message = if was_cancelled {
        format!(
            "Scan stopped early; {} verified finding{} retained.",
            report.findings.len(),
            if report.findings.len() == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "Completed: {} verified finding{}, {} false positive{} filtered.",
            report.findings.len(),
            if report.findings.len() == 1 { "" } else { "s" },
            report.false_positives_filtered,
            if report.false_positives_filtered == 1 {
                ""
            } else {
                "s"
            }
        )
    };

    on_event(PreReviewProgressEvent {
        run_id,
        stage: final_stage,
        message: final_message,
        files_scanned: report.files_scanned,
        files_total: total_files,
        candidates_found: report.candidates_found,
        candidates_verified: report.findings.len(),
        tool_calls_used: report.tool_calls_used,
        tool_calls_limit: max_tool_calls,
        prompt_tokens: report.prompt_tokens,
        completion_tokens: report.completion_tokens,
        elapsed_ms: report.elapsed_ms,
        false_positives_filtered: report.false_positives_filtered,
        finding: None,
        report: Some(report.clone()),
        error: None,
    });

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::AtomicUsize;

    struct ScriptedModel {
        responses: Vec<String>,
        cursor: AtomicUsize,
        on_call: Option<Box<dyn Fn(usize) + Send + Sync>>,
    }

    impl ScriptedModel {
        fn new(responses: Vec<&str>) -> Self {
            Self {
                responses: responses.into_iter().map(str::to_string).collect(),
                cursor: AtomicUsize::new(0),
                on_call: None,
            }
        }

        fn with_hook(mut self, hook: impl Fn(usize) + Send + Sync + 'static) -> Self {
            self.on_call = Some(Box::new(hook));
            self
        }
    }

    impl PreReviewModel for ScriptedModel {
        fn complete(&self, _system: &str, _user: &str) -> Result<ModelTurnOutput, String> {
            let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
            if let Some(ref hook) = self.on_call {
                hook(idx);
            }
            let text = self
                .responses
                .get(idx)
                .cloned()
                .unwrap_or_else(|| "[]".to_string());
            Ok(ModelTurnOutput {
                text,
                prompt_tokens: 120,
                completion_tokens: 45,
            })
        }
    }

    fn init_temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/parser.ts"),
            "export function parseConfig(raw: string) {\n\
             \x20\x20const parts = raw.split(',');\n\
             \x20\x20return parts[0].trim();\n\
             }\n",
        )
        .unwrap();
        fs::write(
            root.join("src/caller.ts"),
            "import { parseConfig } from './parser';\n\
             export function boot() {\n\
             \x20\x20return parseConfig('');\n\
             }\n",
        )
        .unwrap();
        fs::write(
            root.join("src/parser.test.ts"),
            "import { parseConfig } from './parser';\n\
             test('parses', () => expect(parseConfig('a')).toBe('a'));\n",
        )
        .unwrap();

        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .expect("git init");
        assert!(status.success());
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(root)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "initial"])
            .current_dir(root)
            .status()
            .unwrap();
        dir
    }

    #[test]
    fn sandbox_rejects_traversal_absolute_outside_and_git_flag_injection() {
        let dir = init_temp_repo();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "top secret").unwrap();

        let mut exec = ReadOnlyToolExecutor::new(dir.path(), 16).unwrap();

        // 1. Path traversal with ..
        let err = exec.read_file_range("../secret.txt", 1, 5).unwrap_err();
        assert!(err.contains("sandbox"), "unexpected error: {err}");

        // 2. Absolute path outside repository root
        let err = exec
            .read_file_range(secret.to_str().unwrap(), 1, 5)
            .unwrap_err();
        assert!(err.contains("sandbox"), "unexpected error: {err}");

        // 3. Symlink inside repo pointing outside repo root
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, dir.path().join("src/escape.txt")).unwrap();
            let err = exec.read_file_range("src/escape.txt", 1, 5).unwrap_err();
            assert!(err.contains("sandbox"), "unexpected error: {err}");
        }

        // 4. Git option injection
        let err = exec
            .git_show_context("--exec=id", "src/parser.ts", None, None)
            .unwrap_err();
        assert!(err.contains("sandbox"), "unexpected error: {err}");

        // 5. Valid read-only git_show_context works and leaves git clean
        let shown = exec
            .git_show_context("HEAD", "src/parser.ts", Some(1), Some(4))
            .unwrap();
        assert!(shown.content.contains("parseConfig"));

        // Verify no repo files were modified
        let status_out = Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=no"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&status_out.stdout)
                .trim()
                .is_empty(),
            "read-only tools must never modify git state"
        );
    }

    #[test]
    fn tool_call_cap_is_enforced() {
        let dir = init_temp_repo();
        let mut exec = ReadOnlyToolExecutor::new(dir.path(), 2).unwrap();
        assert!(exec.read_file_range("src/parser.ts", 1, 4).is_ok());
        assert!(exec
            .search_symbol("parseConfig", Some("src/parser.ts"))
            .is_ok());
        let err = exec.list_related_tests("src/parser.ts").unwrap_err();
        assert!(
            err.contains("cap reached"),
            "expected cap error, got: {err}"
        );
    }

    #[test]
    fn multi_pass_orchestration_verifies_discards_and_deduplicates() {
        let dir = init_temp_repo();
        let diff = "\
diff --git a/src/parser.ts b/src/parser.ts
--- a/src/parser.ts
+++ b/src/parser.ts
@@ -1,4 +1,4 @@
 export function parseConfig(raw: string) {
-  const parts = raw.split(',');
+  const parts = raw.split(';');
   return parts[0].trim();
 }
";
        // Turn 0 (scan): returns 3 candidates:
        //   1) real defect on lines 2-3 (verified)
        //   2) overlapping duplicate on line 3 (verified -> deduplicated)
        //   3) false positive on line 1 (rejected by verifier)
        let model = ScriptedModel::new(vec![
            r#"[
              {"file_path":"src/parser.ts","start_line":2,"end_line":3,"severity":"high","category":"correctness","title":"Delimiter change breaks callers","description":"Changing comma to semicolon breaks callers.","symbol":"parseConfig","snippet":"const parts = raw.split(';');"},
              {"file_path":"src/parser.ts","start_line":3,"end_line":3,"severity":"critical","category":"correctness","title":"Empty input risk","description":"Overlapping defect on same hunk.","symbol":"parseConfig"},
              {"file_path":"src/parser.ts","start_line":1,"end_line":1,"severity":"low","category":"style","title":"Spurious warning","description":"False positive candidate."}
            ]"#,
            r#"{"verified":true,"confidence":"verified","severity":"high","title":"Delimiter change breaks callers","description":"Verified against caller.ts","evidence_summary":"Called by src/caller.ts:3"}"#,
            r#"{"verified":true,"confidence":"likely","severity":"critical","title":"Delimiter change breaks callers","description":"Confirmed overlapping critical issue","evidence_summary":"src/parser.ts:3"}"#,
            r#"{"verified":false,"confidence":"likely","evidence_summary":"Not an actual defect"}"#,
        ]);

        let mut events = Vec::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let report = run_pre_review(
            "run-1".into(),
            PreReviewRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                diff_text: Some(diff.into()),
                max_tool_calls: Some(16),
                ..Default::default()
            },
            &model,
            cancel,
            |ev| events.push(ev),
        )
        .unwrap();

        assert!(!report.cancelled);
        assert_eq!(report.files_scanned, 1);
        assert_eq!(report.candidates_found, 3);
        assert_eq!(report.false_positives_filtered, 1);
        // Overlapping lines 2-3 and 3-3 merged into 1 finding with higher severity (Critical) and Verified confidence.
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].severity, PreReviewSeverity::Critical);
        assert_eq!(report.findings[0].confidence, PreReviewConfidence::Verified);
        assert!(report.findings[0]
            .verification_trace
            .iter()
            .any(|t| t.tool == "search_symbol"));
        assert!(report.findings[0]
            .verification_trace
            .iter()
            .any(|t| t.tool == "list_related_tests"));
        assert!(events.iter().any(|e| e.stage == PreReviewStage::Completed));
        assert!(report.tool_calls_used > 0);
        assert!(report.prompt_tokens > 0);
    }

    #[test]
    fn cancellation_mid_run_halts_and_preserves_partial_findings() {
        let dir = init_temp_repo();
        let diff = "\
diff --git a/src/parser.ts b/src/parser.ts
--- a/src/parser.ts
+++ b/src/parser.ts
@@ -1,4 +1,4 @@
 export function parseConfig(raw: string) {
   const parts = raw.split(',');
   return parts[0].trim();
 }
";
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);

        // Cancel immediately after verifying candidate #1 (call index 1).
        let model = ScriptedModel::new(vec![
            r#"[
              {"file_path":"src/parser.ts","start_line":2,"end_line":3,"severity":"high","category":"correctness","title":"First defect","description":"Desc 1"},
              {"file_path":"src/parser.ts","start_line":4,"end_line":4,"severity":"medium","category":"correctness","title":"Second defect","description":"Desc 2"}
            ]"#,
            r#"{"verified":true,"confidence":"verified","evidence_summary":"Confirmed line 2"}"#,
            r#"{"verified":true,"confidence":"verified","evidence_summary":"Should never run"}"#,
        ])
        .with_hook(move |call_idx| {
            if call_idx == 1 {
                cancel_trigger.store(true, Ordering::Release);
            }
        });

        let mut events = Vec::new();
        let report = run_pre_review(
            "run-cancel".into(),
            PreReviewRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                diff_text: Some(diff.into()),
                ..Default::default()
            },
            &model,
            cancel,
            |ev| events.push(ev),
        )
        .unwrap();

        assert!(report.cancelled);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].title, "First defect");
        assert!(events.iter().any(|e| e.stage == PreReviewStage::Cancelled));
    }

    #[test]
    fn registry_cleans_up_on_run_guard_drop() {
        let (run_id, cancel) = registry().register();
        assert!(!cancel.load(Ordering::Acquire));
        assert!(registry().cancel(&run_id));
        assert!(cancel.load(Ordering::Acquire));
        {
            let _guard = RunGuard::new(run_id.clone());
        }
        assert!(!registry().cancel(&run_id));
    }

    #[test]
    fn partition_diff_splits_large_multi_file_diffs_without_dropping_files() {
        let mut diff = String::new();
        for i in 0..10 {
            diff.push_str(&format!(
                "diff --git a/src/file_{i}.rs b/src/file_{i}.rs\n\
                 --- a/src/file_{i}.rs\n\
                 +++ b/src/file_{i}.rs\n\
                 @@ -1,3 +1,3 @@\n\
                 +fn f_{i}() {{ /* {} */ }}\n",
                "x".repeat(400)
            ));
        }
        let sections = parse_diff_sections(&diff);
        assert_eq!(sections.len(), 10);
        let parts = partition_diff(&sections, 1_200);
        assert!(parts.len() > 1);
        let covered: HashSet<String> = parts.into_iter().flat_map(|p| p.files).collect();
        assert_eq!(covered.len(), 10);
    }
}
