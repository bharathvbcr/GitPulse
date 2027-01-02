//! Local-first pull request orchestration engine shared across MCP, CLI, and Manvi.
//!
//! All diff fingerprinting, canonical `git patch-id` clustering, stacked-base
//! detection, and cumulative conflict dry-run simulation execute strictly locally
//! against fetched Git objects (`refs/waylode/pr/<n>/head` and `refs/remotes/pr/<n>`)
//! inside an [`ObjectQuarantine`], writing zero bytes into `.git/objects` or
//! `.git/refs`.
//! Remote mutations (`execute_plan`) fail closed unless the repository is
//! trusted, the caller supplies an approval receipt naming the plan, a verified
//! `plan_hash` matching the current state, and a pinned head SHA for every PR it
//! changes, and every merge and close command line passes the command gate
//! (`harness::guard_command`) and every merge the fresh preflight merge gate the
//! single-PR merge uses. They never pass `--admin`, never force-push PR heads,
//! preserve locked-in branches, and respect forge rate limits.

use crate::engine::conflict_service::{merge_in_quarantine, AutoResolveBudget, OdbMerge};
use crate::engine::git_cli::{
    git, git_text, git_text_network, git_with_stdin, validate_repo, validate_repo_git_safe,
    without_lazy_fetch,
};
use crate::engine::git_writer::{is_full_oid, validate_ref_name};
use crate::engine::object_quarantine::{
    refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
};
use crate::engine::process::capture_command;
use crate::github::ast_dedup::{self, AstMatchKind, DiffFingerprint, DEFAULT_TYPE3_THRESHOLD};
use crate::github::forge::{discover_named_forge_remote, ForgeKind, ForgeRepoRef};
use crate::github::pr_coordinator::PrCoordinator;
use crate::github::pr_order::{
    compute_topological_order, PrConflictPair, PrDependencyEdge, PrSnapshotEntry,
    PrSnapshotOptions, MAX_ORCHESTRATION_ORDER_PRS,
};
use crate::github::GitHubRepoRef;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// Wall-clock budget for a full local dry-run simulation batch.
const DRY_RUN_BUDGET: Duration = Duration::from_secs(60);
/// What looking for conflicts that rules would settle may take after that.
const RULES_BUDGET: Duration = Duration::from_secs(30);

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

/// Which dependencies hold a pull request back when a plan is made and executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrDependencyPolicy {
    /// A pull request waits for the one it is stacked on and for every one its
    /// code depends on according to DevMap, and one in a dependency cycle does
    /// not merge.
    #[default]
    Strict,
    /// A pull request waits only for the one it is stacked on in git. The code
    /// dependencies, which DevMap guesses from imports and from which areas
    /// touch, are ignored.
    StackedOnly,
}

impl PrDependencyPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::StackedOnly => "stacked_only",
        }
    }
}

/// The answer to MCP and the command line when they name a dependency policy.
pub const DEPENDENCY_POLICY_IN_APP: &str =
    "Only a person can choose to ignore guessed dependencies between pull requests, in the \
     Waylode app: open Remote, then Merge Queue & Orchestration. Everywhere else the strict rule \
     always applies, so leave the dependency policy out.";

/// The dependency policy of one request to plan or to execute.
///
/// It is `strict` unless a person picked another one in the desktop app:
/// [`Self::chosen_in_app`] is the only way to any other value, and it takes the
/// app's proof of a click. MCP, the command line and a request read from JSON
/// have none, so they cannot ask for anything else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PrDependencyPolicy", into = "PrDependencyPolicy")]
pub struct RequestedDependencyPolicy(PrDependencyPolicy);

impl RequestedDependencyPolicy {
    /// The policy a person picked in the desktop app.
    #[cfg(feature = "gui")]
    pub(crate) fn chosen_in_app(_: crate::commands::AppAction, policy: PrDependencyPolicy) -> Self {
        Self(policy)
    }

    pub fn policy(self) -> PrDependencyPolicy {
        self.0
    }
}

impl TryFrom<PrDependencyPolicy> for RequestedDependencyPolicy {
    type Error = &'static str;

    fn try_from(policy: PrDependencyPolicy) -> Result<Self, Self::Error> {
        match policy {
            PrDependencyPolicy::Strict => Ok(Self(policy)),
            PrDependencyPolicy::StackedOnly => Err(DEPENDENCY_POLICY_IN_APP),
        }
    }
}

impl From<RequestedDependencyPolicy> for PrDependencyPolicy {
    fn from(requested: RequestedDependencyPolicy) -> Self {
        requested.policy()
    }
}

/// Action scheduled in a dry-run plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrPlanActionKind {
    Merge,
    CloseDuplicate,
    SkipConflict,
    SkipDependency,
    SkipCycle,
    SkipEmpty,
    SkipUnknown,
}

/// Typed refusal codes returned when an execution cannot proceed safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrRefusalCode {
    MissingApprovalReceipt,
    InvalidApprovalReceipt,
    MissingPlanHash,
    PlanHashMismatch,
    StaleHeadSha,
    /// A PR the plan would merge or close has no `expected_head_shas` entry:
    /// the same reviewed-head pin a single `waylode_pr_merge` requires.
    UnpinnedHeadSha,
    /// A scheduled `Merge` action would land out of order with respect to the
    /// active `PrDependencyPolicy` (e.g. a skipped upstream or dependency cycle).
    DependencyOrderViolation,
    /// The command gate (`harness::guard_command`) refused a merge or close
    /// command line, or could not judge it.
    CommandGateRefused,
    /// The command gate, under one of Manvi's rules for changes to GitHub.
    ManviRefused,
    /// The fail-closed preflight merge gate refused a merge, or could not run.
    PreflightGateRefused,
    AdminBypassForbidden,
    LockedBranchDeletionForbidden,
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

/// How a deterministic duplicate cluster was matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrClusterMatchKind {
    /// Stage 1: identical canonical `git patch-id --stable`.
    #[default]
    PatchId,
    /// Stage 2: identical Type-1 exact AST diff-fingerprint AND identical `non_ast_digest`.
    AstType1Exact,
}

/// How an advisory (non-auto-close) semantic overlap cluster was matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrAdvisoryMatchKind {
    /// Stage 2 Type-2 structural/rename AST match (advisory only; never auto-closed).
    AstType2Structural,
    /// Stage 2 Type-3 MinHash Jaccard near-clone match (advisory only; never auto-closed).
    AstType3NearClone,
}

/// An advisory semantic overlap cluster (Type-2 structural or Type-3 near-clone).
/// Never eligible for automated `CloseDuplicate` actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrAdvisoryCluster {
    pub match_kind: PrAdvisoryMatchKind,
    pub similarity: f64,
    pub canonical_pr: u64,
    pub related_prs: Vec<u64>,
    pub fingerprint_hash: String,
    pub reason: String,
}

/// A deterministic cluster of PRs sharing an identical canonical `git patch-id`
/// or Stage-2 Type-1 exact AST diff-fingerprint with identical `non_ast_digest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrPatchCluster {
    pub patch_id: String,
    pub is_empty_diff: bool,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub members: Vec<PrRefEntry>,
    #[serde(default)]
    pub match_kind: PrClusterMatchKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ast_type1_hash: Option<String>,
}

/// Request to cluster locally fetched PRs by canonical `git patch-id` and Stage-2 AST fingerprint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrClusterRequest {
    pub repo_path: String,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub locked_branches: Vec<String>,
}

/// Result of 2-stage (patch-ID + AST diff-fingerprint) clustering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrClusterResult {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub total_prs: usize,
    pub unique_clusters: usize,
    pub duplicate_count: usize,
    pub clusters: Vec<PrPatchCluster>,
    #[serde(default)]
    pub advisory_clusters: Vec<PrAdvisoryCluster>,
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
    /// The conflicted files, when rules would settle every one of them. The pull
    /// request is skipped all the same: its host still sees the conflict, and
    /// nothing that waits for it may count on it. Not part of the plan's hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_resolvable: Vec<crate::engine::conflict_service::AutoResolvedFile>,
    pub is_locked_in: bool,
    pub delete_branch: bool,
    pub reason: String,
    /// Upstream PR numbers that should land before this PR (from DevMap + stacked branches).
    #[serde(default)]
    pub depends_on: Vec<u64>,
    /// Peer PR numbers that have a pairwise file-level conflict with this PR.
    #[serde(default)]
    pub conflicts_with: Vec<u64>,
    /// True when this PR participates in a dependency cycle.
    #[serde(default)]
    pub in_cycle: bool,
    /// Upstream PR numbers or cycle peers that blocked this action from merging.
    #[serde(default)]
    pub blocked_by: Vec<u64>,
    /// Pull requests this one's code depends on, as DevMap guesses, that it is
    /// merged without: they are skipped, or come later in the plan. Only a plan
    /// a person made with `stacked_only` has any.
    #[serde(default)]
    pub ignored_dependencies: Vec<u64>,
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
    /// Which dependencies hold a pull request back; `strict` when absent.
    #[serde(default)]
    pub dependency_policy: RequestedDependencyPolicy,
    /// Also try the conflict rules on each pull request that conflicts, and say
    /// which would be settled. Changes no action. Off when absent.
    #[serde(default)]
    pub auto_resolve: bool,
}

/// Deterministic dry-run plan with SHA-256 `plan_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDryRunPlan {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub base_sha: String,
    pub merge_method: PrMergeMethod,
    #[serde(default)]
    pub dependency_policy: PrDependencyPolicy,
    pub plan_hash: String,
    pub total_prs: usize,
    pub ready_to_merge: usize,
    pub duplicate_closures: usize,
    pub skipped: usize,
    pub actions: Vec<PrPlanAction>,
    /// Whether DevMap dependency artifacts were available when ordering this plan.
    #[serde(default)]
    pub devmap_available: bool,
    /// Directed dependency edges (`upstream_pr` -> `downstream_pr`) from DevMap and branch stacking.
    #[serde(default)]
    pub dependencies: Vec<PrDependencyEdge>,
    /// Pairwise conflict verdicts from the shared [`PrCoordinator`] snapshot.
    #[serde(default)]
    pub conflicts: Vec<PrConflictPair>,
    /// Dependency cycle groups detected among planned PRs.
    #[serde(default)]
    pub cycles: Vec<Vec<u64>>,
    /// True when PR or pairwise analysis was truncated by configured caps.
    #[serde(default)]
    pub truncated: bool,
    /// Warnings emitted during ordering, DevMap resolution, or truncation.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// True when the underlying [`PrOrderReport`] was served from the [`PrCoordinator`] cache.
    #[serde(default)]
    pub order_from_cache: bool,
}

/// Request to execute an approved PR plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrExecuteRequest {
    pub repo_path: String,
    /// The repository to merge and close in; see
    /// [`crate::github::unattended_write_target`].
    #[serde(default)]
    pub repository: Option<String>,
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
    /// The policy the approved plan was made with; `strict` when absent.
    #[serde(default)]
    pub dependency_policy: RequestedDependencyPolicy,
    /// Optional explicit pinned head SHAs (`pr_number -> sha`) to verify in addition to `plan_hash`.
    #[serde(default)]
    pub expected_head_shas: BTreeMap<u64, String>,
    /// Rate-limit spacing between remote mutations in milliseconds (default: 500ms).
    #[serde(default)]
    pub rate_limit_delay_ms: Option<u64>,
    /// Explicitly rejected if true; never allowed to bypass branch protection.
    #[serde(default)]
    pub admin: bool,
    /// Optional signed, single-use Ed25519 approval ticket covering the plan's
    /// remote PR mutations. Desktop callers mint one automatically via
    /// [`execute_plan_with_desktop_approval`]; MCP/CLI callers remain blocked
    /// unless they supply a valid signed ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_ticket: Option<crate::harness::approval_ticket::ApprovalTicket>,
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

/// The exact `gh pr merge` command line, program name included, that merging
/// one planned PR runs. Built once per action: the command gate judges this
/// value and the executor runs this same value, never a rebuild of it.
fn merge_argv(
    pr_number: u64,
    method: PrMergeMethod,
    pinned_head_sha: &str,
    delete_branch: bool,
) -> Vec<String> {
    let pr = pr_number.to_string();
    let mut argv: Vec<String> = [
        "gh",
        "pr",
        "merge",
        pr.as_str(),
        method.as_gh_flag(),
        "--match-head-commit",
        pinned_head_sha,
    ]
    .map(String::from)
    .to_vec();
    if delete_branch {
        argv.push("--delete-branch".into());
    }
    argv
}

/// The exact `gh pr close` command line that closing one duplicate runs, with
/// the same build-once contract as [`merge_argv`].
fn close_duplicate_argv(pr_number: u64, canonical_pr: u64, patch_id: &str) -> Vec<String> {
    let comment = format!(
        "Closing as duplicate of #{canonical_pr} (identical canonical git patch-id `{patch_id}`)."
    );
    let pr = pr_number.to_string();
    [
        "gh",
        "pr",
        "close",
        pr.as_str(),
        "--comment",
        comment.as_str(),
    ]
    .map(String::from)
    .to_vec()
}

/// Runs one remote PR mutation, so tests can verify approval gating and rate
/// limiting without touching GitHub. `argv` is the program and its arguments
/// exactly as the command gate judged them.
pub trait RemotePrExecutor {
    fn run_mutation(
        &mut self,
        repo: &Path,
        pr_number: u64,
        argv: &[String],
    ) -> Result<String, PrExecutionRefusal>;
}

/// Default `gh` CLI executor that never passes `--admin` or force-pushes.
pub struct GhRemotePrExecutor;

impl RemotePrExecutor for GhRemotePrExecutor {
    fn run_mutation(
        &mut self,
        repo: &Path,
        pr_number: u64,
        argv: &[String],
    ) -> Result<String, PrExecutionRefusal> {
        let Some(("gh", args)) = argv.split_first().map(|(p, a)| (p.as_str(), a)) else {
            return Err(PrExecutionRefusal {
                code: PrRefusalCode::ExecutionFailed,
                message: "Refused remote mutation: not a gh command.".to_string(),
                pr_number: Some(pr_number),
                expected_plan_hash: None,
                actual_plan_hash: None,
            });
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_gh_mutation(repo, &args, pr_number)
    }
}

/// The checks every remote PR mutation in a plan must pass, injected so tests
/// can drive refusals without a harness sidecar or a `gh` login.
///
/// Repository trust is not here: [`execute_plan_with`] checks it first, through
/// `validate_repo`, before it plans or judges anything.
pub trait PrMutationGates {
    /// The repository every merge and close goes to, from what the caller
    /// named. `Err` when it has to be named and was not, or may not be used.
    fn target(
        &mut self,
        repo_path: &str,
        named: Option<&str>,
    ) -> Result<GitHubRepoRef, CommandError>;

    /// Judges the exact command line through the command gate. `Err` when a
    /// rule refuses it, or when the gate could not run.
    fn guard(&mut self, repo_path: &str, argv: &[&str]) -> Result<(), CommandError>;

    /// Judges the exact command line through the command gate, forwarding an
    /// optional signed approval ticket. Defaults to [`Self::guard`] so mock
    /// gates in unit tests need not override it unless inspecting tickets.
    fn guard_with_ticket(
        &mut self,
        repo_path: &str,
        argv: &[&str],
        _ticket: Option<&crate::harness::approval_ticket::ApprovalTicket>,
    ) -> Result<(), CommandError> {
        self.guard(repo_path, argv)
    }

