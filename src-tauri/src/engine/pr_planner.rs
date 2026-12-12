//! Local-first pull request ref syncing, canonical `git patch-id` clustering,
//! quarantined `git merge-tree` dry-run planning, and fail-closed approval
//! receipt verification.
//!
//! Design invariants:
//! - Strictly local Git operations; zero cloud or GitHub API calls.
//! - `cluster_prs` and `plan_prs` are strictly read-only: they never write
//!   refs, working trees, or repository ODB objects (`plan_prs` runs
//!   `merge-tree` inside [`ObjectQuarantine`]).
//! - No remote PR mutations are executed here; `plan_prs` emits exact `gh`
//!   commands for explicit owner review and approval.
//! - `verify_pr_approval` fails closed on missing, malformed, expired,
//!   action-mismatched, or SHA-mismatched receipts.

use crate::engine::deadbranch::{locked_in_refs, DEFAULT_PROTECTED_BRANCHES};
use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, resolve_git_common_dir, validate_repo_git_safe,
};
use crate::engine::git_reader::compute_default_base;
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Canonical patch-id sentinel for PRs whose diff against merge-base is empty.
pub const EMPTY_PATCH_ID: &str = "0000000000000000000000000000000000000000";

/// Default merge method emitted in dry-run `gh pr merge` commands.
pub const DEFAULT_MERGE_METHOD: &str = "squash";

/// Allowed merge methods for dry-run planning.
pub const ALLOWED_MERGE_METHODS: [&str; 3] = ["merge", "squash", "rebase"];

/// Default local remote name used by `pr sync`.
pub const DEFAULT_REMOTE: &str = "origin";

/// Maximum PR refs inspected in a single local cluster/plan pass.
pub const MAX_PRS_PER_RUN: usize = 256;

/// Subdirectory under `<git-common-dir>/waylode/` storing local owner approval
/// receipts checked by `waylode-hook command-gate`.
pub const PR_APPROVALS_REL_DIR: &str = "waylode/pr-approvals";

const QUARANTINE_BATCH_BUDGET: Duration = Duration::from_secs(30);
const QUARANTINE_PAIR_BUDGET: Duration = Duration::from_secs(10);

