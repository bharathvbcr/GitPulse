//! Local Git pull-request diff reader backed by fetched PR refs (`refs/pull/<n>/head`).
//!
//! Replaces whole-PR `gh pr diff` buffering when local PR refs are present:
//! - [`list_pull_request_diff_files`] runs `git diff --name-status -z` + `--numstat -z`
//!   against the PR merge-base and returns a paginated file list without reading diff bodies.
//! - [`fetch_pull_request_file_diff`] reads a single file's unified diff on demand via
//!   `git diff <base> <head> -- :(literal)<path>` with an explicit stdout byte cap.
//! - `gh pr diff` is retained only as an explicit fallback when local PR refs are absent.

use super::{
    discover_github_remote, gh_unavailable_reason, parse_pr_diff, pr_diff_leading_args,
    probe_gh_cli, run_gh, PullRequestDiff, MAX_PR_DIFF_BYTES,
};
use crate::engine::git_cli::{git_bytes_capped, git_captured, git_text_capped, validate_repo};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Default page size for [`list_pull_request_diff_files`].
pub const DEFAULT_PR_DIFF_PAGE_LIMIT: usize = 100;

/// Maximum page size accepted by [`list_pull_request_diff_files`].
pub const MAX_PR_DIFF_PAGE_LIMIT: usize = 500;

/// Maximum byte ceiling accepted by [`fetch_pull_request_file_diff`] for one file.
pub const MAX_SINGLE_FILE_DIFF_BYTES: usize = 4 * 1024 * 1024;

/// Maximum byte ceiling for `--name-status -z` / `--numstat -z` metadata listings.
const MAX_DIFF_METADATA_BYTES: usize = 8 * 1024 * 1024;

/// Where a PR diff or file list was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestDiffSource {
    LocalGit,
    GhFallback,
}

/// One changed file entry in a pull request diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDiffFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub binary: bool,
}

/// A paginated slice of changed files for one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDiffFileList {
    pub number: u64,
    pub source: PullRequestDiffSource,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub total_files: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub files: Vec<PullRequestDiffFile>,
}

/// Unified diff hunks for a single file in a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestFileDiff {
    pub number: u64,
    pub path: String,
    pub source: PullRequestDiffSource,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub binary: bool,
}

/// Resolved local Git endpoints for comparing a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPrDiffRefs {
    pub base_oid: String,
    pub head_oid: String,
    pub base_ref: String,
    pub head_ref: String,
}

fn is_safe_ref_component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.contains('\0')
        && !s.chars().any(|c| c.is_control())
        && !s.contains("..")
}

fn validate_diff_path(path: &str) -> Result<(), CommandError> {
    if path.is_empty()
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
        || path.starts_with('/')
        || path.starts_with('\\')
    {
        return Err("Invalid pull request file path".into());
    }
    if path.split('/').any(|seg| seg == "..") {
        return Err("Invalid pull request file path".into());
    }
    Ok(())
}

fn resolve_commit_oid(repo: &Path, rev: &str) -> Option<String> {
    if !is_safe_ref_component(rev) {
        return None;
    }
    let query = format!("{rev}^{{commit}}");
    let run = git_captured(repo, &["rev-parse", "--verify", "--quiet", &query]).ok()?;
    if !run.success {
        return None;
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(oid)
    } else {
        None
    }
}

