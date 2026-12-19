//! Local-first, read-only pull request orchestration engine.
//!
//! All diff fingerprinting, canonical `git patch-id` clustering, stacked-base
//! detection, and cumulative conflict dry-run simulation execute strictly locally
//! against fetched Git objects (`refs/waylode/pr/<n>/head` and `refs/remotes/pr/<n>`)
//! inside an [`ObjectQuarantine`], writing zero bytes into `.git/objects` or
//! `.git/refs`.

use crate::engine::git_cli::{
    git, git_text, git_text_network, git_with_stdin, validate_repo, without_lazy_fetch,
};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
};
use crate::github::forge::{discover_forge_remote, ForgeKind, ForgeRepoRef};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Wall-clock budget for a full local dry-run simulation batch.
const DRY_RUN_BUDGET: Duration = Duration::from_secs(60);

/// Canonical ref namespace for locally fetched PR heads.
pub const PR_REF_PREFIX: &str = "refs/waylode/pr/";
/// Secondary ref namespace also recognized for locally fetched PR heads.
pub const LEGACY_PR_REF_PREFIX: &str = "refs/remotes/pr/";

/// Protected / locked-in branch names that must never be deleted on merge.
const PROTECTED_BRANCH_NAMES: &[&str] = &["main", "master", "develop", "dev", "release", "trunk"];

/// Merge strategy for landing a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrMergeMethod {
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl PrMergeMethod {
    /// Parses a merge method string (`squash`, `merge`, `rebase`).
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "squash" => Ok(Self::Squash),
            "merge" => Ok(Self::Merge),
            "rebase" => Ok(Self::Rebase),
            other => Err(format!(
                "unsupported merge method '{other}'; expected one of: squash, merge, rebase"
            )),
        }
    }
}

/// Action scheduled in a dry-run plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrPlanActionKind {
    Merge,
    CloseDuplicate,
    SkipConflict,
    SkipEmpty,
    SkipUnknown,
}

/// Request to sync PR head refs from a remote into local Git refs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrSyncRequest {
    pub repo_path: String,
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub pr_numbers: Vec<u64>,
    #[serde(default)]
    pub offline: bool,
}

/// Result of syncing PR head refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSyncResult {
    pub ok: bool,
    pub repo_path: String,
    pub remote: String,
    pub offline: bool,
    pub forge: Option<ForgeRepoRef>,
    pub synced_prs: Vec<u64>,
    pub total_local_refs: usize,
    pub warnings: Vec<String>,
}

/// Metadata for a locally fetched PR ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRefEntry {
    pub number: u64,
    pub ref_name: String,
    pub head_sha: String,
    pub base_ref: String,
    pub merge_base: String,
    pub title: String,
    pub author: String,
    pub committed_at: String,
    pub changed_files: usize,
    pub stacked_on: Option<u64>,
    pub is_locked_in: bool,
}

/// Request to list locally fetched PR refs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrListRequest {
    pub repo_path: String,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub locked_branches: Vec<String>,
}

/// Result of listing local PR refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrListResult {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub total: usize,
    pub prs: Vec<PrRefEntry>,
}

/// A deterministic cluster of PRs sharing an identical canonical `git patch-id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrPatchCluster {
    pub patch_id: String,
    pub is_empty_diff: bool,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub members: Vec<PrRefEntry>,
}

/// Request to cluster locally fetched PRs by canonical `git patch-id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrClusterRequest {
    pub repo_path: String,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub locked_branches: Vec<String>,
}

/// Result of canonical patch-ID clustering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrClusterResult {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub total_prs: usize,
    pub unique_clusters: usize,
    pub duplicate_count: usize,
    pub clusters: Vec<PrPatchCluster>,
}

/// One deterministic action in a dry-run PR plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrPlanAction {
    pub order: usize,
    pub pr_number: u64,
    pub action: PrPlanActionKind,
    pub head_sha: String,
    pub base_ref: String,
    pub merge_method: PrMergeMethod,
    pub stacked_on: Option<u64>,
    pub duplicate_of: Option<u64>,
    pub patch_id: String,
    pub has_conflicts: bool,
    pub conflict_files: Vec<String>,
    pub is_locked_in: bool,
    pub delete_branch: bool,
    pub reason: String,
}

/// Request to build a local dry-run plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrPlanRequest {
    pub repo_path: String,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub merge_method: PrMergeMethod,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default)]
    pub locked_branches: Vec<String>,
}

/// Deterministic dry-run plan with SHA-256 `plan_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDryRunPlan {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub base_sha: String,
    pub merge_method: PrMergeMethod,
    pub plan_hash: String,
    pub total_prs: usize,
    pub ready_to_merge: usize,
    pub duplicate_closures: usize,
    pub skipped: usize,
    pub actions: Vec<PrPlanAction>,
}