    /// Runs the fresh fail-closed preflight merge gate for one PR pinned at
    /// `pinned_head_sha`. `Err` when it refuses, or when it could not run.
    fn merge_gate(
        &mut self,
        repo_path: &str,
        pr_number: u64,
        pinned_head_sha: &str,
    ) -> Result<(), CommandError>;
}

/// The production gates: the same seams a single-PR merge goes through.
/// [`crate::harness::guard_command`] is the command gate (which also refuses a
/// gate that could not run), and the merge gate is
/// [`crate::github::PrCoordinator::enforce_merge_gate`] with no override, via
/// [`crate::github::pr_preflight::verify_merge_preflight`].
pub struct HarnessPrGates;

impl PrMutationGates for HarnessPrGates {
    fn target(
        &mut self,
        repo_path: &str,
        named: Option<&str>,
    ) -> Result<GitHubRepoRef, CommandError> {
        crate::github::unattended_write_target(repo_path, named)?.require_default_for_merge()
    }

    fn guard(&mut self, repo_path: &str, argv: &[&str]) -> Result<(), CommandError> {
        crate::harness::guard_command_naming_rule(repo_path, argv).map(|_| ())
    }

    fn guard_with_ticket(
        &mut self,
        repo_path: &str,
        argv: &[&str],
        ticket: Option<&crate::harness::approval_ticket::ApprovalTicket>,
    ) -> Result<(), CommandError> {
        crate::harness::guard_ticketed_command_naming_rule(repo_path, argv, ticket).map(|_| ())
    }

