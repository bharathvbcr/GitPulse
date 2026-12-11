//! Deadbranch engine - safe stale branch cleanup, squash/rebase merge detection,
//! pre-deletion backups, and restoration for GitPulse.
//!
//! Inspired by and integrating the core safety semantics of `deadbranch` (Armen Gabrielyan):
//! 1. Fast ancestry merge detection followed by deep `git merge-tree` analysis for PR squash/rebase merges.
//! 2. Multi-tier protection: default branches, worktree-checked-out branches, protected lists, and WIP/draft patterns.
//! 3. Pre-deletion backups saved with restorable branch tips (`git branch <name> <sha>`), one
//!    directory per repository (keyed by its git common directory), and every delete recorded to
//!    GitPulse's durable WAL ledger after it runs, with its outcome.
//! 4. Restoration from those backups only, verified against the backed-up commits.

use crate::ipc_error::{CommandError, IpcErrorKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_reader::{compute_default_base, default_base, GitReader};
use crate::engine::git_writer::{
    checked_out_branches, is_full_oid, repo_mutation_lock, validate_oid, validate_ref_name,
    BranchDeleteJournal,
};
use crate::engine::object_quarantine::{merge_tree_candidate, MergeCandidate, ObjectQuarantine};
use crate::engine::process::canonicalize_plain;
use crate::ledger::Outcome;

/// Largest backup file restore or listing will read. A branch costs about a
/// hundred bytes, so this holds tens of thousands; a larger file is not one
/// GitPulse wrote.
const MAX_BACKUP_BYTES: u64 = 4 * 1024 * 1024;

/// Backups one repository may take within one second before creation fails
/// loudly instead of probing names forever.
const MAX_BACKUPS_PER_SECOND: u32 = 1000;

/// Default list of branches that are never deleted.
pub const DEFAULT_PROTECTED_BRANCHES: &[&str] = &[
    "main",
    "master",
    "develop",
    "staging",
    "production",
    "trunk",
];

/// Default glob patterns for branches representing work-in-progress.
pub const DEFAULT_EXCLUDE_PATTERNS: &[&str] = &["wip/*", "draft/*", "*/draft", "*/wip"];

/// Local git config key naming the branches a repository keeps whatever their
/// state, one value per branch or pattern under `refs/heads/`. Both
/// `waylode.lockedBranch` and legacy `gitpulse.lockedBranch` are dual-read
/// indefinitely.
pub const LOCKED_BRANCH_CONFIG_KEY: &str = "waylode.lockedBranch";
pub const LEGACY_LOCKED_BRANCH_CONFIG_KEY: &str = "gitpulse.lockedBranch";

/// Branch families that are locked-in in every repository.
const ALWAYS_LOCKED_BRANCHES: &[&str] = &["archive"];

/// Full refs of the repository's locked-in branches: every local branch under
/// `waylode.lockedBranch` or legacy `gitpulse.lockedBranch` or under `archive/`,
/// and the same names under each of `remotes`.
///
/// `git for-each-ref` expands the values, so they match exactly as the landing
/// skills match them: a value with no wildcard matches that branch and every
/// branch under it, `*` stays inside one path segment, and `**` crosses `/`.
/// A leading `refs/heads/` or `heads/` on a value is dropped first.
///
/// A config or listing that cannot be read is an error, never an empty set, so
/// a caller about to delete refuses rather than delete a branch the owner kept.
pub(crate) fn locked_in_refs(
    repo: &Path,
    remotes: &[String],
) -> Result<HashSet<String>, CommandError> {
    let mut configured = Vec::new();
    for key in [LOCKED_BRANCH_CONFIG_KEY, LEGACY_LOCKED_BRANCH_CONFIG_KEY] {
        let config = git_captured(repo, &["config", "--get-all", key])?;
        configured.extend(locked_values(&config)?);
    }
    let values = ALWAYS_LOCKED_BRANCHES
        .iter()
        .map(|v| v.to_string())
        .chain(configured);
    let mut patterns = Vec::new();
    for value in values {
        for remote in remotes {
            patterns.push(format!("{REMOTE_REFS}{remote}/{value}"));
        }
        patterns.push(format!("refs/heads/{value}"));
    }
    let mut args = vec!["for-each-ref", "--format=%(refname)"];
    args.extend(patterns.iter().map(String::as_str));
    Ok(git_text(repo, &args)?
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// The values a `git config --get-all gitpulse.lockedBranch` run listed,
/// normalised. Exit 1 with no output is git's answer for an unset key; any
/// other failure, or a cut-short answer, is an error.
fn locked_values(run: &crate::engine::process::BoundedRun) -> Result<Vec<String>, CommandError> {
    if run.success && run.incomplete.is_none() {
        return Ok(String::from_utf8_lossy(&run.stdout)
            .lines()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .strip_prefix("refs/heads/")
                    .or_else(|| value.strip_prefix("heads/"))
                    .unwrap_or(value)
                    .to_string()
            })
            .collect());
    }
    if !run.success && run.status_code == 1 && run.stdout.is_empty() && run.signal.is_none() {
        return Ok(Vec::new());
    }
    Err(format!(
        "could not read {LOCKED_BRANCH_CONFIG_KEY} (git exit {}): {}",
        run.status_code,
        String::from_utf8_lossy(&run.stderr).trim()
    )
    .into())
}

/// Configuration for scanning and cleaning stale branches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchConfig {
    /// Age threshold in days (branches with last commit older than this count as stale). Default: 30.
    #[serde(default = "default_days_threshold")]
    pub days_threshold: u32,
    /// Branches that must never be deleted.
    #[serde(default = "default_protected_branches")]
    pub protected_branches: Vec<String>,
    /// Glob patterns for branches to exclude from cleanup (e.g. "wip/*").
    #[serde(default = "default_exclude_patterns")]
    pub exclude_patterns: Vec<String>,
    /// Whether to include remote tracking branches in the scan.
    #[serde(default)]
    pub include_remote: bool,
    /// Whether to only include branches that have been merged into the default branch.
    #[serde(default = "default_true")]
    pub merged_only: bool,
    /// Whether to perform second-pass `git merge-tree` check to detect squash/rebase merges.
    #[serde(default = "default_true")]
    pub check_squash: bool,
}

fn default_days_threshold() -> u32 {
    30
}

fn default_true() -> bool {
    true
}

fn default_protected_branches() -> Vec<String> {
    DEFAULT_PROTECTED_BRANCHES
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn default_exclude_patterns() -> Vec<String> {
    DEFAULT_EXCLUDE_PATTERNS
        .iter()
        .map(|s| s.to_string())
        .collect()
}

impl Default for DeadbranchConfig {
    fn default() -> Self {
        Self {
            days_threshold: default_days_threshold(),
            protected_branches: default_protected_branches(),
            exclude_patterns: default_exclude_patterns(),
            include_remote: false,
            merged_only: true,
            check_squash: true,
        }
    }
}

/// Metadata and classification for a branch evaluated by deadbranch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaleBranchInfo {
    /// Branch name as listed (e.g. "feature/login" or "origin/feature/login")
    pub name: String,
    /// The branch's full ref (`refs/heads/feature/login` or
    /// `refs/remotes/origin/feature/login`). A cleanup names its targets by this
    /// and nothing else: two branches can share a short name, and a short name
    /// alone cannot say whether it means the local branch or a remote's.
    pub full_ref: String,
    /// Short branch name without the remote's name (e.g. "feature/login")
    pub short_name: String,
    /// The remote a remote-tracking branch belongs to, read from the configured
    /// remote names (a remote's own name may hold a slash); `None` for a local
    /// branch.
    pub remote_name: Option<String>,
    /// Whole days since the branch tip commit
    pub age_days: i64,
    /// Age severity category: "fresh" (0-30), "moderate" (31-90), "stale" (91+)
    pub severity: String,
    /// Whether the branch is merged into the default branch (via ancestry or tree comparison)
    pub is_merged: bool,
    /// True when merge was detected via `git merge-tree` (squash-merge or rebase-merge).
    /// Such branches need `git branch -D` since git's standard ancestry-based `-d` rejects them.
    pub merged_by_tree: bool,
    /// The upstream this branch tracked no longer exists. Only a fact about the
    /// remote: it says nothing about whether the work reached the default
    /// branch, so it never makes a branch merged (see [`classify_merge`]).
    pub upstream_gone: bool,
    /// Whether this is a remote tracking branch
    pub is_remote: bool,
    /// True if the branch matches a protected name
    pub is_protected: bool,
    /// True if the branch matches a WIP/draft pattern
    pub is_wip: bool,
    /// True if the branch is currently checked out in the main worktree or any linked worktree
    pub is_current_or_worktree: bool,
    /// SHA of the branch tip commit
    pub last_commit_sha: String,
    /// Unix timestamp (seconds) of the tip commit
    pub last_commit_timestamp: i64,
    /// Author name of the tip commit
    pub last_author: String,
    /// Subject summary of the tip commit
    pub last_summary: String,
}

/// Report summarizing a stale branch scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchScanResult {
    /// Default branch name (e.g. "main") against which staleness and merges were evaluated
    pub default_branch: String,
    /// Candidate branches matching the requested filter (sliced to the first page for paginated scans)
    pub branches: Vec<StaleBranchInfo>,
    /// Total branches evaluated in the requested scan scope (excluding remote HEAD pointers and skipped remotes)
    pub total_scanned: usize,
    /// Total branches older than `days_threshold`
    pub stale_count: usize,
    /// Total branches that have been merged (ancestry + tree)
    pub merged_count: usize,
    /// Branches detected specifically as squash-merged or rebase-merged via tree comparison
    pub squash_merged_count: usize,
    /// Remote tracking branches skipped because `include_remote` was false
    #[serde(default)]
    pub remote_skipped_count: usize,
    /// Unmerged candidate branches whose squash-merge tree comparison did not run or failed
    #[serde(default)]
    pub unchecked_squash_count: usize,
    /// Opaque identifier for fetching subsequent pages or server-side search results
    #[serde(default)]
    pub scan_id: String,
    /// Total branches matching the scan filter across all pages
    #[serde(default)]
    pub total_matching: usize,
    /// 0-based start offset of `branches` within the matching list
    #[serde(default)]
    pub offset: usize,
    /// Maximum page size applied to this slice
    #[serde(default)]
    pub limit: usize,
    /// Whether additional matching branches exist past `offset + branches.len()`
    #[serde(default)]
    pub has_more: bool,
    /// Non-fatal diagnostics or warnings encountered during tree comparison
    pub warnings: Vec<String>,
    /// Read-only inventory of non-standard ref namespaces (`refs/backup/*`, `refs/gitpulse/*`, etc.),
    /// populated best-effort during scans without deleting any refs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_standard_refs: Option<crate::ops::NonStandardRefInventory>,
}

/// One paginated slice of branches from a cached scan session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchScanPageResult {
    /// Scan session identifier this page was read from
    pub scan_id: String,
    /// Branch rows for the requested slice (at most `limit`)
    pub branches: Vec<StaleBranchInfo>,
    /// Total matching branches after applying `query`
    pub total_matching: usize,
    /// 0-based start offset applied to the filtered list
    pub offset: usize,
    /// Clamped page size limit applied to this call
    pub limit: usize,
    /// Whether additional matching branches exist past `offset + branches.len()`
    pub has_more: bool,
}

/// Result of executing branch cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchCleanResult {
    /// Branch names that were successfully deleted
    pub deleted: Vec<String>,
    /// Branches that failed to delete, with the error reason
    pub failed: Vec<(String, String)>,
    /// Path to the restorable backup file created before deletion, if enabled
    pub backup_path: Option<String>,
    /// Summary message
    pub message: String,
}

/// Information about a saved branch backup file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchBackupInfo {
    pub filename: String,
    pub path: String,
    pub timestamp: u64,
    pub branch_count: usize,
    pub repo_name: String,
}

/// Result of restoring branches from a backup file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadbranchRestoreResult {
    pub restored: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub message: String,
}

/// Tests whether `text` matches `pattern` with simple `*` wildcard support.
pub fn matches_glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }

    let mut remaining = text;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if !remaining.starts_with(part) {
                return false;
            }
            remaining = &remaining[part.len()..];
        } else if i == parts.len() - 1 {
            if !remaining.ends_with(part) {
                return false;
            }
            remaining = "";
        } else if let Some(pos) = remaining.find(part) {
            remaining = &remaining[pos + part.len()..];
        } else {
            return false;
        }
    }
    true
}

/// Classifies age in days into severity tier.
pub fn age_severity(days: i64) -> &'static str {
    match days {
        ..=30 => "fresh",
        31..=90 => "moderate",
        _ => "stale",
    }
}

/// Directory every repository's backup directory lives under.
fn backups_root() -> Result<PathBuf, CommandError> {
    if let Some(explicit) =
        crate::env_compat::var_os_compat("WAYLODE_BACKUPS_DIR", "GITPULSE_BACKUPS_DIR")
    {
        return Ok(PathBuf::from(explicit));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| "User home directory unavailable for backup storage".to_string())?;
    Ok(PathBuf::from(home).join(".gitpulse").join("backups"))
}