/// Syncs PR head refs (`refs/pull/<n>/head`) into `refs/waylode/pr/<n>/head`.
pub fn sync_pr_refs(req: &PrSyncRequest) -> Result<PrSyncResult, CommandError> {
    let repo = validate_repo(&req.repo_path)?;
    let remote_name = req
        .remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("origin")
        .to_string();

    let forge = discover_forge_remote(&req.repo_path).ok().flatten();

    let mut warnings = Vec::new();
    let mut synced_prs = Vec::new();

    if !req.offline {
        let refspecs: Vec<String> = if req.pr_numbers.is_empty() {
            let remote_prefix = match forge.as_ref().map(|f| f.kind) {
                Some(ForgeKind::GitLab) => "+refs/merge-requests/*/head",
                _ => "+refs/pull/*/head",
            };
            vec![format!("{remote_prefix}:{PR_REF_PREFIX}*/head")]
        } else {
            let mut specs = Vec::with_capacity(req.pr_numbers.len());
            for &num in &req.pr_numbers {
                if num == 0 {
                    warnings.push("skipped invalid PR number 0".to_string());
                    continue;
                }
                let src = match forge.as_ref().map(|f| f.kind) {
                    Some(ForgeKind::GitLab) => format!("+refs/merge-requests/{num}/head"),
                    _ => format!("+refs/pull/{num}/head"),
                };
                specs.push(format!("{src}:{PR_REF_PREFIX}{num}/head"));
            }
            specs
        };

        if !refspecs.is_empty() {
            let mut argv: Vec<&str> = vec!["fetch", "--no-tags", remote_name.as_str()];
            for spec in &refspecs {
                argv.push(spec.as_str());
            }
            if let Err(err) = git_text_network(&repo, &argv) {
                warnings.push(format!(
                    "fetch from '{remote_name}' returned error: {}",
                    err.into_message()
                ));
            } else {
                synced_prs.extend(req.pr_numbers.iter().copied().filter(|&n| n > 0));
            }
        }
    }

    let local_refs = discover_local_pr_refs(&repo)?;
    if synced_prs.is_empty() {
        synced_prs = local_refs.keys().copied().collect();
    } else {
        synced_prs.sort_unstable();
        synced_prs.dedup();
    }

    Ok(PrSyncResult {
        ok: true,
        repo_path: repo.to_string_lossy().to_string(),
        remote: remote_name,
        offline: req.offline,
        forge,
        synced_prs,
        total_local_refs: local_refs.len(),
        warnings,
    })
}

/// Lists all locally fetched PR refs with commit metadata, merge-base, and stack detection.
pub fn list_prs(req: &PrListRequest) -> Result<PrListResult, CommandError> {
    let repo = validate_repo(&req.repo_path)?;
    let base_ref = resolve_base_ref(&repo, req.base_ref.as_deref())?;
    let base_sha = rev_parse(&repo, &base_ref)?;
    let local_refs = discover_local_pr_refs(&repo)?;
    let locked_set = build_locked_set(&req.locked_branches);

    // Map head SHA -> lowest PR number for stack-parent detection.
    let mut sha_to_pr: HashMap<String, u64> = HashMap::new();
    for (&num, (_, sha)) in &local_refs {
        sha_to_pr.entry(sha.clone()).or_insert(num);
    }

    let mut prs = Vec::with_capacity(local_refs.len());
    for (&number, (ref_name, head_sha)) in &local_refs {
        let merge_base = git_text(&repo, &["merge-base", &base_sha, head_sha])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| base_sha.clone());

        let (title, author, committed_at) = read_commit_meta(&repo, head_sha);
        let changed_files = count_changed_files(&repo, &merge_base, head_sha);
        let stacked_on = detect_stack_parent(&repo, number, head_sha, &merge_base, &sha_to_pr);
        let is_locked_in = is_branch_locked(&repo, ref_name, head_sha, &locked_set);

        prs.push(PrRefEntry {
            number,
            ref_name: ref_name.clone(),
            head_sha: head_sha.clone(),
            base_ref: base_ref.clone(),
            merge_base,
            title,
            author,
            committed_at,
            changed_files,
            stacked_on,
            is_locked_in,
        });
    }

    Ok(PrListResult {
        ok: true,
        repo_path: repo.to_string_lossy().to_string(),
        base_ref,
        total: prs.len(),
        prs,
    })
}