/// Resolves local Git PR head and base commits (computing the merge-base when possible).
/// Returns `None` when no local PR head ref or no local base ref is present.
pub fn resolve_local_pr_refs(
    repo: &Path,
    number: u64,
    base_ref: Option<&str>,
) -> Option<LocalPrDiffRefs> {
    if number == 0 {
        return None;
    }

    let head_candidates = [
        format!("refs/pull/{number}/head"),
        format!("refs/remotes/origin/pull/{number}/head"),
        format!("refs/remotes/upstream/pull/{number}/head"),
        format!("refs/heads/pr/{number}"),
    ];
    let (head_ref, head_oid) = head_candidates
        .into_iter()
        .find_map(|cand| resolve_commit_oid(repo, &cand).map(|oid| (cand, oid)))?;

    let mut base_candidates: Vec<String> = Vec::new();
    if let Some(base) = base_ref.map(str::trim).filter(|s| is_safe_ref_component(s)) {
        base_candidates.push(format!("refs/remotes/origin/{base}"));
        base_candidates.push(format!("refs/remotes/upstream/{base}"));
        base_candidates.push(format!("refs/heads/{base}"));
        base_candidates.push(base.to_string());
    }
    base_candidates.extend([
        "refs/remotes/origin/HEAD".to_string(),
        "refs/remotes/upstream/HEAD".to_string(),
        "refs/heads/main".to_string(),
        "refs/heads/master".to_string(),
        "HEAD".to_string(),
    ]);

    let (resolved_base_ref, raw_base_oid) = base_candidates
        .into_iter()
        .find_map(|cand| resolve_commit_oid(repo, &cand).map(|oid| (cand, oid)))?;

    // Prefer the merge-base so the local diff matches GitHub's three-dot PR diff.
    let base_oid = git_captured(repo, &["merge-base", &raw_base_oid, &head_oid])
        .ok()
        .filter(|run| run.success)
        .map(|run| String::from_utf8_lossy(&run.stdout).trim().to_string())
        .filter(|oid| oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or(raw_base_oid);

    Some(LocalPrDiffRefs {
        base_oid,
        head_oid,
        base_ref: resolved_base_ref,
        head_ref,
    })
}

/// Parses `git diff --name-status -z` output into `(status, old_path, path)` tuples.
pub(crate) fn parse_name_status_z(raw: &[u8]) -> Vec<(String, Option<String>, String)> {
    let mut parts = raw.split(|&b| b == 0).peekable();
    let mut out = Vec::new();
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_bytes).into_owned();
        let code = status.as_bytes().first().copied().unwrap_or(b'M');
        if code == b'R' || code == b'C' {
            let Some(old_bytes) = parts.next() else {
                break;
            };
            let Some(new_bytes) = parts.next() else {
                break;
            };
            out.push((
                status,
                Some(String::from_utf8_lossy(old_bytes).into_owned()),
                String::from_utf8_lossy(new_bytes).into_owned(),
            ));
        } else {
            let Some(path_bytes) = parts.next() else {
                break;
            };
            out.push((
                status,
                None,
                String::from_utf8_lossy(path_bytes).into_owned(),
            ));
        }
    }
    out
}