/* ── Data types ───────────────────────────────────────────────────────────── */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedPrRef {
    pub pr: u64,
    pub ref_name: String,
    pub head_oid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrSyncReport {
    pub ok: bool,
    pub repo_path: String,
    pub remote: String,
    pub base: String,
    pub synced: Vec<SyncedPrRef>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrEntry {
    pub pr: u64,
    pub ref_name: String,
    pub head_oid: String,
    pub merge_base: Option<String>,
    pub commit_count: usize,
    pub subject: String,
    pub changed_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCluster {
    pub patch_id: String,
    pub canonical_pr: u64,
    pub duplicates: Vec<u64>,
    pub empty_diff: bool,
    pub prs: Vec<PrEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrClusterReport {
    pub ok: bool,
    pub error: String,
    pub repo_path: String,
    pub base: String,
    pub base_oid: String,
    pub total_prs: usize,
    pub unique_clusters: usize,
    pub duplicate_count: usize,
    pub truncated: bool,
    pub clusters: Vec<PrCluster>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPlanItem {
    pub pr: u64,
    pub ref_name: String,
    pub head_oid: String,
    pub subject: String,
    pub patch_id: String,
    /// One of: `ready`, `skip_duplicate`, `skip_empty`, `conflict_with_base`,
    /// `conflict_in_sequence`, `blocked_by_stack`, `unknown`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<u64>,
    pub depends_on: Vec<u64>,
    pub blocks: Vec<u64>,
    pub locked_in: bool,
    pub locked_in_refs: Vec<String>,
    pub conflict_paths: Vec<String>,
    pub conflict_paths_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPlanReport {
    pub ok: bool,
    pub error: String,
    pub repo_path: String,
    pub base: String,
    pub base_oid: String,
    pub method: String,
    pub total_prs: usize,
    pub ready_count: usize,
    pub duplicate_count: usize,
    pub conflict_count: usize,
    pub blocked_count: usize,
    pub locked_in_count: usize,
    pub truncated: bool,
    pub approval_receipt_dir: String,
    pub plan: Vec<PrPlanItem>,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrApprovalReceipt {
    pub pr: u64,
    pub action: String,
    pub head_sha: String,
    pub approved_at_unix: u64,
    pub expires_at_unix: u64,
    #[serde(default)]
    pub approved_by: String,
}

/* ── Helpers ──────────────────────────────────────────────────────────────── */

fn normalize_merge_method(method: Option<&str>) -> Result<&'static str, CommandError> {
    match method
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_MERGE_METHOD)
        .to_ascii_lowercase()
        .as_str()
    {
        "merge" => Ok("merge"),
        "squash" => Ok("squash"),
        "rebase" => Ok("rebase"),
        other => Err(CommandError::plain(format!(
            "invalid merge method {other:?} (expected one of: merge, squash, rebase)"
        ))),
    }
}

fn validate_remote_name(remote: &str) -> Result<&str, CommandError> {
    let trimmed = remote.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c == '\0' || c == '\\')
    {
        return Err(CommandError::plain(format!(
            "invalid remote name {remote:?}"
        )));
    }
    Ok(trimmed)
}

fn validate_base_ref(base: &str) -> Result<&str, CommandError> {
    let trimmed = base.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
    {
        return Err(CommandError::plain(format!("invalid base ref {base:?}")));
    }
    Ok(trimmed)
}

fn default_base_name(repo: &Path) -> Result<String, CommandError> {
    let default = compute_default_base(repo).checked()?;
    Ok(default
        .base
        .map(|(name, _oid)| name)
        .unwrap_or_else(|| "HEAD".to_string()))
}

fn resolve_base(repo: &Path, base: Option<&str>) -> Result<(String, String), CommandError> {
    let base_name = match base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_base_ref(explicit)?.to_string(),
        None => default_base_name(repo)?,
    };
    let verify_spec = format!("{base_name}^{{commit}}");
    let oid = git_text(repo, &["rev-parse", "--verify", &verify_spec])
        .map(|s| s.trim().to_string())
        .map_err(|_| {
            CommandError::plain(format!(
                "base ref {base_name:?} could not be resolved to a local commit"
            ))
        })?;
    if !is_full_oid(&oid) {
        return Err(CommandError::plain(format!(
            "base ref {base_name:?} resolved to non-OID {oid:?}"
        )));
    }
    Ok((base_name, oid))
}

#[derive(Debug, Clone)]
struct LocalPrRef {
    pr: u64,
    ref_name: String,
    head_oid: String,
}

fn parse_pr_number_from_ref(ref_name: &str) -> Option<u64> {
    if let Some(rest) = ref_name.strip_prefix("refs/remotes/pr/") {
        return rest.parse::<u64>().ok().filter(|&n| n > 0);
    }
    if let Some(rest) = ref_name.strip_prefix("refs/pull/") {
        if let Some(num) = rest.strip_suffix("/head") {
            return num.parse::<u64>().ok().filter(|&n| n > 0);
        }
    }
    None
}

/// Discovers locally fetched PR head refs (`refs/remotes/pr/<n>` preferred,
/// falling back to `refs/pull/<n>/head`) in deterministic ascending PR order.
fn discover_local_pr_refs(
    repo: &Path,
    pr_filter: Option<&[u64]>,
) -> Result<(Vec<LocalPrRef>, bool), CommandError> {
    let output = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes/pr/",
            "refs/pull/",
        ],
    )?;

    let filter_set: Option<HashSet<u64>> = pr_filter
        .filter(|s| !s.is_empty())
        .map(|s| s.iter().copied().collect());

    let mut by_pr: BTreeMap<u64, LocalPrRef> = BTreeMap::new();
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let (Some(ref_name), Some(oid)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !is_full_oid(oid) {
            continue;
        }
        let Some(pr) = parse_pr_number_from_ref(ref_name) else {
            continue;
        };
        if let Some(ref allowed) = filter_set {
            if !allowed.contains(&pr) {
                continue;
            }
        }
        let is_preferred = ref_name.starts_with("refs/remotes/pr/");
        match by_pr.get(&pr) {
            Some(existing)
                if existing.ref_name.starts_with("refs/remotes/pr/") && !is_preferred =>
            {
                // Keep refs/remotes/pr/<n> over refs/pull/<n>/head.
            }
            _ => {
                by_pr.insert(
                    pr,
                    LocalPrRef {
                        pr,
                        ref_name: ref_name.to_string(),
                        head_oid: oid.to_string(),
                    },
                );
            }
        }
    }

    let truncated = by_pr.len() > MAX_PRS_PER_RUN;
    let refs = by_pr.into_values().take(MAX_PRS_PER_RUN).collect();
    Ok((refs, truncated))
}

fn compute_canonical_patch_id(
    repo: &Path,
    merge_base: &str,
    head_oid: &str,
) -> Result<(String, bool), CommandError> {
    let diff = git_captured(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            merge_base,
            head_oid,
        ],
    )?;
    if !diff.success || diff.incomplete.is_some() {
        return Err(CommandError::plain(format!(
            "git diff failed for {merge_base}..{head_oid}: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        )));
    }
    if diff.stdout.is_empty() {
        return Ok((EMPTY_PATCH_ID.to_string(), true));
    }

    let pid_run = git_captured_with_stdin(repo, &["patch-id", "--stable"], &diff.stdout)?;
    if !pid_run.success || pid_run.incomplete.is_some() {
        return Err(CommandError::plain(format!(
            "git patch-id failed for {merge_base}..{head_oid}: {}",
            String::from_utf8_lossy(&pid_run.stderr).trim()
        )));
    }
    let out = String::from_utf8_lossy(&pid_run.stdout);
    let patch_id = out
        .split_whitespace()
        .next()
        .unwrap_or(EMPTY_PATCH_ID)
        .to_string();
    if patch_id == EMPTY_PATCH_ID {
        Ok((patch_id, true))
    } else {
        Ok((patch_id, false))
    }
}

fn inspect_pr_entry(
    repo: &Path,
    base_oid: &str,
    pr_ref: &LocalPrRef,
) -> (PrEntry, Option<(String, bool)>) {
    let subject = git_text(repo, &["log", "-1", "--format=%s", &pr_ref.head_oid])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let merge_base = match git_text(repo, &["merge-base", base_oid, &pr_ref.head_oid]) {
        Ok(mb) => {
            let trimmed = mb.trim().to_string();
            if is_full_oid(&trimmed) {
                Some(trimmed)
            } else {
                None
            }
        }
        Err(_) => None,
    };

    let Some(mb) = merge_base else {
        return (
            PrEntry {
                pr: pr_ref.pr,
                ref_name: pr_ref.ref_name.clone(),
                head_oid: pr_ref.head_oid.clone(),
                merge_base: None,
                commit_count: 0,
                subject,
                changed_files: Vec::new(),
                error: Some("unrelated histories: no merge-base with target base".to_string()),
            },
            None,
        );
    };

    let range = format!("{mb}..{}", pr_ref.head_oid);
    let commit_count = git_text(repo, &["rev-list", "--count", &range])
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);

    let mut changed_files: Vec<String> = git_text(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            &mb,
            &pr_ref.head_oid,
        ],
    )
    .map(|s| {
        s.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default();
    changed_files.sort();

    match compute_canonical_patch_id(repo, &mb, &pr_ref.head_oid) {
        Ok((patch_id, empty_diff)) => (
            PrEntry {
                pr: pr_ref.pr,
                ref_name: pr_ref.ref_name.clone(),
                head_oid: pr_ref.head_oid.clone(),
                merge_base: Some(mb),
                commit_count,
                subject,
                changed_files,
                error: None,
            },
            Some((patch_id, empty_diff)),
        ),
        Err(err) => (
            PrEntry {
                pr: pr_ref.pr,
                ref_name: pr_ref.ref_name.clone(),
                head_oid: pr_ref.head_oid.clone(),
                merge_base: Some(mb),
                commit_count,
                subject,
                changed_files,
                error: Some(err.message().to_string()),
            },
            None,
        ),
    }
}

/* ── Public API: sync, cluster, plan ──────────────────────────────────────── */

/// Fetches PR head refs locally from `remote` (`refs/pull/<n>/head` ->
/// `refs/remotes/pr/<n>`) without mutating remote state or the working tree.
pub fn sync_pr_refs(
    repo_path: &str,
    remote: Option<&str>,
    prs: Option<&[u64]>,
    base: Option<&str>,
) -> Result<PrSyncReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let remote_name = validate_remote_name(remote.unwrap_or(DEFAULT_REMOTE))?;
    let base_name = match base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_base_ref(explicit)?.to_string(),
        None => default_base_name(&repo)?,
    };

    let mut errors = Vec::new();

    match prs.filter(|list| !list.is_empty()) {
        Some(pr_list) => {
            let mut sorted: Vec<u64> = pr_list.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            for &pr in &sorted {
                if pr == 0 {
                    errors.push("PR number must be >= 1".to_string());
                    continue;
                }
                let refspec = format!("+refs/pull/{pr}/head:refs/remotes/pr/{pr}");
                let run = git_captured(&repo, &["fetch", "--no-tags", remote_name, &refspec])?;
                if !run.success {
                    let msg = String::from_utf8_lossy(&run.stderr).trim().to_string();
                    errors.push(format!("PR #{pr}: {msg}"));
                }
            }
        }
        None => {
            let refspec = "+refs/pull/*/head:refs/remotes/pr/*";
            let run = git_captured(&repo, &["fetch", "--no-tags", remote_name, refspec])?;
            if !run.success {
                let msg = String::from_utf8_lossy(&run.stderr).trim().to_string();
                errors.push(format!("wildcard fetch from {remote_name} failed: {msg}"));
            }
        }
    }

    let (discovered, _) = discover_local_pr_refs(&repo, prs)?;
    let synced = discovered
        .into_iter()
        .map(|r| SyncedPrRef {
            pr: r.pr,
            ref_name: r.ref_name,
            head_oid: r.head_oid,
        })
        .collect();

    Ok(PrSyncReport {
        ok: errors.is_empty(),
        repo_path: repo.to_string_lossy().to_string(),
        remote: remote_name.to_string(),
        base: base_name,
        synced,
        errors,
    })
}

/// Clusters locally fetched pull requests by canonical `git patch-id --stable`.
/// Strictly read-only: never writes refs, working tree, or ODB objects.
pub fn cluster_prs(
    repo_path: &str,
    base: Option<&str>,
    prs: Option<&[u64]>,
) -> Result<PrClusterReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let (base_name, base_oid) = resolve_base(&repo, base)?;
    let (pr_refs, truncated) = discover_local_pr_refs(&repo, prs)?;

    let mut grouped: BTreeMap<String, (bool, Vec<PrEntry>)> = BTreeMap::new();
    let mut unclustered_errors = Vec::new();

    for pr_ref in &pr_refs {
        let (entry, maybe_pid) = inspect_pr_entry(&repo, &base_oid, pr_ref);
        match maybe_pid {
            Some((patch_id, empty_diff)) => {
                grouped
                    .entry(patch_id)
                    .and_modify(|(empty, list)| {
                        *empty = *empty && empty_diff;
                        list.push(entry.clone());
                    })
                    .or_insert_with(|| (empty_diff, vec![entry]));
            }
            None => {
                // Keep errored PRs in their own deterministic singleton cluster keyed by head_oid.
                let synthetic_key = format!("error:{}", entry.head_oid);
                if let Some(ref e) = entry.error {
                    unclustered_errors.push(format!("PR #{}: {e}", entry.pr));
                }
                grouped
                    .entry(synthetic_key)
                    .or_insert_with(|| (false, Vec::new()))
                    .1
                    .push(entry);
            }
        }
    }

    let mut clusters: Vec<PrCluster> = grouped
        .into_iter()
        .map(|(patch_id, (empty_diff, mut entries))| {
            entries.sort_by_key(|e| e.pr);
            let canonical_pr = entries[0].pr;
            let duplicates = entries.iter().skip(1).map(|e| e.pr).collect();
            PrCluster {
                patch_id,
                canonical_pr,
                duplicates,
                empty_diff,
                prs: entries,
            }
        })
        .collect();

    // Deterministic ordering: oldest canonical PR first, then patch_id.
    clusters.sort_by(|a, b| {
        a.canonical_pr
            .cmp(&b.canonical_pr)
            .then_with(|| a.patch_id.cmp(&b.patch_id))
    });

    let total_prs = pr_refs.len();
    let unique_clusters = clusters.len();
    let duplicate_count: usize = clusters.iter().map(|c| c.duplicates.len()).sum();

    Ok(PrClusterReport {
        ok: unclustered_errors.is_empty(),
        error: unclustered_errors.join("; "),
        repo_path: repo.to_string_lossy().to_string(),
        base: base_name,
        base_oid,
        total_prs,
        unique_clusters,
        duplicate_count,
        truncated,
        clusters,
    })
}