/// Clusters locally fetched PRs deterministically by canonical `git patch-id --stable`.
/// Strictly local against fetched Git objects; performs zero forge API calls.
pub fn cluster_prs(req: &PrClusterRequest) -> Result<PrClusterResult, CommandError> {
    let list = list_prs(&PrListRequest {
        repo_path: req.repo_path.clone(),
        base_ref: req.base_ref.clone(),
        locked_branches: req.locked_branches.clone(),
    })?;
    let repo = PathBuf::from(&list.repo_path);

    let mut groups: BTreeMap<String, (bool, Vec<PrRefEntry>)> = BTreeMap::new();
    for pr in list.prs {
        let effective_base = pr
            .stacked_on
            .and_then(|parent_num| discover_single_pr_sha(&repo, parent_num))
            .unwrap_or_else(|| pr.merge_base.clone());

        let (patch_id, is_empty) =
            compute_canonical_patch_id(&repo, &effective_base, &pr.head_sha)?;
        groups
            .entry(patch_id)
            .or_insert_with(|| (is_empty, Vec::new()))
            .1
            .push(pr);
    }

    let mut clusters = Vec::with_capacity(groups.len());
    let mut duplicate_count = 0usize;
    let mut total_prs = 0usize;

    for (patch_id, (is_empty_diff, mut members)) in groups {
        members.sort_by_key(|m| m.number);
        total_prs += members.len();
        let canonical_pr = members[0].number;
        let duplicate_prs: Vec<u64> = if is_empty_diff {
            Vec::new()
        } else {
            members.iter().skip(1).map(|m| m.number).collect()
        };
        duplicate_count += duplicate_prs.len();
        clusters.push(PrPatchCluster {
            patch_id,
            is_empty_diff,
            canonical_pr,
            duplicate_prs,
            members,
        });
    }

    // Sort clusters deterministically by canonical PR number.
    clusters.sort_by_key(|c| c.canonical_pr);

    Ok(PrClusterResult {
        ok: true,
        repo_path: list.repo_path,
        base_ref: list.base_ref,
        total_prs,
        unique_clusters: clusters.len(),
        duplicate_count,
        clusters,
    })
}

/// Builds a deterministic, hash-pinned dry-run merge and duplicate-closure plan locally.
pub fn plan_dry_run(req: &PrPlanRequest) -> Result<PrDryRunPlan, CommandError> {
    plan_dry_run_within(req, DRY_RUN_BUDGET)
}