/// Where one repository's backups live.
///
/// The directory is named for the repository and keyed by a hash of its git
/// common directory: two repositories called `app` never share one, and every
/// worktree of one repository — which share its branches — does.
struct BackupLocation {
    dir: PathBuf,
    /// Before the key, backups went to `<root>/<checkout name>/`, shared by
    /// every repository of that name. Files there are read only when their
    /// header names a checkout of this repository.
    legacy_dir: PathBuf,
    common_dir: PathBuf,
    repo_name: String,
}

impl BackupLocation {
    fn of(repo: &Path) -> Result<Self, CommandError> {
        let (_, common_dir) = crate::repository_trust::git_directories(repo).map_err(|e| {
            e.wrap(|e| format!("Cannot identify the repository for its backups: {e}"))
        })?;
        // `<repo>/.git` names the repository by its parent; a bare
        // repository's common directory is the repository itself.
        let named = if common_dir.file_name().is_some_and(|n| n == ".git") {
            common_dir.parent().unwrap_or(&common_dir)
        } else {
            &common_dir
        };
        let repo_name = file_name(named);
        let key = crate::ledger::ids::fnv1a64(common_dir.to_string_lossy().as_bytes());
        let root = backups_root()?;
        Ok(Self {
            dir: root.join(format!("{repo_name}-{key:016x}")),
            legacy_dir: root.join(file_name(repo)),
            common_dir,
            repo_name,
        })
    }

    /// Whether a file from [`Self::legacy_dir`] was written for this
    /// repository: its `# Repo path:` header must still resolve to the same
    /// git common directory.
    fn owns_legacy(&self, content: &str) -> bool {
        content
            .lines()
            .take_while(|line| line.starts_with('#') || line.trim().is_empty())
            .find_map(|line| line.strip_prefix("# Repo path:"))
            .and_then(|path| crate::repository_trust::git_directories(Path::new(path.trim())).ok())
            .is_some_and(|(_, common)| common == self.common_dir)
    }

    /// Reads `backup_path` if, and only if, it is one of this repository's
    /// backups: a `backup-*.txt` regular file directly inside its directory
    /// (or a legacy file this repository owns), no larger than
    /// [`MAX_BACKUP_BYTES`].
    fn read_contained(&self, backup_path: &str) -> Result<String, CommandError> {
        let refuse = |why: &str| {
            format!(
                "Refusing to restore from '{backup_path}': {why}. Backups for this repository \
                 live in {}",
                self.dir.display()
            )
        };
        let file = canonicalize_plain(Path::new(backup_path))
            .map_err(|e| format!("Could not read backup file at '{backup_path}': {e}"))?;
        if !file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_backup_file_name)
        {
            return Err(refuse("it is not a backup file").into());
        }
        let parent = file.parent();
        let is_parent = |dir: &Path| canonicalize_plain(dir).ok().as_deref() == parent;
        let legacy = if is_parent(&self.dir) {
            false
        } else if is_parent(&self.legacy_dir) {
            true
        } else {
            return Err(refuse("it is not one of this repository's backups").into());
        };
        let content =
            crate::repository_trust::bounded_text(&file, MAX_BACKUP_BYTES).map_err(|e| {
                e.wrap(|e| format!("Could not read backup file at '{backup_path}': {e}"))
            })?;
        if legacy && !self.owns_legacy(&content) {
            return Err(refuse("it was written for a different repository").into());
        }
        Ok(content)
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("repository")
        .to_string()
}

fn is_backup_file_name(name: &str) -> bool {
    name.starts_with("backup-") && name.ends_with(".txt")
}

/// Creates `backup-<now>.txt` in `dir`, or `backup-<now>-<n>.txt` when that
/// second already has one. `create_new` makes the claim atomic, so two
/// cleans never write the same file.
fn create_unique_backup(
    dir: &Path,
    now_sec: u64,
) -> Result<(PathBuf, std::fs::File), CommandError> {
    for n in 0..MAX_BACKUPS_PER_SECOND {
        let filename = if n == 0 {
            format!("backup-{now_sec}.txt")
        } else {
            format!("backup-{now_sec}-{n}.txt")
        };
        let path = dir.join(filename);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to create backup file: {e}").into()),
        }
    }
    Err(format!(
        "Failed to create backup file: {MAX_BACKUPS_PER_SECOND} backups already exist for \
         second {now_sec} in {}",
        dir.display()
    )
    .into())
}

/// What comparing a branch's content with the default branch's established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeMerge {
    /// The merge of the two is the default branch's own tree: every change on
    /// the branch is already in the default branch (a squash or rebase merge).
    Merged,
    /// The branch has content the default branch lacks, or conflicts with it:
    /// a conflicting merge is an answer ("not merged"), not a failure.
    NotMerged,
    /// The comparison did not run to an answer (a git failure, unrelated
    /// histories, a deadline, a partial clone, a git before 2.38). Never read
    /// as either of the others.
    Unknown(String),
}

impl TreeMerge {
    /// The verdict of one merge against the default branch's tree.
    fn of(candidate: MergeCandidate, default_tree: &str) -> Self {
        match candidate {
            MergeCandidate::Clean { tree } if !tree.is_empty() && tree == default_tree => {
                Self::Merged
            }
            MergeCandidate::Clean { .. } | MergeCandidate::Conflict { .. } => Self::NotMerged,
            MergeCandidate::Unknown { reason } => Self::Unknown(reason),
        }
    }
}

/// What one tree comparison may take, so a stuck git cannot hold a scan.
const TREE_MERGE_BUDGET: Duration = Duration::from_secs(60);

/// Whether the branch's commits are all in the default branch by ancestry: the
/// default branch has moved past it (`behind > 0`) and it holds nothing the
/// default lacks (`ahead == 0`).
///
/// A branch at the default's own tip (`ahead == 0`, `behind == 0`) is not
/// merged: it is as likely a fresh branch with no work yet as a finished one,
/// and a cleanup must not count or pre-select it. An unmeasured branch
/// (`compared_to` is `None`) reports zero counts and is never merged.
pub(crate) fn is_ancestry_merged(branch: &crate::engine::BranchInfo) -> bool {
    branch.compared_to.is_some()
        && branch.commits_ahead_of_base == 0
        && branch.commits_behind_base > 0
}

/// Whether a branch that is not ancestry-merged is worth a tree comparison.
/// Not for a measured branch with nothing ahead: it has no work to find in the
/// default branch, and its tree equals the default's, which a tree comparison
/// would read as "merged".
pub(crate) fn needs_tree_check(branch: &crate::engine::BranchInfo) -> bool {
    !(branch.compared_to.is_some() && branch.commits_ahead_of_base == 0)
}

/// The merge verdict of one branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MergeClass {
    pub merged: bool,
    /// Merged only because its tree is already in the default branch (a squash
    /// or rebase merge), so a plain `git branch -d` would refuse it.
    pub by_tree: bool,
}

/// The one rule for "merged into the default branch", shared by the dead-branch
/// scan and the ops cleanup plan so the two can never disagree.
///
/// A branch is merged by ancestry, or when a tree comparison proved its changes
/// are already in the default branch. A comparison that did not run to an
/// answer (`Unknown`, or none made) is not merged. An upstream that is gone
/// is deliberately not an input: it is not evidence of a merge.
pub(crate) fn classify_merge(ancestry_merged: bool, tree: Option<&TreeMerge>) -> MergeClass {
    if ancestry_merged {
        MergeClass {
            merged: true,
            by_tree: false,
        }
    } else if matches!(tree, Some(TreeMerge::Merged)) {
        MergeClass {
            merged: true,
            by_tree: true,
        }
    } else {
        MergeClass {
            merged: false,
            by_tree: false,
        }
    }
}

/// Tree comparisons one call may run. Each is a quarantined `git merge-tree`
/// process, so an unbounded batch is a process per branch: a repository with
/// hundreds of unmerged branches would spend its whole cleanup scan, and the
/// storage panel's refresh, on them. Branches past the cap are left unmerged
/// and counted (see [`TreeChecks::unchecked`]).
pub(crate) const MAX_TREE_CHECKS: usize = 64;

/// One deadline for every comparison in a call, whatever their number. Fifteen
/// seconds: a merge-tree over a normal branch takes milliseconds, so this is
/// reached only by a stuck git or a huge history, and it is the longest an
/// interactive panel should wait on a background question. It is below the
/// per-comparison [`TREE_MERGE_BUDGET`], which still bounds the name-resolving
/// path used on its own.
const TREE_CHECKS_DEADLINE: Duration = Duration::from_secs(15);

/// What a batch of tree comparisons established.
pub(crate) struct TreeChecks {
    /// One verdict per input branch, in input order. A branch that was not
    /// compared holds [`TreeMerge::Unknown`] with the reason: never merged.
    pub verdicts: Vec<TreeMerge>,
    /// How many branches were not compared or whose comparison failed.
    pub unchecked: usize,
    /// The first reason (in input order) one of them was not checked.
    pub reason: Option<String>,
}

impl TreeChecks {
    fn all_unknown(count: usize, reason: &str) -> Self {
        Self {
            verdicts: vec![TreeMerge::Unknown(reason.to_string()); count],
            unchecked: count,
            reason: (count > 0).then(|| reason.to_string()),
        }
    }
}

/// Compares each `(name, tip)` branch's content with the default branch's tree
/// (`base_oid^{tree}`), in parallel, under one shared budget; one verdict per
/// input in order. The one place both the cleanup plan and the dead-branch scan
/// spend tree comparisons.
///
/// * At most [`MAX_TREE_CHECKS`] branches are compared, chosen by branch name
///   in ascending byte order so the same repository always gets the same
///   answer; the rest are `Unknown("... budget ...")`.
/// * Every comparison shares one [`TREE_CHECKS_DEADLINE`]; one that starts
///   after it, or is cut off by it, is `Unknown`.
/// * A partial clone is refused once for the whole batch (a merge there would
///   make git fetch blobs), and an unreadable default tree makes every branch
///   `Unknown`: the phase is never silently skipped.
pub(crate) fn tree_merge_checks(
    repo: &Path,
    base_oid: &str,
    branches: &[(&str, &str)],
) -> TreeChecks {
    if branches.is_empty() {
        return TreeChecks::all_unknown(0, "");
    }
    let Some(default_tree) = git_text(repo, &["rev-parse", &format!("{base_oid}^{{tree}}")])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return TreeChecks::all_unknown(
            branches.len(),
            "the default branch's tree could not be read",
        );
    };
    if let Err(reason) = crate::engine::object_quarantine::refuse_partial_clone(repo) {
        return TreeChecks::all_unknown(branches.len(), reason.message());
    }

    let mut by_name: Vec<usize> = (0..branches.len()).collect();
    by_name.sort_by(|&a, &b| branches[a].0.cmp(branches[b].0).then(a.cmp(&b)));
    let mut selected = vec![false; branches.len()];
    for &at in by_name.iter().take(MAX_TREE_CHECKS) {
        selected[at] = true;
    }

    let deadline = Instant::now() + TREE_CHECKS_DEADLINE;
    let over_budget = format!("the limit of {MAX_TREE_CHECKS} tree checks per scan was reached");
    let deadline_msg = format!(
        "the {}s tree-check deadline was reached",
        TREE_CHECKS_DEADLINE.as_secs()
    );
    let any_selected = selected.iter().any(|&s| s);
    let mut stream = if any_selected {
        Some(ObjectQuarantine::open_stream(repo, deadline))
    } else {
        None
    };
    let verdicts: Vec<TreeMerge> = branches
        .iter()
        .enumerate()
        .map(|(at, (name, tip))| {
            if !selected[at] {
                return TreeMerge::Unknown(over_budget.clone());
            }
            if Instant::now() >= deadline {
                return TreeMerge::Unknown(deadline_msg.clone());
            }
            let candidate = match stream.as_mut() {
                Some(Ok(stream)) => {
                    if is_full_oid(tip) {
                        stream.merge_candidate(base_oid, tip)
                    } else {
                        stream.merge_candidate_or_resolve(base_oid, name)
                    }
                }
                Some(Err(err)) => MergeCandidate::Unknown {
                    reason: err.to_string(),
                },
                None => MergeCandidate::Unknown {
                    reason: over_budget.clone(),
                },
            };
            TreeMerge::of(candidate, &default_tree)
        })
        .collect();
    let mut unchecked = 0usize;
    let mut reason = None::<String>;
    for verdict in &verdicts {
        if let TreeMerge::Unknown(why) = verdict {
            unchecked += 1;
            reason.get_or_insert_with(|| why.clone());
        }
    }
    TreeChecks {
        verdicts,
        unchecked,
        reason,
    }
}

/// Check if a branch was squash-merged or rebase-merged into the default branch
/// via `git merge-tree --write-tree` (in a quarantined object directory, so the
/// repository gains no object).
///
/// If merging produces the identical tree OID as `default_branch^{tree}`, all changes
/// from `branch` have already been incorporated into `default_branch`. A merge
/// that conflicts is [`TreeMerge::NotMerged`]; one that could not be computed is
/// [`TreeMerge::Unknown`] with its reason.
pub fn is_branch_merged_by_tree(
    repo: &Path,
    default_tree: &str,
    default_branch: &str,
    branch_ref: &str,
) -> TreeMerge {
    TreeMerge::of(
        merge_tree_candidate(
            repo,
            default_branch,
            branch_ref,
            Instant::now() + TREE_MERGE_BUDGET,
        ),
        default_tree,
    )
}