fn collect_locked_in_oids(repo: &Path) -> HashMap<String, Vec<String>> {
    let remotes: Vec<String> = git_text(repo, &["remote"])
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut locked_names: HashSet<String> = locked_in_refs(repo, &remotes).unwrap_or_default();
    for protected in DEFAULT_PROTECTED_BRANCHES {
        locked_names.insert(format!("refs/heads/{protected}"));
        for remote in &remotes {
            locked_names.insert(format!("refs/remotes/{remote}/{protected}"));
        }
    }

    let mut by_oid: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(output) = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads/",
            "refs/remotes/",
        ],
    ) {
        for line in output.lines() {
            let mut parts = line.split_whitespace();
            let (Some(ref_name), Some(oid)) = (parts.next(), parts.next()) else {
                continue;
            };
            if locked_names.contains(ref_name) && is_full_oid(oid) {
                by_oid
                    .entry(oid.to_string())
                    .or_default()
                    .push(ref_name.to_string());
            }
        }
    }
    for refs in by_oid.values_mut() {
        refs.sort();
        refs.dedup();
    }
    by_oid
}

fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    if ancestor == descendant {
        return false;
    }
    git_captured(repo, &["merge-base", "--is-ancestor", ancestor, descendant])
        .map(|r| r.success && r.status_code == 0)
        .unwrap_or(false)
}