/// [`plan_dry_run`] with an explicit wall-clock budget so tests can exercise
/// deadline expiry deterministically without waiting.
fn plan_dry_run_within(
    req: &PrPlanRequest,
    budget: Duration,
) -> Result<PrDryRunPlan, CommandError> {
    let clustered = cluster_prs(&PrClusterRequest {
        repo_path: req.repo_path.clone(),
        base_ref: req.base_ref.clone(),
        locked_branches: req.locked_branches.clone(),
    })?;
    let repo = PathBuf::from(&clustered.repo_path);
    let base_sha = rev_parse(&repo, &clustered.base_ref)?;

    // Refuse partial clones before creating a quarantine or running merge-tree,
    // because merge-tree reads blobs and git would otherwise fetch missing
    // objects from the remote.
    refuse_partial_clone(&repo)?;

    // Single quarantined object directory for the entire dry-run batch: every
    // tree, blob, and synthetic merge commit lands here and is deleted on drop,
    // leaving `.git/objects` untouched. Fatal setup errors propagate as `Err`.
    let quarantine =
        ObjectQuarantine::new(&repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let deadline = Instant::now()
        .checked_add(budget)
        .unwrap_or_else(Instant::now);

    // Map PR number -> (PrRefEntry, patch_id, is_empty_diff, duplicate_of)
    let mut pr_map: BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)> = BTreeMap::new();
    for cluster in &clustered.clusters {
        for member in &cluster.members {
            let dup_of = if !cluster.is_empty_diff && member.number != cluster.canonical_pr {
                Some(cluster.canonical_pr)
            } else {
                None
            };
            pr_map.insert(
                member.number,
                (
                    member.clone(),
                    cluster.patch_id.clone(),
                    cluster.is_empty_diff,
                    dup_of,
                ),
            );
        }
    }

    // Topological sort: stacked bases before dependent PRs, tie-broken by lowest PR number.
    let ordered_nums = topological_pr_order(&pr_map);

    let mut actions = Vec::with_capacity(ordered_nums.len());
    let mut ready_to_merge = 0usize;
    let mut duplicate_closures = 0usize;
    let mut skipped = 0usize;

    // Cumulative speculative commit tip inside `quarantine`. Starts at `base_sha`
    // and advances via quarantined `git commit-tree` after every clean merge so
    // inter-PR conflicts and stacked PRs are evaluated accurately.
    let mut cumulative_tip = base_sha.clone();
    let mut speculative_tips: HashMap<u64, String> = HashMap::new();
    let mut pr_outcomes: HashMap<u64, PrPlanActionKind> = HashMap::new();

    for (idx, pr_num) in ordered_nums.into_iter().enumerate() {
        let (entry, patch_id, is_empty_diff, dup_of) = &pr_map[&pr_num];
        let mut has_conflicts = false;
        let mut conflict_files = Vec::new();

        let (action, reason) = if *is_empty_diff {
            skipped += 1;
            (
                PrPlanActionKind::SkipEmpty,
                "diff against base is empty".to_string(),
            )
        } else if let Some(canonical) = dup_of {
            duplicate_closures += 1;
            (
                PrPlanActionKind::CloseDuplicate,
                format!("duplicate of #{canonical} (patch-id {patch_id})"),
            )
        } else if let Some(blocked) =
            stacked_parent_block_reason(entry.stacked_on, &pr_map, &pr_outcomes, &speculative_tips)
        {
            skipped += 1;
            match blocked {
                StackedParentBlock::Conflicted(parent_num) => {
                    has_conflicts = true;
                    (
                        PrPlanActionKind::SkipConflict,
                        format!("blocked: stacked parent PR #{parent_num} has merge conflicts"),
                    )
                }
                StackedParentBlock::Unknown(parent_num) => (
                    PrPlanActionKind::SkipUnknown,
                    format!("blocked: stacked parent PR #{parent_num} could not be verified"),
                ),
            }
        } else {
            let sim_base = cumulative_tip.as_str();
            let outcome = without_lazy_fetch(|| {
                quarantine.merge_tree(&repo, sim_base, &entry.head_sha, deadline)
            });
            match outcome {
                Ok(MergeOutcome::Clean { tree }) => {
                    match without_lazy_fetch(|| {
                        create_speculative_commit(
                            &quarantine,
                            &repo,
                            &tree,
                            sim_base,
                            &entry.head_sha,
                            entry.number,
                            deadline,
                        )
                    }) {
                        Ok(synthetic_oid) => {
                            speculative_tips.insert(entry.number, synthetic_oid.clone());
                            cumulative_tip = synthetic_oid;
                            ready_to_merge += 1;
                            (
                                PrPlanActionKind::Merge,
                                if let Some(parent) = entry.stacked_on {
                                    format!("ready (stacked on #{parent})")
                                } else {
                                    "ready for landing".to_string()
                                },
                            )
                        }
                        Err(err) => {
                            skipped += 1;
                            (
                                PrPlanActionKind::SkipUnknown,
                                format!("speculative merge commit failed: {err}"),
                            )
                        }
                    }
                }
                Ok(MergeOutcome::Conflicted { paths, .. }) => {
                    has_conflicts = true;
                    conflict_files = paths;
                    skipped += 1;
                    (
                        PrPlanActionKind::SkipConflict,
                        format!(
                            "local merge-tree conflict in {} file(s)",
                            conflict_files.len()
                        ),
                    )
                }
                Err(err) => {
                    skipped += 1;
                    (
                        PrPlanActionKind::SkipUnknown,
                        format!("merge simulation unavailable: {err}"),
                    )
                }
            }
        };

        pr_outcomes.insert(entry.number, action);

        // Never delete a locked-in branch.
        let delete_branch =
            req.delete_branch && !entry.is_locked_in && action == PrPlanActionKind::Merge;

        actions.push(PrPlanAction {
            order: idx + 1,
            pr_number: entry.number,
            action,
            head_sha: entry.head_sha.clone(),
            base_ref: entry.base_ref.clone(),
            merge_method: req.merge_method,
            stacked_on: entry.stacked_on,
            duplicate_of: *dup_of,
            patch_id: patch_id.clone(),
            has_conflicts,
            conflict_files,
            is_locked_in: entry.is_locked_in,
            delete_branch,
            reason,
        });
    }

    let plan_hash = compute_plan_hash(&clustered.base_ref, &base_sha, req.merge_method, &actions);

    Ok(PrDryRunPlan {
        ok: true,
        repo_path: clustered.repo_path,
        base_ref: clustered.base_ref,
        base_sha,
        merge_method: req.merge_method,
        plan_hash,
        total_prs: actions.len(),
        ready_to_merge,
        duplicate_closures,
        skipped,
        actions,
    })
}

enum StackedParentBlock {
    Conflicted(u64),
    Unknown(u64),
}

