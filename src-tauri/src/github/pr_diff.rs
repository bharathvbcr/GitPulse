//! Local-first per-file pull request diff streaming via ephemeral Git refs.
//!
//! Instead of slicing one monolithic `gh pr diff` payload at 512 KiB, this
//! module fetches `refs/pull/{number}/head` into a private namespace ref
//! (`refs/waylode/pr-diff/{number}`) using [`git_text_network`], computes the
//! complete file manifest with `git diff --numstat -M -z` and
//! `git diff --name-status -M -z`, and streams individual file patches on
//! demand with `git --literal-pathspecs diff --color=never --no-ext-diff -M`.
//!
//! The fetch uses `--no-tags --no-write-fetch-head` and writes only into
//! `refs/waylode/pr-diff/*`, so it never checks out files, modifies the
//! working tree, alters `HEAD`, touches `FETCH_HEAD`, or overwrites user
//! branches such as `main`.

use super::{bounded_error, pick_named_github_remote};
use crate::engine::git_cli::{git_text, git_text_capped, git_text_network, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Private Git ref namespace for ephemeral pull request diff refs.
pub const PR_DIFF_REF_PREFIX: &str = "refs/waylode/pr-diff/";

/// Per-file byte cap on streamed unified-diff payloads returned to the WebView.
pub const MAX_PR_FILE_DIFF_BYTES: usize = 512 * 1024;

/// Structured reason why local ref-based PR diffing fell back to `gh pr diff`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrDiffFallbackReason {
    ShallowClone,
    FetchFailed,
    MissingBase,
    MissingMergeBase,
    NoGithubRemote,
}

/// File change status derived from `git diff --name-status` and `--numstat`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrDiffFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Binary,
}

/// One changed file in a pull request manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDiffFileEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: PrDiffFileStatus,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

/// Complete changed-file manifest for a pull request computed from local Git.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDiffManifest {
    pub number: u64,
    pub base_oid: String,
    pub head_oid: String,
    pub files: Vec<PullRequestDiffFileEntry>,
    pub total_additions: u64,
    pub total_deletions: u64,
    pub fallback_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<PrDiffFallbackReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_message: Option<String>,
}

/// Single-file unified diff payload streamed from local Git on demand.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileDiff {
    pub number: u64,
    pub path: String,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
    pub binary: bool,
    pub fallback_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<PrDiffFallbackReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_message: Option<String>,
}

impl PullRequestDiffManifest {
    pub fn fallback(number: u64, reason: PrDiffFallbackReason, message: impl Into<String>) -> Self {
        Self {
            number,
            base_oid: String::new(),
            head_oid: String::new(),
            files: Vec::new(),
            total_additions: 0,
            total_deletions: 0,
            fallback_required: true,
            fallback_reason: Some(reason),
            fallback_message: Some(message.into()),
        }
    }
}

impl PullRequestFileDiff {
    pub fn fallback(
        number: u64,
        path: String,
        reason: PrDiffFallbackReason,
        message: impl Into<String>,
    ) -> Self {
        Self {
            number,
            path,
            patch: String::new(),
            truncated: false,
            total_bytes: 0,
            binary: false,
            fallback_required: true,
            fallback_reason: Some(reason),
            fallback_message: Some(message.into()),
        }
    }
}

/// Ephemeral local ref storing the fetched pull request head commit.
pub fn pr_diff_head_ref(number: u64) -> String {
    format!("{PR_DIFF_REF_PREFIX}{number}")
}

/// Ephemeral local ref storing the fetched pull request base commit.
pub fn pr_diff_base_ref(number: u64) -> String {
    format!("{PR_DIFF_REF_PREFIX}{number}-base")
}

/// One lock per `(canonical_repo, pr_number)` so concurrent opens of the same
/// pull request synchronize ref fetches and cleanup without blocking other PRs.
fn pull_request_diff_lock(repo: &Path, number: u64) -> Arc<Mutex<()>> {
    type DiffLocks = Mutex<HashMap<(PathBuf, u64), Arc<Mutex<()>>>>;
    static REGISTRY: OnceLock<DiffLocks> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (
        repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf()),
        number,
    );
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 64 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Tracks repositories where `refs/waylode/pr-diff/*` refs were created so
/// workspace/app teardown can sweep them cleanly.
fn tracked_repos() -> &'static Mutex<HashSet<PathBuf>> {
    static REPOS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    REPOS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn record_tracked_repo(repo: &Path) {
    let canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let mut set = tracked_repos()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    set.insert(canonical);
}

fn validate_remote_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains('\0')
        || name.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("The remote name {name:?} cannot be fetched safely"));
    }
    Ok(())
}

