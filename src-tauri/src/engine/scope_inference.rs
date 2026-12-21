// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic, strictly local launch-scope inference for preflight gating.
//!
//! Extracts candidate repository-relative file paths and code symbols from
//! task descriptions, CLI/MCP prompts, and kickoff instructions before
//! [`crate::engine::agent_bus::evaluate_launch_preflight`] runs.
//!
//! Guardrails:
//! - Purely local and deterministic (no external LLM/network calls).
//! - Every inferred file path is validated against the Git repository index
//!   (`git ls-files -z`) so nonexistent or prose-like tokens are filtered out.
//! - `git ls-files -z` is only invoked when explicit scope is empty and at
//!   least one path-like token is present in the text.

use crate::engine::git_cli::git_text;
use crate::engine::git_reader::default_base;
use crate::preflight_policy::InferredLaunchScope;
pub use crate::preflight_policy::PreflightScopeSource;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

const MAX_INFERRED_FILES: usize = 64;
const MAX_INFERRED_SYMBOLS: usize = 32;

/// Local inputs used to deterministically infer launch scope for [`infer_launch_scope`].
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

/// Resolved candidate scope ready for [`crate::engine::agent_bus::LaunchPreflightRequest`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InferredScope {
    pub candidate_files: Vec<String>,
    pub candidate_symbols: Vec<String>,
    pub source: PreflightScopeSource,
}

/// Infers files changed on an existing local `target_branch` compared against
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
        let raw_paths = extract_raw_path_candidates(&text_slices, input.repo_path);
        let matched_files = if raw_paths.is_empty() {
            Vec::new()
        } else {
            filter_paths_against_repo_index(input.repo_path, &raw_paths)
        };
        for f in &matched_files {
            if files.insert(f.clone()) {
                added_text = true;
            }
        }
        for sym in extract_symbol_candidates(&text_slices, &raw_paths, &matched_files) {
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

/// Resolves launch scope from explicit caller lists or, when both are empty,
/// infers repo-verified file paths and code symbols from `texts`.
pub fn resolve_launch_scope(
    repo_path: &str,
    explicit_files: &[String],
    explicit_symbols: &[String],
    texts: &[&str],
) -> InferredScope {
    let norm_files = normalize_explicit_files(explicit_files);
    let norm_symbols = normalize_explicit_symbols(explicit_symbols);
    if !norm_files.is_empty() || !norm_symbols.is_empty() {
        return InferredScope {
            candidate_files: norm_files,
            candidate_symbols: norm_symbols,
            source: PreflightScopeSource::Explicit,
        };
    }

    let combined: Vec<&str> = texts
        .iter()
        .copied()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if combined.is_empty() {
        return InferredScope::default();
    }

    let raw_paths = extract_raw_path_candidates(&combined, repo_path);
    let candidate_files = if raw_paths.is_empty() {
        Vec::new()
    } else {
        filter_paths_against_repo_index(repo_path, &raw_paths)
    };
    let candidate_symbols = extract_symbol_candidates(&combined, &raw_paths, &candidate_files);

    let source = if !candidate_files.is_empty() || !candidate_symbols.is_empty() {
        PreflightScopeSource::Inferred
    } else {
        PreflightScopeSource::Empty
    };

    InferredScope {
        candidate_files,
        candidate_symbols,
        source,
    }
}

fn normalize_explicit_files(files: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for raw in files {
        if let Some(norm) = normalize_rel_path(raw) {
            set.insert(norm);
        }
    }
    set.into_iter().take(MAX_INFERRED_FILES).collect()
}

fn normalize_explicit_symbols(symbols: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for raw in symbols {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_string());
        }
    }
    set.into_iter().take(MAX_INFERRED_SYMBOLS).collect()
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/');
    if stripped.is_empty()
        || stripped == "."
        || stripped == ".."
        || stripped.starts_with("../")
        || stripped.contains("/../")
        || stripped.ends_with("/..")
    {
        return None;
    }
    Some(stripped.to_string())
}

/// Strips trailing `:line`, `:line:col`, `:L10-L20`, or `#L10-L20` anchors from a path token.
fn strip_line_anchor(token: &str) -> &str {
    let without_hash = match token.split_once('#') {
        Some((head, frag)) if is_line_fragment(frag) => head,
        _ => token,
    };
    if let Some((head, tail)) = without_hash.split_once(':') {
        if !head.is_empty() && is_line_suffix(tail) {
            return head;
        }
    }
    without_hash
}