/// Default page size for paginated deadbranch scans.
pub(crate) const DEFAULT_SCAN_PAGE_SIZE: usize = 100;

/// Upper bound on rows returned per paginated IPC call.
pub(crate) const MAX_SCAN_PAGE_SIZE: usize = 500;

/// Idle lifetime of a cached deadbranch scan session before eviction.
const SCAN_SESSION_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum number of concurrent cached deadbranch scan sessions kept in memory.
const MAX_CACHED_SCAN_SESSIONS: usize = 16;

const EXPIRED_SESSION_MESSAGE: &str =
    "This branch scan session has expired. Run a fresh scan to continue browsing.";

static SCAN_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

struct CachedScanSession {
    repo_key: String,
    branches: Vec<StaleBranchInfo>,
    last_accessed: Instant,
}

struct ScanSessionStore {
    sessions: HashMap<String, CachedScanSession>,
    ttl: Duration,
    max_entries: usize,
}

impl ScanSessionStore {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            sessions: HashMap::new(),
            ttl,
            max_entries: max_entries.max(1),
        }
    }

    fn evict_expired(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.sessions
            .retain(|_, session| now.saturating_duration_since(session.last_accessed) < ttl);
    }

    fn insert(&mut self, repo_key: String, branches: Vec<StaleBranchInfo>, now: Instant) -> String {
        self.evict_expired(now);
        while self.sessions.len() >= self.max_entries {
            if let Some(oldest_key) = self
                .sessions
                .iter()
                .min_by_key(|(_, session)| session.last_accessed)
                .map(|(key, _)| key.clone())
            {
                self.sessions.remove(&oldest_key);
            } else {
                break;
            }
        }
        let seq = SCAN_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let scan_id = format!("dbscan-{seq}-{nanos:x}");
        self.sessions.insert(
            scan_id.clone(),
            CachedScanSession {
                repo_key,
                branches,
                last_accessed: now,
            },
        );
        scan_id
    }

    fn get_page(
        &mut self,
        scan_id: &str,
        offset: usize,
        limit: usize,
        query: Option<&str>,
        now: Instant,
    ) -> Result<DeadbranchScanPageResult, CommandError> {
        self.evict_expired(now);
        let Some(session) = self.sessions.get_mut(scan_id) else {
            return Err(CommandError::typed(
                IpcErrorKind::ScanSessionExpired,
                EXPIRED_SESSION_MESSAGE,
            ));
        };
        session.last_accessed = now;

        let clamped_limit = limit.clamp(1, MAX_SCAN_PAGE_SIZE);
        let needle = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| q.to_ascii_lowercase());

        let matching: Vec<&StaleBranchInfo> = match needle.as_deref() {
            Some(q) => session
                .branches
                .iter()
                .filter(|b| {
                    b.name.to_ascii_lowercase().contains(q)
                        || b.short_name.to_ascii_lowercase().contains(q)
                        || b.last_author.to_ascii_lowercase().contains(q)
                })
                .collect(),
            None => session.branches.iter().collect(),
        };

        let total_matching = matching.len();
        let start = offset.min(total_matching);
        let end = start.saturating_add(clamped_limit).min(total_matching);
        let branches: Vec<StaleBranchInfo> =
            matching[start..end].iter().copied().cloned().collect();
        let has_more = end < total_matching;

        Ok(DeadbranchScanPageResult {
            scan_id: scan_id.to_string(),
            branches,
            total_matching,
            offset: start,
            limit: clamped_limit,
            has_more,
        })
    }

    fn invalidate_repo(&mut self, repo_key: &str) {
        self.sessions
            .retain(|_, session| session.repo_key != repo_key);
    }
}

fn scan_session_store() -> &'static Mutex<ScanSessionStore> {
    static STORE: OnceLock<Mutex<ScanSessionStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(ScanSessionStore::new(
            SCAN_SESSION_TTL,
            MAX_CACHED_SCAN_SESSIONS,
        ))
    })
}

fn repo_session_key(repo_path: &str) -> String {
    canonicalize_plain(Path::new(repo_path))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo_path.to_string())
}

/// Invalidates all cached deadbranch scan sessions for `repo_path`.
pub fn invalidate_scan_sessions_for_repo(repo_path: &str) {
    let key = repo_session_key(repo_path);
    let mut store = scan_session_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    store.invalidate_repo(&key);
}

/// Scans the repository, caches the matching branches in a bounded session store,
/// and returns summary counts along with the first paginated slice.
pub fn scan_stale_branches_paginated(
    repo_path: &str,
    config: &DeadbranchConfig,
    page_size: Option<usize>,
) -> Result<DeadbranchScanResult, CommandError> {
    let mut result = scan_stale_branches(repo_path, config)?;
    let limit = page_size
        .unwrap_or(DEFAULT_SCAN_PAGE_SIZE)
        .clamp(1, MAX_SCAN_PAGE_SIZE);
    let total_matching = result.branches.len();
    let first_page: Vec<StaleBranchInfo> = result.branches.iter().take(limit).cloned().collect();
    let has_more = first_page.len() < total_matching;

    let all_matching = std::mem::replace(&mut result.branches, first_page);
    let repo_key = repo_session_key(repo_path);
    let scan_id = {
        let mut store = scan_session_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.insert(repo_key, all_matching, Instant::now())
    };

    result.scan_id = scan_id;
    result.total_matching = total_matching;
    result.offset = 0;
    result.limit = limit;
    result.has_more = has_more;
    Ok(result)
}

/// Fetches a page (and optional server-side search filter) from a cached scan session.
pub fn get_scan_page(
    scan_id: &str,
    offset: usize,
    limit: usize,
    query: Option<&str>,
) -> Result<DeadbranchScanPageResult, CommandError> {
    let mut store = scan_session_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    store.get_page(scan_id, offset, limit, query, Instant::now())
}

/// Scans the repository for branches, evaluates staleness and merge status (including squash merges),
/// and applies safety protections.
pub fn scan_stale_branches(
    repo_path: &str,
    config: &DeadbranchConfig,
) -> Result<DeadbranchScanResult, CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut warnings = Vec::new();
    let checked_out = checked_out_branches(&repo).unwrap_or_else(|e| {
        warnings.push(format!(
            "Could not list worktrees ({e}); branches checked out in another worktree are not marked", e = e.message()
        ));
        HashSet::new()
    });
    let remotes = if config.include_remote {
        crate::engine::git_reader::configured_remote_names_fresh(&repo).unwrap_or_else(|e| {
            warnings.push(format!(
                "Could not list remotes ({e}); locked-in remote branches are not marked",
                e = e.message()
            ));
            Vec::new()
        })
    } else {
        Vec::new()
    };
    // A display scan only labels rows; a clean re-reads this and refuses.
    let locked = locked_in_refs(&repo, &remotes).unwrap_or_else(|e| {
        warnings.push(format!(
            "Could not read the locked-in branches ({e}); branches under {LOCKED_BRANCH_CONFIG_KEY} or archive/ are not marked protected",
            e = e.message()
        ));
        HashSet::new()
    });
    scan_branches(
        repo_path,
        &repo,
        config,
        BranchHolds {
            checked_out: &checked_out,
            locked: &locked,
        },
        None,
        false,
        warnings,
    )
    .map(|scan| scan.result)
}

/// The branches a scan marks as held: those checked out in a worktree (one
/// `git worktree list` the caller ran) and the locked-in full refs
/// [`locked_in_refs`] named.
struct BranchHolds<'a> {
    checked_out: &'a HashSet<String>,
    locked: &'a HashSet<String>,
}

/// A scan plus the default branch it was measured against, `None` when no
/// candidate resolved (the result's display name then falls back to "main").
struct Scan {
    result: DeadbranchScanResult,
    default_branch: Option<String>,
}

/// The scan itself. `holds` names the checked-out and locked-in branches;
/// `only`, when given, limits the result — and the per-branch merge-tree
/// work — to branches whose full ref is named there.
///
/// `fresh_base` is for a scan whose default branch protects a delete: the base
/// is then read from git (`compute_default_base`), not from the ref cache,
/// whose stamp cannot see an included config file. It is one read per scan.
fn scan_branches(
    repo_path: &str,
    repo: &Path,
    config: &DeadbranchConfig,
    holds: BranchHolds<'_>,
    only: Option<&HashSet<&str>>,
    fresh_base: bool,
    mut warnings: Vec<String>,
) -> Result<Scan, CommandError> {
    let BranchHolds {
        checked_out,
        locked,
    } = holds;
    let all_branches = GitReader::list_branches(repo_path)?;

    // A display scan takes the resolution `list_branches` just used, so it
    // cannot disagree with the branches' `is_default`; it costs no process
    // unless a ref was written within the ref cache's racy window.
    let resolved = if fresh_base {
        compute_default_base(repo)
    } else {
        default_base(repo)
    };
    let base = resolved.checked()?.base;
    let default_branch = base.as_ref().map(|(short, _)| short.clone());
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    // First pass: collect metadata and evaluate fast ancestry merge status
    let mut candidates: Vec<StaleBranchInfo> = Vec::new();
    // Per candidate: whether a tree comparison could find anything.
    let mut needs_tree: Vec<bool> = Vec::new();
    let mut remote_skipped_count: usize = 0;

    for branch in all_branches {
        let (full_ref, short_name) = match (branch.is_remote, branch.remote_name.as_deref()) {
            (true, Some(remote)) => (
                format!("refs/remotes/{}", branch.name),
                branch
                    .name
                    .strip_prefix(remote)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .unwrap_or(&branch.name)
                    .to_string(),
            ),
            (true, None) => (format!("refs/remotes/{}", branch.name), branch.name.clone()),
            (false, _) => (format!("refs/heads/{}", branch.name), branch.name.clone()),
        };

        // Don't treat remote HEAD pointers as candidate branches or skipped remotes
        if short_name == "HEAD" || branch.name.ends_with("/HEAD") {
            continue;
        }

        if branch.is_remote && !config.include_remote {
            remote_skipped_count += 1;
            continue;
        }

        if only.is_some_and(|only| !only.contains(full_ref.as_str())) {
            continue;
        }

        let is_prot = branch.is_default
            || locked.contains(&full_ref)
            || config.protected_branches.iter().any(|p| {
                p.eq_ignore_ascii_case(&short_name) || p.eq_ignore_ascii_case(&branch.name)
            });

        let is_wip = config
            .exclude_patterns
            .iter()
            .any(|pat| matches_glob(pat, &short_name) || matches_glob(pat, &branch.name));

        let is_curr_or_wt =
            branch.is_current || (!branch.is_remote && checked_out.contains(&short_name));

        let age_days = if branch.last_commit_timestamp > 0 {
            std::cmp::max(0, (now_sec - branch.last_commit_timestamp) / 86400)
        } else {
            0
        };

        let severity = age_severity(age_days).to_string();

        // Ancestry merge detection (the shared rule, see `is_ancestry_merged`);
        // an upstream that is gone is recorded, never counted as a merge.
        let ancestry_merged = is_ancestry_merged(&branch);
        needs_tree.push(needs_tree_check(&branch));

        candidates.push(StaleBranchInfo {
            name: branch.name,
            full_ref,
            short_name,
            remote_name: branch.remote_name,
            age_days,
            severity,
            is_merged: classify_merge(ancestry_merged, None).merged,
            merged_by_tree: false,
            upstream_gone: branch.is_gone,
            is_remote: branch.is_remote,
            is_protected: is_prot,
            is_wip,
            is_current_or_worktree: is_curr_or_wt,
            last_commit_sha: branch.tip_commit_id,
            last_commit_timestamp: branch.last_commit_timestamp,
            last_author: branch.last_author,
            last_summary: branch.last_summary,
        });
    }

    // Second pass: deep tree-based squash/rebase merge detection for unmerged non-protected branches
    let mut unchecked_squash_count: usize = 0;
    if let (Some((_, base_oid)), true) = (&base, config.check_squash) {
        let pending: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(at, branch)| {
                needs_tree[*at]
                    && !branch.is_merged
                    && !branch.is_protected
                    && !branch.is_current_or_worktree
            })
            .map(|(at, _)| at)
            .collect();
        let tips: Vec<(&str, &str)> = pending
            .iter()
            .map(|&at| {
                (
                    candidates[at].name.as_str(),
                    candidates[at].last_commit_sha.as_str(),
                )
            })
            .collect();
        let checks = tree_merge_checks(repo, base_oid, &tips);
        for (at, verdict) in pending.into_iter().zip(&checks.verdicts) {
            let class = classify_merge(false, Some(verdict));
            candidates[at].is_merged = class.merged;
            candidates[at].merged_by_tree = class.by_tree;
        }
        unchecked_squash_count = checks.unchecked;
        if checks.unchecked > 0 {
            warnings.push(format!(
                "Squash-merge tree comparison did not run for {} branch(es); left as unmerged: {}",
                checks.unchecked,
                checks.reason.as_deref().unwrap_or("no reason given")
            ));
        }
    } else if config.check_squash {
        unchecked_squash_count = candidates
            .iter()
            .enumerate()
            .filter(|(at, branch)| {
                needs_tree[*at]
                    && !branch.is_merged
                    && !branch.is_protected
                    && !branch.is_current_or_worktree
            })
            .count();
        warnings.push(format!(
            "Could not resolve tree for default branch '{}'; squash-merge detection skipped",
            default_branch.as_deref().unwrap_or("(none)")
        ));
    }

    // Compute summary metrics over the exact evaluated candidate scope
    let total_scanned = candidates.len();
    let stale_count = candidates
        .iter()
        .filter(|b| b.age_days >= config.days_threshold as i64)
        .count();
    let merged_count = candidates.iter().filter(|b| b.is_merged).count();
    let squash_merged_count = candidates.iter().filter(|b| b.merged_by_tree).count();

    // Filter candidate list based on user configuration
    let filtered: Vec<StaleBranchInfo> = candidates
        .into_iter()
        .filter(|b| {
            if config.merged_only && !b.is_merged {
                return false;
            }
            if b.age_days < config.days_threshold as i64 && !b.is_merged {
                return false;
            }
            true
        })
        .collect();
    let total_matching = filtered.len();

    let non_standard_refs = if only.is_none() {
        crate::ops::non_standard_ref_inventory(repo_path).ok()
    } else {
        None
    };

    Ok(Scan {
        result: DeadbranchScanResult {
            default_branch: default_branch.clone().unwrap_or_else(|| "main".to_string()),
            branches: filtered,
            total_scanned,
            stale_count,
            merged_count,
            squash_merged_count,
            remote_skipped_count,
            unchecked_squash_count,
            scan_id: String::new(),
            total_matching,
            offset: 0,
            limit: total_matching,
            has_more: false,
            warnings,
            non_standard_refs,
        },
        default_branch,
    })
}