/// Validates a user-supplied relative repository path before passing it after
/// `--` to `git diff`. Rejects empty paths, control characters, leading `-`
/// (flag injection), absolute paths, Windows drive prefixes, and `..`/`.`
/// traversal segments.
pub fn validate_diff_file_path(path: &str) -> Result<(), CommandError> {
    if path.is_empty() {
        return Err(CommandError::plain("Diff file path must not be empty"));
    }
    if path.contains('\0') || path.chars().any(|c| c.is_control()) {
        return Err(CommandError::plain(
            "Diff file path contains invalid control characters",
        ));
    }
    if path.starts_with('-') {
        return Err(CommandError::plain(
            "Diff file path must not start with '-'",
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(CommandError::plain(
            "Diff file path must be relative to the repository root",
        ));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(CommandError::plain(
            "Diff file path must not contain a drive prefix",
        ));
    }
    if path.contains('\\') {
        return Err(CommandError::plain(
            "Diff file path must use forward slashes",
        ));
    }
    for segment in path.split('/') {
        if segment == ".." || segment == "." {
            return Err(CommandError::plain(
                "Diff file path must not contain path traversal segments",
            ));
        }
    }
    Ok(())
}

fn sanitize_base_branch_name(base_ref: Option<&str>) -> Option<String> {
    let raw = base_ref?.trim();
    if raw.is_empty() {
        return None;
    }
    let stripped = raw.strip_prefix("refs/heads/").unwrap_or(raw);
    if stripped.is_empty() || stripped.starts_with('-') {
        return None;
    }
    if validate_ref_name(stripped).is_err() {
        return None;
    }
    Some(stripped.to_string())
}

/// Builds the exact `git fetch` argv to fetch `refs/pull/{number}/head` (and
/// optionally `refs/heads/{base_ref}`) into the private `refs/waylode/pr-diff/`
/// namespace without modifying `FETCH_HEAD`, `HEAD`, or any user branches.
pub fn build_pr_fetch_args(
    remote_name: &str,
    number: u64,
    base_branch: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "fetch".to_string(),
        "--no-tags".to_string(),
        "--no-write-fetch-head".to_string(),
        "--".to_string(),
        remote_name.to_string(),
        format!("+refs/pull/{number}/head:{}", pr_diff_head_ref(number)),
    ];
    if let Some(base) = base_branch {
        args.push(format!("+refs/heads/{base}:{}", pr_diff_base_ref(number)));
    }
    args
}

/// Builds the exact `git diff` argv for a single requested path, placing `--`
/// before user-supplied paths and enabling `--literal-pathspecs`.
pub fn build_file_diff_args(
    base_spec: &str,
    head_spec: &str,
    path: &str,
    old_path: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    validate_diff_file_path(path)?;
    if let Some(old) = old_path {
        validate_diff_file_path(old)?;
    }
    let mut args = vec![
        "--literal-pathspecs".to_string(),
        "diff".to_string(),
        "--color=never".to_string(),
        "--no-ext-diff".to_string(),
        "-M".to_string(),
        format!("{base_spec}...{head_spec}"),
        "--".to_string(),
    ];
    if let Some(old) = old_path {
        if old != path {
            args.push(old.to_string());
        }
    }
    args.push(path.to_string());
    Ok(args)
}

/// Bounds a raw unified patch on a UTF-8 character and newline boundary.
pub fn bound_patch_utf8_line_boundary(
    raw: &str,
    max_bytes: usize,
    stream_truncated: bool,
) -> (String, bool, usize) {
    let total_bytes = raw.len();
    if !stream_truncated && total_bytes <= max_bytes {
        return (raw.to_string(), false, total_bytes);
    }
    let mut end = total_bytes.min(max_bytes);
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    (raw[..line_cut].to_string(), true, total_bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NumstatRow {
    path: String,
    old_path: Option<String>,
    additions: u64,
    deletions: u64,
    binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NameStatusRow {
    path: String,
    old_path: Option<String>,
    status: PrDiffFileStatus,
}

/// Parses `git diff --numstat -M -z` output.
///
/// Format:
/// - Standard entry: `<added>\t<deleted>\t<path>\0`
/// - Rename/copy entry: `<added>\t<deleted>\t\0<old_path>\0<new_path>\0`
/// - Binary files use `-` for both `<added>` and `<deleted>`.
fn parse_numstat_z(output: &str) -> Vec<NumstatRow> {
    let mut rows = Vec::new();
    let mut tokens = output.split('\0').peekable();
    while let Some(token) = tokens.next() {
        if token.is_empty() {
            continue;
        }
        let mut parts = token.splitn(3, '\t');
        let Some(added_str) = parts.next() else {
            continue;
        };
        let Some(deleted_str) = parts.next() else {
            continue;
        };
        let Some(path_part) = parts.next() else {
            continue;
        };
        let binary = added_str == "-" || deleted_str == "-";
        let additions = if binary {
            0
        } else {
            added_str.parse::<u64>().unwrap_or(0)
        };
        let deletions = if binary {
            0
        } else {
            deleted_str.parse::<u64>().unwrap_or(0)
        };
        if path_part.is_empty() {
            let Some(old_path) = tokens.next() else {
                break;
            };
            let Some(new_path) = tokens.next() else {
                break;
            };
            if !new_path.is_empty() {
                rows.push(NumstatRow {
                    path: new_path.to_string(),
                    old_path: if old_path.is_empty() || old_path == new_path {
                        None
                    } else {
                        Some(old_path.to_string())
                    },
                    additions,
                    deletions,
                    binary,
                });
            }
        } else {
            rows.push(NumstatRow {
                path: path_part.to_string(),
                old_path: None,
                additions,
                deletions,
                binary,
            });
        }
    }
    rows
}

/// Parses `git diff --name-status -M -z` output.
fn parse_name_status_z(output: &str) -> Vec<NameStatusRow> {
    let mut rows = Vec::new();
    let mut tokens = output.split('\0');
    while let Some(code) = tokens.next() {
        if code.is_empty() {
            continue;
        }
        let Some(first_char) = code.chars().next() else {
            continue;
        };
        match first_char {
            'R' | 'C' => {
                let Some(old_path) = tokens.next() else {
                    break;
                };
                let Some(new_path) = tokens.next() else {
                    break;
                };
                if !new_path.is_empty() {
                    rows.push(NameStatusRow {
                        path: new_path.to_string(),
                        old_path: if old_path.is_empty() || old_path == new_path {
                            None
                        } else {
                            Some(old_path.to_string())
                        },
                        status: if first_char == 'R' {
                            PrDiffFileStatus::Renamed
                        } else {
                            PrDiffFileStatus::Copied
                        },
                    });
                }
            }
            _ => {
                let Some(path) = tokens.next() else {
                    break;
                };
                if path.is_empty() {
                    continue;
                }
                let status = match first_char {
                    'A' => PrDiffFileStatus::Added,
                    'D' => PrDiffFileStatus::Deleted,
                    'T' => PrDiffFileStatus::TypeChanged,
                    _ => PrDiffFileStatus::Modified,
                };
                rows.push(NameStatusRow {
                    path: path.to_string(),
                    old_path: None,
                    status,
                });
            }
        }
    }
    rows
}

/// Combines parsed `--name-status -z` and `--numstat -z` outputs into a
/// complete, ordered file manifest.
pub fn merge_manifest_entries(
    name_status_z: &str,
    numstat_z: &str,
) -> Vec<PullRequestDiffFileEntry> {
    let status_rows = parse_name_status_z(name_status_z);
    let numstat_rows = parse_numstat_z(numstat_z);

    let mut stats_by_key: HashMap<(String, Option<String>), NumstatRow> =
        HashMap::with_capacity(numstat_rows.len());
    let mut stats_by_path: HashMap<String, NumstatRow> = HashMap::with_capacity(numstat_rows.len());
    for row in numstat_rows {
        stats_by_path.insert(row.path.clone(), row.clone());
        stats_by_key.insert((row.path.clone(), row.old_path.clone()), row);
    }

    let mut entries = Vec::with_capacity(status_rows.len());
    for row in status_rows {
        let stat = stats_by_key
            .get(&(row.path.clone(), row.old_path.clone()))
            .or_else(|| stats_by_path.get(&row.path));
        let (additions, deletions, binary) = match stat {
            Some(s) => (s.additions, s.deletions, s.binary),
            None => (0, 0, false),
        };
        let status = if binary && row.status == PrDiffFileStatus::Modified {
            PrDiffFileStatus::Binary
        } else {
            row.status
        };
        entries.push(PullRequestDiffFileEntry {
            path: row.path,
            old_path: row.old_path,
            status,
            additions,
            deletions,
            binary,
        });
    }
    entries
}

fn is_shallow_repository(repo: &Path) -> bool {
    git_text(repo, &["rev-parse", "--is-shallow-repository"])
        .map(|out| out.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn rev_parse_commit(repo: &Path, spec: &str) -> Option<String> {
    let target = format!("{spec}^{{commit}}");
    git_text(repo, &["rev-parse", "--verify", "--quiet", &target])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_base_oid(
    repo: &Path,
    remote_name: &str,
    number: u64,
    base_branch: Option<&str>,
) -> Option<String> {
    if let Some(oid) = rev_parse_commit(repo, &pr_diff_base_ref(number)) {
        return Some(oid);
    }
    if let Some(base) = base_branch {
        let remote_ref = format!("refs/remotes/{remote_name}/{base}");
        if let Some(oid) = rev_parse_commit(repo, &remote_ref) {
            return Some(oid);
        }
    }
    let remote_head = format!("refs/remotes/{remote_name}/HEAD");
    if let Some(oid) = rev_parse_commit(repo, &remote_head) {
        return Some(oid);
    }
    for fallback_branch in ["main", "master"] {
        let remote_ref = format!("refs/remotes/{remote_name}/{fallback_branch}");
        if let Some(oid) = rev_parse_commit(repo, &remote_ref) {
            return Some(oid);
        }
    }
    None
}

fn fetch_pr_refs_locked(
    repo: &Path,
    remote_name: &str,
    number: u64,
    base_branch: Option<&str>,
) -> Result<(), String> {
    validate_remote_name(remote_name)?;
    record_tracked_repo(repo);

    let full_args = build_pr_fetch_args(remote_name, number, base_branch);
    let full_refs: Vec<&str> = full_args.iter().map(String::as_str).collect();
    if git_text_network(repo, &full_refs).is_ok() {
        return Ok(());
    }

    // If fetching both head and base failed (for instance, base_branch is only
    // present under a different local remote ref), retry fetching just the PR
    // head ref before declaring fetch failure.
    if base_branch.is_some() {
        let head_only_args = build_pr_fetch_args(remote_name, number, None);
        let head_only_refs: Vec<&str> = head_only_args.iter().map(String::as_str).collect();
        git_text_network(repo, &head_only_refs)
            .map(|_| ())
            .map_err(|e| bounded_error(e.message().to_string()))
    } else {
        Err("Failed to fetch pull request ref from remote".to_string())
    }
}

fn discover_remote_name(repo: &Path) -> Result<String, PrDiffFallbackReason> {
    let remote_v =
        git_text(repo, &["remote", "-v"]).map_err(|_| PrDiffFallbackReason::NoGithubRemote)?;
    let named = pick_named_github_remote(&remote_v).ok_or(PrDiffFallbackReason::NoGithubRemote)?;
    Ok(named.name)
}

/// Core manifest builder parameterized by `remote_name` so tests can exercise
/// it against local bare repositories without needing a GitHub remote URL.
pub(crate) fn fetch_pr_diff_manifest_with_remote(
    repo: &Path,
    remote_name: &str,
    number: u64,
    base_ref: Option<&str>,
) -> Result<PullRequestDiffManifest, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }

    if is_shallow_repository(repo) {
        return Ok(PullRequestDiffManifest::fallback(
            number,
            PrDiffFallbackReason::ShallowClone,
            "This repository is a shallow clone; falling back to GitHub CLI diff.",
        ));
    }

    let base_branch = sanitize_base_branch_name(base_ref);
    let lock = pull_request_diff_lock(repo, number);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    if let Err(err) = fetch_pr_refs_locked(repo, remote_name, number, base_branch.as_deref()) {
        return Ok(PullRequestDiffManifest::fallback(
            number,
            PrDiffFallbackReason::FetchFailed,
            format!("Could not fetch pull request ref locally ({err}); falling back to GitHub CLI diff."),
        ));
    }

    let head_ref = pr_diff_head_ref(number);
    let Some(head_oid) = rev_parse_commit(repo, &head_ref) else {
        return Ok(PullRequestDiffManifest::fallback(
            number,
            PrDiffFallbackReason::FetchFailed,
            "Fetched pull request head ref could not be resolved; falling back to GitHub CLI diff.",
        ));
    };

    let Some(base_oid) = resolve_base_oid(repo, remote_name, number, base_branch.as_deref()) else {
        return Ok(PullRequestDiffManifest::fallback(
            number,
            PrDiffFallbackReason::MissingBase,
            "Base branch commit is not available locally; falling back to GitHub CLI diff.",
        ));
    };

    if git_text(repo, &["merge-base", &base_oid, &head_oid]).is_err() {
        return Ok(PullRequestDiffManifest::fallback(
            number,
            PrDiffFallbackReason::MissingMergeBase,
            "Could not find a local merge base for this pull request; falling back to GitHub CLI diff.",
        ));
    }

    let range = format!("{base_oid}...{head_oid}");
    let name_status = git_text(
        repo,
        &["diff", "--no-ext-diff", "--name-status", "-M", "-z", &range],
    )?;
    let numstat = git_text(
        repo,
        &["diff", "--no-ext-diff", "--numstat", "-M", "-z", &range],
    )?;
    let files = merge_manifest_entries(&name_status, &numstat);
    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();

    Ok(PullRequestDiffManifest {
        number,
        base_oid,
        head_oid,
        files,
        total_additions,
        total_deletions,
        fallback_required: false,
        fallback_reason: None,
        fallback_message: None,
    })
}

/// Fetches `refs/pull/{number}/head` into `refs/waylode/pr-diff/{number}` and
/// computes the full changed-file manifest locally.
pub fn fetch_pr_diff_manifest(
    repo_path: &str,
    number: u64,
    base_ref: Option<&str>,
) -> Result<PullRequestDiffManifest, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    let repo = validate_repo(repo_path)?;
    let remote_name = match discover_remote_name(&repo) {
        Ok(name) => name,
        Err(reason) => {
            return Ok(PullRequestDiffManifest::fallback(
                number,
                reason,
                "No GitHub remote configured for local ref fetch; falling back to GitHub CLI diff.",
            ));
        }
    };
    fetch_pr_diff_manifest_with_remote(&repo, &remote_name, number, base_ref)
}

/// Core single-file diff reader parameterized by `remote_name`.
pub(crate) fn fetch_pr_diff_file_with_remote(
    repo: &Path,
    remote_name: &str,
    number: u64,
    path: &str,
    old_path: Option<&str>,
    base_ref: Option<&str>,
) -> Result<PullRequestFileDiff, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    validate_diff_file_path(path)?;
    if let Some(old) = old_path {
        validate_diff_file_path(old)?;
    }

    if is_shallow_repository(repo) {
        return Ok(PullRequestFileDiff::fallback(
            number,
            path.to_string(),
            PrDiffFallbackReason::ShallowClone,
            "This repository is a shallow clone; falling back to GitHub CLI diff.",
        ));
    }

    let base_branch = sanitize_base_branch_name(base_ref);
    let head_ref = pr_diff_head_ref(number);

    let (base_oid, head_oid) = {
        let lock = pull_request_diff_lock(repo, number);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if rev_parse_commit(repo, &head_ref).is_none() {
            if let Err(err) =
                fetch_pr_refs_locked(repo, remote_name, number, base_branch.as_deref())
            {
                return Ok(PullRequestFileDiff::fallback(
                    number,
                    path.to_string(),
                    PrDiffFallbackReason::FetchFailed,
                    format!(
                        "Could not fetch pull request ref locally ({err}); falling back to GitHub CLI diff."
                    ),
                ));
            }
        }

        let Some(head_oid) = rev_parse_commit(repo, &head_ref) else {
            return Ok(PullRequestFileDiff::fallback(
                number,
                path.to_string(),
                PrDiffFallbackReason::FetchFailed,
                "Fetched pull request head ref is unavailable; falling back to GitHub CLI diff.",
            ));
        };
        let Some(base_oid) = resolve_base_oid(repo, remote_name, number, base_branch.as_deref())
        else {
            return Ok(PullRequestFileDiff::fallback(
                number,
                path.to_string(),
                PrDiffFallbackReason::MissingBase,
                "Base branch commit is not available locally; falling back to GitHub CLI diff.",
            ));
        };
        if git_text(repo, &["merge-base", &base_oid, &head_oid]).is_err() {
            return Ok(PullRequestFileDiff::fallback(
                number,
                path.to_string(),
                PrDiffFallbackReason::MissingMergeBase,
                "Could not find a local merge base for this pull request; falling back to GitHub CLI diff.",
            ));
        }
        (base_oid, head_oid)
    };

    let args = build_file_diff_args(&base_oid, &head_oid, path, old_path)?;
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (raw_patch, incomplete) = git_text_capped(repo, &arg_refs, MAX_PR_FILE_DIFF_BYTES + 1)?;
    let (patch, truncated, total_bytes) =
        bound_patch_utf8_line_boundary(&raw_patch, MAX_PR_FILE_DIFF_BYTES, incomplete.is_some());
    let binary = patch.lines().any(|line| {
        line == "GIT binary patch"
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
    });

    Ok(PullRequestFileDiff {
        number,
        path: path.to_string(),
        patch,
        truncated,
        total_bytes,
        binary,
        fallback_required: false,
        fallback_reason: None,
        fallback_message: None,
    })
}

/// Streams a single file's unified patch from local fetched PR refs.
pub fn fetch_pr_diff_file(
    repo_path: &str,
    number: u64,
    path: &str,
    old_path: Option<&str>,
    base_ref: Option<&str>,
) -> Result<PullRequestFileDiff, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    validate_diff_file_path(path)?;
    if let Some(old) = old_path {
        validate_diff_file_path(old)?;
    }
    let repo = validate_repo(repo_path)?;
    let remote_name = match discover_remote_name(&repo) {
        Ok(name) => name,
        Err(reason) => {
            return Ok(PullRequestFileDiff::fallback(
                number,
                path.to_string(),
                reason,
                "No GitHub remote configured for local ref diff; falling back to GitHub CLI diff.",
            ));
        }
    };
    fetch_pr_diff_file_with_remote(&repo, &remote_name, number, path, old_path, base_ref)
}

fn delete_ref_if_present(repo: &Path, full_ref: &str) {
    if !full_ref.starts_with(PR_DIFF_REF_PREFIX) {
        return;
    }
    let _ = git_text(repo, &["update-ref", "-d", full_ref]);
}

/// Deletes temporary `refs/waylode/pr-diff/{number}` (and `-base`) refs for
/// one pull request in `repo`.
pub(crate) fn cleanup_pr_diff_refs_in_repo(repo: &Path, number: u64) {
    if number == 0 {
        return;
    }
    let lock = pull_request_diff_lock(repo, number);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    delete_ref_if_present(repo, &pr_diff_head_ref(number));
    delete_ref_if_present(repo, &pr_diff_base_ref(number));
}

/// Deletes temporary `refs/waylode/pr-diff/{number}` refs for one pull request.
pub fn cleanup_pr_diff_refs(repo_path: &str, number: u64) -> Result<(), CommandError> {
    if number == 0 {
        return Ok(());
    }
    let repo = validate_repo(repo_path)?;
    cleanup_pr_diff_refs_in_repo(&repo, number);
    Ok(())
}

/// Sweeps every `refs/waylode/pr-diff/*` ref in a single repository.
pub fn cleanup_all_pr_diff_refs_in_repo(repo: &Path) {
    let Ok(listing) = git_text(
        repo,
        &["for-each-ref", "--format=%(refname)", PR_DIFF_REF_PREFIX],
    ) else {
        return;
    };
    for line in listing.lines() {
        let full_ref = line.trim();
        if full_ref.starts_with(PR_DIFF_REF_PREFIX) {
            delete_ref_if_present(repo, full_ref);
        }
    }
}

/// Sweeps every `refs/waylode/pr-diff/*` ref across all repositories touched
/// during this session. Invoked from `teardown::steps` on workspace/app exit.
pub fn cleanup_all_tracked_pr_diff_refs() {
    let repos: Vec<PathBuf> = {
        let mut set = tracked_repos()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set.drain().collect()
    };
    for repo in repos {
        if repo.exists() {
            cleanup_all_pr_diff_refs_in_repo(&repo);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn init_git_repo(dir: &Path) {
        crate::test_support::git_in(dir, &["init", "-b", "main"]);
    }

    #[test]
    fn build_pr_fetch_args_uses_private_namespace_and_never_writes_fetch_head() {
        let args = build_pr_fetch_args("origin", 42, Some("main"));
        assert_eq!(
            args,
            vec![
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                "origin",
                "+refs/pull/42/head:refs/waylode/pr-diff/42",
                "+refs/heads/main:refs/waylode/pr-diff/42-base",
            ]
        );
    }

    #[test]
    fn build_file_diff_args_separates_paths_after_double_dash() {
        let args = build_file_diff_args("abc123", "def456", "src/new name.ts", Some("src/old.ts"))
            .expect("valid paths");
        assert_eq!(
            args,
            vec![
                "--literal-pathspecs",
                "diff",
                "--color=never",
                "--no-ext-diff",
                "-M",
                "abc123...def456",
                "--",
                "src/old.ts",
                "src/new name.ts",
            ]
        );
        let dd_idx = args.iter().position(|a| a == "--").expect("-- separator");
        assert_eq!(&args[dd_idx + 1..], &["src/old.ts", "src/new name.ts"]);
    }

    #[test]
    fn validate_diff_file_path_rejects_traversal_flags_and_absolute_paths() {
        assert!(validate_diff_file_path("").is_err());
        assert!(validate_diff_file_path("--output=/tmp/pwn").is_err());
        assert!(validate_diff_file_path("-p").is_err());
        assert!(validate_diff_file_path("../secret.txt").is_err());
        assert!(validate_diff_file_path("src/../../etc/passwd").is_err());
        assert!(validate_diff_file_path("./src/lib.rs").is_err());
        assert!(validate_diff_file_path("/etc/passwd").is_err());
        assert!(validate_diff_file_path("C:/Windows/win.ini").is_err());
        assert!(validate_diff_file_path("src\\windows\\path.rs").is_err());
        assert!(validate_diff_file_path("bad\0path.rs").is_err());
        assert!(validate_diff_file_path("bad\npath.rs").is_err());

        // Valid relative paths including dotfiles and spaces
        assert!(validate_diff_file_path(".github/workflows/ci.yml").is_ok());
        assert!(validate_diff_file_path("src/lib/my file (1).ts").is_ok());
        assert!(validate_diff_file_path("Cargo.toml").is_ok());
    }

    #[test]
    fn bound_patch_utf8_line_boundary_preserves_multibyte_chars_and_newlines() {
        let line1 = "diff --git a/a.txt b/a.txt\n";
        let line2 = "+hello 🌍 world\n";
        let line3 = "+second line that pushes over the cap\n";
        let full = format!("{line1}{line2}{line3}");

        // Cap right in the middle of the 4-byte emoji on line2
        let cap = line1.len() + 9;
        let (bounded, truncated, total) = bound_patch_utf8_line_boundary(&full, cap, false);
        assert!(truncated);
        assert_eq!(total, full.len());
        assert_eq!(bounded, line1.trim_end_matches('\n'));

        // Under cap and not stream-truncated returns unchanged
        let (unbounded, truncated_full, _) =
            bound_patch_utf8_line_boundary(&full, full.len() + 10, false);
        assert!(!truncated_full);
        assert_eq!(unbounded, full);

        // Stream-truncated flag forces truncation on newline boundary
        let (stream_cut, was_truncated, _) =
            bound_patch_utf8_line_boundary(&full, full.len() + 10, true);
        assert!(was_truncated);
        assert_eq!(stream_cut, full.trim_end_matches('\n'));
    }

    #[test]
    fn merge_manifest_entries_handles_added_modified_deleted_renamed_and_binary() {
        let name_status = concat!(
            "A\0src/added.rs\0",
            "M\0src/mod.rs\0",
            "D\0src/removed.rs\0",
            "R100\0src/old name.rs\0src/new name.rs\0",
            "M\0assets/logo.png\0",
        );
        let numstat = concat!(
            "12\t0\tsrc/added.rs\0",
            "5\t3\tsrc/mod.rs\0",
            "0\t9\tsrc/removed.rs\0",
            "1\t1\t\0src/old name.rs\0src/new name.rs\0",
            "-\t-\tassets/logo.png\0",
        );
        let entries = merge_manifest_entries(name_status, numstat);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].status, PrDiffFileStatus::Added);
        assert_eq!(entries[0].additions, 12);
        assert_eq!(entries[1].status, PrDiffFileStatus::Modified);
        assert_eq!(entries[1].deletions, 3);
        assert_eq!(entries[2].status, PrDiffFileStatus::Deleted);
        assert_eq!(entries[3].status, PrDiffFileStatus::Renamed);
        assert_eq!(entries[3].old_path.as_deref(), Some("src/old name.rs"));
        assert_eq!(entries[3].path, "src/new name.rs");
        assert_eq!(entries[4].status, PrDiffFileStatus::Binary);
        assert!(entries[4].binary);
    }

    #[test]
    fn end_to_end_local_fetch_manifest_per_file_diff_and_cleanup() {
        let tmp = TempDir::new().expect("tempdir");
        let remote_dir = tmp.path().join("remote.git");
        let seed_dir = tmp.path().join("seed");
        let work_dir = tmp.path().join("work");
        fs::create_dir_all(&remote_dir).unwrap();
        fs::create_dir_all(&seed_dir).unwrap();

        crate::test_support::git_in(&remote_dir, &["init", "--bare", "-b", "main"]);
        init_git_repo(&seed_dir);
        fs::write(seed_dir.join("base.txt"), "line 1\nline 2\n").unwrap();
        fs::write(seed_dir.join("keep.txt"), "unchanged\n").unwrap();
        crate::test_support::git_in(&seed_dir, &["add", "."]);
        crate::test_support::git_in(&seed_dir, &["commit", "-m", "initial"]);
        crate::test_support::git_in(
            &seed_dir,
            &["remote", "add", "origin", remote_dir.to_str().unwrap()],
        );
        crate::test_support::git_in(&seed_dir, &["push", "origin", "main"]);

        // Clone work repo at main
        crate::test_support::git_in(
            tmp.path(),
            &[
                "clone",
                remote_dir.to_str().unwrap(),
                work_dir.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&work_dir);
        let initial_head = git_text(&work_dir, &["rev-parse", "HEAD"]).unwrap();
        let initial_branch = git_text(&work_dir, &["symbolic-ref", "--short", "HEAD"]).unwrap();

        // Create a PR commit in seed and push it ONLY to refs/pull/77/head (like a fork PR)
        crate::test_support::git_in(&seed_dir, &["checkout", "-b", "fork-feature"]);
        fs::write(
            seed_dir.join("base.txt"),
            "line 1\nline 2 modified\nline 3\n",
        )
        .unwrap();
        fs::write(seed_dir.join("added.txt"), "brand new file\n").unwrap();
        crate::test_support::git_in(&seed_dir, &["add", "."]);
        crate::test_support::git_in(&seed_dir, &["commit", "-m", "fork pr commit"]);
        crate::test_support::git_in(&seed_dir, &["push", "origin", "HEAD:refs/pull/77/head"]);

        // Fetch manifest in work_dir
        let manifest = fetch_pr_diff_manifest_with_remote(&work_dir, "origin", 77, Some("main"))
            .expect("manifest");
        assert!(!manifest.fallback_required);
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.total_additions, 3);
        assert_eq!(manifest.total_deletions, 1);

        // HEAD, branch, and working tree must be completely untouched
        assert_eq!(
            git_text(&work_dir, &["rev-parse", "HEAD"]).unwrap(),
            initial_head
        );
        assert_eq!(
            git_text(&work_dir, &["symbolic-ref", "--short", "HEAD"]).unwrap(),
            initial_branch
        );
        assert!(!work_dir.join("added.txt").exists());
        assert_eq!(
            git_text(&work_dir, &["status", "--porcelain"])
                .unwrap()
                .trim(),
            ""
        );

        // Stream individual file patch
        let file_diff = fetch_pr_diff_file_with_remote(
            &work_dir,
            "origin",
            77,
            "added.txt",
            None,
            Some("main"),
        )
        .expect("file diff");
        assert!(!file_diff.fallback_required);
        assert!(!file_diff.truncated);
        assert!(file_diff.patch.contains("+brand new file"));
        assert!(!file_diff.patch.contains("line 2 modified"));

        // Verify ephemeral refs exist, then clean them up
        let refs_before = git_text(
            &work_dir,
            &["for-each-ref", "--format=%(refname)", PR_DIFF_REF_PREFIX],
        )
        .unwrap();
        assert!(refs_before.contains("refs/waylode/pr-diff/77"));

        cleanup_pr_diff_refs_in_repo(&work_dir, 77);
        let refs_after = git_text(
            &work_dir,
            &["for-each-ref", "--format=%(refname)", PR_DIFF_REF_PREFIX],
        )
        .unwrap();
        assert!(refs_after.trim().is_empty());
    }

    #[test]
    fn shallow_clone_returns_structured_fallback_signal() {
        let tmp = TempDir::new().expect("tempdir");
        let remote_dir = tmp.path().join("remote.git");
        let seed_dir = tmp.path().join("seed");
        let shallow_dir = tmp.path().join("shallow");
        fs::create_dir_all(&remote_dir).unwrap();
        fs::create_dir_all(&seed_dir).unwrap();

        crate::test_support::git_in(&remote_dir, &["init", "--bare", "-b", "main"]);
        init_git_repo(&seed_dir);
        fs::write(seed_dir.join("a.txt"), "v1\n").unwrap();
        crate::test_support::git_in(&seed_dir, &["add", "."]);
        crate::test_support::git_in(&seed_dir, &["commit", "-m", "c1"]);
        fs::write(seed_dir.join("a.txt"), "v2\n").unwrap();
        crate::test_support::git_in(&seed_dir, &["add", "."]);
        crate::test_support::git_in(&seed_dir, &["commit", "-m", "c2"]);
        crate::test_support::git_in(
            &seed_dir,
            &["remote", "add", "origin", remote_dir.to_str().unwrap()],
        );
        crate::test_support::git_in(&seed_dir, &["push", "origin", "main"]);

        // Clone with --depth=1 using file:// so Git creates a genuine shallow repo
        let file_url = format!("file://{}", remote_dir.display());
        crate::test_support::git_in(
            tmp.path(),
            &[
                "clone",
                "--depth=1",
                &file_url,
                shallow_dir.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&shallow_dir);

        let manifest = fetch_pr_diff_manifest_with_remote(&shallow_dir, "origin", 5, Some("main"))
            .expect("shallow manifest fallback");
        assert!(manifest.fallback_required);
        assert_eq!(
            manifest.fallback_reason,
            Some(PrDiffFallbackReason::ShallowClone)
        );
        assert!(manifest.fallback_message.is_some());
    }
}