fn is_line_fragment(frag: &str) -> bool {
    let f = frag.trim_start_matches('L');
    !f.is_empty()
        && f.bytes()
            .all(|b| b.is_ascii_digit() || b == b'-' || b == b'L')
}

fn is_line_suffix(tail: &str) -> bool {
    !tail.is_empty()
        && tail
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b':' || b == b'-' || b == b'L')
        && tail.bytes().any(|b| b.is_ascii_digit())
}

fn looks_like_path_token(token: &str) -> bool {
    if token.len() < 3 || token.len() > 260 {
        return false;
    }
    if token.contains("://") || token.contains('@') || token.starts_with("--") {
        return false;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+'))
    {
        return false;
    }
    if token.contains('/') {
        // Must have at least one alphabetic segment, not just a date like 2026/12/20.
        return token.bytes().any(|b| b.is_ascii_alphabetic());
    }
    // Single filename with a known source/config extension or exact well-known filename.
    if matches!(
        token,
        "Makefile" | "Dockerfile" | "Cargo.toml" | "Cargo.lock" | "package.json" | "AGENTS.md"
    ) {
        return true;
    }
    if let Some((_, ext)) = token.rsplit_once('.') {
        return is_known_file_extension(ext);
    }
    false
}

fn is_known_file_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "svelte"
            | "vue"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
            | "sql"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "md"
            | "css"
            | "scss"
            | "html"
            | "xml"
            | "proto"
            | "graphql"
            | "lock"
    )
}

fn extract_raw_path_candidates(texts: &[&str], repo_path: &str) -> Vec<String> {
    let repo_prefix = repo_path.replace('\\', "/");
    let repo_prefix = repo_prefix.trim_end_matches('/');
    let mut out = BTreeSet::new();

    for text in texts {
        for raw_piece in text.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';'
                )
        }) {
            let trimmed = raw_piece
                .trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?'))
                .trim();
            if trimmed.is_empty() {
                continue;
            }
            let cleaned = strip_line_anchor(trimmed);
            let cleaned_slash = cleaned.replace('\\', "/");
            let maybe_rel = if !repo_prefix.is_empty() && cleaned_slash.starts_with(repo_prefix) {
                cleaned_slash
                    .strip_prefix(repo_prefix)
                    .unwrap_or(&cleaned_slash)
                    .trim_start_matches('/')
            } else {
                cleaned_slash.as_str()
            };
            if !looks_like_path_token(maybe_rel) {
                continue;
            }
            if let Some(norm) = normalize_rel_path(maybe_rel) {
                out.insert(norm);
            }
        }
    }
    out.into_iter().collect()
}

fn list_repo_indexed_files(repo_path: &str) -> Option<Vec<String>> {
    let root = Path::new(repo_path);
    let out = crate::engine::git_cli::git_captured(root, &["ls-files", "-z"]).ok()?;
    if out.status_code != 0 {
        return None;
    }
    let mut files = Vec::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        if let Some(norm) = normalize_rel_path(&s) {
            files.push(norm);
        }
    }
    Some(files)
}

fn filter_paths_against_repo_index(repo_path: &str, raw_paths: &[String]) -> Vec<String> {
    let Some(indexed_files) = list_repo_indexed_files(repo_path) else {
        return Vec::new();
    };
    if indexed_files.is_empty() {
        return Vec::new();
    }

    let exact_set: HashSet<&str> = indexed_files.iter().map(String::as_str).collect();
    let mut dir_set: HashSet<&str> = HashSet::new();
    let mut basename_map: HashMap<&str, Option<&str>> = HashMap::new();

    for path in &indexed_files {
        // Track directory prefixes so directory mentions like `src-tauri/src/engine` resolve.
        let mut cursor = path.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if !dir_set.insert(parent) {
                break;
            }
            cursor = parent;
        }
        // Track unique basenames for filename-only mentions like `agent_bus.rs`.
        let base = path.rsplit_once('/').map_or(path.as_str(), |(_, b)| b);
        basename_map
            .entry(base)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(path.as_str()));
    }

    let mut matched = BTreeSet::new();
    for cand in raw_paths {
        if exact_set.contains(cand.as_str()) || dir_set.contains(cand.as_str()) {
            matched.insert(cand.clone());
            continue;
        }
        // Unique basename match (e.g. `agent_bus.rs` -> `src-tauri/src/engine/agent_bus.rs`).
        if !cand.contains('/') {
            if let Some(Some(full)) = basename_map.get(cand.as_str()) {
                matched.insert((*full).to_string());
            }
            continue;
        }
        // Unique path-suffix match (e.g. `engine/agent_bus.rs` -> `src-tauri/src/engine/agent_bus.rs`).
        let suffix = format!("/{cand}");
        let mut suffix_hit: Option<&str> = None;
        let mut ambiguous = false;
        for full in &indexed_files {
            if full.ends_with(&suffix) {
                if suffix_hit.is_some() {
                    ambiguous = true;
                    break;
                }
                suffix_hit = Some(full.as_str());
            }
        }
        if !ambiguous {
            if let Some(full) = suffix_hit {
                matched.insert(full.to_string());
            }
        }
    }

    matched.into_iter().take(MAX_INFERRED_FILES).collect()
}