/// Computes a deterministic dry-run merge plan for locally fetched pull
/// requests, detecting duplicates, stack dependencies, locked-in branches, and
/// individual/sequential merge conflicts using [`ObjectQuarantine`].
/// Strictly read-only: never mutates refs, working trees, or repository ODB.
pub fn plan_prs(
    repo_path: &str,
    base: Option<&str>,
    prs: Option<&[u64]>,
    method: Option<&str>,
) -> Result<PrPlanReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let method_str = normalize_merge_method(method)?;
    let cluster_report = cluster_prs(repo_path, base, prs)?;
    let common_dir = resolve_git_common_dir(&repo)?;
    let receipt_dir = common_dir
        .join(PR_APPROVALS_REL_DIR)
        .to_string_lossy()
        .to_string();

    let locked_by_oid = collect_locked_in_oids(&repo);

    // Separate canonical PRs from duplicates and empty diffs.
    #[derive(Clone)]
    struct CanonicalMeta {
        entry: PrEntry,
        patch_id: String,
        empty_diff: bool,
        locked_refs: Vec<String>,
    }

    let mut canonicals: Vec<CanonicalMeta> = Vec::new();
    let mut duplicate_items: Vec<PrPlanItem> = Vec::new();

    for cluster in &cluster_report.clusters {
        let Some(first) = cluster.prs.first() else {
            continue;
        };
        let locked_refs = locked_by_oid
            .get(&first.head_oid)
            .cloned()
            .unwrap_or_default();
        canonicals.push(CanonicalMeta {
            entry: first.clone(),
            patch_id: cluster.patch_id.clone(),
            empty_diff: cluster.empty_diff,
            locked_refs,
        });

        let short_pid: String = cluster.patch_id.chars().take(12).collect();
        for dup in cluster.prs.iter().skip(1) {
            let dup_locked = locked_by_oid
                .get(&dup.head_oid)
                .cloned()
                .unwrap_or_default();
            duplicate_items.push(PrPlanItem {
                pr: dup.pr,
                ref_name: dup.ref_name.clone(),
                head_oid: dup.head_oid.clone(),
                subject: dup.subject.clone(),
                patch_id: cluster.patch_id.clone(),
                status: "skip_duplicate".to_string(),
                order: None,
                duplicate_of: Some(cluster.canonical_pr),
                depends_on: Vec::new(),
                blocks: Vec::new(),
                locked_in: !dup_locked.is_empty(),
                locked_in_refs: dup_locked,
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: Some(format!(
                    "duplicate of PR #{} (canonical patch-id {short_pid})",
                    cluster.canonical_pr
                )),
                planned_command: Some(format!(
                    "gh pr close {} --comment \"Duplicate of #{} (canonical patch-id {short_pid})\"",
                    dup.pr, cluster.canonical_pr
                )),
            });
        }
    }

    // Detect stack dependencies among non-empty canonical PRs:
    // If A.head_oid is an ancestor of B.head_oid, B depends on A.
    let mut depends_on: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut blocks: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut in_degree: HashMap<u64, usize> = HashMap::new();
    for meta in &canonicals {
        depends_on.insert(meta.entry.pr, Vec::new());
        blocks.insert(meta.entry.pr, Vec::new());
        in_degree.insert(meta.entry.pr, 0);
    }

    for a in &canonicals {
        if a.empty_diff || a.entry.error.is_some() {
            continue;
        }
        for b in &canonicals {
            if a.entry.pr == b.entry.pr || b.empty_diff || b.entry.error.is_some() {
                continue;
            }
            if is_ancestor(&repo, &a.entry.head_oid, &b.entry.head_oid) {
                depends_on.entry(b.entry.pr).or_default().push(a.entry.pr);
                blocks.entry(a.entry.pr).or_default().push(b.entry.pr);
                *in_degree.entry(b.entry.pr).or_default() += 1;
            }
        }
    }
    for deps in depends_on.values_mut() {
        deps.sort_unstable();
        deps.dedup();
    }
    for blks in blocks.values_mut() {
        blks.sort_unstable();
        blks.dedup();
    }

    // Deterministic topological sort (stacks bottom-first, then oldest PR number).
    let by_pr: HashMap<u64, CanonicalMeta> =
        canonicals.iter().map(|m| (m.entry.pr, m.clone())).collect();
    let mut ready_queue: BTreeSet<u64> = in_degree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(&pr, _)| pr)
        .collect();
    let mut ordered_prs: Vec<u64> = Vec::with_capacity(canonicals.len());
    let mut remaining_deg = in_degree;
    while let Some(&pr) = ready_queue.iter().next() {
        ready_queue.remove(&pr);
        ordered_prs.push(pr);
        if let Some(dependents) = blocks.get(&pr) {
            for &dep in dependents {
                if let Some(deg) = remaining_deg.get_mut(&dep) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready_queue.insert(dep);
                    }
                }
            }
        }
    }
    // Append any remaining PRs deterministically if a cycle ever occurred.
    let seen: HashSet<u64> = ordered_prs.iter().copied().collect();
    let mut leftovers: Vec<u64> = canonicals
        .iter()
        .map(|m| m.entry.pr)
        .filter(|pr| !seen.contains(pr))
        .collect();
    leftovers.sort_unstable();
    ordered_prs.extend(leftovers);

    // Run quarantined merge-tree checks.
    let quarantine_err = refuse_partial_clone(&repo)
        .err()
        .map(|e| e.message().to_string());
    let mut quarantine_stream = if quarantine_err.is_none() {
        ObjectQuarantine::open_stream(&repo, Instant::now() + QUARANTINE_BATCH_BUDGET)
            .map_err(|e| e.to_string())
    } else {
        Err(quarantine_err.clone().unwrap_or_default())
    };

    let mut plan_items: Vec<PrPlanItem> = Vec::new();
    let mut ready_set: HashSet<u64> = HashSet::new();
    let mut accumulated_tree = cluster_report.base_oid.clone();
    let mut next_order = 1usize;

    for pr in ordered_prs {
        let meta = &by_pr[&pr];
        let deps = depends_on.get(&pr).cloned().unwrap_or_default();
        let blks = blocks.get(&pr).cloned().unwrap_or_default();
        let locked_in = !meta.locked_refs.is_empty();

        if let Some(ref err) = meta.entry.error {
            plan_items.push(PrPlanItem {
                pr,
                ref_name: meta.entry.ref_name.clone(),
                head_oid: meta.entry.head_oid.clone(),
                subject: meta.entry.subject.clone(),
                patch_id: meta.patch_id.clone(),
                status: "unknown".to_string(),
                order: None,
                duplicate_of: None,
                depends_on: deps,
                blocks: blks,
                locked_in,
                locked_in_refs: meta.locked_refs.clone(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: Some(err.clone()),
                planned_command: None,
            });
            continue;
        }

        if meta.empty_diff {
            plan_items.push(PrPlanItem {
                pr,
                ref_name: meta.entry.ref_name.clone(),
                head_oid: meta.entry.head_oid.clone(),
                subject: meta.entry.subject.clone(),
                patch_id: meta.patch_id.clone(),
                status: "skip_empty".to_string(),
                order: None,
                duplicate_of: None,
                depends_on: deps,
                blocks: blks,
                locked_in,
                locked_in_refs: meta.locked_refs.clone(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: Some(format!(
                    "diff against {} is empty (already integrated or zero changes)",
                    cluster_report.base
                )),
                planned_command: None,
            });
            continue;
        }

        // Check stack prerequisites first.
        let unready_deps: Vec<u64> = deps
            .iter()
            .copied()
            .filter(|d| !ready_set.contains(d))
            .collect();
        if !unready_deps.is_empty() {
            let names: Vec<String> = unready_deps.iter().map(|d| format!("#{d}")).collect();
            plan_items.push(PrPlanItem {
                pr,
                ref_name: meta.entry.ref_name.clone(),
                head_oid: meta.entry.head_oid.clone(),
                subject: meta.entry.subject.clone(),
                patch_id: meta.patch_id.clone(),
                status: "blocked_by_stack".to_string(),
                order: None,
                duplicate_of: None,
                depends_on: deps,
                blocks: blks,
                locked_in,
                locked_in_refs: meta.locked_refs.clone(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: Some(format!(
                    "stacked on unready base PR(s): {}",
                    names.join(", ")
                )),
                planned_command: None,
            });
            continue;
        }

        match quarantine_stream.as_mut() {
            Err(qerr) => {
                plan_items.push(PrPlanItem {
                    pr,
                    ref_name: meta.entry.ref_name.clone(),
                    head_oid: meta.entry.head_oid.clone(),
                    subject: meta.entry.subject.clone(),
                    patch_id: meta.patch_id.clone(),
                    status: "unknown".to_string(),
                    order: None,
                    duplicate_of: None,
                    depends_on: deps,
                    blocks: blks,
                    locked_in,
                    locked_in_refs: meta.locked_refs.clone(),
                    conflict_paths: Vec::new(),
                    conflict_paths_total: 0,
                    reason: Some(format!("quarantined merge-tree unavailable: {qerr}")),
                    planned_command: None,
                });
            }
            Ok(stream) => {
                let pair_deadline = Instant::now() + QUARANTINE_PAIR_BUDGET;
                // 1) Check individually against base.
                match stream.merge_tree_until(
                    &cluster_report.base_oid,
                    &meta.entry.head_oid,
                    pair_deadline,
                ) {
                    Ok(MergeOutcome::Conflicted {
                        paths, paths_total, ..
                    }) => {
                        plan_items.push(PrPlanItem {
                            pr,
                            ref_name: meta.entry.ref_name.clone(),
                            head_oid: meta.entry.head_oid.clone(),
                            subject: meta.entry.subject.clone(),
                            patch_id: meta.patch_id.clone(),
                            status: "conflict_with_base".to_string(),
                            order: None,
                            duplicate_of: None,
                            depends_on: deps,
                            blocks: blks,
                            locked_in,
                            locked_in_refs: meta.locked_refs.clone(),
                            conflict_paths: paths,
                            conflict_paths_total: paths_total,
                            reason: Some(format!(
                                "conflicts with base {} ({paths_total} path(s))",
                                cluster_report.base
                            )),
                            planned_command: None,
                        });
                        continue;
                    }
                    Err(err) => {
                        plan_items.push(PrPlanItem {
                            pr,
                            ref_name: meta.entry.ref_name.clone(),
                            head_oid: meta.entry.head_oid.clone(),
                            subject: meta.entry.subject.clone(),
                            patch_id: meta.patch_id.clone(),
                            status: "unknown".to_string(),
                            order: None,
                            duplicate_of: None,
                            depends_on: deps,
                            blocks: blks,
                            locked_in,
                            locked_in_refs: meta.locked_refs.clone(),
                            conflict_paths: Vec::new(),
                            conflict_paths_total: 0,
                            reason: Some(format_quarantine_err(&err)),
                            planned_command: None,
                        });
                        continue;
                    }
                    Ok(MergeOutcome::Clean { tree: base_tree }) => {
                        // 2) Simulate sequential merge onto accumulated tree.
                        let seq_outcome = if accumulated_tree == cluster_report.base_oid {
                            Ok(MergeOutcome::Clean { tree: base_tree })
                        } else {
                            let seq_deadline = Instant::now() + QUARANTINE_PAIR_BUDGET;
                            stream.merge_tree_with_base(
                                Some(&cluster_report.base_oid),
                                &accumulated_tree,
                                &meta.entry.head_oid,
                                seq_deadline,
                            )
                        };

                        match seq_outcome {
                            Ok(MergeOutcome::Clean { tree }) => {
                                accumulated_tree = tree;
                                ready_set.insert(pr);
                                let order = next_order;
                                next_order += 1;
                                let reason = if locked_in {
                                    Some(format!(
                                        "head matches locked-in ref(s): {} — do not delete branch on merge",
                                        meta.locked_refs.join(", ")
                                    ))
                                } else {
                                    None
                                };
                                plan_items.push(PrPlanItem {
                                    pr,
                                    ref_name: meta.entry.ref_name.clone(),
                                    head_oid: meta.entry.head_oid.clone(),
                                    subject: meta.entry.subject.clone(),
                                    patch_id: meta.patch_id.clone(),
                                    status: "ready".to_string(),
                                    order: Some(order),
                                    duplicate_of: None,
                                    depends_on: deps,
                                    blocks: blks,
                                    locked_in,
                                    locked_in_refs: meta.locked_refs.clone(),
                                    conflict_paths: Vec::new(),
                                    conflict_paths_total: 0,
                                    reason,
                                    planned_command: Some(format!(
                                        "gh pr merge {pr} --{method_str} --match-head-commit {}",
                                        meta.entry.head_oid
                                    )),
                                });
                            }
                            Ok(MergeOutcome::Conflicted {
                                paths, paths_total, ..
                            }) => {
                                plan_items.push(PrPlanItem {
                                    pr,
                                    ref_name: meta.entry.ref_name.clone(),
                                    head_oid: meta.entry.head_oid.clone(),
                                    subject: meta.entry.subject.clone(),
                                    patch_id: meta.patch_id.clone(),
                                    status: "conflict_in_sequence".to_string(),
                                    order: None,
                                    duplicate_of: None,
                                    depends_on: deps,
                                    blocks: blks,
                                    locked_in,
                                    locked_in_refs: meta.locked_refs.clone(),
                                    conflict_paths: paths,
                                    conflict_paths_total: paths_total,
                                    reason: Some(format!(
                                        "clean against {}, but conflicts with earlier PRs in merge order ({paths_total} path(s))",
                                        cluster_report.base
                                    )),
                                    planned_command: None,
                                });
                            }
                            Err(err) => {
                                plan_items.push(PrPlanItem {
                                    pr,
                                    ref_name: meta.entry.ref_name.clone(),
                                    head_oid: meta.entry.head_oid.clone(),
                                    subject: meta.entry.subject.clone(),
                                    patch_id: meta.patch_id.clone(),
                                    status: "unknown".to_string(),
                                    order: None,
                                    duplicate_of: None,
                                    depends_on: deps,
                                    blocks: blks,
                                    locked_in,
                                    locked_in_refs: meta.locked_refs.clone(),
                                    conflict_paths: Vec::new(),
                                    conflict_paths_total: 0,
                                    reason: Some(format_quarantine_err(&err)),
                                    planned_command: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    duplicate_items.sort_by_key(|item| item.pr);
    plan_items.extend(duplicate_items);

    let commands: Vec<String> = plan_items
        .iter()
        .filter_map(|item| item.planned_command.clone())
        .collect();

    let ready_count = plan_items.iter().filter(|i| i.status == "ready").count();
    let duplicate_count = plan_items
        .iter()
        .filter(|i| i.status == "skip_duplicate")
        .count();
    let conflict_count = plan_items
        .iter()
        .filter(|i| i.status == "conflict_with_base" || i.status == "conflict_in_sequence")
        .count();
    let blocked_count = plan_items
        .iter()
        .filter(|i| i.status == "blocked_by_stack")
        .count();
    let locked_in_count = plan_items.iter().filter(|i| i.locked_in).count();

    let plan_error = if let Some(qerr) = quarantine_err {
        qerr
    } else {
        cluster_report.error
    };

    Ok(PrPlanReport {
        ok: plan_error.is_empty(),
        error: plan_error,
        repo_path: cluster_report.repo_path,
        base: cluster_report.base,
        base_oid: cluster_report.base_oid,
        method: method_str.to_string(),
        total_prs: cluster_report.total_prs,
        ready_count,
        duplicate_count,
        conflict_count,
        blocked_count,
        locked_in_count,
        truncated: cluster_report.truncated,
        approval_receipt_dir: receipt_dir,
        plan: plan_items,
        commands,
    })
}

fn format_quarantine_err(err: &QuarantineError) -> String {
    err.to_string()
}

/* ── Local approval receipt verification (used by waylode-hook) ───────────── */

/// Returns the canonical path to the local owner approval receipt for `pr`.
pub fn approval_receipt_path(git_common_dir: &Path, pr: u64) -> PathBuf {
    git_common_dir
        .join(PR_APPROVALS_REL_DIR)
        .join(format!("pr-{pr}.json"))
}

/// Resolves the locally fetched PR head OID (`refs/remotes/pr/<n>` or
/// `refs/pull/<n>/head`), if present.
pub fn resolve_local_pr_head_oid(repo: &Path, pr: u64) -> Option<String> {
    for ref_name in [
        format!("refs/remotes/pr/{pr}"),
        format!("refs/pull/{pr}/head"),
    ] {
        if let Ok(oid) = git_text(repo, &["rev-parse", "--verify", &ref_name]) {
            let trimmed = oid.trim();
            if is_full_oid(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Current unix timestamp in seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Fail-closed verification of a local PR mutation approval receipt.
///
/// Requires:
/// 1. `<git-common-dir>/waylode/pr-approvals/pr-<pr>.json` exists and parses cleanly.
/// 2. `receipt.pr == pr` and `receipt.action == action` (`"merge"` or `"close"`).
/// 3. `receipt.head_sha` is a full 40-char hex OID.
/// 4. `receipt.expires_at_unix > now_unix` and `receipt.expires_at_unix > receipt.approved_at_unix`.
/// 5. If `match_head_commit` was passed on the command line, it matches `receipt.head_sha`.
/// 6. If a local PR ref exists (`refs/remotes/pr/<pr>` or `refs/pull/<pr>/head`), its OID
///    matches `receipt.head_sha`.
/// 7. At least one head-SHA binding (`match_head_commit` or local PR ref) verified `receipt.head_sha`.
pub fn verify_pr_approval(
    repo: &Path,
    pr: u64,
    action: &str,
    match_head_commit: Option<&str>,
    now_unix: u64,
) -> Result<PrApprovalReceipt, String> {
    let common_dir = resolve_git_common_dir(repo)
        .map_err(|e| format!("could not resolve git common directory: {}", e.message()))?;
    let path = approval_receipt_path(&common_dir, pr);
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        format!(
            "missing local approval receipt for PR #{pr} ({action}) at {}",
            path.display()
        )
    })?;
    let receipt: PrApprovalReceipt = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid local approval receipt at {}: {e}", path.display()))?;

    if receipt.pr != pr {
        return Err(format!(
            "approval receipt PR mismatch: file is for PR #{pr}, receipt states PR #{}",
            receipt.pr
        ));
    }
    if !receipt.action.eq_ignore_ascii_case(action) {
        return Err(format!(
            "approval receipt action mismatch for PR #{pr}: expected {action:?}, found {:?}",
            receipt.action
        ));
    }
    if !is_full_oid(&receipt.head_sha) {
        return Err(format!(
            "approval receipt for PR #{pr} has invalid head_sha {:?}",
            receipt.head_sha
        ));
    }
    if receipt.expires_at_unix <= receipt.approved_at_unix || receipt.expires_at_unix <= now_unix {
        return Err(format!(
            "approval receipt for PR #{pr} ({action}) has expired (expires_at_unix={}, now={now_unix})",
            receipt.expires_at_unix
        ));
    }

    let mut sha_verified = false;
    if let Some(cmd_sha) = match_head_commit {
        let trimmed = cmd_sha.trim();
        if !trimmed.eq_ignore_ascii_case(&receipt.head_sha) {
            return Err(format!(
                "approval receipt head SHA mismatch for PR #{pr}: command pins {trimmed}, receipt approves {}",
                receipt.head_sha
            ));
        }
        sha_verified = true;
    }

    if let Some(local_oid) = resolve_local_pr_head_oid(repo, pr) {
        if !local_oid.eq_ignore_ascii_case(&receipt.head_sha) {
            return Err(format!(
                "approval receipt for PR #{pr} is stale: local PR ref is at {local_oid}, receipt approves {}",
                receipt.head_sha
            ));
        }
        sha_verified = true;
    }

    if !sha_verified {
        return Err(format!(
            "cannot verify head SHA for PR #{pr}: pass --match-head-commit {} or sync local PR ref (refs/remotes/pr/{pr})",
            receipt.head_sha
        ));
    }

    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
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

    fn init_repo_with_bare_remote() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bare = tmp.path().join("remote.git");
        let work = tmp.path().join("repo");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(work.join("README.md"), "base\n").unwrap();
        run_git(&work, &["add", "README.md"]);
        run_git(&work, &["commit", "-m", "initial commit"]);
        run_git(&work, &["push", "-u", "origin", "main"]);
        (tmp, bare, work)
    }

    fn make_pr_commit(
        work: &Path,
        bare: &Path,
        base_ref: &str,
        file: &str,
        content: &str,
        msg: &str,
        pr_num: u64,
    ) -> String {
        run_git(work, &["checkout", "--detach", base_ref]);
        std::fs::write(work.join(file), content).unwrap();
        run_git(work, &["add", file]);
        run_git(work, &["commit", "-m", msg]);
        let oid = run_git(work, &["rev-parse", "HEAD"]);
        run_git(
            work,
            &[
                "push",
                bare.to_str().unwrap(),
                &format!("{oid}:refs/pull/{pr_num}/head"),
            ],
        );
        run_git(work, &["checkout", "main"]);
        oid
    }

    #[test]
    fn sync_cluster_and_plan_detect_duplicates_stacks_conflicts_and_locked_branches() {
        let (_tmp, bare, work) = init_repo_with_bare_remote();
        let repo_str = work.to_str().unwrap();

        // PR #10: adds alpha.txt
        let pr10 = make_pr_commit(
            &work,
            &bare,
            "main",
            "alpha.txt",
            "alpha\n",
            "Add alpha",
            10,
        );
        // PR #12: duplicate patch of PR #10 with different commit message / SHA
        let pr12 = make_pr_commit(
            &work,
            &bare,
            "main",
            "alpha.txt",
            "alpha\n",
            "Add alpha (duplicate)",
            12,
        );
        assert_ne!(pr10, pr12);

        // PR #11: stacked on top of PR #10, adds beta.txt
        let pr11 = make_pr_commit(&work, &bare, &pr10, "beta.txt", "beta\n", "Add beta", 11);

        // PR #13: conflicts with PR #10 on alpha.txt
        let _pr13 = make_pr_commit(
            &work,
            &bare,
            "main",
            "alpha.txt",
            "conflicting alpha\n",
            "Conflicting alpha",
            13,
        );

        // Mark PR #11's commit as a locked-in branch (`archive/beta`)
        run_git(&work, &["branch", "archive/beta", &pr11]);

        // 1. Sync PR refs locally from bare remote
        let sync = sync_pr_refs(repo_str, Some("origin"), None, Some("main")).expect("sync");
        assert!(sync.ok, "sync errors: {:?}", sync.errors);
        assert_eq!(sync.synced.len(), 4);

        // 2. Cluster locally using canonical git patch-id
        let clustered = cluster_prs(repo_str, Some("main"), None).expect("cluster");
        assert!(clustered.ok);
        assert_eq!(clustered.total_prs, 4);
        assert_eq!(clustered.unique_clusters, 3);
        assert_eq!(clustered.duplicate_count, 1);

        let alpha_cluster = clustered
            .clusters
            .iter()
            .find(|c| c.canonical_pr == 10)
            .expect("PR 10 cluster");
        assert_eq!(alpha_cluster.duplicates, vec![12]);

        // Deterministic across repeated runs
        let clustered_again = cluster_prs(repo_str, Some("main"), None).expect("cluster 2");
        assert_eq!(
            serde_json::to_string(&clustered).unwrap(),
            serde_json::to_string(&clustered_again).unwrap()
        );

        // 3. Dry-run plan: checks stack ordering, conflicts, duplicates, locked-in branches
        let planned = plan_prs(repo_str, Some("main"), None, Some("squash")).expect("plan");
        assert!(planned.ok, "plan error: {}", planned.error);
        assert_eq!(planned.ready_count, 2); // PR #10 then PR #11
        assert_eq!(planned.duplicate_count, 1); // PR #12
        assert_eq!(planned.conflict_count, 1); // PR #13 conflicts in sequence with PR #10
        assert_eq!(planned.locked_in_count, 1); // PR #11 matches archive/beta

        let item10 = planned.plan.iter().find(|i| i.pr == 10).unwrap();
        assert_eq!(item10.status, "ready");
        assert_eq!(item10.order, Some(1));
        assert_eq!(item10.blocks, vec![11]);
        assert_eq!(
            item10.planned_command.as_deref(),
            Some(format!("gh pr merge 10 --squash --match-head-commit {pr10}").as_str())
        );

        let item11 = planned.plan.iter().find(|i| i.pr == 11).unwrap();
        assert_eq!(item11.status, "ready");
        assert_eq!(item11.order, Some(2));
        assert_eq!(item11.depends_on, vec![10]);
        assert!(item11.locked_in);
        assert!(item11
            .locked_in_refs
            .contains(&"refs/heads/archive/beta".to_string()));

        let item12 = planned.plan.iter().find(|i| i.pr == 12).unwrap();
        assert_eq!(item12.status, "skip_duplicate");
        assert_eq!(item12.duplicate_of, Some(10));
        assert!(item12
            .planned_command
            .as_deref()
            .unwrap()
            .starts_with("gh pr close 12 "));

        let item13 = planned.plan.iter().find(|i| i.pr == 13).unwrap();
        assert_eq!(item13.status, "conflict_in_sequence");
        assert!(item13.conflict_paths.contains(&"alpha.txt".to_string()));
        assert!(item13.planned_command.is_none());
    }

    #[test]
    fn verify_pr_approval_fails_closed_on_missing_expired_or_mismatched_receipt() {
        let (_tmp, bare, work) = init_repo_with_bare_remote();
        let pr10 = make_pr_commit(&work, &bare, "main", "a.txt", "a\n", "Add a", 10);
        sync_pr_refs(
            work.to_str().unwrap(),
            Some("origin"),
            Some(&[10]),
            Some("main"),
        )
        .expect("sync");

        let common = resolve_git_common_dir(&work).unwrap();
        let receipt_path = approval_receipt_path(&common, 10);

        // Missing receipt -> Err
        assert!(verify_pr_approval(&work, 10, "merge", Some(&pr10), 1000).is_err());

        // Write valid receipt
        std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();
        let valid = PrApprovalReceipt {
            pr: 10,
            action: "merge".to_string(),
            head_sha: pr10.clone(),
            approved_at_unix: 900,
            expires_at_unix: 2000,
            approved_by: "owner".to_string(),
        };
        std::fs::write(&receipt_path, serde_json::to_string(&valid).unwrap()).unwrap();

        // Valid -> Ok
        assert!(verify_pr_approval(&work, 10, "merge", Some(&pr10), 1000).is_ok());
        // Expired -> Err
        assert!(verify_pr_approval(&work, 10, "merge", Some(&pr10), 2000).is_err());
        // Wrong action -> Err
        assert!(verify_pr_approval(&work, 10, "close", Some(&pr10), 1000).is_err());
        // Wrong command SHA -> Err
        let wrong_sha = "1111111111111111111111111111111111111111";
        assert!(verify_pr_approval(&work, 10, "merge", Some(wrong_sha), 1000).is_err());
    }
}
