//! Local-first pull request orchestration engine shared across MCP and CLI.
//!
//! All diff fingerprinting, canonical `git patch-id --stable` clustering,
//! stacked-base detection, and conflict dry-run simulation execute strictly
//! locally against fetched Git objects (`refs/waylode/pr/<n>/head` and
//! `refs/remotes/pr/<n>`). Remote mutations (`execute_plan`) fail closed
//! unless the caller supplies both a verified `plan_hash` matching the current
//! pinned head SHAs and a single-use human-approved `ApprovalBroker` ticket
//! bound to `(repo_path, plan_hash)`, never pass `--admin` or `--force`,
//! preserve locked-in branches, and optionally enforce local `pr_gate` checks.

use crate::alerts::approval_broker::{
    consume_pr_plan_approval_via_default_socket, is_plausible_pr_plan_receipt_id, ApprovalBroker,
    PrPlanApprovalStatus,
};
use crate::engine::git_cli::{
    git, git_captured_with_stdin, git_text, git_text_network, git_with_stdin, validate_repo,
};
use crate::engine::process::capture_command;
use crate::github::forge::{discover_forge_remote, ForgeKind, ForgeRepoRef};
use crate::github::pr_gate::run_pr_gate_local;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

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
    pub fn as_gh_flag(self) -> &'static str {
        match self {
            Self::Squash => "--squash",
            Self::Merge => "--merge",
            Self::Rebase => "--rebase",
        }
    }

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
    SkipPrGate,
}

/// Typed refusal codes returned when an execution cannot proceed safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrRefusalCode {
    MissingApprovalReceipt,
    InvalidApprovalReceipt,
    ApprovalBrokerUnavailable,
    MissingPlanHash,
    PlanHashMismatch,
    StaleHeadSha,
    AdminBypassForbidden,
    LockedBranchDeletionForbidden,
    PrGateFailed,
    EmptyPlan,
    ForgeUnavailable,
    RateLimited,
    ExecutionFailed,
}

/// Structured refusal returned by fail-closed orchestration guards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrExecutionRefusal {
    pub code: PrRefusalCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_plan_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_plan_hash: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_gate_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_gate_error_code: Option<String>,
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
    /// When true, runs read-only local `devcouncil pr-gate` on each candidate PR
    /// and marks failing or degraded runs as `SkipPrGate` (fail-closed).
    #[serde(default)]
    pub require_pr_gate: bool,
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

/// Request to execute an approved PR plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrExecuteRequest {
    pub repo_path: String,
    pub plan_hash: String,
    pub approval_receipt: String,
    #[serde(default)]
    pub approved_by: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub merge_method: PrMergeMethod,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default)]
    pub locked_branches: Vec<String>,
    /// Optional explicit pinned head SHAs (`pr_number -> sha`) to verify in addition to `plan_hash`.
    #[serde(default)]
    pub expected_head_shas: BTreeMap<u64, String>,
    /// Rate-limit spacing between remote mutations in milliseconds (default: 500ms).
    #[serde(default)]
    pub rate_limit_delay_ms: Option<u64>,
    /// Explicitly rejected if true; never allowed to bypass branch protection.
    #[serde(default)]
    pub admin: bool,
    /// When true, enforces read-only local `devcouncil pr-gate` before remote merges.
    #[serde(default)]
    pub require_pr_gate: bool,
}

/// Outcome for a single executed PR action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrExecutedAction {
    pub pr_number: u64,
    pub action: PrPlanActionKind,
    pub head_sha: String,
    pub status: String,
    pub detail: String,
}

/// Result of attempting to execute a PR plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrExecuteResult {
    pub ok: bool,
    pub repo_path: String,
    pub plan_hash: String,
    pub approval_receipt: String,
    pub executed_count: usize,
    pub skipped_count: usize,
    pub actions: Vec<PrExecutedAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<PrExecutionRefusal>,
}

/// Verifies and atomically consumes a single-use `ApprovalBroker` PR plan
/// ticket before any remote mutation executes.
pub trait PrApprovalVerifier {
    fn verify_and_consume(
        &self,
        repo_path: &Path,
        plan_hash: &str,
        approval_receipt: &str,
    ) -> PrPlanApprovalStatus;
}

/// Default production verifier communicating with `ApprovalBroker` over the
/// local control-plane Unix socket.
pub struct SocketPrApprovalVerifier;