/// Creates a restorable backup file with branch tips (`git branch <name> <sha>`)
/// in this repository's own backup directory, under a name no other backup
/// has. Nothing is journaled here: the ledger records each delete after it
/// runs (see [`clean_branches_with_gate`]).
pub fn create_backup(
    repo_path: &str,
    branches: &[StaleBranchInfo],
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let location = BackupLocation::of(&repo)?;
    std::fs::create_dir_all(&location.dir)
        .map_err(|e| format!("Failed to create backup directory: {e}"))?;

    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut content = format!(
        "# GitPulse Deadbranch backup\n\
         # Created: {}\n\
         # Repository: {}\n\
         # Repo path: {}\n\
         # Git common dir: {}\n\
         #\n\
         # To restore a branch, run the git command shown below:\n\
         #\n\n",
        now_sec,
        location.repo_name,
        repo_path,
        location.common_dir.display()
    );

    for branch in branches {
        content.push_str(&format!("# {}\n", branch.name));
        // The file tells a person to run these lines, so a name git allows but
        // a shell reads as syntax (`fix/a;b`, `x$(y)`) is quoted, and
        // [`restore_backup_with_gate`] reads the quoting back.
        content.push_str(&format!(
            "git branch {} {}\n\n",
            crate::harness::policy::shell_quote(&branch.short_name),
            branch.last_commit_sha
        ));
    }

    let (backup_path, mut file) = create_unique_backup(&location.dir, now_sec)?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&backup_path);
        return Err(format!("Failed to write backup file: {e}").into());
    }

    Ok(backup_path.to_string_lossy().to_string())
}

/// The exact `git` argv a cleanup will run for one selected branch.
///
/// Local deletes are `git branch -d/-D <short>`. A squash or rebase merge
/// uses `-D`, matching the execute path, because `-d` refuses a branch git
/// does not consider merged. Remote deletes are `git push <remote> --delete`.
pub fn clean_mutation_argv(
    branch: &StaleBranchInfo,
    force: bool,
) -> Result<Vec<String>, CommandError> {
    if branch.is_remote {
        let Some(remote) = branch.remote_name.as_deref().filter(|r| !r.is_empty()) else {
            return Err(format!(
                "Cannot delete '{}': its remote is not a configured remote",
                branch.full_ref
            )
            .into());
        };
        validate_ref_name(remote)?;
        validate_ref_name(&branch.short_name)?;
        return Ok(vec![
            "git".to_string(),
            "push".to_string(),
            remote.to_string(),
            "--delete".to_string(),
            branch.short_name.clone(),
        ]);
    }
    validate_ref_name(&branch.short_name)?;
    let flag = if force || branch.merged_by_tree {
        "-D"
    } else {
        "-d"
    };
    Ok(vec![
        "git".to_string(),
        "branch".to_string(),
        flag.to_string(),
        branch.short_name.clone(),
    ])
}

const LOCAL_REFS: &str = "refs/heads/";
const REMOTE_REFS: &str = "refs/remotes/";

/// The full ref a cleanup target names. A full ref stands for itself; a bare
/// name is a local branch and only ever a local branch, so no caller that sends
/// short names can reach a remote's branch.
fn target_ref(name: &str) -> String {
    if name.starts_with(LOCAL_REFS) || name.starts_with(REMOTE_REFS) {
        name.to_string()
    } else {
        format!("{LOCAL_REFS}{name}")
    }
}

/// Safely cleans the specified branches with pre-deletion backup.
///
/// Targets are full refs (`refs/heads/x`, `refs/remotes/<remote>/x`); a bare
/// name means the local branch of that name.
///
/// Does not consult the command gate. Production callers use
/// [`clean_branches_with_gate`] so each argv is judged before any delete.
pub fn clean_branches(
    repo_path: &str,
    branch_names: &[String],
    force: bool,
    create_backup_file: bool,
) -> Result<DeadbranchCleanResult, CommandError> {
    clean_branches_with_gate(repo_path, branch_names, force, create_backup_file, |_| {
        Ok(())
    })
}

/// Same as [`clean_branches`], but `authorize` sees every `git` argv before
/// the first delete. A refusal returns before any branch is removed. The
/// backup, when requested, is written before that check so a refused cleanup
/// still has a restorable tip list. Ledger rows are written per delete, after
/// it runs, with git's outcome — so a refused or failed clean never records a
/// deletion that did not happen.
///
/// The whole clean costs one worktree listing, one default-branch resolution
/// and one ledger address however many branches it deletes; per branch it
/// spends the delete and, without `force`, the merge-tree that picks `-d` or
/// `-D`.
pub fn clean_branches_with_gate<F>(
    repo_path: &str,
    branch_names: &[String],
    force: bool,
    create_backup_file: bool,
    mut authorize: F,
) -> Result<DeadbranchCleanResult, CommandError>
where
    F: FnMut(&[&str]) -> Result<(), CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // One listing serves the scan's labels and the refusal below. Unlike the
    // read-only scan, a clean refuses when it cannot list worktrees.
    let checked_out = checked_out_branches(&repo)?;
    let target_refs: Vec<String> = branch_names.iter().map(|n| target_ref(n)).collect();
    let target_set: HashSet<&str> = target_refs.iter().map(String::as_str).collect();
    // The remote-tracking refs are listed only when a target is one.
    let wants_remote = target_refs.iter().any(|r| r.starts_with(REMOTE_REFS));
    // Read before anything is deleted; a config that cannot be read refuses
    // the whole clean.
    let locked_remotes = if wants_remote {
        crate::engine::git_reader::configured_remote_names_fresh(&repo)?
    } else {
        Vec::new()
    };
    let locked = locked_in_refs(&repo, &locked_remotes)?;

    // Rescan only the targets, for exact tips and squash-merge metadata. With
    // `force` every delete is `-D`, so the merge-tree pass would decide nothing.
    let scan = scan_branches(
        repo_path,
        &repo,
        &DeadbranchConfig {
            merged_only: false,
            days_threshold: 0,
            include_remote: wants_remote,
            check_squash: !force,
            ..Default::default()
        },
        BranchHolds {
            checked_out: &checked_out,
            locked: &locked,
        },
        Some(&target_set),
        true,
        Vec::new(),
    )?;
    let to_clean = scan.result.branches;

    // A remote delete is judged against the remote names git reads right now,
    // not the cached ones the scan labelled rows with: a remote removed or
    // renamed since, or one that only a nested name stood in for, must not
    // retarget the delete to another remote. A remote that exists only as a
    // legacy `.git/remotes` file is not configured here and is refused.
    if to_clean.iter().any(|b| b.is_remote) {
        let remotes = crate::engine::git_reader::configured_remote_names_fresh(&repo)?;
        let claims = crate::engine::remotes::FetchClaims::read(&repo)?;
        for b in to_clean.iter().filter(|b| b.is_remote) {
            let rest = b.full_ref.strip_prefix(REMOTE_REFS).unwrap_or(&b.full_ref);
            let owned = crate::engine::remotes::configured_owner(&remotes, rest);
            if owned != b.remote_name.as_deref().map(|r| (r, b.short_name.as_str())) {
                return Err(format!(
                    "Refusing to delete '{}': its remote is not a configured remote",
                    b.full_ref
                )
                .into());
            }
            // The delete goes to the remote that fetches into this ref. Its
            // name owner must be the one and only remote whose fetch refspec
            // writes it: several claimants leave the owner a guess (`origin`
            // and `origin/eu` both map onto refs/remotes/origin/eu/x), a lone
            // other claimant means the name owner never fetched it, and none
            // means the ref is stale. Every wrong guess deletes some other
            // remote's branch. A remote with no `fetch` refspec has git's
            // default, so for an ordinary remote this check changes nothing.
            let owner = b.remote_name.as_deref().unwrap_or_default();
            let claimants = claims.claimants(rest);
            match claimants.as_slice() {
                [only] if only == owner => {}
                [] => {
                    return Err(format!(
                        "Refusing to delete '{}': no configured fetch refspec writes it, so its owner cannot be proven",
                        b.full_ref
                    )
                    .into());
                }
                [only] => {
                    return Err(format!(
                        "Refusing to delete '{}': it is named for '{owner}' but only '{only}' fetches into it",
                        b.full_ref
                    )
                    .into());
                }
                many => {
                    let (last, rest_names) = many.split_last().expect("two or more");
                    let quantity = if many.len() == 2 { "both" } else { "all" };
                    return Err(format!(
                        "Refusing to delete '{}': the remotes {} and {last} {quantity} fetch into it, so its owner is ambiguous",
                        b.full_ref,
                        rest_names.join(", ")
                    )
                    .into());
                }
            }
        }
    }

    if to_clean.is_empty() {
        return Ok(DeadbranchCleanResult {
            deleted: Vec::new(),
            failed: Vec::new(),
            backup_path: None,
            message: "No matching branches to clean".to_string(),
        });
    }

    // Safety checks: reject deleting the default branch, a locked-in branch or
    // any worktree-checked-out branch
    for b in &to_clean {
        if locked.contains(&b.full_ref) {
            return Err(format!(
                "Refusing to delete '{name}': it is locked-in ({LOCKED_BRANCH_CONFIG_KEY} or archive/)",
                name = b.name
            )
            .into());
        }
        if scan.default_branch.as_deref() == Some(b.short_name.as_str()) {
            return Err(format!(
                "Refusing to delete '{name}': it is the repository's default branch",
                name = b.short_name
            )
            .into());
        }
        if !b.is_remote && checked_out.contains(&b.short_name) {
            return Err(format!(
                "Refusing to delete '{name}': it is checked out in a linked worktree",
                name = b.short_name
            )
            .into());
        }
    }

    // Create backup file before executing mutations
    let backup_path = if create_backup_file {
        Some(create_backup(repo_path, &to_clean)?)
    } else {
        None
    };

    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    let mut planned = Vec::new();

    for b in to_clean {
        match clean_mutation_argv(&b, force) {
            Ok(argv) => planned.push((b, argv)),
            Err(err) if b.is_remote => failed.push((b.name, err.into_message())),
            Err(err) => return Err(err),
        }
    }

    // Judge every line before the first delete, so a refusal cannot land
    // halfway through the batch.
    for (_, argv) in &planned {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        authorize(&refs)?;
    }

    let journal = (!planned.is_empty()).then(|| BranchDeleteJournal::resolve(repo_path));
    for (b, argv) in planned {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let result = git_text(&repo, &refs[1..]);
        if let Some(journal) = &journal {
            let object = if b.is_remote { &b.name } else { &b.short_name };
            let outcome = if result.is_ok() {
                Outcome::Ok
            } else {
                Outcome::Failed
            };
            journal.record(&refs, object, &b.last_commit_sha, outcome);
        }
        match result {
            Ok(_) => deleted.push(b.name),
            Err(err) => failed.push((b.name, err.into_message())),
        }
    }

    if !deleted.is_empty() {
        invalidate_scan_sessions_for_repo(repo_path);
    }

    let message = format!(
        "Successfully cleaned {} branch(es){}",
        deleted.len(),
        if !failed.is_empty() {
            format!("; {} failed", failed.len())
        } else {
            String::new()
        }
    );

    Ok(DeadbranchCleanResult {
        deleted,
        failed,
        backup_path,
        message,
    })
}

/// Lists this repository's branch backups, newest first: its own backup
/// directory, plus files in the pre-key shared directory whose header names
/// this repository.
pub fn list_backups(repo_path: &str) -> Result<Vec<DeadbranchBackupInfo>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let location = BackupLocation::of(&repo)?;
    let mut backups = Vec::new();
    collect_backups(&location, &location.dir, false, &mut backups)?;
    collect_backups(&location, &location.legacy_dir, true, &mut backups)?;

    // Newest backups first; the file name breaks ties within one second.
    backups.sort_by(|a, b| (b.timestamp, &b.filename).cmp(&(a.timestamp, &a.filename)));
    Ok(backups)
}