fn stacked_parent_block_reason(
    stacked_on: Option<u64>,
    pr_map: &BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)>,
    pr_outcomes: &HashMap<u64, PrPlanActionKind>,
    speculative_tips: &HashMap<u64, String>,
) -> Option<StackedParentBlock> {
    let parent_num = stacked_on?;
    if !pr_map.contains_key(&parent_num) {
        return None;
    }
    if speculative_tips.contains_key(&parent_num) {
        return None;
    }
    match pr_outcomes.get(&parent_num).copied() {
        Some(PrPlanActionKind::Merge | PrPlanActionKind::SkipEmpty) => None,
        Some(PrPlanActionKind::CloseDuplicate) => {
            let canonical = pr_map.get(&parent_num).and_then(|(_, _, _, dup)| *dup)?;
            if speculative_tips.contains_key(&canonical) {
                None
            } else {
                match pr_outcomes.get(&canonical).copied() {
                    Some(PrPlanActionKind::SkipConflict) => {
                        Some(StackedParentBlock::Conflicted(parent_num))
                    }
                    Some(PrPlanActionKind::SkipUnknown) => {
                        Some(StackedParentBlock::Unknown(parent_num))
                    }
                    _ => None,
                }
            }
        }
        Some(PrPlanActionKind::SkipConflict) => Some(StackedParentBlock::Conflicted(parent_num)),
        Some(PrPlanActionKind::SkipUnknown) | None => Some(StackedParentBlock::Unknown(parent_num)),
    }
}

/// Discovers local PR refs under `refs/waylode/pr/<n>/head` and `refs/remotes/pr/<n>`.
pub(crate) fn discover_local_pr_refs(
    repo: &Path,
) -> Result<BTreeMap<u64, (String, String)>, CommandError> {
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            PR_REF_PREFIX,
            LEGACY_PR_REF_PREFIX,
        ],
    )?;

    let mut refs: BTreeMap<u64, (String, String)> = BTreeMap::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(refname) = parts.next() else {
            continue;
        };
        let Some(oid) = parts.next() else {
            continue;
        };
        if let Some(num) = parse_pr_number_from_ref(refname) {
            // Prefer canonical `refs/waylode/pr/<n>/head` over legacy `refs/remotes/pr/<n>`.
            let is_canonical = refname.starts_with(PR_REF_PREFIX);
            if is_canonical || !refs.contains_key(&num) {
                refs.insert(num, (refname.to_string(), oid.to_string()));
            }
        }
    }
    Ok(refs)
}

fn discover_single_pr_sha(repo: &Path, number: u64) -> Option<String> {
    let canonical = format!("{PR_REF_PREFIX}{number}/head");
    if let Ok(sha) = rev_parse(repo, &canonical) {
        return Some(sha);
    }
    let legacy = format!("{LEGACY_PR_REF_PREFIX}{number}");
    rev_parse(repo, &legacy).ok()
}

fn parse_pr_number_from_ref(refname: &str) -> Option<u64> {
    if let Some(rest) = refname.strip_prefix(PR_REF_PREFIX) {
        let num_str = rest.strip_suffix("/head").unwrap_or(rest);
        return num_str.parse::<u64>().ok().filter(|&n| n > 0);
    }
    if let Some(rest) = refname.strip_prefix(LEGACY_PR_REF_PREFIX) {
        let num_str = rest.strip_suffix("/head").unwrap_or(rest);
        return num_str.parse::<u64>().ok().filter(|&n| n > 0);
    }
    None
}

fn resolve_base_ref(repo: &Path, requested: Option<&str>) -> Result<String, CommandError> {
    if let Some(explicit) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if rev_parse(repo, explicit).is_ok() {
            return Ok(explicit.to_string());
        }
        return Err(CommandError::plain(format!(
            "base ref '{explicit}' could not be resolved"
        )));
    }
    if let Ok(sym) = git_text(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        let trimmed = sym.trim();
        if !trimmed.is_empty() && rev_parse(repo, trimmed).is_ok() {
            return Ok(trimmed.to_string());
        }
    }
    for candidate in ["origin/main", "origin/master", "main", "master", "HEAD"] {
        if rev_parse(repo, candidate).is_ok() {
            return Ok(candidate.to_string());
        }
    }
    Err(CommandError::plain(
        "could not resolve a default base ref (tried origin/main, main, master, HEAD)",
    ))
}

fn rev_parse(repo: &Path, spec: &str) -> Result<String, CommandError> {
    let out = git_text(repo, &["rev-parse", "--verify", spec])?;
    Ok(out.trim().to_string())
}

fn read_commit_meta(repo: &Path, sha: &str) -> (String, String, String) {
    let raw = git_text(repo, &["show", "-s", "--format=%s%n%an%n%cI", sha]).unwrap_or_default();
    let mut lines = raw.lines();
    let title = lines.next().unwrap_or("").trim().to_string();
    let author = lines.next().unwrap_or("").trim().to_string();
    let committed_at = lines.next().unwrap_or("").trim().to_string();
    (title, author, committed_at)
}