impl PrApprovalVerifier for SocketPrApprovalVerifier {
    fn verify_and_consume(
        &self,
        repo_path: &Path,
        plan_hash: &str,
        approval_receipt: &str,
    ) -> PrPlanApprovalStatus {
        consume_pr_plan_approval_via_default_socket(
            approval_receipt,
            &repo_path.to_string_lossy(),
            plan_hash,
        )
    }
}

/// Direct in-process `ApprovalBroker` verifier (useful for in-process callers
/// and cross-platform unit tests).
pub struct InProcessBrokerVerifier {
    broker: Arc<ApprovalBroker>,
}

impl InProcessBrokerVerifier {
    pub fn new(broker: Arc<ApprovalBroker>) -> Self {
        Self { broker }
    }
}

impl PrApprovalVerifier for InProcessBrokerVerifier {
    fn verify_and_consume(
        &self,
        repo_path: &Path,
        plan_hash: &str,
        approval_receipt: &str,
    ) -> PrPlanApprovalStatus {
        self.broker.consume_pr_plan_approval(
            approval_receipt,
            &repo_path.to_string_lossy(),
            plan_hash,
        )
    }
}

/// Remote mutation command abstraction so tests can verify approval gating and
/// rate limiting without touching GitHub.
pub trait RemotePrExecutor {
    fn merge_pr(
        &mut self,
        repo: &Path,
        pr_number: u64,
        method: PrMergeMethod,
        pinned_head_sha: &str,
        delete_branch: bool,
    ) -> Result<String, PrExecutionRefusal>;

    fn close_duplicate_pr(
        &mut self,
        repo: &Path,
        pr_number: u64,
        canonical_pr: u64,
        patch_id: &str,
    ) -> Result<String, PrExecutionRefusal>;
}

/// Default `gh` CLI executor that never passes `--admin` or `--force`.
pub struct GhRemotePrExecutor;

impl RemotePrExecutor for GhRemotePrExecutor {
    fn merge_pr(
        &mut self,
        repo: &Path,
        pr_number: u64,
        method: PrMergeMethod,
        pinned_head_sha: &str,
        delete_branch: bool,
    ) -> Result<String, PrExecutionRefusal> {
        let pr_str = pr_number.to_string();
        let mut args = vec![
            "pr",
            "merge",
            pr_str.as_str(),
            method.as_gh_flag(),
            "--match-head-commit",
            pinned_head_sha,
        ];
        if delete_branch {
            args.push("--delete-branch");
        }
        run_gh_mutation(repo, &args, pr_number)
    }

    fn close_duplicate_pr(
        &mut self,
        repo: &Path,
        pr_number: u64,
        canonical_pr: u64,
        patch_id: &str,
    ) -> Result<String, PrExecutionRefusal> {
        let pr_str = pr_number.to_string();
        let comment = format!(
            "Closing as duplicate of #{canonical_pr} (identical canonical git patch-id `{patch_id}`)."
        );
        let args = vec![
            "pr",
            "close",
            pr_str.as_str(),
            "--comment",
            comment.as_str(),
        ];
        run_gh_mutation(repo, &args, pr_number)
    }
}

