// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic local launch-scope inference ahead of `evaluate_launch_preflight`.
//!
//! Populates candidate files and symbols purely from local signals (no LLM calls,
//! no network requests):
//! 1. Caller-supplied explicit `candidate_files` and `candidate_symbols`.
//! 2. Task metadata (`workbench::intake::declared_paths` and `declared_symbols`,
//!    extending DevCouncil `TaskScope` and `## Planned files` markdown lists).
//! 3. Repo-verified file paths (validated against `git ls-files -z` only when
//!    path-like tokens appear in text) and backticked/qualified code symbols
//!    extracted from task title, task description, kickoff instructions, or
//!    terminal prompts.
//! 4. Local target-branch diff against the repository's base branch when
//!    `refs/heads/<target_branch>` already exists locally.

use crate::engine::git_cli::{git_captured, git_text};
use crate::engine::git_reader::default_base;
use crate::preflight_policy::{InferredLaunchScope, PreflightScopeSource};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// Maximum candidate files returned by deterministic scope inference.
const MAX_INFERRED_FILES: usize = 64;

/// Maximum candidate symbols returned by deterministic scope inference.
const MAX_INFERRED_SYMBOLS: usize = 64;

/// Known source/config extensions accepted for bare-filename mentions in text.
const KNOWN_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "svelte", "vue", "py", "go", "java", "kt",
    "swift", "c", "cc", "cpp", "h", "hpp", "cs", "rb", "php", "sql", "json", "toml", "yaml", "yml",
    "md", "css", "scss", "html", "sh", "zsh", "bash", "ps1", "proto", "graphql", "lock",
];

/// Local inputs used to deterministically infer launch scope.
#[derive(Debug, Clone, Default)]
pub struct ScopeInferenceInput<'a> {
    pub repo_path: &'a str,
    pub explicit_files: &'a [String],
    pub explicit_symbols: &'a [String],
    pub task_id: Option<&'a str>,
    pub task_title: Option<&'a str>,
    pub task_description: Option<&'a str>,
    pub extra_text: &'a [&'a str],
    pub target_branch: Option<&'a str>,
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_start_matches("./").trim_end_matches('/');
    if stripped.is_empty()
        || stripped.starts_with('/')
        || stripped == ".."
        || stripped.starts_with("../")
        || stripped.contains("/../")
        || stripped.contains(char::is_whitespace)
    {
        return None;
    }
    Some(stripped.to_string())
}

/// Strips surrounding punctuation and `:line` / `#L123` anchors from a path token.
fn clean_path_token(raw: &str) -> Option<String> {
    let mut token = raw.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '!'
                | '?'
        )
    });
    token = token.trim_end_matches('.');
    if token.is_empty()
        || token.contains("://")
        || token.starts_with("http:")
        || token.starts_with("https:")
        || token.starts_with("--")
    {
        return None;
    }
    if let Some((before_hash, _)) = token.split_once('#') {
        token = before_hash;
    }
    // Strip trailing `:line` or `:line:col` or `:L123-L456`.
    if let Some(colon_idx) = token.find(':') {
        let suffix = &token[colon_idx + 1..];
        let is_line_anchor = !suffix.is_empty()
            && suffix
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ':' | '-' | 'L' | 'l'));
        if is_line_anchor {
            token = &token[..colon_idx];
        } else {
            // Qualified Rust/C++ symbol like `foo::bar`, not a file path.
            return None;
        }
    }
    normalize_rel_path(token)
}

fn looks_like_path(token: &str) -> bool {
    if token.contains('/') {
        // Require at least one alphanumeric character on each side of a slash.
        let parts: Vec<&str> = token.split('/').collect();
        return parts.len() >= 2
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().any(|c| c.is_ascii_alphanumeric()));
    }
    if let Some((_, ext)) = token.rsplit_once('.') {
        let ext_lower = ext.to_ascii_lowercase();
        return KNOWN_EXTENSIONS.contains(&ext_lower.as_str());
    }
    false
}

/// Extracts candidate path tokens from freeform text without spawning git.
fn extract_candidate_path_tokens(texts: &[&str]) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    for text in texts {
        for word in text.split_whitespace() {
            if let Some(cleaned) = clean_path_token(word) {
                if looks_like_path(&cleaned) {
                    candidates.insert(cleaned);
                }
            }
        }
    }
    candidates
}

/// Lists tracked repository files via `git ls-files -z`, returning normalized
/// repo-relative paths.
fn read_repo_tracked_files(repo: &Path) -> Option<HashSet<String>> {
    let out = git_captured(repo, &["ls-files", "-z"]).ok()?;
    if out.status_code != 0 {
        return None;
    }
    let mut files = HashSet::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        if let Some(norm) = normalize_rel_path(&s) {
            files.insert(norm);
        }
    }
    Some(files)
}