fn collect_backups(
    location: &BackupLocation,
    dir: &Path,
    legacy: bool,
    backups: &mut Vec<DeadbranchBackupInfo>,
) -> Result<(), CommandError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Could not read backups directory: {e}").into()),
    };

    for entry in entries.flatten() {
        // Regular files only: a link here could point anywhere.
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().into_owned();
        if !is_backup_file_name(&filename) {
            continue;
        }
        let Ok(content) = crate::repository_trust::bounded_text(&path, MAX_BACKUP_BYTES) else {
            continue;
        };
        if legacy && !location.owns_legacy(&content) {
            continue;
        }

        let mut timestamp = 0u64;
        let mut count = 0;
        for line in content.lines() {
            if let Some(created) = line.strip_prefix("# Created:") {
                if let Ok(ts) = created.trim().parse::<u64>() {
                    timestamp = ts;
                }
            } else if line.starts_with("git branch ") {
                count += 1;
            }
        }
        if timestamp == 0 {
            // Fallback: parse from filename `backup-<ts>[-<n>].txt`
            timestamp = filename
                .trim_start_matches("backup-")
                .trim_end_matches(".txt")
                .split('-')
                .next()
                .and_then(|ts| ts.parse::<u64>().ok())
                .unwrap_or_default();
        }

        backups.push(DeadbranchBackupInfo {
            filename,
            path: path.to_string_lossy().to_string(),
            timestamp,
            branch_count: count,
            repo_name: location.repo_name.clone(),
        });
    }
    Ok(())
}

/// Restores branches from a saved backup file.
///
/// Does not consult the command gate. Production callers use
/// [`restore_backup_with_gate`].
pub fn restore_backup(
    repo_path: &str,
    backup_path: &str,
    branches_to_restore: Option<Vec<String>>,
) -> Result<DeadbranchRestoreResult, CommandError> {
    restore_backup_with_gate(repo_path, backup_path, branches_to_restore, |_| Ok(()))
}

/// One branch a restore will recreate.
struct PlannedRestore {
    name: String,
    oid: String,
    argv: Vec<String>,
}

/// Same as [`restore_backup`], but `authorize` sees each
/// `git branch -- <name> <oid>` before the first restore.
///
/// `backup_path` must be one of this repository's backups (see
/// [`BackupLocation::read_contained`]). Each line must be exactly
/// `git branch <name> <full oid>`; any other shape fails that branch. A
/// branch counts as restored only when, afterwards, it exists at the
/// backed-up commit — git's exit status alone is never the answer.
pub fn restore_backup_with_gate<F>(
    repo_path: &str,
    backup_path: &str,
    branches_to_restore: Option<Vec<String>>,
    mut authorize: F,
) -> Result<DeadbranchRestoreResult, CommandError>
where
    F: FnMut(&[&str]) -> Result<(), CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let content = BackupLocation::of(&repo)?.read_contained(backup_path)?;

    let filter_set: Option<HashSet<String>> = branches_to_restore.map(|v| v.into_iter().collect());

    let mut restored = Vec::new();
    let mut failed = Vec::new();
    let mut planned: Vec<PlannedRestore> = Vec::new();

    for line in content.lines() {
        let Some(cmd) = line.trim().strip_prefix("git branch ") else {
            continue;
        };
        let parts: Vec<&str> = cmd.split_whitespace().collect();
        let Some(&word) = parts.first() else {
            continue;
        };
        let Some(unquoted) = unquote_backup_word(word) else {
            failed.push((
                word.to_string(),
                "Malformed backup line: the branch name's quoting is not closed".to_string(),
            ));
            continue;
        };
        let name = unquoted.as_str();

        if let Some(ref set) = filter_set {
            if !set.contains(name) {
                continue;
            }
        }

        let [_, oid] = parts[..] else {
            failed.push((
                name.to_string(),
                "Malformed backup line: expected `git branch <name> <commit>`".to_string(),
            ));
            continue;
        };
        if let Err(e) = validate_ref_name(name) {
            failed.push((
                name.to_string(),
                format!("Invalid branch name: {e}", e = e.message()),
            ));
            continue;
        }
        if let Err(e) = validate_full_oid(oid) {
            failed.push((
                name.to_string(),
                format!("Invalid commit in backup: {e}", e = e.message()),
            ));
            continue;
        }

        let oid = oid.to_ascii_lowercase();
        planned.push(PlannedRestore {
            name: name.to_string(),
            argv: vec![
                "git".to_string(),
                "branch".to_string(),
                "--".to_string(),
                name.to_string(),
                oid.clone(),
            ],
            oid,
        });
    }

    for plan in &planned {
        let refs: Vec<&str> = plan.argv.iter().map(String::as_str).collect();
        authorize(&refs)?;
    }

    let mut ran = Vec::with_capacity(planned.len());
    for plan in planned {
        let refs: Vec<&str> = plan.argv.iter().map(String::as_str).collect();
        let result = git_text(&repo, &refs[1..]);
        ran.push((plan, result));
    }

    // One listing verifies every branch, rather than a rev-parse apiece.
    let heads = if ran.is_empty() {
        Ok(HashMap::new())
    } else {
        local_branch_tips(&repo)
    };
    for (plan, result) in ran {
        let now = heads
            .as_ref()
            .map(|heads| heads.get(&plan.name).map(String::as_str));
        let at_backup = matches!(now, Ok(Some(oid)) if oid == plan.oid);
        match (result, now) {
            (Ok(_), _) if at_backup => restored.push(plan.name),
            (Ok(_), Ok(Some(oid))) => failed.push((
                plan.name,
                format!("git created the branch, but it points at {oid}, not the backed-up {}", plan.oid),
            )),
            (Ok(_), Ok(None)) => failed.push((
                plan.name,
                "git reported success, but the branch does not exist afterwards".to_string(),
            )),
            (Ok(_), Err(e)) => failed.push((
                plan.name,
                format!("git reported success, but the branch could not be verified: {e}", e = e.message()),
            )),
            (Err(err), _) if at_backup => failed.push((
                plan.name,
                format!("{err} (the existing branch already points at the backed-up commit; left unchanged)", err = err.message()),
            )),
            (Err(err), _) => failed.push((plan.name, err.into_message())),
        }
    }

    if !restored.is_empty() {
        invalidate_scan_sessions_for_repo(repo_path);
    }

    let message = format!(
        "Restored {} branch(es){}",
        restored.len(),
        if !failed.is_empty() {
            format!("; {} failed", failed.len())
        } else {
            String::new()
        }
    );

    Ok(DeadbranchRestoreResult {
        restored,
        failed,
        message,
    })
}

/// A full object id (SHA-1 or SHA-256), which is what a backup records. An
/// abbreviation could resolve to a different commit than the one backed up.
fn validate_full_oid(oid: &str) -> Result<(), CommandError> {
    validate_oid(oid)?;
    if !matches!(oid.len(), 40 | 64) {
        return Err("Invalid commit id: expected a full object id".into());
    }
    Ok(())
}

/// The branch name in a backup line, with the quoting
/// [`crate::harness::policy::shell_quote`] wrote taken off: a bare word (every
/// backup before names were quoted) is itself, and quoted runs are joined with
/// `\'`. `None` when a quote is left open.
///
/// A ref name never contains a backslash or whitespace, so splitting the line on
/// whitespace first cannot cut a quoted name in two.
fn unquote_backup_word(word: &str) -> Option<String> {
    let mut name = String::with_capacity(word.len());
    let mut quoted = false;
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted && chars.peek() == Some(&'\'') => {
                name.push('\'');
                chars.next();
            }
            _ => name.push(c),
        }
    }
    (!quoted).then_some(name)
}