fn run_gh_mutation(
    repo: &Path,
    args: &[&str],
    pr_number: u64,
) -> Result<String, PrExecutionRefusal> {
    // Hard invariant: never pass --admin or --force.
    if args.iter().any(|a| {
        *a == "--admin" || a.starts_with("--admin=") || *a == "--force" || a.starts_with("--force=")
    }) {
        return Err(PrExecutionRefusal {
            code: PrRefusalCode::AdminBypassForbidden,
            message: "Refused remote mutation: --admin and --force are forbidden.".to_string(),
            pr_number: Some(pr_number),
            expected_plan_hash: None,
            actual_plan_hash: None,
        });
    }
    let captured =
        capture_command("gh", args, Some(repo), Duration::from_secs(60), &[]).map_err(|err| {
            PrExecutionRefusal {
                code: PrRefusalCode::ForgeUnavailable,
                message: format!("gh command failed to launch: {}", err.into_message()),
                pr_number: Some(pr_number),
                expected_plan_hash: None,
                actual_plan_hash: None,
            }
        })?;

    let stdout = String::from_utf8_lossy(&captured.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&captured.stderr).trim().to_string();
    if captured.success {
        return Ok(if stdout.is_empty() {
            "completed".to_string()
        } else {
            stdout
        });
    }

    let combined = format!("{stdout}\n{stderr}");
    let lower = combined.to_ascii_lowercase();
    let code = if lower.contains("rate limit")
        || lower.contains("secondary rate")
        || lower.contains("http 429")
    {
        PrRefusalCode::RateLimited
    } else if lower.contains("head commit") || lower.contains("match-head-commit") {
        PrRefusalCode::StaleHeadSha
    } else {
        PrRefusalCode::ExecutionFailed
    };
    Err(PrExecutionRefusal {
        code,
        message: if stderr.is_empty() { stdout } else { stderr },
        pr_number: Some(pr_number),
        expected_plan_hash: None,
        actual_plan_hash: None,
    })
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
    let clustered = cluster_prs(&PrClusterRequest {
        repo_path: req.repo_path.clone(),
        base_ref: req.base_ref.clone(),
        locked_branches: req.locked_branches.clone(),
    })?;
    let repo = PathBuf::from(&clustered.repo_path);
    let base_sha = rev_parse(&repo, &clustered.base_ref)?;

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

    for (idx, pr_num) in ordered_nums.into_iter().enumerate() {
        let (entry, patch_id, is_empty_diff, dup_of) = &pr_map[&pr_num];
        let sim_base = entry
            .stacked_on
            .and_then(|p| pr_map.get(&p).map(|(e, _, _, _)| e.head_sha.as_str()))
            .unwrap_or(base_sha.as_str());
        let (has_conflicts, conflict_files) = if *is_empty_diff || dup_of.is_some() {
            (false, Vec::new())
        } else {
            simulate_merge_conflicts(&repo, sim_base, &entry.head_sha)
        };

        let mut pr_gate_outcome: Option<String> = None;
        let mut pr_gate_error_code: Option<String> = None;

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
        } else if has_conflicts {
            skipped += 1;
            (
                PrPlanActionKind::SkipConflict,
                format!(
                    "local merge-tree conflict in {} file(s)",
                    conflict_files.len()
                ),
            )
        } else if req.require_pr_gate {
            match run_pr_gate_local(&clustered.repo_path, sim_base, &entry.head_sha) {
                Ok(report) if report.is_clean_pass() => {
                    pr_gate_outcome = Some(report.outcome);
                    ready_to_merge += 1;
                    (
                        PrPlanActionKind::Merge,
                        if let Some(parent) = entry.stacked_on {
                            format!("ready (stacked on #{parent}, local pr_gate passed)")
                        } else {
                            "ready for landing (local pr_gate passed)".to_string()
                        },
                    )
                }
                Ok(report) => {
                    skipped += 1;
                    pr_gate_outcome = Some(report.outcome.clone());
                    if !report.error_code.is_empty() {
                        pr_gate_error_code = Some(report.error_code.clone());
                    }
                    let detail = if !report.status_description.trim().is_empty() {
                        report.status_description
                    } else if !report.error_code.is_empty() {
                        report.error_code
                    } else {
                        format!("exit code {}", report.exit_code)
                    };
                    (
                        PrPlanActionKind::SkipPrGate,
                        format!("local pr_gate {}: {detail}", report.outcome),
                    )
                }
                Err(err) => {
                    skipped += 1;
                    pr_gate_outcome = Some("error".to_string());
                    pr_gate_error_code = Some("invalid_sha".to_string());
                    (
                        PrPlanActionKind::SkipPrGate,
                        format!("local pr_gate error: {}", err.into_message()),
                    )
                }
            }
        } else {
            ready_to_merge += 1;
            (
                PrPlanActionKind::Merge,
                if let Some(parent) = entry.stacked_on {
                    format!("ready (stacked on #{parent})")
                } else {
                    "ready for landing".to_string()
                },
            )
        };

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
            pr_gate_outcome,
            pr_gate_error_code,
            reason,
        });
    }

    let plan_hash = compute_plan_hash(
        &clustered.base_ref,
        &base_sha,
        req.merge_method,
        req.require_pr_gate,
        &actions,
    );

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

/// Executes an approved PR plan using the default `gh` CLI executor and
/// local control-plane `ApprovalBroker` socket verification.
pub fn execute_plan(req: &PrExecuteRequest) -> Result<PrExecuteResult, CommandError> {
    let mut executor = GhRemotePrExecutor;
    execute_plan_with(req, &mut executor)
}

/// Executes an approved PR plan with an injected [`RemotePrExecutor`],
/// verifying `approval_receipt` against `ApprovalBroker` over the local
/// control-plane socket before any remote mutation runs.
pub fn execute_plan_with<E: RemotePrExecutor>(
    req: &PrExecuteRequest,
    executor: &mut E,
) -> Result<PrExecuteResult, CommandError> {
    let verifier = SocketPrApprovalVerifier;
    execute_plan_with_verifier(req, executor, &verifier)
}