fn count_changed_files(repo: &Path, base: &str, head: &str) -> usize {
    let range = format!("{base}..{head}");
    git_text(repo, &["diff", "--name-only", &range])
        .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn detect_stack_parent(
    repo: &Path,
    self_num: u64,
    head_sha: &str,
    merge_base: &str,
    sha_to_pr: &HashMap<String, u64>,
) -> Option<u64> {
    // Walk first-parent ancestors between merge_base and head_sha (excluding head_sha itself).
    let range = format!("{merge_base}..{head_sha}");
    let rev_list = git_text(repo, &["rev-list", "--first-parent", &range]).ok()?;
    for ancestor in rev_list.lines().skip(1) {
        let sha = ancestor.trim();
        if let Some(&parent_pr) = sha_to_pr.get(sha) {
            if parent_pr != self_num {
                return Some(parent_pr);
            }
        }
    }
    None
}

fn build_locked_set(extra: &[String]) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = PROTECTED_BRANCH_NAMES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for item in extra {
        let trimmed = item.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_string());
        }
    }
    set
}

fn is_branch_locked(
    repo: &Path,
    ref_name: &str,
    head_sha: &str,
    locked_set: &BTreeSet<String>,
) -> bool {
    if locked_set.contains(ref_name) {
        return true;
    }
    // Check if any locked local/remote branch points to this exact head SHA.
    for locked in locked_set {
        let candidates = [
            format!("refs/heads/{locked}"),
            format!("refs/remotes/origin/{locked}"),
        ];
        for cand in &candidates {
            if let Ok(oid) = rev_parse(repo, cand) {
                if oid == head_sha {
                    return true;
                }
            }
        }
    }
    false
}

/// Computes canonical `git patch-id --stable` over `git diff <base> <head>`.
/// Returns `(patch_id, is_empty_diff)`.
pub fn compute_canonical_patch_id(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<(String, bool), CommandError> {
    let diff_bytes = git(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            base,
            head,
        ],
    )?;
    if diff_bytes.is_empty() {
        return Ok(("empty".to_string(), true));
    }

    let output = git_with_stdin(repo, &["patch-id", "--stable"], &diff_bytes)?;
    let stdout = String::from_utf8_lossy(&output);
    let patch_id = stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if patch_id.is_empty() {
        Ok(("empty".to_string(), true))
    } else {
        Ok((patch_id, false))
    }
}

/// Creates a synthetic merge commit inside `quarantine` from the merged `tree`
/// with `parent_tip` and `pr_head` as parents so subsequent PRs in the batch
/// can be simulated cumulatively without writing to `.git/objects`.
fn create_speculative_commit(
    quarantine: &ObjectQuarantine,
    repo: &Path,
    tree: &str,
    parent_tip: &str,
    pr_head: &str,
    pr_number: u64,
    deadline: Instant,
) -> Result<String, QuarantineError> {
    let message = format!("waylode speculative dry-run merge PR #{pr_number}");
    let run = quarantine.run(
        repo,
        &[
            "-c",
            "user.name=Waylode Dry-Run",
            "-c",
            "user.email=dry-run@waylode.local",
            "commit-tree",
            tree,
            "-p",
            parent_tip,
            "-p",
            pr_head,
            "-m",
            &message,
        ],
        deadline,
    )?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr);
        return Err(QuarantineError::Git(
            format!(
                "git commit-tree exited {}: {}",
                run.status_code,
                stderr.trim()
            )
            .into(),
        ));
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if !is_full_oid(&oid) {
        return Err(QuarantineError::Git(
            format!("git commit-tree returned invalid commit OID {oid:?}").into(),
        ));
    }
    Ok(oid)
}

fn topological_pr_order(
    pr_map: &BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)>,
) -> Vec<u64> {
    let mut visited = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    let mut out = Vec::with_capacity(pr_map.len());

    fn visit(
        num: u64,
        pr_map: &BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)>,
        visited: &mut BTreeSet<u64>,
        visiting: &mut BTreeSet<u64>,
        out: &mut Vec<u64>,
    ) {
        if visited.contains(&num) || visiting.contains(&num) {
            return;
        }
        visiting.insert(num);
        if let Some((entry, _, _, _)) = pr_map.get(&num) {
            if let Some(parent) = entry.stacked_on {
                if pr_map.contains_key(&parent) {
                    visit(parent, pr_map, visited, visiting, out);
                }
            }
        }
        visiting.remove(&num);
        visited.insert(num);
        out.push(num);
    }

    for &num in pr_map.keys() {
        visit(num, pr_map, &mut visited, &mut visiting, &mut out);
    }
    out
}