fn is_valid_symbol_ident(s: &str) -> bool {
    if s.len() < 3 || s.len() > 128 {
        return false;
    }
    if s.contains('/') || s.contains('\\') || s.contains("://") || s.starts_with("--") {
        return false;
    }
    if let Some((_, ext)) = s.rsplit_once('.') {
        if KNOWN_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            return false;
        }
    }
    let has_ident_shape = s.contains("::")
        || s.contains('_')
        || (s.chars().any(|c| c.is_ascii_lowercase()) && s.chars().any(|c| c.is_ascii_uppercase()));
    if !has_ident_shape {
        return false;
    }
    let first = s.chars().next().unwrap_or(' ');
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.'))
}

/// Extracts deterministic code symbol mentions (backticked identifiers or
/// `::`-qualified symbols) from freeform text.
fn extract_symbols_from_text(texts: &[&str]) -> BTreeSet<String> {
    let mut symbols = BTreeSet::new();
    for text in texts {
        // 1. Backtick-delimited spans: `evaluate_launch_preflight`, `PrCoordinator::enforce_merge_gate`
        let mut rest = *text;
        while let Some(start) = rest.find('`') {
            rest = &rest[start + 1..];
            let Some(end) = rest.find('`') else {
                break;
            };
            let span = rest[..end].trim();
            rest = &rest[end + 1..];
            // Strip optional trailing `()` call suffix.
            let span = span.strip_suffix("()").unwrap_or(span).trim();
            if !span.contains(char::is_whitespace) && is_valid_symbol_ident(span) {
                symbols.insert(span.to_string());
            }
        }
        // 2. Bare qualified symbols like `crate::preflight_policy::LaunchCoordinator`
        for word in text.split_whitespace() {
            let trimmed = word.trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '.' | '!' | '?'
                )
            });
            let trimmed = trimmed.strip_suffix("()").unwrap_or(trimmed);
            if trimmed.contains("::") && is_valid_symbol_ident(trimmed) {
                symbols.insert(trimmed.to_string());
            }
        }
    }
    symbols
}