/// Executes an approved PR plan with an injected [`RemotePrExecutor`] and
/// [`PrApprovalVerifier`].
///
/// Fails closed with a typed [`PrExecutionRefusal`] and performs zero remote
/// mutations if:
/// - `admin` is true;
/// - `approval_receipt` is missing or not a valid broker-issued PR plan ticket;
/// - `plan_hash` is missing or does not match the freshly computed plan hash;
/// - any `expected_head_shas` entry does not match the current local ref OID;
/// - `require_pr_gate` blocks all candidate merges;
/// - `ApprovalBroker` is unreachable (explicit headless fallback refusal), or
///   rejects the ticket as invalid, pending, denied, expired, already consumed,
///   wrong repo, or bound to a different `plan_hash`.
pub fn execute_plan_with_verifier<E: RemotePrExecutor, V: PrApprovalVerifier>(
    req: &PrExecuteRequest,
    executor: &mut E,
    verifier: &V,
) -> Result<PrExecuteResult, CommandError> {
    let repo = validate_repo(&req.repo_path)?;
    let repo_str = repo.to_string_lossy().to_string();

    if req.admin {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::AdminBypassForbidden,
                message: "Refused: --admin bypass is forbidden for PR orchestration.".to_string(),
                pr_number: None,
                expected_plan_hash: None,
                actual_plan_hash: None,
            },
        ));
    }

    let receipt = req.approval_receipt.trim();
    if receipt.is_empty() {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::MissingApprovalReceipt,
                message:
                    "Refused: explicit approval_receipt is required before remote PR mutations."
                        .to_string(),
                pr_number: None,
                expected_plan_hash: None,
                actual_plan_hash: None,
            },
        ));
    }
    if !is_plausible_pr_plan_receipt_id(receipt) {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::InvalidApprovalReceipt,
                message: "Refused: approval_receipt must be a human-approved ApprovalBroker PR plan ticket (arbitrary strings are rejected)."
                    .to_string(),
                pr_number: None,
                expected_plan_hash: None,
                actual_plan_hash: None,
            },
        ));
    }

    let supplied_hash = req.plan_hash.trim();
    if supplied_hash.is_empty() {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::MissingPlanHash,
                message:
                    "Refused: plan_hash is required to pin execution to a verified dry-run plan."
                        .to_string(),
                pr_number: None,
                expected_plan_hash: None,
                actual_plan_hash: None,
            },
        ));
    }

    let plan = plan_dry_run(&PrPlanRequest {
        repo_path: repo_str.clone(),
        base_ref: req.base_ref.clone(),
        merge_method: req.merge_method,
        delete_branch: req.delete_branch,
        locked_branches: req.locked_branches.clone(),
        require_pr_gate: req.require_pr_gate,
    })?;

    // Check explicit pinned head SHAs first so stale-SHA errors are reported specifically.
    for (&pr_num, expected_sha) in &req.expected_head_shas {
        let current = plan
            .actions
            .iter()
            .find(|a| a.pr_number == pr_num)
            .map(|a| a.head_sha.as_str());
        if current != Some(expected_sha.as_str()) {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::StaleHeadSha,
                    message: format!(
                        "Refused: PR #{pr_num} head SHA is stale (expected {expected_sha}, current {}). Re-run dry-run plan.",
                        current.unwrap_or("<missing>")
                    ),
                    pr_number: Some(pr_num),
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
    }

    if plan.plan_hash != supplied_hash {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::PlanHashMismatch,
                message: format!(
                    "Refused: plan_hash mismatch (supplied {supplied_hash}, current {}). Head SHAs or plan state changed; re-run dry-run and re-approve.",
                    plan.plan_hash
                ),
                pr_number: None,
                expected_plan_hash: Some(supplied_hash.to_string()),
                actual_plan_hash: Some(plan.plan_hash.clone()),
            },
        ));
    }

    if plan.ready_to_merge == 0 && plan.duplicate_closures == 0 {
        let gate_blocked = plan
            .actions
            .iter()
            .find(|a| a.action == PrPlanActionKind::SkipPrGate);
        let (code, message, pr_number) = if let Some(blocked) = gate_blocked {
            (
                PrRefusalCode::PrGateFailed,
                format!(
                    "Refused: local PR gate blocked execution ({})",
                    blocked.reason
                ),
                Some(blocked.pr_number),
            )
        } else {
            (
                PrRefusalCode::EmptyPlan,
                "Refused: plan contains zero merge or duplicate-closure actions.".to_string(),
                None,
            )
        };
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code,
                message,
                pr_number,
                expected_plan_hash: Some(supplied_hash.to_string()),
                actual_plan_hash: Some(plan.plan_hash.clone()),
            },
        ));
    }

    // Verify and atomically consume the single-use human-approved ticket in
    // ApprovalBroker before executing any RemotePrExecutor action.
    match verifier.verify_and_consume(&repo, &plan.plan_hash, receipt) {
        PrPlanApprovalStatus::Approved { .. } => {}
        PrPlanApprovalStatus::BrokerUnavailable { reason } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::ApprovalBrokerUnavailable,
                    message: format!(
                        "Refused: ApprovalBroker is unreachable ({reason}). Remote PR mutations fail closed in headless mode without a running ApprovalBroker."
                    ),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::PlanHashMismatch { expected, actual } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::PlanHashMismatch,
                    message: format!(
                        "Refused: ApprovalBroker ticket is bound to plan_hash {expected}, not {actual}."
                    ),
                    pr_number: None,
                    expected_plan_hash: Some(expected),
                    actual_plan_hash: Some(actual),
                },
            ));
        }
        PrPlanApprovalStatus::AlreadyConsumed { ticket_id } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message: format!(
                        "Refused: ApprovalBroker ticket '{ticket_id}' was already consumed (single-use)."
                    ),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::Expired { reason } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message: format!("Refused: {reason}."),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::PendingApproval { ticket_id } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message: format!(
                        "Refused: ApprovalBroker ticket '{ticket_id}' is still pending human approval."
                    ),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::Denied { reason } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message: format!("Refused: {reason}."),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::RepoPathMismatch => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message:
                        "Refused: ApprovalBroker ticket is bound to a different repository path."
                            .to_string(),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
        PrPlanApprovalStatus::InvalidReceipt { reason } => {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: PrRefusalCode::InvalidApprovalReceipt,
                    message: format!("Refused: {reason}."),
                    pr_number: None,
                    expected_plan_hash: Some(supplied_hash.to_string()),
                    actual_plan_hash: Some(plan.plan_hash.clone()),
                },
            ));
        }
    }

    let delay = Duration::from_millis(req.rate_limit_delay_ms.unwrap_or(500));
    let mut executed = Vec::new();
    let mut executed_count = 0usize;
    let mut skipped_count = 0usize;

    for action in &plan.actions {
        match action.action {
            PrPlanActionKind::SkipConflict
            | PrPlanActionKind::SkipEmpty
            | PrPlanActionKind::SkipPrGate => {
                skipped_count += 1;
                executed.push(PrExecutedAction {
                    pr_number: action.pr_number,
                    action: action.action,
                    head_sha: action.head_sha.clone(),
                    status: "skipped".to_string(),
                    detail: action.reason.clone(),
                });
            }
            PrPlanActionKind::Merge => {
                if executed_count > 0 && !delay.is_zero() {
                    thread::sleep(delay);
                }
                let delete_branch = action.delete_branch && !action.is_locked_in;
                match executor.merge_pr(
                    &repo,
                    action.pr_number,
                    action.merge_method,
                    &action.head_sha,
                    delete_branch,
                ) {
                    Ok(detail) => {
                        executed_count += 1;
                        executed.push(PrExecutedAction {
                            pr_number: action.pr_number,
                            action: action.action,
                            head_sha: action.head_sha.clone(),
                            status: "merged".to_string(),
                            detail,
                        });
                    }
                    Err(refusal) => {
                        return Ok(PrExecuteResult {
                            ok: false,
                            repo_path: repo_str,
                            plan_hash: plan.plan_hash,
                            approval_receipt: receipt.to_string(),
                            executed_count,
                            skipped_count,
                            actions: executed,
                            refusal: Some(refusal),
                        });
                    }
                }
            }
            PrPlanActionKind::CloseDuplicate => {
                if executed_count > 0 && !delay.is_zero() {
                    thread::sleep(delay);
                }
                let canonical = action.duplicate_of.unwrap_or(0);
                match executor.close_duplicate_pr(
                    &repo,
                    action.pr_number,
                    canonical,
                    &action.patch_id,
                ) {
                    Ok(detail) => {
                        executed_count += 1;
                        executed.push(PrExecutedAction {
                            pr_number: action.pr_number,
                            action: action.action,
                            head_sha: action.head_sha.clone(),
                            status: "closed_duplicate".to_string(),
                            detail,
                        });
                    }
                    Err(refusal) => {
                        return Ok(PrExecuteResult {
                            ok: false,
                            repo_path: repo_str,
                            plan_hash: plan.plan_hash,
                            approval_receipt: receipt.to_string(),
                            executed_count,
                            skipped_count,
                            actions: executed,
                            refusal: Some(refusal),
                        });
                    }
                }
            }
        }
    }

    Ok(PrExecuteResult {
        ok: true,
        repo_path: repo_str,
        plan_hash: plan.plan_hash,
        approval_receipt: receipt.to_string(),
        executed_count,
        skipped_count,
        actions: executed,
        refusal: None,
    })
}