    fn merge_gate(
        &mut self,
        repo_path: &str,
        pr_number: u64,
        pinned_head_sha: &str,
    ) -> Result<(), CommandError> {
        crate::github::pr_preflight::verify_merge_preflight(repo_path, pr_number, pinned_head_sha)
            .map(|_| ())
    }
}

fn run_gh_mutation(
    repo: &Path,
    args: &[&str],
    pr_number: u64,
) -> Result<String, PrExecutionRefusal> {
    // Hard invariant: never pass --admin or --force.
    if args.iter().any(|a| *a == "--admin" || *a == "--force") {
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

/// Validates a PR-sync remote name so option-like flags (`--upload-pack=...`)
/// and URL/path-shaped inputs (`https://...`, `file:///...`) are rejected
/// before reaching `policy::guard` or `git fetch`.
pub(crate) fn validate_sync_remote_name(remote_name: &str) -> Result<(), CommandError> {
    if remote_name.starts_with('-') {
        return Err(format!("Unsafe remote name: {remote_name:?}").into());
    }
    validate_ref_name(remote_name)
}

/// Resolves and validates the effective remote name for [`sync_pr_refs`].
///
/// Callers that gate `git fetch` through policy run this first so malformed
/// remote names are refused before emitting a judged command line.
pub(crate) fn resolve_sync_remote(
    repo_path: &str,
    requested: Option<&str>,
) -> Result<String, CommandError> {
    let remote_name = if let Some(explicit) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        explicit.to_string()
    } else {
        discover_named_forge_remote(repo_path)
            .ok()
            .flatten()
            .map(|found| found.remote_name)
            .unwrap_or_else(|| "origin".to_string())
    };
    validate_sync_remote_name(&remote_name)?;
    Ok(remote_name)
}

/// Builds the canonical `git fetch` argv prefix for [`sync_pr_refs`].
///
/// Shared by `cmd_github_pr_sync_refs`, `waylode_pr_sync`, and `sync_pr_refs`
/// so the command line judged by policy matches the executed `git fetch`
/// invocation (`git fetch --no-tags -- <remote>`).
pub(crate) fn sync_pr_refs_fetch_argv(remote_name: &str) -> Vec<String> {
    vec![
        "git".to_string(),
        "fetch".to_string(),
        "--no-tags".to_string(),
        "--".to_string(),
        remote_name.to_string(),
    ]
}

/// Syncs PR head refs (`refs/pull/<n>/head`) into `refs/waylode/pr/<n>/head`.
pub fn sync_pr_refs(req: &PrSyncRequest) -> Result<PrSyncResult, CommandError> {
    let repo = if req.offline {
        validate_repo_git_safe(&req.repo_path)?
    } else {
        validate_repo(&req.repo_path)?
    };
    let discovered = discover_named_forge_remote(&req.repo_path).ok().flatten();
    let remote_name = req
        .remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        // The remote the forge was read from, so the refs and the listing
        // describe one repository.
        .or(discovered.as_ref().map(|found| found.remote_name.as_str()))
        .unwrap_or("origin")
        .to_string();
    validate_sync_remote_name(&remote_name)?;

    let forge = discovered.map(|found| found.repo);

    let mut warnings = Vec::new();
    let mut synced_prs = Vec::new();

    if !req.offline {
        crate::engine::remotes::require_configured(&repo, &remote_name)?;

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
            let fetch_argv = sync_pr_refs_fetch_argv(&remote_name);
            let mut argv: Vec<&str> = fetch_argv[1..].iter().map(String::as_str).collect();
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
    let repo = validate_repo_git_safe(&req.repo_path)?;
    let base_ref = resolve_base_ref(&repo, req.base_ref.as_deref())?;
    let base_sha = rev_parse(&repo, &base_ref)?;
    let local_refs = discover_local_pr_refs(&repo)?;
    let locked_set = build_locked_set(&req.locked_branches);
    let locked_tips = read_locked_tips(&repo, &locked_set)?;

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
        let is_locked_in = is_branch_locked(ref_name, head_sha, &locked_set, &locked_tips);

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

    // Stage 1: canonical `git patch-id --stable` grouping.
    let mut groups: BTreeMap<String, (bool, Vec<(PrRefEntry, String)>)> = BTreeMap::new();
    for pr in list.prs {
        let effective_base = pr
            .stacked_on
            .and_then(|parent_num| {
                // Use parent PR ref as diff base when stacked so patch-id reflects this PR's delta.
                discover_single_pr_sha(&repo, parent_num)
            })
            .unwrap_or_else(|| pr.merge_base.clone());

        let (patch_id, is_empty) =
            compute_canonical_patch_id(&repo, &effective_base, &pr.head_sha)?;
        groups
            .entry(patch_id)
            .or_insert_with(|| (is_empty, Vec::new()))
            .1
            .push((pr, effective_base));
    }

    struct StageCluster {
        patch_id: String,
        is_empty_diff: bool,
        members: Vec<PrRefEntry>,
        match_kind: PrClusterMatchKind,
        ast_fp: Option<DiffFingerprint>,
    }

    let mut stage1: Vec<StageCluster> = Vec::with_capacity(groups.len());
    for (patch_id, (is_empty_diff, mut entries)) in groups {
        entries.sort_by_key(|(m, _)| m.number);
        let ast_fp = if is_empty_diff {
            None
        } else {
            let (rep, effective_base) = &entries[0];
            ast_dedup::compute_diff_fingerprint(&repo, effective_base, &rep.head_sha).ok()
        };
        let members = entries.into_iter().map(|(m, _)| m).collect();
        stage1.push(StageCluster {
            patch_id,
            is_empty_diff,
            members,
            match_kind: PrClusterMatchKind::PatchId,
            ast_fp,
        });
    }
    stage1.sort_by_key(|c| c.members[0].number);

    // Stage 2a: merge deterministic Type-1 exact AST matches with identical `non_ast_digest`.
    let mut merged: Vec<StageCluster> = Vec::with_capacity(stage1.len());
    let mut type1_index: HashMap<(String, String), usize> = HashMap::new();
    for cluster in stage1 {
        let type1_key = cluster.ast_fp.as_ref().and_then(|fp| {
            if !cluster.is_empty_diff && fp.complete && !fp.type1_hash.is_empty() {
                Some((fp.type1_hash.clone(), fp.non_ast_digest.clone()))
            } else {
                None
            }
        });
        if let Some(key) = type1_key {
            if let Some(&existing_idx) = type1_index.get(&key) {
                merged[existing_idx].members.extend(cluster.members);
                merged[existing_idx].members.sort_by_key(|m| m.number);
                merged[existing_idx].match_kind = PrClusterMatchKind::AstType1Exact;
                continue;
            }
            let idx = merged.len();
            type1_index.insert(key, idx);
        }
        merged.push(cluster);
    }

    // Stage 2b: identify advisory Type-2 structural matches and Type-3 MinHash near-clones.
    // Advisory clusters NEVER trigger automated `CloseDuplicate`.
    let mut advisory_clusters: Vec<PrAdvisoryCluster> = Vec::new();
    let mut seen_pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
    for i in 0..merged.len() {
        let Some(ref fp_a) = merged[i].ast_fp else {
            continue;
        };
        let canon_a = merged[i].members[0].number;
        for other in &merged[(i + 1)..] {
            let Some(ref fp_b) = other.ast_fp else {
                continue;
            };
            let canon_b = other.members[0].number;
            let pair = if canon_a < canon_b {
                (canon_a, canon_b)
            } else {
                (canon_b, canon_a)
            };
            if !seen_pairs.insert(pair) {
                continue;
            }
            let cmp = ast_dedup::compare_diff_fingerprints(fp_a, fp_b, DEFAULT_TYPE3_THRESHOLD);
            match cmp.kind {
                AstMatchKind::Type2Structural => {
                    advisory_clusters.push(PrAdvisoryCluster {
                        match_kind: PrAdvisoryMatchKind::AstType2Structural,
                        similarity: 1.0,
                        canonical_pr: pair.0,
                        related_prs: vec![pair.1],
                        fingerprint_hash: fp_a.type2_hash.clone(),
                        reason: format!(
                            "advisory Type-2 structural AST match with #{} (variable/literal rename; never auto-closed)",
                            pair.0
                        ),
                    });
                }
                AstMatchKind::Type3NearClone => {
                    advisory_clusters.push(PrAdvisoryCluster {
                        match_kind: PrAdvisoryMatchKind::AstType3NearClone,
                        similarity: cmp.similarity,
                        canonical_pr: pair.0,
                        related_prs: vec![pair.1],
                        fingerprint_hash: fp_a.type2_hash.clone(),
                        reason: format!(
                            "advisory Type-3 near-clone AST match with #{} (MinHash Jaccard {:.2}; never auto-closed)",
                            pair.0, cmp.similarity
                        ),
                    });
                }
                AstMatchKind::None | AstMatchKind::Type1Exact => {}
            }
        }
    }

    let mut clusters = Vec::with_capacity(merged.len());
    let mut duplicate_count = 0usize;
    let mut total_prs = 0usize;

    for mut c in merged {
        c.members.sort_by_key(|m| m.number);
        total_prs += c.members.len();
        let canonical_pr = c.members[0].number;
        let duplicate_prs: Vec<u64> = if c.is_empty_diff {
            Vec::new()
        } else {
            c.members.iter().skip(1).map(|m| m.number).collect()
        };
        duplicate_count += duplicate_prs.len();
        let ast_type1_hash = c
            .ast_fp
            .as_ref()
            .filter(|fp| !fp.type1_hash.is_empty())
            .map(|fp| fp.type1_hash.clone());
        clusters.push(PrPatchCluster {
            patch_id: c.patch_id,
            is_empty_diff: c.is_empty_diff,
            canonical_pr,
            duplicate_prs,
            members: c.members,
            match_kind: c.match_kind,
            ast_type1_hash,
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
        advisory_clusters,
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
    plan_dry_run_within_options(req, budget, MAX_ORCHESTRATION_ORDER_PRS, RULES_BUDGET)
}

/// [`plan_dry_run`] with explicit wall-clock budgets, for the plan and for the
/// conflict rules after it, and PR ordering cap.
fn plan_dry_run_within_options(
    req: &PrPlanRequest,
    budget: Duration,
    max_order_prs: usize,
    rules_budget: Duration,
) -> Result<PrDryRunPlan, CommandError> {
    let dependency_policy = req.dependency_policy.policy();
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

    // Obtain unified DevMap dependency edges, pairwise conflicts, and cycle groups
    // from the shared PrCoordinator cache keyed by base_sha, (pr_number, head_sha),
    // and DevMap artifact fingerprints.
    let snapshot_entries: Vec<PrSnapshotEntry> = pr_map
        .values()
        .map(|(entry, _, _, _)| PrSnapshotEntry {
            number: entry.number,
            title: entry.title.clone(),
            head_ref: entry.ref_name.clone(),
            base_ref: entry.base_ref.clone(),
            head_oid: entry.head_sha.clone(),
            base_oid: Some(base_sha.clone()),
            url: String::new(),
            is_draft: false,
        })
        .collect();
    let coordinator = PrCoordinator::for_repo(&clustered.repo_path);
    let mut snapshot_opts = PrSnapshotOptions::for_orchestration(budget);
    snapshot_opts.max_prs = max_order_prs;
    let order_report =
        coordinator.order_snapshot_from_entries(&repo, snapshot_entries, snapshot_opts);

    // Merge DevMap dependency edges with explicit stacked-branch ancestry edges.
    let mut combined_edges = order_report.dependencies.clone();
    let mut existing_edge_keys: HashSet<(u64, u64, String)> = combined_edges
        .iter()
        .map(|e| (e.upstream_pr, e.downstream_pr, e.basis.clone()))
        .collect();
    for (&pr_num, (entry, _, _, _)) in &pr_map {
        if let Some(parent) = entry.stacked_on {
            if pr_map.contains_key(&parent)
                && parent != pr_num
                && existing_edge_keys.insert((parent, pr_num, "stacked_branch".to_string()))
            {
                combined_edges.push(PrDependencyEdge {
                    upstream_pr: parent,
                    downstream_pr: pr_num,
                    basis: "stacked_branch".to_string(),
                    evidence: vec![format!("#{pr_num} stacked on #{parent}")],
                });
            }
        }
    }

    // Unified topological sort: DevMap dependencies + stacked-branch ancestry,
    // tie-broken by lowest PR number with deterministic cycle reporting.
    let (ordered_nums, cycles) = topological_pr_order(&pr_map, &combined_edges);

    let mut warnings = order_report.warnings.clone();
    if !cycles.is_empty() && order_report.cycles.is_empty() {
        warnings.push(format!(
            "Dependency cycle detected among PRs: {}",
            cycles
                .iter()
                .flatten()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let cycle_set: HashSet<u64> = cycles.iter().flatten().copied().collect();
    let mut depends_on_map: HashMap<u64, BTreeSet<u64>> = HashMap::new();
    for edge in &combined_edges {
        depends_on_map
            .entry(edge.downstream_pr)
            .or_default()
            .insert(edge.upstream_pr);
    }
    let mut conflicts_map: HashMap<u64, BTreeSet<u64>> = HashMap::new();
    for pair in &order_report.conflicts {
        if pair.state == "conflict" {
            conflicts_map
                .entry(pair.pr_a)
                .or_default()
                .insert(pair.pr_b);
            conflicts_map
                .entry(pair.pr_b)
                .or_default()
                .insert(pair.pr_a);
        }
    }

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
    // Each conflicting pull request, by its place in `actions`, and what it was merged into.
    let mut conflicting: Vec<(usize, String)> = Vec::new();

    for (idx, pr_num) in ordered_nums.into_iter().enumerate() {
        let (entry, patch_id, is_empty_diff, dup_of) = &pr_map[&pr_num];
        let mut has_conflicts = false;
        let mut conflict_files = Vec::new();
        let mut blocked_by = Vec::new();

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
        } else if dependency_policy == PrDependencyPolicy::Strict
            && cycle_set.contains(&entry.number)
        {
            skipped += 1;
            blocked_by = cycle_peers_for(entry.number, &cycles);
            (
                PrPlanActionKind::SkipCycle,
                format!(
                    "blocked: dependency cycle with {}",
                    format_pr_list(&blocked_by)
                ),
            )
        } else if let Some(blockers) = upstream_dependency_blockers(
            entry,
            dependency_policy,
            &depends_on_map,
            &pr_map,
            &pr_outcomes,
            &speculative_tips,
        ) {
            skipped += 1;
            blocked_by = blockers;
            (
                PrPlanActionKind::SkipDependency,
                format!(
                    "blocked: upstream dependency {} skipped",
                    format_pr_list(&blocked_by)
                ),
            )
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
                    conflicting.push((actions.len(), sim_base.to_string()));
                    let reason = format!(
                        "local merge-tree conflict in {} file(s)",
                        conflict_files.len()
                    );
                    (PrPlanActionKind::SkipConflict, reason)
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

        let ignored_dependencies = if action == PrPlanActionKind::Merge
            && dependency_policy == PrDependencyPolicy::StackedOnly
        {
            // What the strict rule would still wait for at this point. The pull
            // request it is stacked on is not among them: this one merges, so
            // that one was not in its way.
            upstream_dependency_blockers(
                entry,
                PrDependencyPolicy::Strict,
                &depends_on_map,
                &pr_map,
                &pr_outcomes,
                &speculative_tips,
            )
            .unwrap_or_default()
        } else {
            Vec::new()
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
            auto_resolvable: Vec::new(),
            is_locked_in: entry.is_locked_in,
            delete_branch,
            reason,
            depends_on: depends_on_map
                .get(&entry.number)
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default(),
            conflicts_with: conflicts_map
                .get(&entry.number)
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default(),
            in_cycle: cycle_set.contains(&entry.number),
            blocked_by,
            ignored_dependencies,
        });
    }

    let plan_hash = compute_plan_hash(
        &clustered.base_ref,
        &base_sha,
        req.merge_method,
        dependency_policy,
        &actions,
    );
    // After everything the plan consists of: it is the same plan however long this takes.
    if req.auto_resolve {
        let mut budget = AutoResolveBudget::lasting(rules_budget);
        for (at, merged_into) in &conflicting {
            say_what_rules_would_settle(
                &repo,
                &quarantine,
                merged_into,
                &mut actions[*at],
                &mut budget,
            );
        }
    }

    Ok(PrDryRunPlan {
        ok: true,
        repo_path: clustered.repo_path,
        base_ref: clustered.base_ref,
        base_sha,
        merge_method: req.merge_method,
        dependency_policy,
        plan_hash,
        total_prs: actions.len(),
        ready_to_merge,
        duplicate_closures,
        skipped,
        actions,
        devmap_available: order_report.devmap_available,
        dependencies: combined_edges,
        conflicts: order_report.conflicts,
        cycles,
        truncated: order_report.truncated,
        warnings,
        order_from_cache: order_report.from_cache,
    })
}

/// Adds to a skipped pull request whether the conflict rules would settle it. Only what
/// is said about it changes, and nothing that the plan's hash covers.
fn say_what_rules_would_settle(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    merged_into: &str,
    action: &mut PrPlanAction,
    budget: &mut AutoResolveBudget,
) {
    let settled = without_lazy_fetch(|| {
        merge_in_quarantine(
            repo,
            quarantine,
            merged_into,
            &action.head_sha,
            None,
            budget,
        )
    });
    let left = match settled {
        Ok(OdbMerge::Settled { files, .. }) => {
            action.auto_resolvable = files;
            action
                .reason
                .push_str("; rules would settle all of them in a merge done here");
            return;
        }
        Ok(OdbMerge::Clean { .. }) => return,
        Ok(OdbMerge::Left { why }) => format!("; no rule settles it: {why}"),
        Err(error) => format!(
            "; whether rules would settle it was not found out: {}",
            error.message()
        ),
    };
    action.reason.push_str(&left);
}

fn format_pr_list(prs: &[u64]) -> String {
    prs.iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn cycle_peers_for(pr_num: u64, cycles: &[Vec<u64>]) -> Vec<u64> {
    let mut peers = BTreeSet::new();
    for group in cycles {
        if group.contains(&pr_num) {
            for &member in group {
                if member != pr_num {
                    peers.insert(member);
                }
            }
        }
    }
    if peers.is_empty() {
        peers.insert(pr_num);
    }
    peers.into_iter().collect()
}

fn is_upstream_satisfied(
    upstream: u64,
    pr_map: &BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)>,
    pr_outcomes: &HashMap<u64, PrPlanActionKind>,
    speculative_tips: &HashMap<u64, String>,
) -> bool {
    if !pr_map.contains_key(&upstream) || speculative_tips.contains_key(&upstream) {
        return true;
    }
    match pr_outcomes.get(&upstream).copied() {
        Some(PrPlanActionKind::Merge | PrPlanActionKind::SkipEmpty) => true,
        Some(PrPlanActionKind::CloseDuplicate) => {
            let Some(canonical) = pr_map.get(&upstream).and_then(|(_, _, _, dup)| *dup) else {
                return false;
            };
            speculative_tips.contains_key(&canonical)
                || matches!(
                    pr_outcomes.get(&canonical).copied(),
                    Some(PrPlanActionKind::Merge | PrPlanActionKind::SkipEmpty)
                )
        }
        Some(
            PrPlanActionKind::SkipConflict
            | PrPlanActionKind::SkipDependency
            | PrPlanActionKind::SkipCycle
            | PrPlanActionKind::SkipUnknown,
        )
        | None => false,
    }
}

fn upstream_dependency_blockers(
    entry: &PrRefEntry,
    policy: PrDependencyPolicy,
    depends_on_map: &HashMap<u64, BTreeSet<u64>>,
    pr_map: &BTreeMap<u64, (PrRefEntry, String, bool, Option<u64>)>,
    pr_outcomes: &HashMap<u64, PrPlanActionKind>,
    speculative_tips: &HashMap<u64, String>,
) -> Option<Vec<u64>> {
    let mut candidates = BTreeSet::new();
    match policy {
        PrDependencyPolicy::Strict => {
            if let Some(deps) = depends_on_map.get(&entry.number) {
                candidates.extend(deps.iter().copied());
            }
            if let Some(parent) = entry.stacked_on {
                candidates.insert(parent);
            }
        }
        PrDependencyPolicy::StackedOnly => {
            if let Some(parent) = entry.stacked_on {
                candidates.insert(parent);
            }
        }
    }
    candidates.remove(&entry.number);

    let blockers: Vec<u64> = candidates
        .into_iter()
        .filter(|&up| {
            pr_map.contains_key(&up)
                && !is_upstream_satisfied(up, pr_map, pr_outcomes, speculative_tips)
        })
        .collect();

    if blockers.is_empty() {
        None
    } else {
        Some(blockers)
    }
}

/// Defense-in-depth invariant check verifying that no `Merge` action in `plan`
/// violates the active `policy` before any remote mutation runs.
fn validate_plan_dependency_order(
    plan: &PrDryRunPlan,
    policy: PrDependencyPolicy,
) -> Result<(), PrExecutionRefusal> {
    let all_prs: HashSet<u64> = plan.actions.iter().map(|a| a.pr_number).collect();
    let canonical_of: HashMap<u64, u64> = plan
        .actions
        .iter()
        .filter_map(|a| {
            if a.action == PrPlanActionKind::CloseDuplicate {
                a.duplicate_of.map(|canonical| (a.pr_number, canonical))
            } else {
                None
            }
        })
        .collect();
    let mut satisfied_so_far: HashSet<u64> = HashSet::new();

    for action in &plan.actions {
        match action.action {
            PrPlanActionKind::Merge => {
                if policy == PrDependencyPolicy::Strict && action.in_cycle {
                    return Err(PrExecutionRefusal {
                        code: PrRefusalCode::DependencyOrderViolation,
                        message: format!(
                            "Refused: PR #{} is in a dependency cycle and cannot merge under strict policy.",
                            action.pr_number
                        ),
                        pr_number: Some(action.pr_number),
                        expected_plan_hash: None,
                        actual_plan_hash: Some(plan.plan_hash.clone()),
                    });
                }

                let mut required = BTreeSet::new();
                match policy {
                    PrDependencyPolicy::Strict => {
                        required.extend(action.depends_on.iter().copied());
                        if let Some(parent) = action.stacked_on {
                            required.insert(parent);
                        }
                    }
                    PrDependencyPolicy::StackedOnly => {
                        if let Some(parent) = action.stacked_on {
                            required.insert(parent);
                        }
                    }
                }
                required.remove(&action.pr_number);

                for upstream in required {
                    if !all_prs.contains(&upstream) {
                        continue;
                    }
                    let satisfied = satisfied_so_far.contains(&upstream)
                        || canonical_of
                            .get(&upstream)
                            .is_some_and(|c| satisfied_so_far.contains(c));
                    if !satisfied {
                        return Err(PrExecutionRefusal {
                            code: PrRefusalCode::DependencyOrderViolation,
                            message: format!(
                                "Refused: PR #{} cannot merge because required upstream PR #{upstream} is not satisfied earlier in the plan under {} policy.",
                                action.pr_number,
                                policy.as_str()
                            ),
                            pr_number: Some(action.pr_number),
                            expected_plan_hash: None,
                            actual_plan_hash: Some(plan.plan_hash.clone()),
                        });
                    }
                }
                satisfied_so_far.insert(action.pr_number);
            }
            PrPlanActionKind::SkipEmpty => {
                satisfied_so_far.insert(action.pr_number);
            }
            PrPlanActionKind::CloseDuplicate => {
                if action
                    .duplicate_of
                    .is_some_and(|c| satisfied_so_far.contains(&c))
                {
                    satisfied_so_far.insert(action.pr_number);
                }
            }
            PrPlanActionKind::SkipConflict
            | PrPlanActionKind::SkipDependency
            | PrPlanActionKind::SkipCycle
            | PrPlanActionKind::SkipUnknown => {}
        }
    }

    Ok(())
}

/// Executes an approved PR plan using the default `gh` CLI executor and the
/// production gates. The one entry the MCP tool and `wl pr execute` call; no
/// approval ticket is minted here.
pub fn execute_plan(req: &PrExecuteRequest) -> Result<PrExecuteResult, CommandError> {
    execute_plan_with(req, &mut GhRemotePrExecutor, &mut HarnessPrGates)
}

/// Executes an approved PR plan confirmed in the Waylode desktop UI, minting a
/// single-use Ed25519 bulk approval ticket covering the exact verified plan
/// items before judging each command line through Manvi.
#[cfg(feature = "gui")]
pub fn execute_plan_with_desktop_approval(
    req: &PrExecuteRequest,
    app: crate::commands::AppAction,
) -> Result<PrExecuteResult, CommandError> {
    execute_plan_inner(
        req,
        &mut GhRemotePrExecutor,
        &mut HarnessPrGates,
        &mut |repo_path, observed| {
            crate::lappi::pr_triage::record_pr_triage_observed_action(repo_path, observed);
        },
        Some(app),
    )
}

/// Executes an approved PR plan with an injected [`RemotePrExecutor`] and
/// [`PrMutationGates`].
///
/// Returns `Err` before planning anything when the repository is not trusted.
/// Fails closed with a typed [`PrExecutionRefusal`] and performs zero remote
/// mutations if:
/// - `admin` is true;
/// - `approval_receipt` is missing, or does not contain the whole `plan_hash`
///   of the plan it approves;
/// - `plan_hash` is missing or does not match the freshly computed plan hash;
/// - any `expected_head_shas` entry does not match the current local ref OID,
///   or a PR the plan would merge or close has no entry at all;
/// - the command gate refuses, or cannot judge, any merge or close command
///   line in the plan (every one is judged before the first runs).
///
/// Each merge is then preceded by the fresh preflight merge gate for that PR
/// at its pinned head; a refusal, or a gate that could not run, stops the plan
/// there and reports what already ran.
pub fn execute_plan_with<E: RemotePrExecutor, G: PrMutationGates>(
    req: &PrExecuteRequest,
    executor: &mut E,
    gates: &mut G,
) -> Result<PrExecuteResult, CommandError> {
    execute_plan_with_observer(req, executor, gates, &mut |repo_path, observed| {
        crate::lappi::pr_triage::record_pr_triage_observed_action(repo_path, observed);
    })
}

/// Executes an approved PR plan with an explicit PR triage outcome observer
/// (used by tests to inject a temporary held-out caller-record store).
pub(crate) fn execute_plan_with_observer<E, G, F>(
    req: &PrExecuteRequest,
    executor: &mut E,
    gates: &mut G,
    observe_outcome: &mut F,
) -> Result<PrExecuteResult, CommandError>
where
    E: RemotePrExecutor,
    G: PrMutationGates,
    F: FnMut(&str, &crate::lappi::record::PrTriageObservedAction),
{
    #[cfg(feature = "gui")]
    {
        execute_plan_inner(req, executor, gates, observe_outcome, None)
    }
    #[cfg(not(feature = "gui"))]
    {
        execute_plan_inner(req, executor, gates, observe_outcome)
    }
}

fn execute_plan_inner<E, G, F>(
    req: &PrExecuteRequest,
    executor: &mut E,
    gates: &mut G,
    observe_outcome: &mut F,
    #[cfg(feature = "gui")] desktop_app: Option<crate::commands::AppAction>,
) -> Result<PrExecuteResult, CommandError>
where
    E: RemotePrExecutor,
    G: PrMutationGates,
    F: FnMut(&str, &crate::lappi::record::PrTriageObservedAction),
{
    // Repository trust: `validate_repo` requires a person's approval.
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

    // The receipt must say which plan it approves. A free-text label such as
    // `rcpt-1` approves nothing in particular, so it is refused. This binds a
    // confirmation to the plan; it does not authenticate who typed it. That is
    // the command gate's job below, where only a signed approval ticket clears
    // the hard `command.remote_pr_mutation` rule.
    if !receipt_names_plan(receipt, supplied_hash) {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::InvalidApprovalReceipt,
                message: format!(
                    "Refused: approval_receipt must name the plan it approves; include the whole plan_hash `{supplied_hash}`."
                ),
                pr_number: None,
                expected_plan_hash: Some(supplied_hash.to_string()),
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
        dependency_policy: req.dependency_policy,
        // What rules would settle is not in the hash, so it is not asked again.
        auto_resolve: false,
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
        let made_in_app = match req.dependency_policy.policy() {
            PrDependencyPolicy::Strict => {
                " A plan made in the app that ignores guessed dependencies can only be executed there."
            }
            PrDependencyPolicy::StackedOnly => "",
        };
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::PlanHashMismatch,
                message: format!(
                    "Refused: plan_hash mismatch (supplied {supplied_hash}, current {}). Head SHAs or plan state changed; re-run dry-run and re-approve.{made_in_app}",
                    plan.plan_hash
                ),
                pr_number: None,
                expected_plan_hash: Some(supplied_hash.to_string()),
                actual_plan_hash: Some(plan.plan_hash.clone()),
            },
        ));
    }

    if plan.ready_to_merge == 0 && plan.duplicate_closures == 0 {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::EmptyPlan,
                message: "Refused: plan contains zero merge or duplicate-closure actions."
                    .to_string(),
                pr_number: None,
                expected_plan_hash: Some(supplied_hash.to_string()),
                actual_plan_hash: Some(plan.plan_hash.clone()),
            },
        ));
    }

    // The reviewed-head pin a single `waylode_pr_merge` requires (`head_oid`)
    // is required here for every PR the plan would change. The loop above
    // already refused a pin that disagrees with the plan.
    if let Some(unpinned) = plan.actions.iter().find(|a| {
        matches!(
            a.action,
            PrPlanActionKind::Merge | PrPlanActionKind::CloseDuplicate
        ) && !req.expected_head_shas.contains_key(&a.pr_number)
    }) {
        return Ok(refused_result(
            repo_str,
            req,
            PrExecutionRefusal {
                code: PrRefusalCode::UnpinnedHeadSha,
                message: format!(
                    "Refused: PR #{} would be {} but expected_head_shas does not pin its head (expected {}). Pin every merged or closed PR to the head that was reviewed.",
                    unpinned.pr_number,
                    if unpinned.action == PrPlanActionKind::Merge {
                        "merged"
                    } else {
                        "closed"
                    },
                    unpinned.head_sha
                ),
                pr_number: Some(unpinned.pr_number),
                expected_plan_hash: Some(supplied_hash.to_string()),
                actual_plan_hash: Some(plan.plan_hash.clone()),
            },
        ));
    }

    if let Err(mut refusal) = validate_plan_dependency_order(&plan, req.dependency_policy.policy())
    {
        refusal.expected_plan_hash = Some(supplied_hash.to_string());
        return Ok(refused_result(repo_str, req, refusal));
    }

    let target_repo = gates.target(&repo_str, req.repository.as_deref())?;
    let repo_flags = crate::github::gh_repo_flags(&target_repo);

    // Every remote mutation, rendered once. The command gate judges each of
    // these, and the executor later runs exactly these.
    let mutations: Vec<(&PrPlanAction, Vec<String>)> = plan
        .actions
        .iter()
        .filter_map(|action| match action.action {
            PrPlanActionKind::Merge => Some((
                action,
                merge_argv(
                    action.pr_number,
                    action.merge_method,
                    &action.head_sha,
                    action.delete_branch && !action.is_locked_in,
                ),
            )),
            PrPlanActionKind::CloseDuplicate => Some((
                action,
                close_duplicate_argv(
                    action.pr_number,
                    action.duplicate_of.unwrap_or(0),
                    &action.patch_id,
                ),
            )),
            PrPlanActionKind::SkipConflict
            | PrPlanActionKind::SkipDependency
            | PrPlanActionKind::SkipCycle
            | PrPlanActionKind::SkipEmpty
            | PrPlanActionKind::SkipUnknown => None,
        })
        .map(|(action, mut argv)| {
            argv.extend(repo_flags.iter().cloned());
            (action, argv)
        })
        .collect();

    // When confirmed in the Waylode desktop UI (and no explicit ticket was
    // supplied), mint one Ed25519 bulk approval ticket bound to the exact
    // verified plan items so each merge/close command passes `manvi serve`.
    #[cfg(feature = "gui")]
    let minted_desktop_ticket = if req.approval_ticket.is_none() {
        if let Some(app) = desktop_app {
            let items: Vec<crate::harness::approval_ticket::BulkPlanItem> = mutations
                .iter()
                .map(|(action, _)| match action.action {
                    PrPlanActionKind::Merge => {
                        let method = match action.merge_method {
                            PrMergeMethod::Merge => "merge",
                            PrMergeMethod::Squash => "squash",
                            PrMergeMethod::Rebase => "rebase",
                        };
                        crate::harness::approval_ticket::BulkPlanItem {
                            number: action.pr_number,
                            action: "merge".to_string(),
                            head_oid: action.head_sha.clone(),
                            method: method.to_string(),
                            delete_branch: action.delete_branch && !action.is_locked_in,
                            comment: String::new(),
                        }
                    }
                    PrPlanActionKind::CloseDuplicate => {
                        crate::harness::approval_ticket::BulkPlanItem {
                            number: action.pr_number,
                            action: "close".to_string(),
                            head_oid: action.head_sha.clone(),
                            method: String::new(),
                            delete_branch: false,
                            comment: String::new(),
                        }
                    }
                    _ => unreachable!("mutations contains only Merge and CloseDuplicate"),
                })
                .collect();
            crate::harness::approval_ticket::mint_desktop_ticket(
                app,
                &target_repo.slug(),
                items,
                req.approved_by.as_deref(),
            )
            .map_err(CommandError::from)?
        } else {
            None
        }
    } else {
        None
    };
    #[cfg(not(feature = "gui"))]
    let minted_desktop_ticket: Option<crate::harness::approval_ticket::ApprovalTicket> = None;
    let effective_ticket = req
        .approval_ticket
        .as_ref()
        .or(minted_desktop_ticket.as_ref());

    // All judged before any runs, so a refused close cannot follow a merge
    // that already landed.
    for (action, argv) in &mutations {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        if let Err(refused) = gates.guard_with_ticket(&repo_str, &refs, effective_ticket) {
            return Ok(refused_result(
                repo_str,
                req,
                PrExecutionRefusal {
                    code: if refused.detail().is_some() {
                        PrRefusalCode::ManviRefused
                    } else {
                        PrRefusalCode::CommandGateRefused
                    },
                    message: format!(
                        "Refused: the command gate did not admit `{}` for PR #{}: {}",
                        refs[..refs.len().min(3)].join(" "),
                        action.pr_number,
                        refused.message()
                    ),
                    pr_number: Some(action.pr_number),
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
    let mut argvs = mutations.iter().map(|(_, argv)| argv);

    for action in &plan.actions {
        let status = match action.action {
            PrPlanActionKind::SkipConflict
            | PrPlanActionKind::SkipDependency
            | PrPlanActionKind::SkipCycle
            | PrPlanActionKind::SkipEmpty
            | PrPlanActionKind::SkipUnknown => {
                skipped_count += 1;
                executed.push(PrExecutedAction {
                    pr_number: action.pr_number,
                    action: action.action,
                    head_sha: action.head_sha.clone(),
                    status: "skipped".to_string(),
                    detail: action.reason.clone(),
                });
                continue;
            }
            PrPlanActionKind::Merge => "merged",
            PrPlanActionKind::CloseDuplicate => "closed_duplicate",
        };
        let argv = argvs
            .next()
            .expect("one rendered command line per merge or close action");
        if executed_count > 0 && !delay.is_zero() {
            thread::sleep(delay);
        }
        // Fresh for each merge: an earlier merge in this plan moves the base,
        // so a verdict taken before it says nothing about this one.
        let outcome = if action.action == PrPlanActionKind::Merge {
            gates
                .merge_gate(&repo_str, action.pr_number, &action.head_sha)
                .map_err(|refused| PrExecutionRefusal {
                    code: PrRefusalCode::PreflightGateRefused,
                    message: refused.into_message(),
                    pr_number: Some(action.pr_number),
                    expected_plan_hash: None,
                    actual_plan_hash: None,
                })
        } else {
            Ok(())
        }
        .and_then(|()| executor.run_mutation(&repo, action.pr_number, argv));
        match outcome {
            Ok(detail) => {
                match action.action {
                    PrPlanActionKind::Merge => {
                        let method = match action.merge_method {
                            PrMergeMethod::Merge => crate::github::PrMergeMethod::Merge,
                            PrMergeMethod::Squash => crate::github::PrMergeMethod::Squash,
                            PrMergeMethod::Rebase => crate::github::PrMergeMethod::Rebase,
                        };
                        observe_outcome(
                            &repo_str,
                            &crate::lappi::record::PrTriageObservedAction::Merge {
                                pr_number: action.pr_number,
                                method,
                                delete_branch: action.delete_branch && !action.is_locked_in,
                                override_preflight: false,
                            },
                        );
                    }
                    PrPlanActionKind::CloseDuplicate => {
                        observe_outcome(
                            &repo_str,
                            &crate::lappi::record::PrTriageObservedAction::CloseDuplicate {
                                pr_number: action.pr_number,
                                duplicate_of: action.duplicate_of,
                            },
                        );
                    }
                    PrPlanActionKind::SkipConflict
                    | PrPlanActionKind::SkipDependency
                    | PrPlanActionKind::SkipCycle
                    | PrPlanActionKind::SkipEmpty
                    | PrPlanActionKind::SkipUnknown => {}
                }
                executed_count += 1;
                executed.push(PrExecutedAction {
                    pr_number: action.pr_number,
                    action: action.action,
                    head_sha: action.head_sha.clone(),
                    status: status.to_string(),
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

/// Whether `receipt` contains the whole `plan_hash`, ignoring case. The receipt
/// must contain all of it. The panel's `receiptNamesPlan` in
/// `src/lib/github/mergePlan.ts` asks the same.
fn receipt_names_plan(receipt: &str, plan_hash: &str) -> bool {
    !plan_hash.is_empty()
        && receipt
            .to_ascii_lowercase()
            .contains(&plan_hash.to_ascii_lowercase())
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
pub(crate) fn discover_local_pr_refs(
    repo: &Path,
) -> Result<BTreeMap<u64, (String, String)>, CommandError> {
    discover_unmerged_pr_refs(repo, &[])
}

/// [`discover_local_pr_refs`] without the PRs whose head one of `bases` (commits
/// or refs that resolve) already contains. A squash-merged PR is not contained
/// in anything, so it is still listed.
pub(crate) fn discover_unmerged_pr_refs(
    repo: &Path,
    bases: &[&str],
) -> Result<BTreeMap<u64, (String, String)>, CommandError> {
    let unmerged: Vec<String> = bases
        .iter()
        .map(|base| format!("--no-merged={base}"))
        .collect();
    let mut args = vec!["for-each-ref", "--format=%(refname) %(objectname)"];
    args.extend(unmerged.iter().map(String::as_str));
    args.extend([PR_REF_PREFIX, LEGACY_PR_REF_PREFIX]);
    let raw = git_text(repo, &args)?;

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

/// The commits the locked branches point at, here and on `origin`.
///
/// One git process for every name. A lookup per name, repeated for each pull
/// request, started 36 processes to list three of them, and a repository with a
/// dozen or more ran into the spawn limit (see `engine::process`). An error is
/// returned rather than read as "no such branch": the answer decides whether a
/// merge may delete the head branch.
fn read_locked_tips(
    repo: &Path,
    locked_set: &BTreeSet<String>,
) -> Result<HashSet<String>, CommandError> {
    let names: BTreeSet<String> = locked_set
        .iter()
        .flat_map(|locked| {
            [
                format!("refs/heads/{locked}"),
                format!("refs/remotes/origin/{locked}"),
            ]
        })
        .collect();
    let mut args = vec!["for-each-ref", "--format=%(objectname) %(refname)"];
    args.extend(names.iter().map(String::as_str));
    let raw = git_text(repo, &args)?;
    Ok(raw
        .lines()
        .filter_map(|line| line.split_once(' '))
        // `refs/heads/dev` also lists `refs/heads/dev/x`, which is not locked.
        .filter(|(_, refname)| names.contains(*refname))
        .map(|(oid, _)| oid.to_string())
        .collect())
}

/// Whether `ref_name` is a locked branch, or `head_sha` is the tip of one.
fn is_branch_locked(
    ref_name: &str,
    head_sha: &str,
    locked_set: &BTreeSet<String>,
    locked_tips: &HashSet<String>,
) -> bool {
    locked_set.contains(ref_name) || locked_tips.contains(head_sha)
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
            // Submodules are listed whatever `.gitmodules` says.
            "--ignore-submodules=none",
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
    combined_edges: &[PrDependencyEdge],
) -> (Vec<u64>, Vec<Vec<u64>>) {
    let pr_numbers: Vec<u64> = pr_map.keys().copied().collect();
    let (mut ordered, cycles) = compute_topological_order(&pr_numbers, combined_edges);

    // Within any cyclic tail, preserve hard git-ancestry `stacked_on` ordering
    // so a stacked child is never evaluated before its stacked parent.
    if !cycles.is_empty() {
        let cycle_nodes: HashSet<u64> = cycles.iter().flatten().copied().collect();
        let acyclic_prefix: Vec<u64> = ordered
            .iter()
            .copied()
            .filter(|n| !cycle_nodes.contains(n))
            .collect();
        let mut cycle_tail: Vec<u64> = ordered
            .iter()
            .copied()
            .filter(|n| cycle_nodes.contains(n))
            .collect();
        let stacked_edges: Vec<PrDependencyEdge> = cycle_tail
            .iter()
            .filter_map(|&num| {
                let parent = pr_map.get(&num)?.0.stacked_on?;
                if cycle_nodes.contains(&parent) && parent != num {
                    Some(PrDependencyEdge {
                        upstream_pr: parent,
                        downstream_pr: num,
                        basis: "stacked_branch".to_string(),
                        evidence: Vec::new(),
                    })
                } else {
                    None
                }
            })
            .collect();
        if !stacked_edges.is_empty() {
            let (reordered_tail, _) = compute_topological_order(&cycle_tail, &stacked_edges);
            cycle_tail = reordered_tail;
        }
        ordered = acyclic_prefix;
        ordered.extend(cycle_tail);
    }

    (ordered, cycles)
}

/// Computes the deterministic SHA-256 hash pinning a dry-run plan's base,
/// merge method, dependency policy, and ordered per-PR actions (including
/// `SkipDependency`, `SkipCycle`, `SkipUnknown`, `blocked_by`, and
/// `ignored_dependencies`).
pub fn compute_plan_hash(
    base_ref: &str,
    base_sha: &str,
    merge_method: PrMergeMethod,
    dependency_policy: PrDependencyPolicy,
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
        blocked_by: &'a [u64],
        ignored_dependencies: &'a [u64],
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
            blocked_by: &a.blocked_by,
            ignored_dependencies: &a.ignored_dependencies,
        })
        .collect();

    let payload = serde_json::json!({
        "base_ref": base_ref,
        "base_sha": base_sha,
        "merge_method": merge_method,
        "dependency_policy": dependency_policy,
        "actions": canonical,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    waylode_protocol::canonical::hex_encode(&digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// What a person picks in the app. The app's own way to it is tested in
    /// `commands`; here only this module's private field reaches it.
    const IGNORING_GUESSES: RequestedDependencyPolicy =
        RequestedDependencyPolicy(PrDependencyPolicy::StackedOnly);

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
        crate::test_support::git_stdout(repo, args)
            .trim()
            .to_string()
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

    /// Records every command line it is asked to run, and runs none.
    struct RecordingExecutor {
        merges: Vec<(u64, Vec<String>)>,
        closures: Vec<(u64, Vec<String>)>,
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
        fn run_mutation(
            &mut self,
            _repo: &Path,
            pr_number: u64,
            argv: &[String],
        ) -> Result<String, PrExecutionRefusal> {
            match argv.get(2).map(String::as_str) {
                Some("merge") => self.merges.push((pr_number, argv.to_vec())),
                Some("close") => self.closures.push((pr_number, argv.to_vec())),
                other => panic!("unexpected mutation {other:?} in {argv:?}"),
            }
            Ok(format!("ran {}", argv.join(" ")))
        }
    }

    /// A moved submodule counts in the patch id, whatever `.gitmodules` says.
    #[test]
    fn a_submodule_that_diffs_ignore_counts_in_the_patch_id() {
        let dir = init_repo();
        let repo = dir.path();
        let submodule_at = |digit: &str| {
            let entry = format!("160000,{},sub", digit.repeat(40));
            run_git(repo, &["update-index", "--add", "--cacheinfo", &entry]);
        };
        fs::write(
            repo.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = all\n",
        )
        .unwrap();
        run_git(repo, &["add", ".gitmodules"]);
        submodule_at("1");
        run_git(repo, &["commit", "-m", "base"]);
        let base = run_git(repo, &["rev-parse", "HEAD"]);
        let moved_to = |digit: &str| {
            submodule_at(digit);
            let tree = run_git(repo, &["write-tree"]);
            run_git(repo, &["commit-tree", &tree, "-p", &base, "-m", digit])
        };
        let two = moved_to("2");
        let three = moved_to("3");

        let (id_two, empty) = compute_canonical_patch_id(repo, &base, &two).unwrap();
        assert!(!empty);
        let (id_three, _) = compute_canonical_patch_id(repo, &base, &three).unwrap();
        assert_ne!(id_two, id_three);
    }

    /// The value after `flag` in `argv`.
    fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
        argv.iter()
            .position(|a| a == flag)
            .and_then(|i| argv.get(i + 1))
            .map(String::as_str)
    }

    /// Gates that record what they were asked and answer as configured.
    #[derive(Default)]
    struct FakeGates {
        guarded: Vec<Vec<String>>,
        merge_gated: Vec<(u64, String)>,
        /// Refuse any command line whose gh subcommand (`merge`, `close`) is this.
        refuse_command: Option<&'static str>,
        /// Refuse every merge gate with this message.
        refuse_merge_gate: Option<&'static str>,
    }

    impl PrMutationGates for FakeGates {
        fn target(
            &mut self,
            _repo_path: &str,
            _named: Option<&str>,
        ) -> Result<GitHubRepoRef, CommandError> {
            Ok(GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                name: "app".into(),
            })
        }

        fn guard(&mut self, _repo_path: &str, argv: &[&str]) -> Result<(), CommandError> {
            self.guarded
                .push(argv.iter().map(|s| s.to_string()).collect());
            match self.refuse_command {
                Some(sub) if argv.get(2) == Some(&sub) => {
                    Err(format!("command gate refused gh pr {sub}").into())
                }
                _ => Ok(()),
            }
        }

        fn merge_gate(
            &mut self,
            _repo_path: &str,
            pr_number: u64,
            pinned_head_sha: &str,
        ) -> Result<(), CommandError> {
            self.merge_gated
                .push((pr_number, pinned_head_sha.to_string()));
            match self.refuse_merge_gate {
                Some(message) => Err(CommandError::plain(message)),
                None => Ok(()),
            }
        }
    }

    #[test]
    fn a_plan_merges_only_in_a_repository_the_caller_can_be_held_to() {
        let dir = init_repo();
        for (name, url) in [
            ("origin", "https://github.com/me/app.git"),
            ("upstream", "https://github.com/acme/app.git"),
        ] {
            run_git(dir.path(), &["remote", "add", name, url]);
        }
        run_git(
            dir.path(),
            &["config", "remote.upstream.gh-resolved", "base"],
        );
        let root = dir.path().to_string_lossy().to_string();
        let target = |named: Option<&str>| {
            HarnessPrGates
                .target(&root, named)
                .map(|repo| repo.slug())
                .map_err(CommandError::into_message)
        };
        let unnamed = target(None).unwrap_err();
        assert!(unnamed.contains("its `origin` is me/app"), "{unnamed}");
        assert_eq!(target(Some("acme/app")), Ok("acme/app".to_string()));
        let fork = target(Some("me/app")).unwrap_err();
        assert!(fork.contains("cannot merge one in me/app"), "{fork}");
    }

    /// A receipt that names `plan`, as a person approving it would write.
    fn receipt_for(plan: &PrDryRunPlan) -> String {
        format!("owner approved plan {}", plan.plan_hash)
    }

    fn list_with_locked(repo: &Path, locked: &[&str]) -> Result<PrListResult, CommandError> {
        list_prs(&PrListRequest {
            repo_path: repo.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: locked.iter().map(|name| name.to_string()).collect(),
        })
    }

    #[test]
    fn a_pull_request_at_the_tip_of_a_locked_branch_is_locked_in() {
        let dir = init_repo();
        let mut heads = HashMap::new();
        for number in 1..=6 {
            let file = format!("f{number}.txt");
            let sha = create_pr_ref(dir.path(), "main", number, &file, "x\n", "change");
            heads.insert(number, sha);
        }
        for (refname, number) in [
            ("refs/heads/release", 1),
            ("refs/remotes/origin/develop", 2),
            ("refs/heads/mine", 3),
            // Under a locked name, or matching one as a pattern, is not locked.
            ("refs/heads/dev/topic", 4),
            ("refs/heads/feature-a", 5),
        ] {
            run_git(dir.path(), &["update-ref", refname, &heads[&number]]);
        }
        let list = list_with_locked(dir.path(), &["mine", "feature-*"]).expect("list_prs");
        let locked: Vec<u64> = list
            .prs
            .iter()
            .filter(|pr| pr.is_locked_in)
            .map(|pr| pr.number)
            .collect();
        assert_eq!(locked, vec![1, 2, 3]);
    }

    #[test]
    fn the_locked_branches_are_read_once_however_many_pull_requests_there_are() {
        let spawned = |count: u64| {
            let dir = init_repo();
            for number in 1..=count {
                let file = format!("f{number}.txt");
                create_pr_ref(dir.path(), "main", number, &file, "x\n", "change");
            }
            let before = crate::engine::process::spawn_log::spawns_in(dir.path()).len();
            let list = list_with_locked(dir.path(), &[]).expect("list_prs");
            assert_eq!(list.total as u64, count);
            crate::engine::process::spawn_log::spawns_in(dir.path()).len() - before
        };
        let (one, four) = (spawned(1), spawned(4));
        assert!(one > 0, "the count sees no git at all");
        // What a further pull request costs: its merge base, its commit, its
        // files and its ancestors. A lookup per locked name made it 16.
        assert!(
            four - one <= 3 * 4,
            "{one} git processes for one pull request, {four} for four"
        );
    }

    #[test]
    fn locked_branches_that_could_not_be_read_are_an_error_not_unlocked() {
        let dir = init_repo();
        let locked = build_locked_set(&[]);
        assert!(read_locked_tips(dir.path(), &locked).is_ok());
        let refused =
            crate::engine::process::with_forced_deferral(|| read_locked_tips(dir.path(), &locked));
        let message = refused.expect_err("nothing was read").into_message();
        assert!(message.contains("deferred under load"), "{message}");
    }

    #[test]
    fn clusters_duplicate_patches_deterministically_offline() {
        let dir = init_repo();
        // PR 10 and PR 12 make the exact same code change with different commit messages.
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
        // PR 15 makes a different change.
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
        // PR 20 is stacked on PR 10 (PR 10 -> PR 20). Even though 20 > 10, test reverse numbering too:
        // PR 5 is stacked on PR 30!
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

        // Advance main on conflict.txt, while PR 40 modifies conflict.txt from an older base.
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
            ..Default::default()
        })
        .expect("plan_dry_run");

        assert!(plan.ok);
        assert_eq!(plan.ready_to_merge, 2);
        assert_eq!(plan.skipped, 1);

        // PR 30 MUST come before PR 5 even though 5 < 30.
        let pos30 = plan.actions.iter().position(|a| a.pr_number == 30).unwrap();
        let pos5 = plan.actions.iter().position(|a| a.pr_number == 5).unwrap();
        assert!(pos30 < pos5, "stacked base #30 must precede dependent #5");
        assert_eq!(plan.actions[pos5].stacked_on, Some(30));

        let pr40 = plan.actions.iter().find(|a| a.pr_number == 40).unwrap();
        assert_eq!(pr40.action, PrPlanActionKind::SkipConflict);
        assert!(pr40.has_conflicts);
    }

    #[test]
    fn execute_plan_fails_closed_without_receipt_or_with_stale_sha() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        let receipt = receipt_for(&plan);

        // 1. Missing approval receipt -> refused, zero remote mutations.
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates::default();
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &pins, "   "),
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::MissingApprovalReceipt
        );
        assert!(exec.merges.is_empty() && exec.closures.is_empty());

        // 2. Stale head SHA -> refused, zero remote mutations.
        let mut stale = pins.clone();
        stale.insert(1, "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string());
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &stale, &receipt),
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::StaleHeadSha
        );
        assert!(exec.merges.is_empty() && exec.closures.is_empty());

        // 3. Admin bypass -> refused, zero remote mutations.
        let res = execute_plan_with(
            &PrExecuteRequest {
                admin: true,
                ..approved_request(&dir, &plan, &pins, &receipt)
            },
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::AdminBypassForbidden
        );
        assert!(exec.merges.is_empty() && exec.closures.is_empty());
        assert!(gates.guarded.is_empty() && gates.merge_gated.is_empty());

        // 4. Receipt naming the plan + matching plan_hash + every head pinned
        //    -> executes merge + duplicate close, each through the gates.
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &pins, &receipt),
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
        assert_eq!(res.executed_count, 2);
        assert_eq!(exec.merges.len(), 1);
        assert_eq!(exec.merges[0].0, 1);
        assert_eq!(
            flag_value(&exec.merges[0].1, "--match-head-commit"),
            Some(pins[&1].as_str())
        );
        assert_eq!(exec.closures.len(), 1);
        assert_eq!(exec.closures[0].0, 2);
        assert!(
            flag_value(&exec.closures[0].1, "--comment")
                .is_some_and(|c| c.contains("duplicate of #1")),
            "{:?}",
            exec.closures[0].1
        );
        assert_eq!(gates.merge_gated, vec![(1, pins[&1].clone())]);
    }

    /// A repository with one PR ready to merge (#1) and its duplicate (#2),
    /// planned, with every mutated head pinned.
    fn planned_merge_and_duplicate() -> (TempDir, PrDryRunPlan, BTreeMap<u64, String>) {
        let dir = init_repo();
        let sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
        let sha2 = create_pr_ref(dir.path(), "main", 2, "a.txt", "a\n", "PR 2 dup");
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            ..Default::default()
        })
        .expect("plan");
        let pins = BTreeMap::from([(1, sha1), (2, sha2)]);
        (dir, plan, pins)
    }

    fn approved_request(
        dir: &TempDir,
        plan: &PrDryRunPlan,
        pins: &BTreeMap<u64, String>,
        receipt: &str,
    ) -> PrExecuteRequest {
        PrExecuteRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            plan_hash: plan.plan_hash.clone(),
            approval_receipt: receipt.to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            expected_head_shas: pins.clone(),
            rate_limit_delay_ms: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn execute_plan_rejects_a_receipt_that_does_not_name_the_plan() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        for receipt in [
            "rcpt-1",
            "abcd",
            "owner-approved-1234",
            &plan.plan_hash[..12],
            format!("approved plan {}", &plan.plan_hash[..63]).as_str(),
            format!("approved plan {}", &plan.plan_hash[1..]).as_str(),
        ] {
            let mut exec = RecordingExecutor::new();
            let mut gates = FakeGates::default();
            let res = execute_plan_with(
                &approved_request(&dir, &plan, &pins, receipt),
                &mut exec,
                &mut gates,
            )
            .expect("execute");
            assert!(!res.ok, "{receipt:?} was accepted as an approval");
            assert_eq!(
                res.refusal.as_ref().unwrap().code,
                PrRefusalCode::InvalidApprovalReceipt,
                "{receipt:?}"
            );
            assert!(
                exec.merges.is_empty() && exec.closures.is_empty(),
                "{receipt:?} reached the forge"
            );
        }

        // Naming the plan, in either case, is what approves it.
        let upper = format!("APPROVED {}", plan.plan_hash.to_ascii_uppercase());
        let mut exec = RecordingExecutor::new();
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &pins, &upper),
            &mut exec,
            &mut FakeGates::default(),
        )
        .expect("execute");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
    }

    #[test]
    fn execute_plan_requires_every_merged_or_closed_head_pinned() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        // #1 (merge) pinned, #2 (close) not: the close is what is refused.
        let only_merge = BTreeMap::from([(1, pins[&1].clone())]);
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates::default();
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &only_merge, &receipt_for(&plan)),
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(!res.ok);
        let refusal = res.refusal.unwrap();
        assert_eq!(refusal.code, PrRefusalCode::UnpinnedHeadSha);
        assert_eq!(refusal.pr_number, Some(2));
        assert!(exec.merges.is_empty() && exec.closures.is_empty());
        assert!(gates.guarded.is_empty());
    }

    #[test]
    fn execute_plan_guards_the_exact_close_and_merge_command_lines() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        let req = approved_request(&dir, &plan, &pins, &receipt_for(&plan));

        // Every command line is judged, and what runs is what was judged.
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates::default();
        let res = execute_plan_with(&req, &mut exec, &mut gates).expect("execute");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
        let ran: Vec<Vec<String>> = exec
            .merges
            .iter()
            .chain(&exec.closures)
            .map(|(_, argv)| argv.clone())
            .collect();
        assert_eq!(gates.guarded.len(), 2, "{:?}", gates.guarded);
        for argv in &ran {
            assert!(gates.guarded.contains(argv), "{argv:?} ran unjudged");
            assert!(
                argv.ends_with(&["--repo".to_string(), "acme/app".to_string()]),
                "{argv:?} does not say where it goes"
            );
        }
        assert!(gates
            .guarded
            .iter()
            .any(|argv| argv[..4] == ["gh", "pr", "close", "2"]));
        assert!(gates
            .guarded
            .iter()
            .any(|argv| argv[..4] == ["gh", "pr", "merge", "1"]));

        // A refused close stops the plan before anything runs: the merge, which
        // the gate would have admitted, does not land either.
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates {
            refuse_command: Some("close"),
            ..FakeGates::default()
        };
        let res = execute_plan_with(&req, &mut exec, &mut gates).expect("execute");
        assert!(!res.ok);
        let refusal = res.refusal.unwrap();
        assert_eq!(refusal.code, PrRefusalCode::CommandGateRefused);
        assert_eq!(refusal.pr_number, Some(2));
        assert!(refusal.message.contains("command gate refused gh pr close"));
        assert!(exec.merges.is_empty() && exec.closures.is_empty());
        assert!(gates.merge_gated.is_empty());
    }