/// Computes the deterministic SHA-256 hash pinning a dry-run plan's base,
/// merge method, and ordered per-PR actions (including `SkipUnknown`).
pub fn compute_plan_hash(
    base_ref: &str,
    base_sha: &str,
    merge_method: PrMergeMethod,
    actions: &[PrPlanAction],
) -> String {
    #[derive(Serialize)]
    struct CanonicalEntry<'a> {
        order: usize,
        pr_number: u64,
        action: PrPlanActionKind,
        head_sha: &'a str,
        base_ref: &'a str,
        merge_method: PrMergeMethod,
        delete_branch: bool,
    }

    let canonical: Vec<CanonicalEntry<'_>> = actions
        .iter()
        .map(|a| CanonicalEntry {
            order: a.order,
            pr_number: a.pr_number,
            action: a.action,
            head_sha: &a.head_sha,
            base_ref: &a.base_ref,
            merge_method: a.merge_method,
            delete_branch: a.delete_branch,
        })
        .collect();

    let payload = serde_json::json!({
        "base_ref": base_ref,
        "base_sha": base_sha,
        "merge_method": merge_method,
        "actions": canonical,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    format!("{digest:x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    /// Snapshot of every file under `<repo>/.git/objects` so tests can prove
    /// dry-run simulations add zero loose objects to the live ODB.
    fn snapshot_object_store(repo: &Path) -> Vec<(String, u64)> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) {
            for entry in fs::read_dir(dir).expect("read_dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    let meta = fs::metadata(&path).expect("metadata");
                    let rel = path.strip_prefix(root).unwrap().display().to_string();
                    out.push((rel, meta.len()));
                }
            }
        }
        let objects = repo.join(".git").join("objects");
        let mut out = Vec::new();
        walk(&objects, &objects, &mut out);
        out.sort();
        out
    }

    fn run_git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("git spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        run_git(dir.path(), &["init", "-b", "main"]);
        fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        run_git(dir.path(), &["add", "README.md"]);
        run_git(dir.path(), &["commit", "-m", "initial"]);
        let repo_str = dir.path().to_string_lossy().to_string();
        let preview = crate::repository_trust::inspect(&repo_str).expect("inspect test repo");
        crate::repository_trust::grant(&repo_str, &preview.identity, false)
            .expect("grant trust to test repo");
        dir
    }

    fn create_pr_ref(
        repo: &Path,
        base: &str,
        pr_num: u64,
        file: &str,
        content: &str,
        msg: &str,
    ) -> String {
        run_git(repo, &["checkout", "--detach", base]);
        fs::write(repo.join(file), content).unwrap();
        run_git(repo, &["add", file]);
        run_git(repo, &["commit", "-m", msg]);
        let sha = run_git(repo, &["rev-parse", "HEAD"]);
        let refname = format!("{PR_REF_PREFIX}{pr_num}/head");
        run_git(repo, &["update-ref", &refname, &sha]);
        run_git(repo, &["checkout", "main"]);
        sha
    }

    #[test]
    fn clusters_duplicate_patches_deterministically_offline() {
        let dir = init_repo();
        let _sha10 = create_pr_ref(
            dir.path(),
            "main",
            10,
            "feature.txt",
            "same patch\n",
            "PR 10: feat",
        );
        let _sha12 = create_pr_ref(
            dir.path(),
            "main",
            12,
            "feature.txt",
            "same patch\n",
            "PR 12: duplicate feat",
        );
        let _sha15 = create_pr_ref(
            dir.path(),
            "main",
            15,
            "other.txt",
            "other patch\n",
            "PR 15: other",
        );

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: vec![],
        })
        .expect("cluster_prs");

        assert!(res.ok);
        assert_eq!(res.total_prs, 3);
        assert_eq!(res.unique_clusters, 2);
        assert_eq!(res.duplicate_count, 1);

        let dup_cluster = res
            .clusters
            .iter()
            .find(|c| c.canonical_pr == 10)
            .expect("cluster for PR 10");
        assert_eq!(dup_cluster.duplicate_prs, vec![12]);
        assert!(!dup_cluster.patch_id.is_empty());
        assert!(!dup_cluster.is_empty_diff);
    }

    #[test]
    fn cumulative_dry_run_detects_inter_pr_conflict_and_writes_zero_odb_objects() {
        let dir = init_repo();
        let _sha1 = create_pr_ref(
            dir.path(),
            "main",
            1,
            "shared.txt",
            "change from PR 1\n",
            "PR 1: edit shared.txt",
        );
        let _sha2 = create_pr_ref(
            dir.path(),
            "main",
            2,
            "shared.txt",
            "conflicting change from PR 2\n",
            "PR 2: edit shared.txt",
        );

        let before = snapshot_object_store(dir.path());
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
        })
        .expect("plan_dry_run");
        let after = snapshot_object_store(dir.path());

        assert_eq!(
            before, after,
            "dry-run simulation must add zero loose objects to .git/objects"
        );
        assert!(plan.ok);
        assert_eq!(plan.ready_to_merge, 1);
        assert_eq!(plan.skipped, 1);

        let pr1 = plan.actions.iter().find(|a| a.pr_number == 1).unwrap();
        assert_eq!(pr1.action, PrPlanActionKind::Merge);
        assert!(!pr1.has_conflicts);

        let pr2 = plan.actions.iter().find(|a| a.pr_number == 2).unwrap();
        assert_eq!(pr2.action, PrPlanActionKind::SkipConflict);
        assert!(pr2.has_conflicts);
        assert!(
            pr2.conflict_files.iter().any(|p| p == "shared.txt"),
            "expected shared.txt in conflict_files, got {:?}",
            pr2.conflict_files
        );
    }

    #[test]
    fn timeout_marks_affected_pr_skip_unknown_and_pins_hash() {
        let dir = init_repo();
        let _sha1 = create_pr_ref(
            dir.path(),
            "main",
            1,
            "a.txt",
            "feature a\n",
            "PR 1: feature a",
        );

        let unknown_plan = plan_dry_run_within(
            &PrPlanRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
            },
            Duration::ZERO,
        )
        .expect("plan_dry_run_within");

        assert!(unknown_plan.ok);
        assert_eq!(unknown_plan.ready_to_merge, 0);
        assert_eq!(unknown_plan.skipped, 1);
        assert_eq!(
            unknown_plan.actions[0].action,
            PrPlanActionKind::SkipUnknown
        );

        let clean_plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
        })
        .expect("clean plan_dry_run");
        assert_eq!(clean_plan.actions[0].action, PrPlanActionKind::Merge);
        assert_ne!(unknown_plan.plan_hash, clean_plan.plan_hash);
    }

    #[test]
    fn stacked_pr_merges_on_clean_parent_and_blocks_on_conflicted_parent() {
        let dir = init_repo();
        let old_main = run_git(dir.path(), &["rev-parse", "main"]);

        fs::write(dir.path().join("README.md"), "updated main\n").unwrap();
        run_git(dir.path(), &["add", "README.md"]);
        run_git(dir.path(), &["commit", "-m", "advance main"]);

        let sha10 = create_pr_ref(
            dir.path(),
            &old_main,
            10,
            "README.md",
            "conflicting parent\n",
            "PR 10 conflicting parent",
        );
        let _sha11 = create_pr_ref(
            dir.path(),
            &sha10,
            11,
            "child_only.txt",
            "child change\n",
            "PR 11 stacked on conflicting 10",
        );

        let sha20 = create_pr_ref(
            dir.path(),
            "main",
            20,
            "stack.txt",
            "line 1\n",
            "PR 20 clean parent",
        );
        let _sha21 = create_pr_ref(
            dir.path(),
            &sha20,
            21,
            "stack.txt",
            "line 1\nline 2\n",
            "PR 21 stacked on clean 20",
        );

        let before = snapshot_object_store(dir.path());
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
        })
        .expect("plan_dry_run");
        let after = snapshot_object_store(dir.path());

        assert_eq!(before, after, "dry-run must not mutate .git/objects");
        assert!(plan.ok);

        let pr10 = plan.actions.iter().find(|a| a.pr_number == 10).unwrap();
        let pr11 = plan.actions.iter().find(|a| a.pr_number == 11).unwrap();
        let pr20 = plan.actions.iter().find(|a| a.pr_number == 20).unwrap();
        let pr21 = plan.actions.iter().find(|a| a.pr_number == 21).unwrap();

        assert_eq!(pr10.action, PrPlanActionKind::SkipConflict);
        assert_eq!(pr11.stacked_on, Some(10));
        assert_eq!(pr11.action, PrPlanActionKind::SkipConflict);
        assert!(pr11.has_conflicts);

        assert_eq!(pr20.action, PrPlanActionKind::Merge);
        assert_eq!(pr21.stacked_on, Some(20));
        assert_eq!(pr21.action, PrPlanActionKind::Merge);
    }

    #[test]
    fn dry_run_refuses_partial_clone_up_front() {
        let dir = init_repo();
        let _sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
        run_git(
            dir.path(),
            &["config", "remote.origin.url", "file:///nowhere"],
        );
        run_git(dir.path(), &["config", "remote.origin.promisor", "true"]);

        let err = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
        })
        .expect_err("partial clone must be refused");
        assert!(
            err.message().contains("partial clone"),
            "expected partial clone error, got: {}",
            err.message()
        );
    }
}