/// Parses `git diff --numstat -z` output into a map `path -> (additions, deletions, binary)`.
pub(crate) fn parse_numstat_z(raw: &[u8]) -> HashMap<String, (Option<u64>, Option<u64>, bool)> {
    let mut out = HashMap::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(rec) = parts.next() {
        if rec.is_empty() {
            continue;
        }
        let rec_str = String::from_utf8_lossy(rec);
        let mut fields = rec_str.splitn(3, '\t');
        let (Some(add_s), Some(del_s), Some(path_part)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (additions, deletions, binary) = if add_s == "-" && del_s == "-" {
            (None, None, true)
        } else {
            (add_s.parse::<u64>().ok(), del_s.parse::<u64>().ok(), false)
        };
        // For renames/copies under `-z`, git emits `<add>\t<del>\t\0<old>\0<new>\0`.
        let path = if path_part.is_empty() {
            let _old = parts.next();
            let Some(new_bytes) = parts.next() else {
                break;
            };
            String::from_utf8_lossy(new_bytes).into_owned()
        } else {
            path_part.to_string()
        };
        out.insert(path, (additions, deletions, binary));
    }
    out
}

fn bound_patch_on_line_boundary(raw: &str, cap: usize, already_truncated: bool) -> (String, bool) {
    if !already_truncated && raw.len() <= cap {
        return (raw.to_string(), false);
    }
    let mut end = cap.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    (raw[..line_cut].to_string(), true)
}

fn looks_like_binary_patch(patch: &str) -> bool {
    patch.lines().any(|line| {
        line.starts_with("GIT binary patch")
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
    })
}

/// Lists changed files for a pull request with pagination.
///
/// Uses local Git refs (`refs/pull/<n>/head` against base) whenever available so
/// large PRs never buffer whole-PR patches in memory. Falls back explicitly to
/// `gh pr diff --name-only` only when local PR refs are absent.
pub fn list_pull_request_diff_files(
    repo_path: &str,
    number: u64,
    base_ref: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<PullRequestDiffFileList, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    let effective_limit = if limit == 0 {
        DEFAULT_PR_DIFF_PAGE_LIMIT
    } else {
        limit.min(MAX_PR_DIFF_PAGE_LIMIT)
    };

    if let Some(refs) = resolve_local_pr_refs(&repo, number, base_ref) {
        let (ns_bytes, _) = git_bytes_capped(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--name-status",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                &refs.base_oid,
                &refs.head_oid,
            ],
            MAX_DIFF_METADATA_BYTES,
        )?;
        let (numstat_bytes, _) = git_bytes_capped(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--numstat",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                &refs.base_oid,
                &refs.head_oid,
            ],
            MAX_DIFF_METADATA_BYTES,
        )?;

        let stats = parse_numstat_z(&numstat_bytes);
        let all_files: Vec<PullRequestDiffFile> = parse_name_status_z(&ns_bytes)
            .into_iter()
            .map(|(status, old_path, path)| {
                let (additions, deletions, binary) =
                    stats.get(&path).copied().unwrap_or((None, None, false));
                PullRequestDiffFile {
                    path,
                    old_path,
                    status,
                    additions,
                    deletions,
                    binary,
                }
            })
            .collect();

        let total_files = all_files.len();
        let page: Vec<PullRequestDiffFile> = all_files
            .into_iter()
            .skip(offset)
            .take(effective_limit)
            .collect();
        let has_more = offset.saturating_add(page.len()) < total_files;

        return Ok(PullRequestDiffFileList {
            number,
            source: PullRequestDiffSource::LocalGit,
            base_ref: Some(refs.base_ref),
            head_ref: Some(refs.head_ref),
            total_files,
            offset,
            limit: effective_limit,
            has_more,
            files: page,
        });
    }

    // Explicit fallback when local PR refs are absent: `gh pr diff --name-only`.
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let num_str = number.to_string();
    let mut args = pr_diff_leading_args(&num_str).to_vec();
    args.push("--name-only");
    let stdout = run_gh(&remote, &args, Duration::from_secs(45), Some(&repo))?;
    let text = String::from_utf8_lossy(&stdout);
    let all_files: Vec<PullRequestDiffFile> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|path| PullRequestDiffFile {
            path: path.to_string(),
            old_path: None,
            status: "M".to_string(),
            additions: None,
            deletions: None,
            binary: false,
        })
        .collect();

    let total_files = all_files.len();
    let page: Vec<PullRequestDiffFile> = all_files
        .into_iter()
        .skip(offset)
        .take(effective_limit)
        .collect();
    let has_more = offset.saturating_add(page.len()) < total_files;

    Ok(PullRequestDiffFileList {
        number,
        source: PullRequestDiffSource::GhFallback,
        base_ref: base_ref.map(ToString::to_string),
        head_ref: None,
        total_files,
        offset,
        limit: effective_limit,
        has_more,
        files: page,
    })
}