    #[test]
    fn execute_plan_refuses_a_merge_whose_preflight_gate_fails() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates {
            refuse_merge_gate: Some(
                "Preflight gate refused merge for PR #1: 1 CI check run(s) failed: test",
            ),
            ..FakeGates::default()
        };
        let res = execute_plan_with(
            &approved_request(&dir, &plan, &pins, &receipt_for(&plan)),
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(!res.ok);
        let refusal = res.refusal.unwrap();
        assert_eq!(refusal.code, PrRefusalCode::PreflightGateRefused);
        assert_eq!(refusal.pr_number, Some(1));
        assert!(refusal.message.contains("CI check run(s) failed"));
        // Asked about #1 at its pinned head, and #1 never reached the forge.
        assert_eq!(gates.merge_gated, vec![(1, pins[&1].clone())]);
        assert!(exec.merges.is_empty());
        assert_eq!(res.executed_count, 0);
    }

    #[test]
    fn execute_plan_refuses_when_a_gate_cannot_run() {
        let (dir, plan, pins) = planned_merge_and_duplicate();
        let req = approved_request(&dir, &plan, &pins, &receipt_for(&plan));

        // The command gate could not judge the line (a wedged harness): the
        // same refusal as a rule firing, never a pass.
        struct UnjudgedGates;
        impl PrMutationGates for UnjudgedGates {
            fn target(&mut self, _: &str, _: Option<&str>) -> Result<GitHubRepoRef, CommandError> {
                FakeGates::default().target("", None)
            }
            fn guard(&mut self, _repo_path: &str, _argv: &[&str]) -> Result<(), CommandError> {
                Err(CommandError::plain(
                    "The command gate could not run, so this was not checked",
                ))
            }
            fn merge_gate(&mut self, _: &str, _: u64, _: &str) -> Result<(), CommandError> {
                panic!("no merge gate runs after the command gate refused")
            }
        }
        let mut exec = RecordingExecutor::new();
        let res = execute_plan_with(&req, &mut exec, &mut UnjudgedGates).expect("execute");
        assert!(!res.ok);
        assert_eq!(res.refusal.unwrap().code, PrRefusalCode::CommandGateRefused);
        assert!(exec.merges.is_empty() && exec.closures.is_empty());

        // The preflight could not read the pull request (gh missing): the
        // production merge gate's own words for that, refused.
        let report_that_read_nothing = "Preflight gate refused merge for PR #1: preflight could not read the head commit of PR #1 (gh is not installed)";
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates {
            refuse_merge_gate: Some(report_that_read_nothing),
            ..FakeGates::default()
        };
        let res = execute_plan_with(&req, &mut exec, &mut gates).expect("execute");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.unwrap().code,
            PrRefusalCode::PreflightGateRefused
        );
        assert!(exec.merges.is_empty());
    }

    /// The production merge gate, not a stand-in: on a trusted repository
    /// whose pull request cannot be read (no forge remote, or no `gh` at all,
    /// whichever this machine has), it refuses rather than admitting a merge.
    #[test]
    fn the_production_merge_gate_refuses_a_pull_request_it_cannot_read() {
        let dir = init_repo();
        let sha = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
        let repo = dir.path().to_string_lossy().to_string();
        let refused = HarnessPrGates
            .merge_gate(&repo, 1, &sha)
            .expect_err("a merge gate that read no pull request must refuse");
        assert!(!refused.message().is_empty());
    }

    #[test]
    fn stage2_ast_clustering_type1_merges_and_type2_type3_stay_advisory() {
        let dir = init_repo();
        let base_rs = r#"pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 0;
    for value in items {
        if *value > 0 {
            total += (*value) * factor;
        } else {
            total -= *value;
        }
    }
    if total > 1000 {
        return 1000;
    }
    total
}
"#;
        std::fs::write(dir.path().join("lib.rs"), base_rs).expect("write base");
        run_git(dir.path(), &["add", "lib.rs"]);
        run_git(dir.path(), &["commit", "-m", "add lib.rs"]);

        let pr20_rs = r#"pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;
        // PR 21: Type-1 exact AST duplicate (comment + whitespace only difference).
        let pr21_rs = r#"// Identical AST with different comments and formatting
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    /* initial offset */
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2; // boosted
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;
        // PR 22: Type-2 structural match (variable renames -> advisory only, NEVER auto-closed).
        let pr22_rs = r#"pub fn compute_score(entries: &[i64], weight: i64) -> i64 {
    let mut acc: i64 = 1;
    for elem in entries {
        if *elem > 0 {
            acc += (*elem) * weight + 2;
        } else {
            acc -= *elem;
        }
    }
    if acc > 2000 {
        return 2000;
    }
    acc
}
"#;
        // PR 23: Type-3 near-clone (extra statement in body -> advisory only, NEVER auto-closed).
        let pr23_rs = r#"pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total < -500 {
        total = -500;
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;

        let _ = create_pr_ref(dir.path(), "main", 20, "lib.rs", pr20_rs, "PR 20");
        let _ = create_pr_ref(dir.path(), "main", 21, "lib.rs", pr21_rs, "PR 21");
        let _ = create_pr_ref(dir.path(), "main", 22, "lib.rs", pr22_rs, "PR 22");
        let _ = create_pr_ref(dir.path(), "main", 23, "lib.rs", pr23_rs, "PR 23");

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: Vec::new(),
        })
        .expect("cluster_prs");

        // PR 20 & PR 21 must merge into one deterministic Type-1 AST duplicate cluster.
        let c20 = res
            .clusters
            .iter()
            .find(|c| c.canonical_pr == 20)
            .expect("cluster 20");
        assert_eq!(c20.duplicate_prs, vec![21]);
        assert_eq!(c20.match_kind, PrClusterMatchKind::AstType1Exact);
        assert!(c20.ast_type1_hash.is_some());

        // PR 22 (Type-2) and PR 23 (Type-3) MUST remain separate clusters (not auto-closed).
        assert!(res
            .clusters
            .iter()
            .any(|c| c.canonical_pr == 22 && c.duplicate_prs.is_empty()));
        assert!(res
            .clusters
            .iter()
            .any(|c| c.canonical_pr == 23 && c.duplicate_prs.is_empty()));

        // Advisory clusters must surface Type-2 for (20, 22) and Type-3 for (20, 23).
        assert!(
            res.advisory_clusters.iter().any(|a| {
                a.canonical_pr == 20
                    && a.related_prs == vec![22]
                    && a.match_kind == PrAdvisoryMatchKind::AstType2Structural
            }),
            "expected Type-2 advisory cluster for #20/#22, got {:?}",
            res.advisory_clusters
        );
        assert!(
            res.advisory_clusters.iter().any(|a| {
                a.canonical_pr == 20
                    && a.related_prs == vec![23]
                    && a.match_kind == PrAdvisoryMatchKind::AstType3NearClone
                    && a.similarity >= DEFAULT_TYPE3_THRESHOLD
            }),
            "expected Type-3 advisory cluster for #20/#23, got {:?}",
            res.advisory_clusters
        );

        // Dry-run plan must schedule CloseDuplicate ONLY for #21, NEVER for #22 or #23.
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
            ..Default::default()
        })
        .expect("plan_dry_run");
        assert_eq!(plan.duplicate_closures, 1);
        let closed: Vec<u64> = plan
            .actions
            .iter()
            .filter(|a| a.action == PrPlanActionKind::CloseDuplicate)
            .map(|a| a.pr_number)
            .collect();
        assert_eq!(closed, vec![21]);
    }

    #[test]
    fn stage2_ast_type1_does_not_merge_when_non_ast_digest_differs() {
        let dir = init_repo();
        let base_rs = r#"pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 0;
    for value in items {
        if *value > 0 {
            total += (*value) * factor;
        } else {
            total -= *value;
        }
    }
    if total > 1000 {
        return 1000;
    }
    total
}
"#;
        std::fs::write(dir.path().join("lib.rs"), base_rs).expect("write base");
        std::fs::write(dir.path().join("config.json"), "{\"limit\":1000}\n").expect("write cfg");
        run_git(dir.path(), &["add", "lib.rs", "config.json"]);
        run_git(dir.path(), &["commit", "-m", "add lib.rs and config.json"]);

        let edited_rs = base_rs.replace("1000", "2000");
        let commented_rs = format!("// comment only\n{edited_rs}");

        // PR 30: edited_rs + config.json {"limit":2000}
        let make_two_file_pr = |pr_num: u64, rs: &str, cfg: &str| {
            let branch = format!("pr-{pr_num}");
            run_git(dir.path(), &["checkout", "-B", &branch, "main"]);
            std::fs::write(dir.path().join("lib.rs"), rs).unwrap();
            std::fs::write(dir.path().join("config.json"), cfg).unwrap();
            run_git(dir.path(), &["add", "lib.rs", "config.json"]);
            run_git(dir.path(), &["commit", "-m", &format!("PR {pr_num}")]);
            let sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
            run_git(
                dir.path(),
                &["update-ref", &format!("{PR_REF_PREFIX}{pr_num}/head"), &sha],
            );
            run_git(dir.path(), &["checkout", "main"]);
        };

        make_two_file_pr(30, &edited_rs, "{\"limit\":2000}\n");
        make_two_file_pr(31, &commented_rs, "{\"limit\":3000}\n");

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: Vec::new(),
        })
        .expect("cluster_prs");

        // Different non-AST config.json MUST prevent Type-1 duplicate merging.
        assert_eq!(res.duplicate_count, 0);
        assert_eq!(res.clusters.len(), 2);
    }

    #[test]
    fn stage2_ast_type1_does_not_merge_when_top_level_rust_declarations_or_modifiers_differ() {
        let dir = init_repo();
        let base_rs = "pub fn compute(x: i64) -> i64 {\n    x + 1\n}\n";
        std::fs::write(dir.path().join("lib.rs"), base_rs).expect("write base");
        run_git(dir.path(), &["add", "lib.rs"]);
        run_git(dir.path(), &["commit", "-m", "add lib.rs"]);

        let pr40 = "const SCALE: i64 = 1;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n";
        let pr41 = "const SCALE: i64 = 2;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n";
        let pr42 = "const SCALE: i64 = 1;\nfn compute(x: i64) -> i64 {\n    x + 2\n}\n";

        let _ = create_pr_ref(dir.path(), "main", 40, "lib.rs", pr40, "PR 40");
        let _ = create_pr_ref(dir.path(), "main", 41, "lib.rs", pr41, "PR 41");
        let _ = create_pr_ref(dir.path(), "main", 42, "lib.rs", pr42, "PR 42");

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: Vec::new(),
        })
        .expect("cluster_prs");

        assert_eq!(res.duplicate_count, 0);
        assert_eq!(res.clusters.len(), 3);

        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
            ..Default::default()
        })
        .expect("plan_dry_run");
        assert_eq!(plan.duplicate_closures, 0);
    }

    #[test]
    fn stage2_ast_type1_js_top_level_diff_and_parse_error_never_auto_close() {
        let dir = init_repo();
        let base_js = "function compute(x) {\n  return x + 1;\n}\n";
        std::fs::write(dir.path().join("app.js"), base_js).expect("write base");
        run_git(dir.path(), &["add", "app.js"]);
        run_git(dir.path(), &["commit", "-m", "add app.js"]);

        let pr50 = "export const factor = () => 2;\nfunction compute(x) {\n  return x + 2;\n}\n";
        let pr51 = "export const factor = () => 3;\nfunction compute(x) {\n  return x + 2;\n}\n";
        let pr52 = "function compute(x { return x + 2; }\n";
        let pr53 = "// comment only on broken js\nfunction compute(x { return x + 2; }\n";

        let _ = create_pr_ref(dir.path(), "main", 50, "app.js", pr50, "PR 50");
        let _ = create_pr_ref(dir.path(), "main", 51, "app.js", pr51, "PR 51");
        let _ = create_pr_ref(dir.path(), "main", 52, "app.js", pr52, "PR 52");
        let _ = create_pr_ref(dir.path(), "main", 53, "app.js", pr53, "PR 53");

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: Vec::new(),
        })
        .expect("cluster_prs");

        assert_eq!(res.duplicate_count, 0);
        assert_eq!(res.clusters.len(), 4);
    }

    #[test]
    fn stage2_ast_type1_python_separates_scoping_changes_and_merges_comment_duplicates() {
        let dir = init_repo();
        let base_py = "def calc(x):\n    return x\n";
        std::fs::write(dir.path().join("calc.py"), base_py).expect("write base");
        run_git(dir.path(), &["add", "calc.py"]);
        run_git(dir.path(), &["commit", "-m", "add calc.py"]);

        let pr60 = "def calc(x):\n    if x > 0:\n        x += 1\n        return x\n    return 0\n";
        let pr61 = "# duplicate with comment\ndef calc(x):\n    if x > 0:\n        x += 1  # bump\n        return x\n\n    return 0\n";
        let pr62 = "def calc(x):\n    if x > 0:\n        x += 1\n    return x\n    return 0\n";

        let _ = create_pr_ref(dir.path(), "main", 60, "calc.py", pr60, "PR 60");
        let _ = create_pr_ref(dir.path(), "main", 61, "calc.py", pr61, "PR 61");
        let _ = create_pr_ref(dir.path(), "main", 62, "calc.py", pr62, "PR 62");

        let res = cluster_prs(&PrClusterRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            locked_branches: Vec::new(),
        })
        .expect("cluster_prs");

        let c60 = res
            .clusters
            .iter()
            .find(|c| c.canonical_pr == 60)
            .expect("cluster 60");
        assert_eq!(c60.duplicate_prs, vec![61]);
        assert_eq!(c60.match_kind, PrClusterMatchKind::AstType1Exact);
        assert!(res
            .clusters
            .iter()
            .any(|c| c.canonical_pr == 62 && c.duplicate_prs.is_empty()));

        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
            ..Default::default()
        })
        .expect("plan_dry_run");
        let closed: Vec<u64> = plan
            .actions
            .iter()
            .filter(|a| a.action == PrPlanActionKind::CloseDuplicate)
            .map(|a| a.pr_number)
            .collect();
        assert_eq!(closed, vec![61]);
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
            ..Default::default()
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
                ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
        assert!(pr10.has_conflicts);
        assert!(pr10.blocked_by.is_empty());
        assert_eq!(pr11.stacked_on, Some(10));
        assert_eq!(pr11.action, PrPlanActionKind::SkipDependency);
        assert!(!pr11.has_conflicts);
        assert_eq!(pr11.blocked_by, vec![10]);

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
            ..Default::default()
        })
        .expect_err("partial clone must be refused");
        assert!(
            err.message().contains("partial clone"),
            "expected partial clone error, got: {}",
            err.message()
        );
    }

    #[test]
    fn plan_dry_run_follows_devmap_order_merges_stacked_edges_and_surfaces_metadata() {
        let dir = init_repo();
        let root = dir.path();

        // Seed base files src/core.rs and src/app.rs on main.
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/core.rs"), "pub fn core() {}\n").unwrap();
        fs::write(root.join("src/app.rs"), "pub fn app() {}\n").unwrap();
        run_git(root, &["add", "src/core.rs", "src/app.rs"]);
        run_git(root, &["commit", "-m", "add core and app"]);

        // PR #10 modifies src/app.rs (downstream)
        let _sha10 = create_pr_ref(
            root,
            "main",
            10,
            "src/app.rs",
            "pub fn app() { /* pr10 */ }\n",
            "PR 10 app",
        );
        // PR #20 modifies src/core.rs (upstream)
        let sha20 = create_pr_ref(
            root,
            "main",
            20,
            "src/core.rs",
            "pub fn core() { /* pr20 */ }\n",
            "PR 20 core",
        );
        // PR #21 is stacked on PR #20
        let _sha21 = create_pr_ref(
            root,
            &sha20,
            21,
            "src/extra.rs",
            "pub fn extra() {}\n",
            "PR 21 stacked on 20",
        );
        // PR #30 conflicts with PR #10 on src/app.rs
        let _sha30 = create_pr_ref(
            root,
            "main",
            30,
            "src/app.rs",
            "pub fn app() { /* pr30 */ }\n",
            "PR 30 conflicting app",
        );

        // Write DevMap code_graph.json where src/app.rs imports src/core.rs.
        let cg_path = root.join(".devcouncil/graph/code_graph.json");
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_string(&serde_json::json!({
                "nodes": [
                    { "id": "src/core.rs", "path": "src/core.rs", "kind": "file" },
                    { "id": "src/app.rs", "path": "src/app.rs", "kind": "file" },
                    { "id": "src/extra.rs", "path": "src/extra.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/app.rs", "target": "src/core.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let before = snapshot_object_store(root);
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            ..Default::default()
        })
        .expect("plan_dry_run");
        let after = snapshot_object_store(root);
        assert_eq!(before, after, "dry-run must not mutate .git/objects");

        assert!(plan.ok);
        assert!(plan.devmap_available);
        assert!(!plan.truncated);

        // PR #20 (upstream core.rs) must land before PR #10 (downstream app.rs)
        // AND before PR #21 (stacked on #20).
        let pos = |n: u64| plan.actions.iter().position(|a| a.pr_number == n).unwrap();
        assert!(
            pos(20) < pos(10),
            "DevMap upstream PR #20 must precede downstream PR #10; order={:?}",
            plan.actions.iter().map(|a| a.pr_number).collect::<Vec<_>>()
        );
        assert!(
            pos(20) < pos(21),
            "Stacked parent PR #20 must precede child PR #21"
        );

        let a10 = plan.actions.iter().find(|a| a.pr_number == 10).unwrap();
        let a21 = plan.actions.iter().find(|a| a.pr_number == 21).unwrap();
        assert!(a10.depends_on.contains(&20));
        assert!(a10.conflicts_with.contains(&30));
        assert!(a21.depends_on.contains(&20));
        assert_eq!(a21.stacked_on, Some(20));

        assert!(plan
            .dependencies
            .iter()
            .any(|e| e.upstream_pr == 20 && e.downstream_pr == 10 && e.basis == "file_import"));
        assert!(plan
            .dependencies
            .iter()
            .any(|e| e.upstream_pr == 20 && e.downstream_pr == 21 && e.basis == "stacked_branch"));
        assert!(plan.conflicts.iter().any(|c| {
            ((c.pr_a == 10 && c.pr_b == 30) || (c.pr_a == 30 && c.pr_b == 10))
                && c.state == "conflict"
        }));

        // Second call with unchanged heads and DevMap hits PrCoordinator cache
        // and produces the exact same plan_hash.
        let plan2 = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            ..Default::default()
        })
        .expect("second plan_dry_run");
        assert!(
            plan2.order_from_cache,
            "second dry-run must reuse cached PrOrderReport from PrCoordinator"
        );
        assert_eq!(plan.plan_hash, plan2.plan_hash);

        // Reversing the DevMap edge immediately invalidates PrCoordinator cache
        // and changes both the topological order and plan_hash.
        fs::write(
            &cg_path,
            serde_json::to_string(&serde_json::json!({
                "nodes": [
                    { "id": "src/core.rs", "path": "src/core.rs", "kind": "file" },
                    { "id": "src/app.rs", "path": "src/app.rs", "kind": "file" },
                    { "id": "src/extra.rs", "path": "src/extra.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/core.rs", "target": "src/app.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let plan3 = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            ..Default::default()
        })
        .expect("third plan_dry_run");
        assert!(
            !plan3.order_from_cache,
            "modifying DevMap code_graph.json must invalidate PrCoordinator cache"
        );
        let pos3 = |n: u64| plan3.actions.iter().position(|a| a.pr_number == n).unwrap();
        assert!(
            pos3(10) < pos3(20),
            "reversed DevMap edge must put PR #10 before PR #20"
        );
        assert_ne!(
            plan.plan_hash, plan3.plan_hash,
            "changed DevMap order must produce a new plan_hash"
        );
    }

    /// #1 merges, #2 conflicts with it over an import, and #3 merges after that. What the
    /// rules make of #2 is looked at when #3 has its place already: it used to take from
    /// the time that #3 needs, which was then skipped, and the plan had another hash.
    #[test]
    fn the_rules_take_no_time_from_the_plan_and_cannot_change_it() {
        let dir = init_repo();
        let root = dir.path();
        let source = |import: &str| format!("use std::fmt;\n{import}\nfn main() {{}}\n");
        fs::write(root.join("src.rs"), source("")).unwrap();
        run_git(root, &["add", "src.rs"]);
        run_git(root, &["commit", "-m", "source"]);
        let io = source("use std::io;\n");
        create_pr_ref(root, "main", 1, "src.rs", &source("use std::fs;\n"), "PR 1");
        create_pr_ref(root, "main", 2, "src.rs", &io, "PR 2");
        create_pr_ref(root, "main", 3, "three.txt", "three\n", "PR 3");
        let plan = |auto_resolve: bool, rules_budget: Duration| {
            let request = PrPlanRequest {
                repo_path: root.to_string_lossy().to_string(),
                base_ref: Some("main".to_string()),
                auto_resolve,
                ..Default::default()
            };
            crate::engine::process::spawn_labels_during(|| {
                plan_dry_run_within_options(&request, DRY_RUN_BUDGET, 10, rules_budget).unwrap()
            })
        };
        let (off, _) = plan(false, RULES_BUDGET);
        let kinds = |plan: &PrDryRunPlan| -> Vec<(u64, PrPlanActionKind)> {
            let actions = plan.actions.iter();
            actions.map(|a| (a.pr_number, a.action)).collect()
        };
        use PrPlanActionKind::{Merge, SkipConflict};
        assert_eq!(kinds(&off), [(1, Merge), (2, SkipConflict), (3, Merge)]);

        let (on, ran) = plan(true, RULES_BUDGET);
        assert_eq!((kinds(&on), &on.plan_hash), (kinds(&off), &off.plan_hash));
        assert_eq!(on.actions[1].auto_resolvable.len(), 1, "{on:?}");
        let rules = ran.iter().position(|label| label == "git check-attr");
        let planned = ran.iter().rposition(|label| label == "git commit-tree");
        assert!(planned.unwrap() < rules.unwrap(), "{ran:?}");

        let (late, _) = plan(true, Duration::ZERO);
        assert_eq!(
            (kinds(&late), &late.plan_hash),
            (kinds(&off), &off.plan_hash)
        );
        let said = &late.actions[1].reason;
        assert!(said.contains("not found out: the time allowed"), "{said}");
        assert!(late.actions[1].auto_resolvable.is_empty());
    }

    #[test]
    fn plan_dry_run_reports_truncation_warning_when_prs_exceed_cap() {
        let dir = init_repo();
        let root = dir.path();
        for n in 1..=4u64 {
            let _ = create_pr_ref(
                root,
                "main",
                n,
                &format!("f{n}.txt"),
                &format!("content {n}\n"),
                &format!("PR {n}"),
            );
        }

        let plan = plan_dry_run_within_options(
            &PrPlanRequest {
                repo_path: root.to_string_lossy().to_string(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                ..Default::default()
            },
            DRY_RUN_BUDGET,
            2,
            RULES_BUDGET,
        )
        .expect("plan_dry_run_within_options");

        assert!(plan.truncated);
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("exceeded cap (2)") && w.contains("truncated")),
            "expected truncation warning for cap 2, got: {:?}",
            plan.warnings
        );
    }

    #[test]
    fn strict_blocks_downstream_devmap_pr_on_conflicted_upstream_and_stacked_only_allows_disjoint()
    {
        let dir = init_repo();
        let root = dir.path();

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/core.rs"), "pub fn core() {}\n").unwrap();
        fs::write(root.join("src/app.rs"), "pub fn app() {}\n").unwrap();
        run_git(root, &["add", "src/core.rs", "src/app.rs"]);
        run_git(root, &["commit", "-m", "seed core and app"]);
        let old_main = run_git(root, &["rev-parse", "main"]);

        // Advance main on src/core.rs so upstream PR #20 conflicts.
        fs::write(root.join("src/core.rs"), "pub fn core() { /* main */ }\n").unwrap();
        run_git(root, &["add", "src/core.rs"]);
        run_git(root, &["commit", "-m", "advance core on main"]);

        // PR #20 conflicts on src/core.rs (DevMap upstream).
        let sha20 = create_pr_ref(
            root,
            &old_main,
            20,
            "src/core.rs",
            "pub fn core() { /* pr20 */ }\n",
            "PR 20 conflicted upstream",
        );
        // PR #21 is stacked on conflicted PR #20 (git-ancestry child).
        let _sha21 = create_pr_ref(
            root,
            &sha20,
            21,
            "src/child.rs",
            "pub fn child() {}\n",
            "PR 21 stacked child",
        );
        // PR #10 modifies disjoint src/app.rs (DevMap downstream of #20, NOT stacked).
        let sha10 = create_pr_ref(
            root,
            "main",
            10,
            "src/app.rs",
            "pub fn app() { /* pr10 */ }\n",
            "PR 10 downstream app",
        );

        let cg_path = root.join(".devcouncil/graph/code_graph.json");
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_string(&serde_json::json!({
                "nodes": [
                    { "id": "src/core.rs", "path": "src/core.rs", "kind": "file" },
                    { "id": "src/app.rs", "path": "src/app.rs", "kind": "file" },
                    { "id": "src/child.rs", "path": "src/child.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/app.rs", "target": "src/core.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        // Default Strict policy: #20 is SkipConflict, #10 and #21 are SkipDependency with blocked_by=[20].
        let strict_plan = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            dependency_policy: RequestedDependencyPolicy::default(),
            auto_resolve: false,
        })
        .expect("strict plan");

        assert_eq!(strict_plan.dependency_policy, PrDependencyPolicy::Strict);
        let s20 = strict_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 20)
            .unwrap();
        let s21 = strict_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 21)
            .unwrap();
        let s10 = strict_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 10)
            .unwrap();

        assert_eq!(s20.action, PrPlanActionKind::SkipConflict);
        assert!(s20.has_conflicts);
        assert!(s20.blocked_by.is_empty());

        assert_eq!(s10.action, PrPlanActionKind::SkipDependency);
        assert!(!s10.has_conflicts);
        // Both #20 and stacked #21 touch src/core.rs relative to main, so DevMap
        // marks both as upstream dependencies of #10 and both were skipped.
        assert_eq!(s10.blocked_by, vec![20, 21]);

        assert_eq!(s21.action, PrPlanActionKind::SkipDependency);
        assert!(!s21.has_conflicts);
        assert_eq!(s21.blocked_by, vec![20]);

        // StackedOnly policy: disjoint DevMap downstream #10 merges, stacked child #21 STILL blocks!
        let stacked_plan = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            dependency_policy: IGNORING_GUESSES,
            auto_resolve: false,
        })
        .expect("stacked_only plan");

        assert_eq!(
            stacked_plan.dependency_policy,
            PrDependencyPolicy::StackedOnly
        );
        assert_ne!(
            strict_plan.plan_hash, stacked_plan.plan_hash,
            "changing dependency_policy must change plan_hash"
        );

        let p20 = stacked_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 20)
            .unwrap();
        let p21 = stacked_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 21)
            .unwrap();
        let p10 = stacked_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 10)
            .unwrap();

        assert_eq!(p20.action, PrPlanActionKind::SkipConflict);
        assert_eq!(p21.action, PrPlanActionKind::SkipDependency);
        assert_eq!(p21.blocked_by, vec![20]);
        assert_eq!(p10.action, PrPlanActionKind::Merge);
        assert!(p10.blocked_by.is_empty());
        // The plan says what it did not wait for, and for which pull request.
        assert_eq!(p10.ignored_dependencies, vec![20, 21]);
        assert!(p20.ignored_dependencies.is_empty() && p21.ignored_dependencies.is_empty());
        assert!(strict_plan
            .actions
            .iter()
            .all(|a| a.ignored_dependencies.is_empty()));
        // The approval pins it: the same steps with another dependency ignored
        // are another plan.
        let mut other = stacked_plan.actions.clone();
        for action in &mut other {
            if action.pr_number == 10 {
                action.ignored_dependencies = vec![20];
            }
        }
        assert_ne!(
            compute_plan_hash(
                &stacked_plan.base_ref,
                &stacked_plan.base_sha,
                stacked_plan.merge_method,
                stacked_plan.dependency_policy,
                &other,
            ),
            stacked_plan.plan_hash
        );

        // Replaying the Strict receipt against a StackedOnly execution request must fail with PlanHashMismatch.
        let strict_receipt = format!("approved {}", strict_plan.plan_hash);
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates::default();
        let res = execute_plan_with(
            &PrExecuteRequest {
                repo_path: root.to_string_lossy().to_string(),
                plan_hash: strict_plan.plan_hash.clone(),
                approval_receipt: strict_receipt,
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                dependency_policy: IGNORING_GUESSES,
                expected_head_shas: BTreeMap::from([(10, sha10.clone())]),
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &mut gates,
        )
        .expect("execute replay");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().unwrap().code,
            PrRefusalCode::PlanHashMismatch
        );
        assert!(exec.merges.is_empty());

        // Approving the StackedOnly plan_hash executes #10 and skips #20 and #21 cleanly.
        let stacked_receipt = format!("approved {}", stacked_plan.plan_hash);
        let res = execute_plan_with(
            &PrExecuteRequest {
                repo_path: root.to_string_lossy().to_string(),
                plan_hash: stacked_plan.plan_hash.clone(),
                approval_receipt: stacked_receipt,
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                dependency_policy: IGNORING_GUESSES,
                expected_head_shas: BTreeMap::from([(10, sha10)]),
                rate_limit_delay_ms: Some(0),
                ..Default::default()
            },
            &mut exec,
            &mut gates,
        )
        .expect("execute stacked_only");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
        assert_eq!(res.executed_count, 1);
        assert_eq!(res.skipped_count, 2);
        assert_eq!(exec.merges.len(), 1);
        assert_eq!(exec.merges[0].0, 10);
        // Ignoring a guess skips no other check: the merge still went through
        // the command gate and the fresh merge gate, at its pinned head.
        assert_eq!(gates.guarded.len(), 1);
        assert_eq!(gates.merge_gated.len(), 1);
        assert_eq!(gates.merge_gated[0].0, 10);
    }

    /// The hash of a plan made in the app is no way round the strict rule: a
    /// request without the app's proof plans with it, and the policy is in the
    /// hash, so the two never match, even where both rules plan the same.
    #[test]
    fn a_plan_that_ignores_guesses_is_not_executed_for_anyone_but_the_app() {
        let (dir, strict, pins) = planned_merge_and_duplicate();
        let ignoring = plan_dry_run(&PrPlanRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            dependency_policy: IGNORING_GUESSES,
            ..Default::default()
        })
        .expect("plan");
        assert_eq!(strict.actions, ignoring.actions);
        assert_ne!(strict.plan_hash, ignoring.plan_hash);

        // What MCP and `wl pr execute` build: no policy named.
        let mut exec = RecordingExecutor::new();
        let mut gates = FakeGates::default();
        let request = approved_request(&dir, &ignoring, &pins, &receipt_for(&ignoring));
        assert_eq!(
            request.dependency_policy.policy(),
            PrDependencyPolicy::Strict
        );
        let refusal = execute_plan_with(&request, &mut exec, &mut gates)
            .expect("execute")
            .refusal
            .expect("refused");
        assert_eq!(refusal.code, PrRefusalCode::PlanHashMismatch);
        assert!(
            refusal.message.contains("can only be executed there"),
            "{}",
            refusal.message
        );
        assert!(exec.merges.is_empty() && exec.closures.is_empty());
        assert!(gates.guarded.is_empty() && gates.merge_gated.is_empty());

        // The same plan and approval from the app.
        let res = execute_plan_with(
            &PrExecuteRequest {
                dependency_policy: IGNORING_GUESSES,
                ..request
            },
            &mut exec,
            &mut gates,
        )
        .expect("execute");
        assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
    }

    /// Text can name the strict policy or none. It cannot name the other one.
    #[test]
    fn a_request_read_from_json_is_strict_or_refused() {
        let plan = serde_json::json!({ "repo_path": "/r" });
        let execute =
            serde_json::json!({ "repo_path": "/r", "plan_hash": "h", "approval_receipt": "h" });
        let with = |request: &serde_json::Value, policy: &str| {
            let mut request = request.clone();
            request["dependency_policy"] = serde_json::json!(policy);
            request
        };

        for request in [plan.clone(), with(&plan, "strict")] {
            let read: PrPlanRequest = serde_json::from_value(request).expect("strict");
            assert_eq!(read.dependency_policy, RequestedDependencyPolicy::default());
        }
        for request in [execute.clone(), with(&execute, "strict")] {
            let read: PrExecuteRequest = serde_json::from_value(request).expect("strict");
            assert_eq!(read.dependency_policy, RequestedDependencyPolicy::default());
        }
        let refused = [
            serde_json::from_value::<PrPlanRequest>(with(&plan, "stacked_only"))
                .expect_err("a plan request chose for itself"),
            serde_json::from_value::<PrExecuteRequest>(with(&execute, "stacked_only"))
                .expect_err("an execute request chose for itself"),
        ];
        for error in refused {
            assert!(
                error.to_string().contains(DEPENDENCY_POLICY_IN_APP),
                "{error}"
            );
        }
    }

    #[test]
    fn strict_blocks_devmap_cycle_with_skip_cycle_and_stacked_only_allows_override() {
        let dir = init_repo();
        let root = dir.path();

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(root.join("src/b.rs"), "pub fn b() {}\n").unwrap();
        run_git(root, &["add", "src/a.rs", "src/b.rs"]);
        run_git(root, &["commit", "-m", "seed a and b"]);

        let _sha10 = create_pr_ref(
            root,
            "main",
            10,
            "src/a.rs",
            "pub fn a() { /* 10 */ }\n",
            "PR 10",
        );
        let _sha20 = create_pr_ref(
            root,
            "main",
            20,
            "src/b.rs",
            "pub fn b() { /* 20 */ }\n",
            "PR 20",
        );

        let cg_path = root.join(".devcouncil/graph/code_graph.json");
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_string(&serde_json::json!({
                "nodes": [
                    { "id": "src/a.rs", "path": "src/a.rs", "kind": "file" },
                    { "id": "src/b.rs", "path": "src/b.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/a.rs", "target": "src/b.rs", "kind": "imports" },
                    { "source": "src/b.rs", "target": "src/a.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let strict_plan = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            dependency_policy: RequestedDependencyPolicy::default(),
            auto_resolve: false,
        })
        .expect("strict cycle plan");

        let a10 = strict_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 10)
            .unwrap();
        let a20 = strict_plan
            .actions
            .iter()
            .find(|a| a.pr_number == 20)
            .unwrap();
        assert_eq!(a10.action, PrPlanActionKind::SkipCycle);
        assert_eq!(a10.blocked_by, vec![20]);
        assert!(a10.in_cycle);
        assert_eq!(a20.action, PrPlanActionKind::SkipCycle);
        assert_eq!(a20.blocked_by, vec![10]);
        assert!(a20.in_cycle);
        assert_eq!(strict_plan.ready_to_merge, 0);
        assert_eq!(strict_plan.skipped, 2);

        let stacked_plan = plan_dry_run(&PrPlanRequest {
            repo_path: root.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: vec![],
            dependency_policy: IGNORING_GUESSES,
            auto_resolve: false,
        })
        .expect("stacked_only cycle plan");

        assert_ne!(strict_plan.plan_hash, stacked_plan.plan_hash);
        assert_eq!(stacked_plan.ready_to_merge, 2);
        assert_eq!(stacked_plan.skipped, 0);
        assert!(stacked_plan
            .actions
            .iter()
            .all(|a| a.action == PrPlanActionKind::Merge && a.blocked_by.is_empty()));
        // #10 goes first, without #20. By then #20's wait for #10 is over.
        let ignored: Vec<(u64, Vec<u64>)> = stacked_plan
            .actions
            .iter()
            .map(|a| (a.pr_number, a.ignored_dependencies.clone()))
            .collect();
        assert_eq!(ignored, vec![(10, vec![20]), (20, vec![])]);
    }

    /// A cycle of one real edge and one guessed one: #10 is stacked on #20, and
    /// #20's code imports what #10 changes. Only the guess is ignored, so #20
    /// still lands first, and #10 is held back when #20 cannot land.
    #[test]
    fn ignoring_guesses_in_a_cycle_keeps_the_stacked_order() {
        for parent_conflicts in [false, true] {
            let dir = init_repo();
            let root = dir.path();
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("src/a.rs"), "pub fn a() {}\n").unwrap();
            fs::write(root.join("src/b.rs"), "pub fn b() {}\n").unwrap();
            run_git(root, &["add", "src/a.rs", "src/b.rs"]);
            run_git(root, &["commit", "-m", "seed a and b"]);
            let old_main = run_git(root, &["rev-parse", "main"]);
            if parent_conflicts {
                fs::write(root.join("src/a.rs"), "pub fn a() { /* main */ }\n").unwrap();
                run_git(root, &["add", "src/a.rs"]);
                run_git(root, &["commit", "-m", "advance a on main"]);
            }
            let sha20 = create_pr_ref(
                root,
                &old_main,
                20,
                "src/a.rs",
                "pub fn a() { /* 20 */ }\n",
                "PR 20",
            );
            create_pr_ref(
                root,
                &sha20,
                10,
                "src/b.rs",
                "pub fn b() { /* 10 */ }\n",
                "PR 10 stacked on 20",
            );
            let cg_path = root.join(".devcouncil/graph/code_graph.json");
            fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
            fs::write(
                &cg_path,
                serde_json::to_string(&serde_json::json!({
                    "nodes": [
                        { "id": "src/a.rs", "path": "src/a.rs", "kind": "file" },
                        { "id": "src/b.rs", "path": "src/b.rs", "kind": "file" }
                    ],
                    "edges": [
                        { "source": "src/a.rs", "target": "src/b.rs", "kind": "imports" }
                    ]
                }))
                .unwrap(),
            )
            .unwrap();
            let plan = |dependency_policy: RequestedDependencyPolicy| {
                plan_dry_run(&PrPlanRequest {
                    repo_path: root.to_string_lossy().to_string(),
                    base_ref: Some("main".to_string()),
                    dependency_policy,
                    ..Default::default()
                })
                .expect("plan")
            };
            let steps = |plan: &PrDryRunPlan| -> Vec<(u64, PrPlanActionKind, Vec<u64>)> {
                plan.actions
                    .iter()
                    .map(|a| (a.pr_number, a.action, a.ignored_dependencies.clone()))
                    .collect()
            };

            let strict = plan(RequestedDependencyPolicy::default());
            assert!(
                strict
                    .actions
                    .iter()
                    .all(|a| a.in_cycle && a.action == PrPlanActionKind::SkipCycle),
                "not the cycle this test is about: {:?}",
                strict.actions
            );

            let ignoring = plan(IGNORING_GUESSES);
            let expected: Vec<(u64, PrPlanActionKind, Vec<u64>)> = if parent_conflicts {
                vec![
                    (20, PrPlanActionKind::SkipConflict, vec![]),
                    (10, PrPlanActionKind::SkipDependency, vec![]),
                ]
            } else {
                vec![
                    (20, PrPlanActionKind::Merge, vec![10]),
                    (10, PrPlanActionKind::Merge, vec![]),
                ]
            };
            assert_eq!(steps(&ignoring), expected);
            validate_plan_dependency_order(&ignoring, PrDependencyPolicy::StackedOnly)
                .expect("the stacked order holds");
        }
    }

    #[test]
    fn strict_blocks_downstream_devmap_pr_when_upstream_is_skip_unknown() {
        let dir = init_repo();
        let root = dir.path();

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/core.rs"), "pub fn core() {}\n").unwrap();
        fs::write(root.join("src/app.rs"), "pub fn app() {}\n").unwrap();
        run_git(root, &["add", "src/core.rs", "src/app.rs"]);
        run_git(root, &["commit", "-m", "seed core and app"]);

        let _sha20 = create_pr_ref(
            root,
            "main",
            20,
            "src/core.rs",
            "pub fn core() { /* 20 */ }\n",
            "PR 20",
        );
        let _sha10 = create_pr_ref(
            root,
            "main",
            10,
            "src/app.rs",
            "pub fn app() { /* 10 */ }\n",
            "PR 10",
        );

        let cg_path = root.join(".devcouncil/graph/code_graph.json");
        fs::create_dir_all(cg_path.parent().unwrap()).unwrap();
        fs::write(
            &cg_path,
            serde_json::to_string(&serde_json::json!({
                "nodes": [
                    { "id": "src/core.rs", "path": "src/core.rs", "kind": "file" },
                    { "id": "src/app.rs", "path": "src/app.rs", "kind": "file" }
                ],
                "edges": [
                    { "source": "src/app.rs", "target": "src/core.rs", "kind": "imports" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        // Zero budget causes upstream #20 to fail simulation with SkipUnknown,
        // so downstream #10 must be blocked with SkipDependency (blocked_by=[20]).
        let plan = plan_dry_run_within(
            &PrPlanRequest {
                repo_path: root.to_string_lossy().to_string(),
                base_ref: Some("main".to_string()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                dependency_policy: RequestedDependencyPolicy::default(),
                auto_resolve: false,
            },
            Duration::ZERO,
        )
        .expect("zero-budget plan");

        let a20 = plan.actions.iter().find(|a| a.pr_number == 20).unwrap();
        let a10 = plan.actions.iter().find(|a| a.pr_number == 10).unwrap();
        assert_eq!(a20.action, PrPlanActionKind::SkipUnknown);
        assert_eq!(a10.action, PrPlanActionKind::SkipDependency);
        assert_eq!(a10.blocked_by, vec![20]);
    }

    #[test]
    fn validate_plan_dependency_order_refuses_invariant_breaches() {
        let make_action = |order: usize,
                           pr_number: u64,
                           action: PrPlanActionKind,
                           stacked_on: Option<u64>,
                           depends_on: Vec<u64>,
                           in_cycle: bool| PrPlanAction {
            order,
            pr_number,
            action,
            head_sha: "a".repeat(40),
            base_ref: "main".to_string(),
            merge_method: PrMergeMethod::Squash,
            stacked_on,
            duplicate_of: None,
            patch_id: "pid".to_string(),
            has_conflicts: false,
            conflict_files: vec![],
            auto_resolvable: vec![],
            is_locked_in: false,
            delete_branch: false,
            reason: String::new(),
            depends_on,
            conflicts_with: vec![],
            in_cycle,
            blocked_by: vec![],
            ignored_dependencies: vec![],
        };

        let wrap =
            |actions: Vec<PrPlanAction>, dependency_policy: PrDependencyPolicy| PrDryRunPlan {
                ok: true,
                repo_path: "/tmp/repo".to_string(),
                base_ref: "main".to_string(),
                base_sha: "b".repeat(40),
                merge_method: PrMergeMethod::Squash,
                dependency_policy,
                plan_hash: "c".repeat(64),
                total_prs: actions.len(),
                ready_to_merge: 1,
                duplicate_closures: 0,
                skipped: 1,
                actions,
                devmap_available: true,
                dependencies: vec![],
                conflicts: vec![],
                cycles: vec![],
                truncated: false,
                warnings: vec![],
                order_from_cache: false,
            };

        // 1. Strict refuses Merge after skipped DevMap upstream.
        let plan_skipped_dep = wrap(
            vec![
                make_action(1, 20, PrPlanActionKind::SkipConflict, None, vec![], false),
                make_action(2, 10, PrPlanActionKind::Merge, None, vec![20], false),
            ],
            PrDependencyPolicy::Strict,
        );
        let err = validate_plan_dependency_order(&plan_skipped_dep, PrDependencyPolicy::Strict)
            .expect_err("strict must refuse merge after skipped upstream");
        assert_eq!(err.code, PrRefusalCode::DependencyOrderViolation);
        assert_eq!(err.pr_number, Some(10));

        // 2. StackedOnly allows that same DevMap-only Merge.
        validate_plan_dependency_order(&plan_skipped_dep, PrDependencyPolicy::StackedOnly)
            .expect("stacked_only allows disjoint DevMap-only merge");

        // 3. Strict refuses Merge on a cyclic PR.
        let plan_cycle = wrap(
            vec![make_action(
                1,
                10,
                PrPlanActionKind::Merge,
                None,
                vec![20],
                true,
            )],
            PrDependencyPolicy::Strict,
        );
        let err = validate_plan_dependency_order(&plan_cycle, PrDependencyPolicy::Strict)
            .expect_err("strict must refuse cyclic merge");
        assert_eq!(err.code, PrRefusalCode::DependencyOrderViolation);
        assert_eq!(err.pr_number, Some(10));

        // 4. StackedOnly still refuses Merge when git-ancestry stacked_on parent was skipped.
        let plan_stacked_breach = wrap(
            vec![
                make_action(1, 20, PrPlanActionKind::SkipConflict, None, vec![], false),
                make_action(2, 21, PrPlanActionKind::Merge, Some(20), vec![20], false),
            ],
            PrDependencyPolicy::StackedOnly,
        );
        let err =
            validate_plan_dependency_order(&plan_stacked_breach, PrDependencyPolicy::StackedOnly)
                .expect_err("stacked_only must refuse merge after skipped stacked parent");
        assert_eq!(err.code, PrRefusalCode::DependencyOrderViolation);
        assert_eq!(err.pr_number, Some(21));
    }

    #[test]
    fn sync_pr_refs_rejects_flag_url_and_unconfigured_remotes() {
        let dir = init_repo();
        let repo_path = dir.path().to_string_lossy().to_string();

        for bad_remote in [
            "--upload-pack=touch /tmp/pwned",
            "-o",
            "https://example.com/owner/repo.git",
            "file:///tmp/some-repo",
            "unconfigured-remote",
        ] {
            let req = PrSyncRequest {
                repo_path: repo_path.clone(),
                remote: Some(bad_remote.to_string()),
                pr_numbers: vec![1],
                offline: false,
            };
            let err = sync_pr_refs(&req)
                .expect_err(&format!("sync_pr_refs must reject remote {bad_remote:?}"));
            let msg = err.into_message();
            assert!(
                !msg.is_empty(),
                "expected descriptive rejection for {bad_remote:?}"
            );
        }

        // Defaulting to "origin" in a repo with no remotes must also fail online.
        let default_req = PrSyncRequest {
            repo_path,
            remote: None,
            pr_numbers: vec![],
            offline: false,
        };
        assert!(
            sync_pr_refs(&default_req).is_err(),
            "online sync must reject unconfigured default remote 'origin'"
        );
    }

    #[test]
    fn sync_pr_refs_fetches_from_configured_remote() {
        let upstream = TempDir::new().expect("upstream tempdir");
        run_git(upstream.path(), &["init", "--bare", "-b", "main"]);

        let seed = init_repo();
        let upstream_str = upstream.path().to_string_lossy().to_string();
        run_git(seed.path(), &["remote", "add", "origin", &upstream_str]);
        run_git(seed.path(), &["push", "origin", "main"]);

        // Create a PR head commit on the bare remote under refs/pull/7/head.
        run_git(seed.path(), &["checkout", "-b", "pr-7"]);
        fs::write(seed.path().join("pr7.txt"), "from pr 7\n").unwrap();
        run_git(seed.path(), &["add", "pr7.txt"]);
        run_git(seed.path(), &["commit", "-m", "pr 7"]);
        let pr7_sha = run_git(seed.path(), &["rev-parse", "HEAD"]);
        run_git(seed.path(), &["push", "origin", "HEAD:refs/pull/7/head"]);

        // Sync into a separate local repository configured with that remote.
        let local = init_repo();
        run_git(local.path(), &["remote", "add", "origin", &upstream_str]);
        let req = PrSyncRequest {
            repo_path: local.path().to_string_lossy().to_string(),
            remote: Some("origin".to_string()),
            pr_numbers: vec![7],
            offline: false,
        };
        let res = sync_pr_refs(&req).expect("sync_pr_refs must succeed for configured remote");
        assert!(res.ok);
        assert_eq!(res.remote, "origin");
        assert_eq!(res.synced_prs, vec![7]);
        assert_eq!(res.total_local_refs, 1);
        assert!(res.warnings.is_empty(), "warnings: {:?}", res.warnings);

        let fetched_sha = run_git(
            local.path(),
            &["rev-parse", "--verify", "refs/waylode/pr/7/head"],
        );
        assert_eq!(fetched_sha, pr7_sha);
    }

    #[test]
    fn sync_pr_refs_offline_works_without_configured_remotes() {
        let dir = init_repo();
        let base_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
        create_pr_ref(
            dir.path(),
            &base_sha,
            42,
            "pr42.txt",
            "offline pr\n",
            "pr 42",
        );

        let req = PrSyncRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            remote: None,
            pr_numbers: vec![],
            offline: true,
        };
        let res = sync_pr_refs(&req).expect("offline sync must succeed without configured remotes");
        assert!(res.ok);
        assert!(res.offline);
        assert_eq!(res.remote, "origin");
        assert_eq!(res.synced_prs, vec![42]);
        assert_eq!(res.total_local_refs, 1);
        assert!(res.warnings.is_empty(), "warnings: {:?}", res.warnings);
    }
}