/// Every local branch and the commit it points at, from one listing.
fn local_branch_tips(repo: &Path) -> Result<HashMap<String, String>, CommandError> {
    let listed = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            "refs/heads/",
        ],
    )?;
    Ok(listed
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .filter_map(|(refname, oid)| {
            refname
                .strip_prefix("refs/heads/")
                .map(|name| (name.to_string(), oid.trim().to_ascii_lowercase()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};

    /// `GITPULSE_BACKUPS_DIR` is process-wide; the binding holds the process's
    /// environment lock and restores the variable when the store drops, including
    /// on a failing test.
    ///
    /// Field order is drop order: the binding goes first, so the variable is
    /// back to what it was before the directory it names is deleted. The other
    /// way round, a reader that does not take the environment lock (the backups
    /// root is read without it) sees a path that no longer exists
    /// (`test_support::pin_adversary_tests::drop_order` shows both orders).
    struct BackupStore {
        _env: crate::test_support::env::EnvBinding<'static>,
        dir: tempfile::TempDir,
    }

    impl BackupStore {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env =
                crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
                    .set("GITPULSE_BACKUPS_DIR", dir.path());
            Self { _env: env, dir }
        }
    }

    fn rev(repo: &Path, name: &str) -> Option<String> {
        git_text(repo, &["rev-parse", "--verify", "--quiet", name])
            .ok()
            .map(|s| s.trim().to_string())
    }

    fn seeded_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = git_repo();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let canon = dir.path().canonicalize().unwrap();
        (dir, canon)
    }

    fn repo_named(parent: &Path, name: &str) -> PathBuf {
        let path = parent.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git_in(&path, &["init", "-q", "-b", "main"]);
        git_in(&path, &["commit", "-q", "--allow-empty", "-m", "init"]);
        crate::test_support::trust_repo(&path);
        path.canonicalize().unwrap()
    }

    fn branch_delete_rows(repo: &Path) -> Vec<crate::ledger::LedgerEvent> {
        crate::ledger::tail(repo.to_str().unwrap(), 0, 1000)
            .unwrap_or_default()
            .into_iter()
            .filter(|event| {
                event
                    .detail_json
                    .as_deref()
                    .is_some_and(|d| d.contains("branch.delete"))
            })
            .collect()
    }

    /// A backup line whose "sha" is an option must never reach git as one,
    /// even when the file sits where this repository's backups live.
    #[test]
    fn restore_refuses_an_option_shaped_sha_inside_the_backup_dir() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        git_in(&repo, &["branch", "foo"]);
        let backup = create_backup(repo.to_str().unwrap(), &[]).unwrap();
        std::fs::write(&backup, "git branch foo -D\n").unwrap();

        let result = restore_backup(repo.to_str().unwrap(), &backup, None);
        assert!(
            rev(&repo, "refs/heads/foo").is_some(),
            "restore of 'git branch foo -D' deleted branch foo; result = {result:?}"
        );
        let result = result.expect("a bad line is a per-branch failure, not an error");
        assert!(result.restored.is_empty(), "{result:?}");
        assert_eq!(result.failed.len(), 1, "{result:?}");
    }

    /// The brief's repro: a file outside the backup directory is refused.
    #[test]
    fn restore_refuses_a_file_outside_the_backup_dir() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        git_in(&repo, &["branch", "foo"]);
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("backup-1.txt");
        std::fs::write(&file, "git branch foo -D\n").unwrap();

        let result = restore_backup(repo.to_str().unwrap(), file.to_str().unwrap(), None);
        assert!(rev(&repo, "refs/heads/foo").is_some(), "{result:?}");
        assert!(result.is_err(), "{result:?}");
    }

    /// Two repositories with the same basename must not share backups, and
    /// two backups in one second must not share a file.
    #[test]
    fn backups_of_same_basename_repos_do_not_mix() {
        let _store = BackupStore::new();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let repo_a = repo_named(a.path(), "app");
        let repo_b = repo_named(b.path(), "app");

        let first = create_backup(repo_a.to_str().unwrap(), &[]).unwrap();
        let second = create_backup(repo_a.to_str().unwrap(), &[]).unwrap();
        assert_ne!(first, second, "same-second backups share a file name");
        assert!(Path::new(&first).is_file() && Path::new(&second).is_file());

        let seen_by_a = list_backups(repo_a.to_str().unwrap()).unwrap();
        let seen_by_b = list_backups(repo_b.to_str().unwrap()).unwrap();
        assert_eq!(seen_by_a.len(), 2, "{seen_by_a:?}");
        assert!(
            seen_by_b.is_empty(),
            "repo B lists repo A's backups: {seen_by_b:?}"
        );

        let crossed = restore_backup(repo_b.to_str().unwrap(), &first, None);
        assert!(
            crossed.is_err(),
            "repo B restored repo A's backup: {crossed:?}"
        );
    }

    /// Backups written before the per-repository key sit in a directory
    /// shared by every repository of that name. Each repository sees only
    /// the files whose header names it.
    #[test]
    fn legacy_backups_are_read_only_by_the_repository_they_name() {
        let store = BackupStore::new();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let repo_a = repo_named(a.path(), "app");
        let repo_b = repo_named(b.path(), "app");
        let tip = rev(&repo_a, "HEAD").unwrap();
        let legacy = store.dir.path().join("app");
        std::fs::create_dir_all(&legacy).unwrap();
        let file = legacy.join("backup-1700000000.txt");
        std::fs::write(
            &file,
            format!(
                "# GitPulse Deadbranch backup\n# Created: 1700000000\n# Repository: app\n\
                 # Repo path: {}\n#\n\ngit branch old {tip}\n",
                repo_a.display()
            ),
        )
        .unwrap();

        let listed = list_backups(repo_a.to_str().unwrap()).unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].timestamp, 1_700_000_000);
        assert!(list_backups(repo_b.to_str().unwrap()).unwrap().is_empty());

        let file = file.to_str().unwrap();
        assert!(restore_backup(repo_b.to_str().unwrap(), file, None).is_err());
        let restored = restore_backup(repo_a.to_str().unwrap(), file, None).unwrap();
        assert_eq!(restored.restored, vec!["old".to_string()], "{restored:?}");
        assert_eq!(rev(&repo_a, "refs/heads/old"), Some(tip));
    }

    /// Only full object ids restore, the gate sees `--` before the name, and
    /// a branch counts as restored only when it is at the backed-up commit.
    #[test]
    fn restore_reports_what_happened_to_each_branch() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        let first = rev(&repo, "HEAD").unwrap();
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = rev(&repo, "HEAD").unwrap();
        git_in(&repo, &["branch", "taken", &second]);
        let backup = create_backup(repo.to_str().unwrap(), &[]).unwrap();
        std::fs::write(
            &backup,
            format!(
                "git branch back {first}\ngit branch short {}\ngit branch taken {first}\n\
                 git branch extra {first} --force\n",
                &first[..12]
            ),
        )
        .unwrap();

        let mut judged = Vec::new();
        let result = restore_backup_with_gate(repo.to_str().unwrap(), &backup, None, |argv| {
            judged.push(argv.join(" "));
            Ok(())
        })
        .unwrap();

        assert_eq!(
            judged,
            vec![
                format!("git branch -- back {first}"),
                format!("git branch -- taken {first}"),
            ]
        );
        assert_eq!(result.restored, vec!["back".to_string()], "{result:?}");
        let failed: Vec<&str> = result.failed.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(failed, vec!["short", "extra", "taken"], "{result:?}");
        assert_eq!(rev(&repo, "refs/heads/back"), Some(first));
        assert_eq!(rev(&repo, "refs/heads/taken"), Some(second));
        assert!(rev(&repo, "refs/heads/short").is_none());
        assert!(rev(&repo, "refs/heads/extra").is_none());
    }

    fn stale(name: &str, sha: &str) -> StaleBranchInfo {
        StaleBranchInfo {
            name: name.to_string(),
            full_ref: format!("refs/heads/{name}"),
            short_name: name.to_string(),
            remote_name: None,
            age_days: 400,
            severity: "stale".to_string(),
            is_merged: true,
            merged_by_tree: false,
            upstream_gone: false,
            is_remote: false,
            is_protected: false,
            is_wip: false,
            is_current_or_worktree: false,
            last_commit_sha: sha.to_string(),
            last_commit_timestamp: 0,
            last_author: "t".to_string(),
            last_summary: "s".to_string(),
        }
    }

    /// The backup file says "run the git command shown below". A branch name
    /// git allows but a shell reads as syntax must be written quoted, so a
    /// person pasting the line cannot run part of the name; and the app's own
    /// restore must read the quoting back to the exact name.
    #[test]
    fn a_backup_quotes_names_a_shell_would_run_and_restores_them_exactly() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        let tip = rev(&repo, "HEAD").unwrap();
        let names = [
            "fix/a&b",
            "x;touch${IFS}owned",
            "q$(id)",
            "it's",
            "plain/ok",
        ];
        let branches: Vec<StaleBranchInfo> = names.iter().map(|n| stale(n, &tip)).collect();
        let backup = create_backup(repo.to_str().unwrap(), &branches).unwrap();

        let text = std::fs::read_to_string(&backup).unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("git branch "))
            .collect();
        assert_eq!(lines.len(), names.len(), "{text}");
        assert!(
            lines.contains(&format!("git branch 'fix/a&b' {tip}").as_str()),
            "{text}"
        );
        assert!(lines.contains(&format!("git branch 'x;touch${{IFS}}owned' {tip}").as_str()));
        assert!(lines.contains(&format!("git branch 'q$(id)' {tip}").as_str()));
        assert!(lines.contains(&format!("git branch 'it'\\''s' {tip}").as_str()));
        assert!(lines.contains(&format!("git branch plain/ok {tip}").as_str()));

        let result =
            restore_backup_with_gate(repo.to_str().unwrap(), &backup, None, |_| Ok(())).unwrap();
        assert!(result.failed.is_empty(), "{result:?}");
        let mut restored = result.restored.clone();
        restored.sort();
        let mut expected: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        expected.sort();
        assert_eq!(restored, expected);
        for name in names {
            assert_eq!(
                rev(&repo, &format!("refs/heads/{name}")),
                Some(tip.clone()),
                "{name}"
            );
        }
    }

    #[test]
    fn an_unclosed_quote_in_a_backup_line_fails_that_line_only() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        let tip = rev(&repo, "HEAD").unwrap();
        let backup = create_backup(repo.to_str().unwrap(), &[]).unwrap();
        std::fs::write(
            &backup,
            format!("git branch 'open {tip}\ngit branch fine {tip}\n"),
        )
        .unwrap();
        let result =
            restore_backup_with_gate(repo.to_str().unwrap(), &backup, None, |_| Ok(())).unwrap();
        assert_eq!(result.restored, vec!["fine".to_string()], "{result:?}");
        assert_eq!(result.failed.len(), 1, "{result:?}");
        assert!(result.failed[0].1.contains("quoting"), "{result:?}");
    }

    #[test]
    fn locked_in_branches_are_marked_protected_and_a_clean_refuses_them() {
        let (_dir, repo) = seeded_repo();
        for name in [
            "labs/geek",
            "labs/team/v2",
            "labs-other",
            "archive/old",
            "keep",
            "feature/done",
            "team/a",
            "team/b/c",
            "frozen",
            "x/frozen",
        ] {
            git_in(&repo, &["branch", name]);
        }
        for value in ["team/*", "**/frozen"] {
            git_in(
                &repo,
                &[
                    "config",
                    "--local",
                    "--add",
                    LOCKED_BRANCH_CONFIG_KEY,
                    value,
                ],
            );
        }
        git_in(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                LOCKED_BRANCH_CONFIG_KEY,
                "labs",
            ],
        );
        git_in(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                LOCKED_BRANCH_CONFIG_KEY,
                "refs/heads/keep",
            ],
        );
        let repo_path = repo.to_str().unwrap();

        let scan = scan_stale_branches(
            repo_path,
            &DeadbranchConfig {
                days_threshold: 0,
                merged_only: false,
                ..Default::default()
            },
        )
        .unwrap();
        let protected = |name: &str| {
            scan.branches
                .iter()
                .find(|b| b.short_name == name)
                .unwrap_or_else(|| panic!("{name} not scanned: {:?}", scan.branches))
                .is_protected
        };
        // A bare value covers its whole subtree, as `git for-each-ref` reads it.
        // `*` stays inside one segment; `**` crosses `/` and matches at the top.
        for kept in [
            "labs/geek",
            "labs/team/v2",
            "archive/old",
            "keep",
            "team/a",
            "frozen",
            "x/frozen",
        ] {
            assert!(protected(kept), "{kept} should be locked-in");
        }
        for free in ["labs-other", "feature/done", "team/b/c"] {
            assert!(!protected(free), "{free} should not be locked-in");
        }

        for kept in ["labs/team/v2", "archive/old", "keep"] {
            let err = clean_branches(repo_path, &[kept.to_string()], true, false)
                .expect_err("a locked-in branch is refused");
            assert!(
                err.message().contains("locked-in"),
                "{kept}: {}",
                err.message()
            );
            assert!(
                rev(&repo, &format!("refs/heads/{kept}")).is_some(),
                "{kept} was deleted"
            );
        }
        let done = clean_branches(repo_path, &["feature/done".to_string()], true, false).unwrap();
        assert_eq!(done.deleted, vec!["feature/done".to_string()]);
    }

    #[test]
    fn a_locked_in_remote_branch_is_marked_and_its_remote_delete_refused() {
        let (_dir, bare, repo) = repo_with_remote_branch("origin", "archive/old");
        let repo_path = repo.to_str().unwrap();
        let scan = scan_stale_branches(
            repo_path,
            &DeadbranchConfig {
                include_remote: true,
                merged_only: false,
                days_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let row = scan
            .branches
            .iter()
            .find(|b| b.full_ref == "refs/remotes/origin/archive/old")
            .unwrap_or_else(|| panic!("remote row not scanned: {:?}", scan.branches));
        assert!(row.is_protected, "{row:?}");

        let err = clean_branches(
            repo_path,
            &["refs/remotes/origin/archive/old".to_string()],
            true,
            false,
        )
        .expect_err("a locked-in remote branch is refused");
        assert!(err.message().contains("locked-in"), "{}", err.message());
        assert!(
            rev(bare.path(), "refs/heads/archive/old").is_some(),
            "the remote's branch was deleted"
        );
    }

    #[test]
    fn locked_values_read_an_unset_key_as_empty_and_any_other_failure_as_an_error() {
        let run =
            |success: bool, status_code: i32, stdout: &str| crate::engine::process::BoundedRun {
                stdout: stdout.as_bytes().to_vec(),
                stderr: b"fatal: bad config line 3".to_vec(),
                success,
                status_code,
                signal: None,
                incomplete: None,
                stderr_incomplete: None,
                cancelled: false,
            };
        assert_eq!(
            locked_values(&run(true, 0, "labs\nrefs/heads/keep\nheads/x/y\n\n")).unwrap(),
            vec!["labs".to_string(), "keep".to_string(), "x/y".to_string()]
        );
        assert!(locked_values(&run(false, 1, "")).unwrap().is_empty());
        // A malformed config exits 128 (`fatal: bad config line`): that is
        // not "nothing is locked".
        let err = locked_values(&run(false, 128, "")).unwrap_err();
        assert!(
            err.message().contains(LOCKED_BRANCH_CONFIG_KEY),
            "{}",
            err.message()
        );
        assert!(locked_values(&run(false, 1, "labs\n")).is_err());
    }

    /// A refused clean deletes nothing, so it journals no deletion.
    #[test]
    fn a_refused_clean_journals_no_deletes() {
        let _store = BackupStore::new();
        let (_dir, repo) = seeded_repo();
        git_in(&repo, &["branch", "gone"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "ahead"]);

        let refused = clean_branches_with_gate(
            repo.to_str().unwrap(),
            &["gone".to_string()],
            false,
            true,
            |_| Err("refused by test".into()),
        );
        assert!(refused.is_err());
        assert!(rev(&repo, "refs/heads/gone").is_some());
        let rows = branch_delete_rows(&repo);
        assert!(rows.is_empty(), "refused clean journaled deletes: {rows:?}");
    }

    /// Each delete row carries what actually happened to that branch.
    #[test]
    fn delete_rows_carry_each_branch_outcome() {
        let (_dir, repo) = seeded_repo();
        git_in(&repo, &["branch", "merged"]);
        git_in(&repo, &["checkout", "-q", "-b", "unmerged"]);
        std::fs::write(repo.join("only-here.txt"), "work\n").unwrap();
        git_in(&repo, &["add", "only-here.txt"]);
        git_in(&repo, &["commit", "-q", "-m", "unmerged work"]);
        git_in(&repo, &["checkout", "-q", "main"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "ahead"]);
        let unmerged_tip = rev(&repo, "refs/heads/unmerged").unwrap();

        let result = clean_branches(
            repo.to_str().unwrap(),
            &["merged".to_string(), "unmerged".to_string()],
            false,
            false,
        )
        .unwrap();
        assert_eq!(result.deleted, vec!["merged".to_string()], "{result:?}");
        assert_eq!(result.failed.len(), 1, "{result:?}");

        let rows = branch_delete_rows(&repo);
        let outcome = |name: &str| {
            rows.iter()
                .filter(|row| row.object.as_deref() == Some(name))
                .map(|row| row.outcome.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(outcome("merged"), vec!["ok"], "{rows:?}");
        assert_eq!(outcome("unmerged"), vec!["failed"], "{rows:?}");
        let failed_row = rows
            .iter()
            .find(|row| row.object.as_deref() == Some("unmerged"))
            .unwrap();
        assert_eq!(
            failed_row.before_ref.as_deref(),
            Some(unmerged_tip.as_str())
        );
    }

    /// A seeded repository whose remote `remote` (a bare repository next to it)
    /// holds `branch` at the same commit as `main`, so the remote-tracking ref
    /// `refs/remotes/<remote>/<branch>` exists and is merged.
    fn repo_with_remote_branch(
        remote: &str,
        branch: &str,
    ) -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let (dir, repo) = seeded_repo();
        let bare = tempfile::tempdir().unwrap();
        git_in(bare.path(), &["init", "-q", "--bare"]);
        git_in(
            &repo,
            &["remote", "add", remote, bare.path().to_str().unwrap()],
        );
        git_in(
            &repo,
            &["push", "-q", remote, &format!("HEAD:refs/heads/{branch}")],
        );
        (dir, bare, repo)
    }

    /// Every argv the gate is shown for one clean, and what the clean returned.
    fn clean_judged(
        repo: &Path,
        names: &[&str],
    ) -> (Vec<String>, Result<DeadbranchCleanResult, CommandError>) {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let mut judged = Vec::new();
        let result =
            clean_branches_with_gate(repo.to_str().unwrap(), &names, false, false, |argv| {
                judged.push(argv.join(" "));
                Ok(())
            });
        (judged, result)
    }

    /// The card's case: local `feature` and `refs/remotes/origin/feature` both
    /// exist, and selecting the local one must never reach the shared remote.
    #[test]
    fn selecting_a_local_branch_never_deletes_its_same_named_remote_branch() {
        let (_dir, bare, repo) = repo_with_remote_branch("origin", "feature");
        git_in(&repo, &["branch", "feature"]);

        let (judged, result) = clean_judged(&repo, &["feature"]);
        assert_eq!(
            judged,
            vec!["git branch -d feature".to_string()],
            "{result:?}"
        );
        assert_eq!(result.unwrap().deleted, vec!["feature".to_string()]);
        assert!(rev(&repo, "refs/heads/feature").is_none());
        assert!(rev(&repo, "refs/remotes/origin/feature").is_some());
        assert!(rev(bare.path(), "refs/heads/feature").is_some());
    }

    /// A short name has always meant a local branch; naming `origin/feature`
    /// is not a way to reach the remote either.
    #[test]
    fn a_remote_style_short_name_selects_no_remote_branch() {
        let (_dir, bare, repo) = repo_with_remote_branch("origin", "feature");

        let (judged, result) = clean_judged(&repo, &["origin/feature"]);
        assert!(judged.is_empty(), "{judged:?}");
        assert!(result.unwrap().deleted.is_empty());
        assert!(rev(&repo, "refs/remotes/origin/feature").is_some());
        assert!(rev(bare.path(), "refs/heads/feature").is_some());
    }

    /// Selecting only the remote ref deletes the remote branch and leaves the
    /// local branch of the same name alone.
    #[test]
    fn selecting_a_remote_ref_deletes_only_the_remote_branch() {
        let (_dir, bare, repo) = repo_with_remote_branch("origin", "feature");
        git_in(&repo, &["branch", "feature"]);

        let (judged, result) = clean_judged(&repo, &["refs/remotes/origin/feature"]);
        assert_eq!(
            judged,
            vec!["git push origin --delete feature".to_string()],
            "{result:?}"
        );
        assert_eq!(result.unwrap().deleted, vec!["origin/feature".to_string()]);
        assert!(rev(&repo, "refs/heads/feature").is_some());
        assert!(rev(bare.path(), "refs/heads/feature").is_none());
    }

    /// A remote whose own name holds a slash: the first slash is not the
    /// remote's end.
    #[test]
    fn a_remote_named_with_a_slash_is_split_by_its_configured_name() {
        let (_dir, bare, repo) = repo_with_remote_branch("team/eu", "x");

        let (judged, result) = clean_judged(&repo, &["refs/remotes/team/eu/x"]);
        assert_eq!(
            judged,
            vec!["git push team/eu --delete x".to_string()],
            "{result:?}"
        );
        assert_eq!(result.unwrap().deleted, vec!["team/eu/x".to_string()]);
        assert!(rev(bare.path(), "refs/heads/x").is_none());
    }

    /// The scan labels a branch of any remote, not only `origin`, by that
    /// remote's own name.
    #[test]
    fn the_scan_names_a_non_origin_remote_branch_by_its_remote() {
        let (_dir, _bare, repo) = repo_with_remote_branch("upstream", "feature");
        let scan = scan_stale_branches(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: true,
                merged_only: false,
                days_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let listed: Vec<&StaleBranchInfo> = scan
            .branches
            .iter()
            .filter(|b| b.name == "upstream/feature")
            .collect();
        assert_eq!(listed.len(), 1, "{:?}", scan.branches);
        assert_eq!(listed[0].short_name, "feature");
        assert_eq!(listed[0].full_ref, "refs/remotes/upstream/feature");
        assert_eq!(listed[0].remote_name.as_deref(), Some("upstream"));
    }

    /// A remote whose name holds a slash is labelled by that name, and a local
    /// branch carries no remote.
    #[test]
    fn the_scan_carries_each_branchs_full_ref_and_remote() {
        let (_dir, _bare, repo) = repo_with_remote_branch("team/eu", "x");
        git_in(&repo, &["branch", "x"]);
        let scan = scan_stale_branches(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: true,
                merged_only: false,
                days_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let by_ref = |full_ref: &str| {
            scan.branches
                .iter()
                .find(|b| b.full_ref == full_ref)
                .unwrap_or_else(|| panic!("{full_ref} not scanned: {:?}", scan.branches))
        };
        let remote = by_ref("refs/remotes/team/eu/x");
        assert_eq!(remote.short_name, "x");
        assert_eq!(remote.remote_name.as_deref(), Some("team/eu"));
        let local = by_ref("refs/heads/x");
        assert_eq!(local.short_name, "x");
        assert_eq!(local.remote_name, None);
    }

    /// Two remotes may hold the same branch name; only the one selected goes.
    #[test]
    fn a_remote_ref_selects_its_own_remote_among_same_named_branches() {
        let (_dir, bare, repo) = repo_with_remote_branch("origin", "feature");
        let other = tempfile::tempdir().unwrap();
        git_in(other.path(), &["init", "-q", "--bare"]);
        git_in(
            &repo,
            &["remote", "add", "upstream", other.path().to_str().unwrap()],
        );
        git_in(
            &repo,
            &["push", "-q", "upstream", "HEAD:refs/heads/feature"],
        );

        let (judged, result) = clean_judged(&repo, &["refs/remotes/upstream/feature"]);
        assert_eq!(
            judged,
            vec!["git push upstream --delete feature".to_string()],
            "{result:?}"
        );
        assert!(rev(other.path(), "refs/heads/feature").is_none());
        assert!(rev(bare.path(), "refs/heads/feature").is_some());
    }

    /// Two remotes whose HEADs name `main` and `develop`, with a local branch
    /// for each. Which one is "the default" is decided by
    /// `checkout.defaultRemote`, which the caller sets.
    fn two_default_candidates() -> (tempfile::TempDir, PathBuf) {
        let (dir, repo) = seeded_repo();
        git_in(&repo, &["branch", "develop"]);
        for (remote, branch) in [("origin", "main"), ("upstream", "develop")] {
            // checkout.defaultRemote only counts when it names a configured
            // remote, so each one needs a remote.<name>.url, not just refs.
            git_in(
                &repo,
                &[
                    "remote",
                    "add",
                    remote,
                    &format!("https://example.com/{remote}.git"),
                ],
            );
            git_in(
                &repo,
                &[
                    "update-ref",
                    &format!("refs/remotes/{remote}/{branch}"),
                    "HEAD",
                ],
            );
            git_in(
                &repo,
                &[
                    "symbolic-ref",
                    &format!("refs/remotes/{remote}/HEAD"),
                    &format!("refs/remotes/{remote}/{branch}"),
                ],
            );
        }
        (dir, repo)
    }

    /// The clean can run `-D`, and the default branch is what it must never
    /// delete. The cached default base cannot see an included config file, so
    /// a default that flips through one just before a clean was unprotected
    /// for up to the cache's TTL. The protection reads the base fresh.
    #[test]
    fn a_default_changed_through_an_include_file_just_before_a_clean_is_protected() {
        let _kept = crate::engine::ref_cache::retention();
        let (_dir, repo) = two_default_candidates();
        let include = tempfile::TempDir::new().unwrap();
        let inc = include.path().join("inc.cfg");
        std::fs::write(&inc, "[checkout]\n\tdefaultRemote = origin\n").unwrap();
        git_in(&repo, &["config", "include.path", inc.to_str().unwrap()]);
        crate::engine::ref_cache::eager(|| {
            // Warm: the cached answer says `main` is the default.
            assert_eq!(
                default_base(&repo).base.map(|(name, _)| name).as_deref(),
                Some("main")
            );
            std::fs::write(&inc, "[checkout]\n\tdefaultRemote = upstream\n").unwrap();
            let refused = clean_branches(
                repo.to_str().unwrap(),
                &["develop".to_string()],
                true,
                false,
            )
            .expect_err("develop is now the default branch");
            assert!(
                refused.contains("default branch"),
                "{refused}",
                refused = refused.message()
            );
            assert!(
                git_text(&repo, &["rev-parse", "--verify", "refs/heads/develop"]).is_ok(),
                "develop was deleted"
            );
        });
    }

    /// The same flip through the repository's own config, which the ref
    /// cache's stamp does see: nothing may be deleted either way.
    #[test]
    fn a_default_changed_in_the_local_config_just_before_a_clean_is_protected() {
        let _kept = crate::engine::ref_cache::retention();
        let (_dir, repo) = two_default_candidates();
        git_in(&repo, &["config", "checkout.defaultRemote", "origin"]);
        crate::engine::ref_cache::eager(|| {
            assert_eq!(
                default_base(&repo).base.map(|(name, _)| name).as_deref(),
                Some("main")
            );
            git_in(&repo, &["config", "checkout.defaultRemote", "upstream"]);
            let refused = clean_branches(
                repo.to_str().unwrap(),
                &["develop".to_string()],
                true,
                false,
            )
            .expect_err("develop is now the default branch");
            assert!(
                refused.contains("default branch"),
                "{refused}",
                refused = refused.message()
            );
        });
    }

    /// Fifty squash-merged branches: one worktree listing and a constant
    /// number of default-branch resolutions for the whole clean, and no
    /// per-branch fan-out beyond the merge-tree that picks `-d`/`-D` and the
    /// delete itself.
    #[test]
    fn a_fifty_branch_clean_spawns_once_per_branch_plus_a_constant() {
        const BRANCHES: usize = 50;
        let (_dir, repo) = seeded_repo();
        let root = rev(&repo, "HEAD").unwrap();
        let tree = rev(&repo, "HEAD^{tree}").unwrap();
        let mut names = Vec::new();
        for i in 0..BRANCHES {
            let name = format!("feature/b{i:02}");
            let commit = git_text(&repo, &["commit-tree", &tree, "-p", &root, "-m", &name])
                .unwrap()
                .trim()
                .to_string();
            git_in(
                &repo,
                &["update-ref", &format!("refs/heads/{name}"), &commit],
            );
            names.push(name);
        }

        let spawned = || crate::engine::process::spawn_log::spawns_in(&repo);
        let before = spawned().len();
        let result = clean_branches(repo.to_str().unwrap(), &names, false, true);
        let used: Vec<Vec<String>> = spawned()[before..].to_vec();
        let result = result.unwrap();
        assert_eq!(result.deleted.len(), BRANCHES, "{result:?}");

        let count = |pred: &dyn Fn(&Vec<String>) -> bool| used.iter().filter(|a| pred(a)).count();
        let tail = |a: &Vec<String>, end: &[&str]| {
            a.iter().rev().zip(end.iter().rev()).all(|(x, y)| x == y) && a.len() >= end.len()
        };
        // Two listings, both `-z` now that every reader of the worktree list
        // goes through `worktree::read_worktree_entries`: the clean's own,
        // behind its labels and its refusal, and the ledger authenticating the
        // worktree family for its rows. Still one each, whatever the number of
        // branches.
        let worktree_lists = count(&|a| tail(a, &["worktree", "list", "--porcelain", "-z"]));
        let any_worktree = count(&|a| a.iter().any(|x| x == "worktree"));
        let default_lookups = count(&|a| a.iter().any(|x| x == "refs/remotes/origin/HEAD"));
        let merge_trees = count(&|a| a.iter().any(|x| x == "merge-tree"));
        let deletes = count(&|a| a.iter().any(|x| x == "-D" || x == "-d"));
        assert_eq!(worktree_lists, 2, "worktree listings: {used:#?}");
        assert_eq!(any_worktree, 2, "no other worktree listing: {used:#?}");
        // Two, whatever the number of branches: the branch list's own
        // (cached) resolution for its labels, and the one fresh read that
        // protects the default branch from the delete. Previously one,
        // shared through the memo; the protection no longer trusts it.
        assert_eq!(default_lookups, 2, "default-branch lookups: {used:#?}");
        assert_eq!(merge_trees, 1, "single merge-tree stream: {used:#?}");
        assert_eq!(deletes, BRANCHES);
        // 16 plus the two `git config` reads that tell a partial clone once
        // for the whole scan (a merge there would make git fetch blobs), plus
        // the dual-read locked-in checks (`waylode.lockedBranch` and
        // `gitpulse.lockedBranch` + `for-each-ref`) once per scan and clean,
        // plus the two `git check-ignore` spawns of the ledger's first open
        // in a repository (ask whether its machine files are ignored, write
        // the exclude rule, ask again to verify the write took effect). That
        // is once per repository, never per branch: later opens find the
        // ledger and spawn nothing. Without it this clean spawned 71.
        const CONSTANT: usize = 24;
        assert!(
            used.len() <= BRANCHES + CONSTANT,
            "{} spawns for {BRANCHES} branches: {used:#?}",
            used.len()
        );
    }

    #[test]
    fn twenty_branch_tree_merge_checks_uses_single_stream() {
        const BRANCHES: usize = 20;
        let (_dir, repo) = seeded_repo();
        let root = rev(&repo, "HEAD").unwrap();
        let tree = rev(&repo, "HEAD^{tree}").unwrap();
        let mut owned = Vec::new();
        for i in 0..BRANCHES {
            let name = format!("feat/s{i:02}");
            let tip = git_text(&repo, &["commit-tree", &tree, "-p", &root, "-m", &name])
                .unwrap()
                .trim()
                .to_string();
            git_in(&repo, &["update-ref", &format!("refs/heads/{name}"), &tip]);
            owned.push((name, tip));
        }
        let tips: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, tip)| (name.as_str(), tip.as_str()))
            .collect();

        let spawned = || crate::engine::process::spawn_log::spawns_in(&repo);
        let before = spawned().len();
        let checks = tree_merge_checks(&repo, &root, &tips);
        let used: Vec<Vec<String>> = spawned()[before..].to_vec();
        let merge_trees = used
            .iter()
            .filter(|a| a.iter().any(|x| x == "merge-tree"))
            .count();

        assert_eq!(checks.unchecked, 0, "{:?}", checks.reason);
        assert_eq!(checks.verdicts.len(), BRANCHES);
        assert!(checks
            .verdicts
            .iter()
            .all(|v| matches!(v, TreeMerge::Merged)));
        assert_eq!(
            merge_trees, 1,
            "expected 1 merge-tree stream spawn for 20 branches: {used:#?}"
        );
    }

    #[test]
    fn dual_reads_waylode_and_legacy_gitpulse_locked_branch_keys() {
        let (_dir, repo) = seeded_repo();
        for name in ["keep-new", "keep-legacy", "delete-me"] {
            git_in(&repo, &["branch", name]);
        }
        git_in(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                LOCKED_BRANCH_CONFIG_KEY,
                "keep-new",
            ],
        );
        git_in(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                LEGACY_LOCKED_BRANCH_CONFIG_KEY,
                "keep-legacy",
            ],
        );
        let refs = locked_in_refs(&repo, &[]).unwrap();
        assert!(refs.contains("refs/heads/keep-new"), "{refs:?}");
        assert!(refs.contains("refs/heads/keep-legacy"), "{refs:?}");
        assert!(!refs.contains("refs/heads/delete-me"), "{refs:?}");
    }

    #[test]
    fn scan_stale_branches_populates_non_standard_refs_without_deleting_backup_or_gitpulse_refs() {
        let (_dir, repo) = seeded_repo();
        let head = rev(&repo, "HEAD").unwrap();
        let non_standard = [
            "refs/backup/old-branch",
            "refs/gitpulse/proposals/0123456789abcdef/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "refs/gitpulse/turns/turn-1",
        ];
        for r in non_standard {
            git_in(&repo, &["update-ref", r, &head]);
        }

        let scan = scan_stale_branches(repo.to_str().unwrap(), &DeadbranchConfig::default())
            .expect("scan_stale_branches");
        let inv = scan
            .non_standard_refs
            .expect("non_standard_refs must be populated");
        assert_eq!(inv.total_refs, 3, "{inv:?}");
        let backup = inv
            .namespaces
            .iter()
            .find(|n| n.namespace == "refs/backup")
            .expect("refs/backup summary");
        assert_eq!(backup.count, 1);
        let gitpulse = inv
            .namespaces
            .iter()
            .find(|n| n.namespace == "refs/gitpulse")
            .expect("refs/gitpulse summary");
        assert_eq!(gitpulse.count, 2);

        // Read-only inventory must never delete any refs/backup/* or refs/gitpulse/* ref.
        for r in non_standard {
            assert_eq!(
                rev(&repo, r).as_deref(),
                Some(head.as_str()),
                "non-standard ref {r} must remain untouched after scan"
            );
        }
    }

    fn fake_stale_branch(name: &str, author: &str, is_remote: bool) -> StaleBranchInfo {
        let short_name = if is_remote {
            name.strip_prefix("origin/").unwrap_or(name).to_string()
        } else {
            name.to_string()
        };
        let full_ref = if is_remote {
            format!("refs/remotes/{name}")
        } else {
            format!("refs/heads/{name}")
        };
        StaleBranchInfo {
            name: name.to_string(),
            full_ref,
            short_name,
            remote_name: is_remote.then(|| "origin".to_string()),
            age_days: 45,
            severity: "moderate".to_string(),
            is_merged: true,
            merged_by_tree: false,
            upstream_gone: false,
            is_remote,
            is_protected: false,
            is_wip: false,
            is_current_or_worktree: false,
            last_commit_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            last_commit_timestamp: 1_700_000_000,
            last_author: author.to_string(),
            last_summary: format!("Commit on {name}"),
        }
    }

    #[test]
    fn scan_counts_exclude_remote_head_and_track_remote_skipped_count() {
        let (_dir, repo) = seeded_repo();
        let head = rev(&repo, "HEAD").unwrap();
        // Seed two local branches and two remote branches plus a remote HEAD symref.
        git_in(&repo, &["branch", "feat/local-a"]);
        git_in(&repo, &["branch", "feat/local-b"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", &head]);
        git_in(
            &repo,
            &["update-ref", "refs/remotes/origin/feat/remote-a", &head],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );

        let local_scan = scan_stale_branches(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: false,
                merged_only: false,
                days_threshold: 0,
                check_squash: false,
                ..Default::default()
            },
        )
        .expect("local scan");
        // Local branches: main, feat/local-a, feat/local-b (3 total).
        assert_eq!(local_scan.total_scanned, 3);
        assert_eq!(local_scan.remote_skipped_count, 2);
        assert!(local_scan.stale_count <= local_scan.total_scanned);
        assert!(local_scan.merged_count <= local_scan.total_scanned);
        assert!(local_scan.squash_merged_count <= local_scan.total_scanned);

        let all_scan = scan_stale_branches(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: true,
                merged_only: false,
                days_threshold: 0,
                check_squash: false,
                ..Default::default()
            },
        )
        .expect("local+remote scan");
        // 3 local + 2 remote (origin/HEAD is excluded).
        assert_eq!(all_scan.total_scanned, 5);
        assert_eq!(all_scan.remote_skipped_count, 0);
        assert!(all_scan.stale_count <= all_scan.total_scanned);
        assert!(all_scan.merged_count <= all_scan.total_scanned);
    }

    #[test]
    fn scan_records_unchecked_squash_count_when_tree_check_cap_is_hit() {
        let (_dir, repo) = seeded_repo();
        // Create MAX_TREE_CHECKS + 3 unmerged non-protected branches with distinct commits.
        let extra = 3usize;
        let total_unmerged = MAX_TREE_CHECKS + extra;
        let base_head = rev(&repo, "HEAD").unwrap();
        for i in 0..total_unmerged {
            let name = format!("feat/cap-{i:03}");
            git_in(&repo, &["checkout", "-b", &name, &base_head]);
            std::fs::write(repo.join(format!("file-{i}.txt")), format!("content {i}")).unwrap();
            git_in(&repo, &["add", "."]);
            git_in(&repo, &["commit", "-m", &format!("commit {i}")]);
        }
        git_in(&repo, &["checkout", "main"]);

        let scan = scan_stale_branches(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: false,
                merged_only: false,
                days_threshold: 0,
                check_squash: true,
                ..Default::default()
            },
        )
        .expect("scan with cap");

        assert_eq!(scan.unchecked_squash_count, extra);
        assert!(
            scan.warnings
                .iter()
                .any(|w| w.contains(&format!("{extra} branch(es)"))),
            "expected truncation warning, got {:?}",
            scan.warnings
        );
    }

    #[test]
    fn session_store_handles_ttl_eviction_capacity_cap_search_and_slicing() {
        let mut store = ScanSessionStore::new(Duration::from_secs(60), 2);
        let t0 = Instant::now();

        let branches = vec![
            fake_stale_branch("feature/alpha", "Elena Rostova", false),
            fake_stale_branch("origin/fix/beta", "Marcus Vance", true),
            fake_stale_branch("chore/gamma", "Elena Rostova", false),
            fake_stale_branch("feature/delta", "Priya Nair", false),
            fake_stale_branch("fix/epsilon", "Sarah Jenkins", false),
        ];

        let id1 = store.insert("/repo/a".to_string(), branches.clone(), t0);
        // Slicing boundaries: page 0 (size 2), page 1 (size 2), page 2 (size 2), past end.
        let p0 = store
            .get_page(&id1, 0, 2, None, t0 + Duration::from_secs(5))
            .unwrap();
        assert_eq!(p0.total_matching, 5);
        assert_eq!(p0.offset, 0);
        assert_eq!(p0.limit, 2);
        assert!(p0.has_more);
        assert_eq!(p0.branches.len(), 2);

        let p1 = store
            .get_page(&id1, 2, 2, None, t0 + Duration::from_secs(10))
            .unwrap();
        assert_eq!(p1.offset, 2);
        assert!(p1.has_more);
        assert_eq!(p1.branches.len(), 2);

        let p2 = store
            .get_page(&id1, 4, 2, None, t0 + Duration::from_secs(15))
            .unwrap();
        assert_eq!(p2.offset, 4);
        assert!(!p2.has_more);
        assert_eq!(p2.branches.len(), 1);

        let past_end = store
            .get_page(&id1, 99, 2, None, t0 + Duration::from_secs(16))
            .unwrap();
        assert_eq!(past_end.offset, 5);
        assert!(!past_end.has_more);
        assert!(past_end.branches.is_empty());

        // Server-side search filtering (case-insensitive on branch name and author).
        let by_author = store
            .get_page(&id1, 0, 10, Some("  elena "), t0 + Duration::from_secs(17))
            .unwrap();
        assert_eq!(by_author.total_matching, 2);
        assert_eq!(by_author.branches.len(), 2);

        let by_name = store
            .get_page(&id1, 0, 10, Some("BETA"), t0 + Duration::from_secs(18))
            .unwrap();
        assert_eq!(by_name.total_matching, 1);
        assert_eq!(by_name.branches[0].name, "origin/fix/beta");

        // Limit clamping (0 -> 1, huge -> MAX_SCAN_PAGE_SIZE).
        let clamped_low = store
            .get_page(&id1, 0, 0, None, t0 + Duration::from_secs(19))
            .unwrap();
        assert_eq!(clamped_low.limit, 1);
        assert_eq!(clamped_low.branches.len(), 1);

        let clamped_high = store
            .get_page(
                &id1,
                0,
                MAX_SCAN_PAGE_SIZE + 50,
                None,
                t0 + Duration::from_secs(20),
            )
            .unwrap();
        assert_eq!(clamped_high.limit, MAX_SCAN_PAGE_SIZE);

        // Capacity cap eviction (max_entries = 2): insert id2 at t0+25, id3 at t0+30 -> id1 (last accessed t0+20) is evicted.
        let id2 = store.insert(
            "/repo/b".to_string(),
            branches.clone(),
            t0 + Duration::from_secs(25),
        );
        let id3 = store.insert(
            "/repo/c".to_string(),
            branches,
            t0 + Duration::from_secs(30),
        );

        let evicted = store
            .get_page(&id1, 0, 10, None, t0 + Duration::from_secs(31))
            .expect_err("oldest session evicted at capacity cap");
        assert_eq!(evicted.kind(), IpcErrorKind::ScanSessionExpired);

        // id2 and id3 still exist at t0+31.
        assert!(store
            .get_page(&id2, 0, 10, None, t0 + Duration::from_secs(31))
            .is_ok());
        assert!(store
            .get_page(&id3, 0, 10, None, t0 + Duration::from_secs(31))
            .is_ok());

        // TTL eviction: past 60s idle from t0+31 -> both expire.
        let expired = store
            .get_page(&id2, 0, 10, None, t0 + Duration::from_secs(95))
            .expect_err("session expired after TTL");
        assert_eq!(expired.kind(), IpcErrorKind::ScanSessionExpired);
    }

    #[test]
    fn paginated_scan_returns_bounded_slice_and_serves_subsequent_pages() {
        let (_dir, repo) = seeded_repo();
        for i in 0..5 {
            git_in(&repo, &["branch", &format!("feat/page-{i}")]);
        }

        let scan = scan_stale_branches_paginated(
            repo.to_str().unwrap(),
            &DeadbranchConfig {
                include_remote: false,
                merged_only: false,
                days_threshold: 0,
                check_squash: false,
                ..Default::default()
            },
            Some(2),
        )
        .expect("paginated scan");

        assert!(!scan.scan_id.is_empty());
        assert_eq!(scan.total_scanned, 6);
        assert_eq!(scan.total_matching, 6);
        assert_eq!(scan.offset, 0);
        assert_eq!(scan.limit, 2);
        assert_eq!(scan.branches.len(), 2);
        assert!(scan.has_more);

        let next = get_scan_page(&scan.scan_id, 2, 2, None).expect("second page");
        assert_eq!(next.branches.len(), 2);
        assert_eq!(next.offset, 2);
        assert!(next.has_more);

        // Invalidation clears the session.
        invalidate_scan_sessions_for_repo(repo.to_str().unwrap());
        let after_invalidation =
            get_scan_page(&scan.scan_id, 0, 2, None).expect_err("invalidated session should error");
        assert_eq!(after_invalidation.kind(), IpcErrorKind::ScanSessionExpired);
    }
}