/// Fetches the unified diff for a single file in a pull request.
///
/// Prefers local Git refs (`git diff <merge-base> <head> -- :(literal)<path>`)
/// with a strict stdout byte ceiling. Falls back to `gh pr diff` only when local
/// PR refs are absent.
pub fn fetch_pull_request_file_diff(
    repo_path: &str,
    number: u64,
    path: &str,
    base_ref: Option<&str>,
    max_bytes: Option<usize>,
) -> Result<PullRequestFileDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    validate_diff_path(path)?;
    let repo = validate_repo(repo_path)?;
    let cap = max_bytes
        .unwrap_or(MAX_PR_DIFF_BYTES)
        .clamp(4096, MAX_SINGLE_FILE_DIFF_BYTES);

    if let Some(refs) = resolve_local_pr_refs(&repo, number, base_ref) {
        let pathspec = format!(":(literal){path}");
        let (raw, incomplete) = git_text_capped(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                &refs.base_oid,
                &refs.head_oid,
                "--",
                &pathspec,
            ],
            cap,
        )?;
        let total_bytes = raw.len();
        let (patch, truncated) = bound_patch_on_line_boundary(&raw, cap, incomplete.is_some());
        let binary = looks_like_binary_patch(&patch);
        return Ok(PullRequestFileDiff {
            number,
            path: path.to_string(),
            source: PullRequestDiffSource::LocalGit,
            patch,
            truncated,
            total_bytes,
            binary,
        });
    }

    // Explicit fallback when local PR refs are absent.
    let full = fetch_pull_request_diff_via_gh(&repo, repo_path, number)?;
    let section = extract_single_file_section(&full, path);
    let total_bytes = section.len();
    let (patch, truncated) = bound_patch_on_line_boundary(&section, cap, false);
    let binary = looks_like_binary_patch(&patch);
    Ok(PullRequestFileDiff {
        number,
        path: path.to_string(),
        source: PullRequestDiffSource::GhFallback,
        patch,
        truncated,
        total_bytes,
        binary,
    })
}

fn extract_single_file_section(full_diff: &str, target_path: &str) -> String {
    let mut collecting = false;
    let mut out = String::new();
    for line in full_diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            if collecting {
                break;
            }
            let needle_b = format!(" b/{target_path}");
            let needle_a = format!(" a/{target_path} ");
            collecting = line.trim_end().ends_with(&needle_b) || line.contains(&needle_a);
        }
        if collecting {
            out.push_str(line);
        }
    }
    out
}

fn fetch_pull_request_diff_via_gh(
    repo: &Path,
    repo_path: &str,
    number: u64,
) -> Result<String, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let num_str = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_diff_leading_args(&num_str),
        Duration::from_secs(45),
        Some(repo),
    )?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Fetches the unified diff for one pull request.