fn is_valid_symbol_token(token: &str) -> bool {
    if token.len() < 4 || token.len() > 120 {
        return false;
    }
    if token.contains('/') || token.contains('.') || token.contains('-') {
        return false;
    }
    let first = token.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
    {
        return false;
    }
    // Reject single colons (must only use `::` for qualified Rust/C++ symbols).
    if token.contains(':') {
        let valid_double_colon = token
            .split("::")
            .all(|seg| !seg.is_empty() && !seg.contains(':'));
        if !valid_double_colon {
            return false;
        }
        return true;
    }
    // Must look like a code identifier:
    // - snake_case (has '_' and lowercase)
    // - camelCase (starts lowercase, contains uppercase)
    // - PascalCase (starts uppercase, contains lowercase and a second uppercase letter)
    let has_underscore = token.contains('_');
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
    if has_underscore && has_lower {
        return true;
    }
    if first.is_ascii_lowercase() && has_upper {
        return true;
    }
    if first.is_ascii_uppercase() && has_lower {
        // Require a second uppercase byte after index 0 so plain capitalized
        // English words ("Please", "Investigate", "General") are not treated as symbols.
        return token.as_bytes()[1..].iter().any(|b| b.is_ascii_uppercase());
    }
    false
}

fn extract_symbol_candidates(
    texts: &[&str],
    raw_paths: &[String],
    matched_files: &[String],
) -> Vec<String> {
    let mut path_stems: HashSet<&str> = HashSet::new();
    for path in raw_paths.iter().chain(matched_files.iter()) {
        path_stems.insert(path.as_str());
        let base = path.rsplit_once('/').map_or(path.as_str(), |(_, b)| b);
        path_stems.insert(base);
        if let Some((stem, _)) = base.rsplit_once('.') {
            if !stem.is_empty() {
                path_stems.insert(stem);
            }
        }
    }
    let mut symbols = BTreeSet::new();

    for text in texts {
        // 1. High-signal backtick-quoted spans: `evaluate_launch_preflight`, `OrchestrateCall::Spawn`
        let mut rest = *text;
        while let Some((_, after_open)) = rest.split_once('`') {
            if let Some((inside, after_close)) = after_open.split_once('`') {
                let candidate = inside.trim().trim_end_matches("()");
                if !path_stems.contains(candidate) && is_valid_symbol_token(candidate) {
                    symbols.insert(candidate.to_string());
                }
                rest = after_close;
            } else {
                break;
            }
        }

        // 2. Qualified `::` tokens and snake_case / camelCase identifiers in prose.
        for piece in text.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '`' | '\''
                        | '"'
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
                        | '.'
                        | '!'
                        | '?'
                )
        }) {
            let trimmed = piece.trim_matches(':');
            if trimmed.is_empty() || path_stems.contains(trimmed) {
                continue;
            }
            // Require >= 6 chars for unquoted prose tokens to avoid noisy short words.
            if trimmed.len() >= 6 && is_valid_symbol_token(trimmed) {
                symbols.insert(trimmed.to_string());
            }
        }
    }

    symbols.into_iter().take(MAX_INFERRED_SYMBOLS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn seed_repo_with_files(files: &[&str]) -> tempfile::TempDir {
        let repo = crate::test_support::git_repo();
        for rel in files {
            let full = repo.path().join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, "// fixture\n").unwrap();
        }
        crate::test_support::git_in(repo.path(), &["add", "."]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "seed"]);
        repo
    }

    #[test]
    fn explicit_scope_takes_precedence_and_records_explicit_source() {
        let repo = seed_repo_with_files(&["src/a.rs", "src/b.rs"]);
        let resolved = resolve_launch_scope(
            repo.path().to_str().unwrap(),
            &["./src/a.rs".to_string()],
            &[],
            &["Also mentions src/b.rs and `evaluate_launch_preflight`"],
        );
        assert_eq!(resolved.source, PreflightScopeSource::Explicit);
        assert_eq!(resolved.candidate_files, vec!["src/a.rs"]);
        assert!(resolved.candidate_symbols.is_empty());
    }

    #[test]
    fn infers_repo_verified_paths_and_filters_nonexistent_paths() {
        let repo = seed_repo_with_files(&[
            "src-tauri/src/engine/agent_bus.rs",
            "src/lib/workbench/taskHandoff.ts",
        ]);
        let prompt = "Update `src-tauri/src/engine/agent_bus.rs:L7808-L8230` and taskHandoff.ts, ignore nonexistent/fake_file.rs and https://example.com/foo.rs";
        let resolved = resolve_launch_scope(repo.path().to_str().unwrap(), &[], &[], &[prompt]);
        assert_eq!(resolved.source, PreflightScopeSource::Inferred);
        assert_eq!(
            resolved.candidate_files,
            vec![
                "src-tauri/src/engine/agent_bus.rs",
                "src/lib/workbench/taskHandoff.ts",
            ]
        );
    }

    #[test]
    fn infers_code_symbols_from_backticks_and_qualified_identifiers() {
        let repo = seed_repo_with_files(&["src/main.rs"]);
        let prompt =
            "Fix `evaluate_launch_preflight` and OrchestrateCall::Spawn plus handoffGate logic";
        let resolved = resolve_launch_scope(repo.path().to_str().unwrap(), &[], &[], &[prompt]);
        assert_eq!(resolved.source, PreflightScopeSource::Inferred);
        assert!(resolved.candidate_files.is_empty());
        assert!(resolved
            .candidate_symbols
            .contains(&"evaluate_launch_preflight".to_string()));
        assert!(resolved
            .candidate_symbols
            .contains(&"OrchestrateCall::Spawn".to_string()));
        assert!(resolved
            .candidate_symbols
            .contains(&"handoffGate".to_string()));
    }

    #[test]
    fn returns_empty_when_prompt_has_no_valid_paths_or_symbols() {
        let repo = seed_repo_with_files(&["src/main.rs"]);
        let resolved = resolve_launch_scope(
            repo.path().to_str().unwrap(),
            &[],
            &[],
            &["Please investigate why tests are slow today."],
        );
        assert_eq!(resolved.source, PreflightScopeSource::Empty);
        assert!(resolved.candidate_files.is_empty());
        assert!(resolved.candidate_symbols.is_empty());

        // Nonexistent single filenames must not leak their stem into candidate_symbols.
        let fake_only = resolve_launch_scope(
            repo.path().to_str().unwrap(),
            &[],
            &[],
            &["Ignore nonexistent_file.rs and fake_module.ts"],
        );
        assert_eq!(fake_only.source, PreflightScopeSource::Empty);
        assert!(fake_only.candidate_files.is_empty());
        assert!(fake_only.candidate_symbols.is_empty());
    }

    #[test]
    fn infers_repo_verified_paths_and_symbols_from_text() {
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/auth.rs"), "pub fn verify_token() {}\n").unwrap();
        crate::test_support::git_in(root, &["add", "src/auth.rs"]);
        crate::test_support::git_in(root, &["commit", "-m", "add auth"]);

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
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/base.rs"), "pub fn base() {}\n").unwrap();
        crate::test_support::git_in(root, &["add", "src/base.rs"]);
        crate::test_support::git_in(root, &["commit", "-m", "base"]);

        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(root, &["checkout", "-b", "feat/branch-scope"]);
        fs::write(root.join("src/feature.rs"), "pub fn feat() {}\n").unwrap();
        crate::test_support::git_in(root, &["add", "src/feature.rs"]);
        crate::test_support::git_in(root, &["commit", "-m", "feat"]);
        crate::test_support::git_in(root, &["checkout", &base_branch]);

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
        let dir = crate::test_support::git_repo();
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