fn refused_result(
    repo_path: String,
    req: &PrExecuteRequest,
    refusal: PrExecutionRefusal,
) -> PrExecuteResult {
    PrExecuteResult {
        ok: false,
        repo_path,
        plan_hash: req.plan_hash.trim().to_string(),
        approval_receipt: req.approval_receipt.trim().to_string(),
        executed_count: 0,
        skipped_count: 0,
        actions: Vec::new(),
        refusal: Some(refusal),
    }
}

/// Discovers local PR refs under `refs/waylode/pr/<n>/head` and `refs/remotes/pr/<n>`.
fn discover_local_pr_refs(repo: &Path) -> Result<BTreeMap<u64, (String, String)>, CommandError> {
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

    let out_bytes = git_with_stdin(repo, &["patch-id", "--stable"], &diff_bytes)?;
    let stdout = String::from_utf8_lossy(&out_bytes);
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

/// Runs strictly local `git merge-tree --write-tree --no-messages <base> <head>`
/// to detect merge conflicts without touching the working tree or index.
fn simulate_merge_conflicts(repo: &Path, base: &str, head: &str) -> (bool, Vec<String>) {
    let Ok(out) = git_captured_with_stdin(
        repo,
        &["merge-tree", "--write-tree", "--no-messages", base, head],
        b"",
    ) else {
        return (false, Vec::new());
    };
    if out.success {
        return (false, Vec::new());
    }
    // Exit status 1 indicates conflicts; parse conflicted file paths from stdout.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut files = BTreeSet::new();
    for line in stdout.lines().skip(1) {
        if let Some((_, path)) = line.split_once('\t') {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                files.insert(trimmed.to_string());
            }
        }
    }
    (true, files.into_iter().collect())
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

fn compute_plan_hash(
    base_ref: &str,
    base_sha: &str,
    merge_method: PrMergeMethod,
    require_pr_gate: bool,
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
        "require_pr_gate": require_pr_gate,
        "actions": canonical,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    format!("{digest:x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::approval_broker::{
        configure_test_trust_anchor, ApprovalDecision, MockPresenceProvider, RegisterPrPlanRequest,
        ResolveStatus, TrustedApprovalKeyStore, UserPresence,
    };
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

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

    fn make_test_broker(dir: &Path) -> Arc<ApprovalBroker> {
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        configure_test_trust_anchor(&keys);
        Arc::new(ApprovalBroker::new(
            "host-pr-test",
            dir.join("mailbox"),
            Arc::new(MockPresenceProvider::new(UserPresence::Present)),
            keys,
        ))
    }

    fn issue_and_approve_ticket(broker: &ApprovalBroker, repo: &Path, plan_hash: &str) -> String {
        let ticket = broker
            .register_pr_plan_ticket(&RegisterPrPlanRequest {
                repo_path: repo.to_string_lossy().to_string(),
                plan_hash: plan_hash.to_string(),
                summary: "Approve test PR plan".to_string(),
                ttl_secs: Some(300),
            })
            .expect("register PR plan ticket");
        let resolved =
            broker.resolve_in_process(&ticket.ticket_id, ApprovalDecision::AllowOnce, None);
        assert_eq!(resolved.status, ResolveStatus::Applied);
        ticket.ticket_id
    }

    struct RecordingExecutor {
        merges: Vec<(u64, PrMergeMethod, String, bool)>,
        closures: Vec<(u64, u64, String)>,
    }

    impl RecordingExecutor {
        fn new() -> Self {
            Self {
                merges: Vec::new(),
                closures: Vec::new(),
            }
        }
    }

    impl RemotePrExecutor for RecordingExecutor {
        fn merge_pr(
            &mut self,
            _repo: &Path,
            pr_number: u64,
            method: PrMergeMethod,
            pinned_head_sha: &str,
            delete_branch: bool,
        ) -> Result<String, PrExecutionRefusal> {
            self.merges.push((
                pr_number,
                method,
                pinned_head_sha.to_string(),
                delete_branch,
            ));
            Ok(format!("merged #{pr_number}"))
        }

        fn close_duplicate_pr(
            &mut self,
            _repo: &Path,
            pr_number: u64,
            canonical_pr: u64,
            patch_id: &str,
        ) -> Result<String, PrExecutionRefusal> {
            self.closures
                .push((pr_number, canonical_pr, patch_id.to_string()));
            Ok(format!(
                "closed #{pr_number} as duplicate of #{canonical_pr}"
            ))
        }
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
    fn dry_run_orders_stacks_and_detects_conflicts() {
        let dir = init_repo();
        let sha30 = create_pr_ref(
            dir.path(),
            "main",
            30,
            "base_layer.txt",
            "layer1\n",
            "PR 30 base",
        );
        let _sha5 = create_pr_ref(
            dir.path(),
            &sha30,
            5,
            "top_layer.txt",
            "layer2\n",
            "PR 5 stacked on 30",
        );

        let old_main = run_git(dir.path(), &["rev-parse", "main"]);
        fs::write(dir.path().join("README.md"), "main version\n").unwrap();
        run_git(dir.path(), &["add", "README.md"]);
        run_git(dir.path(), &["commit", "-m", "advance main"]);
        let _sha40 = create_pr_ref(
            dir.path(),
            &old_main,
            40,
            "README.md",
            "conflicting version\n",
            "PR 40 conflict",
        );

        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: true,
            locked_branches: vec![],
            require_pr_gate: false,
        })
        .expect("plan_dry_run");

        assert!(plan.ok);
        assert_eq!(plan.ready_to_merge, 2);
        assert_eq!(plan.skipped, 1);

        let pos30 = plan.actions.iter().position(|a| a.pr_number == 30).unwrap();
        let pos5 = plan.actions.iter().position(|a| a.pr_number == 5).unwrap();
        assert!(pos30 < pos5, "stacked base #30 must precede dependent #5");
        assert_eq!(plan.actions[pos5].stacked_on, Some(30));

        let pr40 = plan.actions.iter().find(|a| a.pr_number == 40).unwrap();
        assert_eq!(pr40.action, PrPlanActionKind::SkipConflict);
        assert!(pr40.has_conflicts);
    }

    #[test]
    fn execute_plan_rejects_arbitrary_receipt_and_enforces_single_use_broker_ticket() {
        let dir = init_repo();
        let sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
        let _sha2 = create_pr_ref(dir.path(), "main", 2, "a.txt", "a\n", "PR 2 dup");

        let plan_a = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            require_pr_gate: false,
        })
        .expect("plan A");

        let broker = make_test_broker(dir.path());
        let verifier = InProcessBrokerVerifier::new(broker.clone());
        let mut exec = RecordingExecutor::new();

        // 1. Arbitrary 4-character receipt string -> InvalidApprovalReceipt, zero remote calls.
        let res = execute_plan_with_verifier(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan_a.plan_hash.clone(),
                approval_receipt: "ok12".to_string(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &verifier,
        )
        .expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::InvalidApprovalReceipt
        );
        assert!(exec.merges.is_empty() && exec.closures.is_empty());

        // 2. Broker-issued ticket bound to plan A succeeds once on plan A.
        let receipt_a = issue_and_approve_ticket(&broker, dir.path(), &plan_a.plan_hash);
        let mut expected_shas = BTreeMap::new();
        expected_shas.insert(1, sha1);
        let res = execute_plan_with_verifier(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan_a.plan_hash.clone(),
                approval_receipt: receipt_a.clone(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                expected_head_shas: expected_shas,
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &verifier,
        )
        .expect("execute");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
        assert_eq!(res.executed_count, 2);
        assert_eq!(exec.merges.len(), 1);
        assert_eq!(exec.closures.len(), 1);

        // 3. Replaying the same ticket fails closed with zero additional remote calls.
        let replay = execute_plan_with_verifier(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan_a.plan_hash.clone(),
                approval_receipt: receipt_a,
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &verifier,
        )
        .expect("replay");
        assert!(!replay.ok);
        assert_eq!(
            replay.refusal.as_ref().unwrap().code,
            PrRefusalCode::InvalidApprovalReceipt
        );
        assert_eq!(exec.merges.len(), 1);
        assert_eq!(exec.closures.len(), 1);

        // 4. Ticket bound to plan A fails on plan B after PR #1 head SHA changes.
        let receipt_a2 = issue_and_approve_ticket(&broker, dir.path(), &plan_a.plan_hash);
        let _new_sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "changed\n", "PR 1 updated");
        let plan_b = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            require_pr_gate: false,
        })
        .expect("plan B");
        assert_ne!(plan_a.plan_hash, plan_b.plan_hash);

        let mismatch = execute_plan_with_verifier(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan_b.plan_hash,
                approval_receipt: receipt_a2,
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &verifier,
        )
        .expect("plan B");
        assert!(!mismatch.ok);
        assert_eq!(
            mismatch.refusal.as_ref().unwrap().code,
            PrRefusalCode::PlanHashMismatch
        );
        assert_eq!(exec.merges.len(), 1);
    }

    #[test]
    fn execute_plan_fails_closed_when_approval_broker_unreachable() {
        let dir = init_repo();
        let _sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            require_pr_gate: false,
        })
        .expect("plan");

        let serial = crate::test_support::env::env_serial();
        let missing_sock = dir.path().join("no-broker.sock");
        let _env = crate::test_support::env::bind_env(&serial).set(
            crate::alerts::approval_broker::SOCKET_ENV,
            missing_sock.to_string_lossy().as_ref(),
        );

        let mut exec = RecordingExecutor::new();
        let res = execute_plan_with(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan.plan_hash,
                approval_receipt: "host-headless:pr-1".to_string(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
        )
        .expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::ApprovalBrokerUnavailable
        );
        assert!(exec.merges.is_empty());
    }

    #[test]
    fn require_pr_gate_blocks_merge_when_devcouncil_is_missing_or_inside_repo() {
        let dir = init_repo();
        let _sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");

        let serial = crate::test_support::env::env_serial();
        // 1. Missing binary -> SkipPrGate with outcome = "error", prevents remote merge.
        let missing_bin = dir
            .path()
            .parent()
            .unwrap()
            .join("nonexistent-devcouncil-bin");
        let _env = crate::test_support::env::bind_env(&serial).set(
            "WAYLODE_DEVCOUNCIL_BIN",
            missing_bin.to_string_lossy().as_ref(),
        );

        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            require_pr_gate: true,
        })
        .expect("plan with pr_gate");
        assert_eq!(plan.ready_to_merge, 0);
        assert_eq!(plan.skipped, 1);
        assert_eq!(plan.actions[0].action, PrPlanActionKind::SkipPrGate);
        assert_eq!(plan.actions[0].pr_gate_outcome.as_deref(), Some("error"));

        let broker = make_test_broker(dir.path());
        let verifier = InProcessBrokerVerifier::new(broker.clone());
        let receipt = issue_and_approve_ticket(&broker, dir.path(), &plan.plan_hash);
        let mut exec = RecordingExecutor::new();
        let res = execute_plan_with_verifier(
            &PrExecuteRequest {
                repo_path: dir.path().to_string_lossy().to_string(),
                plan_hash: plan.plan_hash,
                approval_receipt: receipt,
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                rate_limit_delay_ms: Some(0),
                require_pr_gate: true,
                ..Default::default()
            },
            &mut exec,
            &verifier,
        )
        .expect("execute with failing pr_gate");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::PrGateFailed
        );
        assert!(exec.merges.is_empty());

        // 2. Repo-local binary -> refused with outcome = "error" and error_code = "binary_inside_repo".
        let repo_bin = dir.path().join("devcouncil");
        fs::write(&repo_bin, "#!/bin/sh\necho ok\n").unwrap();
        drop(_env);
        let _env2 = crate::test_support::env::bind_env(&serial).set(
            "WAYLODE_DEVCOUNCIL_BIN",
            repo_bin.to_string_lossy().as_ref(),
        );
        let plan2 = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            require_pr_gate: true,
        })
        .expect("plan with repo-local binary");
        assert_eq!(plan2.ready_to_merge, 0);
        assert_eq!(plan2.actions[0].action, PrPlanActionKind::SkipPrGate);
        assert_eq!(plan2.actions[0].pr_gate_outcome.as_deref(), Some("error"));
        assert_eq!(
            plan2.actions[0].pr_gate_error_code.as_deref(),
            Some("binary_inside_repo")
        );
    }
}