///
/// Prefers local Git refs (`refs/pull/<n>/head` against base) bounded at
/// [`MAX_PR_DIFF_BYTES`]. Falls back explicitly to `gh pr diff` only when local
/// PR refs are absent.
pub fn fetch_pull_request_diff_local_or_gh(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(refs) = resolve_local_pr_refs(&repo, number, None) {
        let (raw, incomplete) = git_text_capped(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                &refs.base_oid,
                &refs.head_oid,
            ],
            MAX_PR_DIFF_BYTES,
        )?;
        let total_bytes = raw.len();
        let (patch, truncated) =
            bound_patch_on_line_boundary(&raw, MAX_PR_DIFF_BYTES, incomplete.is_some());
        return Ok(PullRequestDiff {
            number,
            patch,
            truncated,
            total_bytes,
        });
    }
    let raw = fetch_pull_request_diff_via_gh(&repo, repo_path, number)?;
    Ok(parse_pr_diff(number, &raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn run_git_test(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn parse_name_status_and_numstat_handle_renames_and_binaries() {
        let ns = b"A\0src/new.rs\0R100\0old.txt\0new.txt\0M\0assets/logo.png\0";
        let parsed_ns = parse_name_status_z(ns);
        assert_eq!(parsed_ns.len(), 3);
        assert_eq!(parsed_ns[0], ("A".into(), None, "src/new.rs".into()));
        assert_eq!(
            parsed_ns[1],
            ("R100".into(), Some("old.txt".into()), "new.txt".into())
        );
        assert_eq!(parsed_ns[2], ("M".into(), None, "assets/logo.png".into()));

        let numstat = b"12\t0\tsrc/new.rs\00\t0\t\0old.txt\0new.txt\0-\t-\tassets/logo.png\0";
        let parsed_stats = parse_numstat_z(numstat);
        assert_eq!(
            parsed_stats.get("src/new.rs"),
            Some(&(Some(12), Some(0), false))
        );
        assert_eq!(
            parsed_stats.get("new.txt"),
            Some(&(Some(0), Some(0), false))
        );
        assert_eq!(
            parsed_stats.get("assets/logo.png"),
            Some(&(None, None, true))
        );
    }

    #[test]
    fn local_pr_refs_paginate_and_read_trailing_file_in_20mib_pr() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let canonical = root.canonicalize().expect("canonical");
        crate::repository_trust::grant_for_test(&canonical);

        run_git_test(root, &["init", "-b", "main"]);
        fs::write(root.join("README.md"), "base\n").unwrap();
        run_git_test(root, &["add", "."]);
        run_git_test(root, &["commit", "-m", "base"]);

        // Create a PR branch with >20 MiB across 5 big files plus a trailing file.
        run_git_test(root, &["checkout", "-b", "feature/huge-pr"]);
        let line = format!("{}\n", "a".repeat(1023)); // 1 KiB per line
        let big_payload = line.repeat(4200); // ~4.2 MiB per file -> 5 files = ~21 MiB
        for i in 0..5 {
            let rel = format!("generated/blob_{i:02}.txt");
            let full = root.join(&rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, &big_payload).unwrap();
        }
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/trailing.rs"),
            "pub fn trailing_marker() -> u32 { 42 }\n",
        )
        .unwrap();
        run_git_test(root, &["add", "."]);
        run_git_test(root, &["commit", "-m", "add 21 MiB PR"]);
        let pr_head = run_git_test(root, &["rev-parse", "HEAD"]);
        run_git_test(root, &["update-ref", "refs/pull/42/head", &pr_head]);
        run_git_test(root, &["checkout", "main"]);

        let repo_str = canonical.to_string_lossy().to_string();

        // Page 1 (limit 4) -> 4 files, has_more = true.
        let page1 =
            list_pull_request_diff_files(&repo_str, 42, Some("main"), 0, 4).expect("list page 1");
        assert_eq!(page1.source, PullRequestDiffSource::LocalGit);
        assert_eq!(page1.total_files, 6);
        assert_eq!(page1.files.len(), 4);
        assert!(page1.has_more);

        // Page 2 (offset 4, limit 4) -> remaining 2 files including src/trailing.rs.
        let page2 =
            list_pull_request_diff_files(&repo_str, 42, Some("main"), 4, 4).expect("list page 2");
        assert_eq!(page2.source, PullRequestDiffSource::LocalGit);
        assert_eq!(page2.files.len(), 2);
        assert!(!page2.has_more);
        let trailing = page2
            .files
            .iter()
            .find(|f| f.path == "src/trailing.rs")
            .expect("trailing file must appear in page 2");
        assert_eq!(trailing.additions, Some(1));
        assert_eq!(trailing.deletions, Some(0));
        assert!(!trailing.binary);

        // Fetch single trailing file on demand — must NOT be truncated despite 21 MiB PR!
        let trailing_diff =
            fetch_pull_request_file_diff(&repo_str, 42, "src/trailing.rs", Some("main"), None)
                .expect("fetch trailing file diff");
        assert_eq!(trailing_diff.source, PullRequestDiffSource::LocalGit);
        assert!(!trailing_diff.truncated);
        assert!(trailing_diff
            .patch
            .contains("+pub fn trailing_marker() -> u32 { 42 }"));

        // Fetch one of the 4.2 MiB files with a 64 KiB cap — cleanly truncated on line boundary.
        let capped_big = fetch_pull_request_file_diff(
            &repo_str,
            42,
            "generated/blob_00.txt",
            Some("main"),
            Some(64 * 1024),
        )
        .expect("fetch capped big file");
        assert_eq!(capped_big.source, PullRequestDiffSource::LocalGit);
        assert!(capped_big.truncated);
        assert!(capped_big.patch.len() <= 64 * 1024);
    }
}