/// Extracts repo-relative files modified on a local `target_branch` compared to
/// the repository's base branch, without touching the working tree or network.
fn infer_files_from_local_branch_diff(repo: &Path, target_branch: &str) -> Vec<String> {
    let tb = target_branch.trim();
    if tb.is_empty() {
        return Vec::new();
    }
    let target_ref = format!("refs/heads/{tb}");
    if git_text(repo, &["show-ref", "--verify", "--quiet", &target_ref]).is_err() {
        return Vec::new();
    }

    let base_branch = default_base(repo)
        .base
        .map(|(name, _)| name)
        .or_else(|| {
            git_text(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "HEAD".to_string());

    if base_branch == tb {
        return Vec::new();
    }
    let base_ref = if base_branch == "HEAD" {
        "HEAD".to_string()
    } else if git_text(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{base_branch}"),
        ],
    )
    .is_ok()
    {
        format!("refs/heads/{base_branch}")
    } else {
        "HEAD".to_string()
    };

    let range = format!("{base_ref}...{target_ref}");
    let Ok(diff_out) = git_text(repo, &["diff", "--name-only", &range]) else {
        return Vec::new();
    };
    let mut files = BTreeSet::new();
    for line in diff_out.lines() {
        if let Some(norm) = normalize_rel_path(line) {
            files.insert(norm);
            if files.len() >= MAX_INFERRED_FILES {
                break;
            }
        }
    }
    files.into_iter().collect()
}

/// Deterministically infers candidate files and symbols from local repository
/// metadata, task records, text hints, and local branch diffs.
pub fn infer_launch_scope(input: &ScopeInferenceInput<'_>) -> InferredLaunchScope {
    let mut files = BTreeSet::new();
    let mut symbols = BTreeSet::new();
    let mut sources: Vec<String> = Vec::new();

    // 1. Explicit caller-provided scope.
    let mut had_explicit = false;
    for raw in input.explicit_files {
        if let Some(norm) = normalize_rel_path(raw) {
            files.insert(norm);
            had_explicit = true;
        }
    }
    for raw in input.explicit_symbols {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            symbols.insert(trimmed.to_string());
            had_explicit = true;
        }
    }
    if had_explicit {
        sources.push("explicit".to_string());
    }

    // 2. Task metadata via workbench::intake::declared_paths / declared_symbols.
    if let Some(task_id) = input.task_id.map(str::trim).filter(|s| !s.is_empty()) {
        let desc = input.task_description.unwrap_or_default();
        let mut added_task = false;
        for path in crate::workbench::intake::declared_paths(input.repo_path, task_id, desc) {
            if let Some(norm) = normalize_rel_path(&path) {
                if files.insert(norm) {
                    added_task = true;
                }
            }
        }
        for sym in crate::workbench::intake::declared_symbols(input.repo_path, task_id) {
            let trimmed = sym.trim();
            if !trimmed.is_empty() && symbols.insert(trimmed.to_string()) {
                added_task = true;
            }
        }
        if added_task {
            sources.push("task_metadata".to_string());
        }
    }

    // 3. Deterministic text extraction (validated against tracked git files for paths).
    let mut text_slices: Vec<&str> = Vec::new();
    if let Some(title) = input.task_title.filter(|s| !s.trim().is_empty()) {
        text_slices.push(title);
    }
    if let Some(desc) = input.task_description.filter(|s| !s.trim().is_empty()) {
        text_slices.push(desc);
    }
    for extra in input.extra_text {
        if !extra.trim().is_empty() {
            text_slices.push(extra);
        }
    }

    if !text_slices.is_empty() {
        let mut added_text = false;
        let path_candidates = extract_candidate_path_tokens(&text_slices);
        if !path_candidates.is_empty() {
            let repo = Path::new(input.repo_path);
            if let Some(tracked) = read_repo_tracked_files(repo) {
                for cand in path_candidates {
                    if tracked.contains(&cand) && files.insert(cand) {
                        added_text = true;
                    }
                }
            }
        }
        for sym in extract_symbols_from_text(&text_slices) {
            if symbols.insert(sym) {
                added_text = true;
            }
        }
        if added_text {
            sources.push("text_mentions".to_string());
        }
    }

    // 4. Local target-branch diff against base branch.
    if let Some(target_branch) = input.target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        let repo = Path::new(input.repo_path);
        let branch_files = infer_files_from_local_branch_diff(repo, target_branch);
        let mut added_branch = false;
        for f in branch_files {
            if files.insert(f) {
                added_branch = true;
            }
        }
        if added_branch {
            sources.push("branch_diff".to_string());
        }
    }

    let final_files: Vec<String> = files.into_iter().take(MAX_INFERRED_FILES).collect();
    let final_symbols: Vec<String> = symbols.into_iter().take(MAX_INFERRED_SYMBOLS).collect();

    let source = if had_explicit {
        PreflightScopeSource::Explicit
    } else if !final_files.is_empty() || !final_symbols.is_empty() {
        PreflightScopeSource::Inferred
    } else {
        PreflightScopeSource::Empty
    };

    InferredLaunchScope {
        source,
        files: final_files,
        symbols: final_symbols,
        sources,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};
    use std::fs;

    #[test]
    fn infers_repo_verified_paths_and_symbols_from_text() {
        let dir = git_repo();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/auth.rs"), "pub fn verify_token() {}\n").unwrap();
        git_in(root, &["add", "src/auth.rs"]);
        git_in(root, &["commit", "-m", "add auth"]);

        let scope = infer_launch_scope(&ScopeInferenceInput {
            repo_path: root.to_str().unwrap(),
            explicit_files: &[],
            explicit_symbols: &[],
            task_id: None,
            task_title: Some("Fix token check in src/auth.rs:12"),
            task_description: Some(
                "Update `verify_token` and `auth::TokenGuard` while ignoring src/nonexistent.rs",
            ),
            extra_text: &[],
            target_branch: None,
        });

        assert_eq!(scope.source, PreflightScopeSource::Inferred);
        assert_eq!(scope.files, vec!["src/auth.rs".to_string()]);
        assert!(scope.symbols.contains(&"verify_token".to_string()));
        assert!(scope.symbols.contains(&"auth::TokenGuard".to_string()));
        assert!(scope.sources.contains(&"text_mentions".to_string()));
    }

    #[test]
    fn infers_files_from_local_target_branch_diff_against_base() {
        let dir = git_repo();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/base.rs"), "pub fn base() {}\n").unwrap();
        git_in(root, &["add", "src/base.rs"]);
        git_in(root, &["commit", "-m", "base"]);

        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/branch-scope"]);
        fs::write(root.join("src/feature.rs"), "pub fn feat() {}\n").unwrap();
        git_in(root, &["add", "src/feature.rs"]);
        git_in(root, &["commit", "-m", "feat"]);
        git_in(root, &["checkout", &base_branch]);

        let scope = infer_launch_scope(&ScopeInferenceInput {
            repo_path: root.to_str().unwrap(),
            explicit_files: &[],
            explicit_symbols: &[],
            task_id: None,
            task_title: Some("Continue work"),
            task_description: None,
            extra_text: &[],
            target_branch: Some("feat/branch-scope"),
        });

        assert_eq!(scope.source, PreflightScopeSource::Inferred);
        assert_eq!(scope.files, vec!["src/feature.rs".to_string()]);
        assert!(scope.sources.contains(&"branch_diff".to_string()));
    }

    #[test]
    fn returns_empty_scope_when_no_local_signals_match() {
        let dir = git_repo();
        let scope = infer_launch_scope(&ScopeInferenceInput {
            repo_path: dir.path().to_str().unwrap(),
            explicit_files: &[],
            explicit_symbols: &[],
            task_id: None,
            task_title: Some("Investigate issue"),
            task_description: Some("Look into general performance"),
            extra_text: &[],
            target_branch: Some("feat/not-created-yet"),
        });

        assert_eq!(scope.source, PreflightScopeSource::Empty);
        assert!(scope.files.is_empty());
        assert!(scope.symbols.is_empty());
    }
}
