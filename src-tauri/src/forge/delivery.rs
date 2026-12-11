//! Local resumable delivery transaction engine persisted under
//! `<git-common-dir>/gitpulse/delivery-state.json`.
//!
//! Coordinates multi-branch restacking, `--force-with-lease` pushing, PR base
//! retargeting, scratch verification of ODB conflict proposals, and atomic CAS
//! landing governed by [`ConflictVerdictCache`] and [`decide_land`].
//!
//! # Invariants
//! - Zero external cloud backend dependencies: all state lives strictly inside
//!   `<git-common-dir>/gitpulse/delivery-state.json`.
//! - Every load/resume reconciles persisted state against live Git refs
//!   (`refs/heads/*`, `refs/gitpulse/proposals/*`) so stale state never
//!   overwrites newer commits.
//! - Every mutating Git or forge command passes [`crate::harness::guard_command`]
//!   with its exact argv before execution.
//! - Model-originated conflict proposals NEVER land without exact
//!   `verified_tree_oid == candidate_tree_oid` and zero held files via [`decide_land`].

use super::{detect_adapter, ForgeAdapter, ForgeAdapterKind};
use crate::diff::conflict_session::{
    self, BuildProposalTreeRequest, ProposalFileResolution, ProposalResolutionChoice,
};
use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, resolve_git_common_dir, validate_repo,
};
use crate::engine::git_writer::{validate_short_ref_name, GitWriter, SNAPSHOT_IDENTITY_ARGS};
use crate::engine::land_proposals::{
    self, ConflictFileKey, ConflictVerdictCache, FileResolutionOutcome, FileResolutionVerdict,
    LandAnswer, LandDecisionInput, ResolutionOrigin,
};
use crate::harness::{guard_command, PolicyVerdict};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DELIVERY_STATE_DIR: &str = "gitpulse";
const DELIVERY_STATE_FILE: &str = "delivery-state.json";
const MAX_STATE_FILE_BYTES: u64 = 4 * 1024 * 1024;

// ── Wire & Persistence Data Types ────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Planned,
    InProgress,
    Paused,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStepStatus {
    Pending,
    Ready,
    InProgress,
    Completed,
    Paused,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryStepState {
    pub step_number: u8,
    pub key: String,
    pub label: String,
    pub status: DeliveryStepStatus,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalLifecycleState {
    Pending,
    Resolved,
    Verified,
    Landed,
    Held,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedFileVerdict {
    pub key: ConflictFileKey,
    /// `"rule"` or `"model"`.
    pub origin: String,
    /// `"resolved"`, `"proposed"`, or `"unresolved"`.
    pub outcome: String,
    #[serde(default)]
    pub hold_reason: Option<String>,
    #[serde(default)]
    pub resolved_mode: Option<String>,
}

impl PersistedFileVerdict {
    pub fn to_runtime(&self) -> FileResolutionVerdict {
        let origin = if self.origin.eq_ignore_ascii_case("rule") {
            ResolutionOrigin::Rule
        } else {
            ResolutionOrigin::Model
        };
        let outcome = match self.outcome.as_str() {
            "resolved" => FileResolutionOutcome::Resolved,
            "unresolved" => FileResolutionOutcome::Unresolved,
            _ => FileResolutionOutcome::Proposed,
        };
        FileResolutionVerdict {
            key: self.key.clone(),
            outcome,
            origin,
            hold_reason: self.hold_reason.clone(),
            resolved_mode: self.resolved_mode.clone(),
            resolved_bytes: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedVerdictCache {
    #[serde(default)]
    pub verdicts: Vec<PersistedFileVerdict>,
    #[serde(default)]
    pub verified_trees: Vec<String>,
}

impl PersistedVerdictCache {
    pub fn upsert_verdict(&mut self, verdict: PersistedFileVerdict) {
        if let Some(existing) = self.verdicts.iter_mut().find(|v| v.key == verdict.key) {
            *existing = verdict;
        } else {
            self.verdicts.push(verdict);
        }
    }

    pub fn mark_verified_tree(&mut self, tree_oid: &str) -> Result<(), CommandError> {
        if !land_proposals::is_full_lowercase_oid(tree_oid) {
            return Err(format!("Invalid tree OID for verification cache: {tree_oid:?}").into());
        }
        if !self.verified_trees.iter().any(|t| t == tree_oid) {
            self.verified_trees.push(tree_oid.to_string());
        }
        Ok(())
    }

    pub fn is_tree_verified(&self, tree_oid: &str) -> bool {
        land_proposals::is_full_lowercase_oid(tree_oid)
            && self.verified_trees.iter().any(|t| t == tree_oid)
    }

    /// Hydrates the persisted cache into a live [`ConflictVerdictCache`].
    pub fn to_runtime_cache(&self) -> ConflictVerdictCache {
        let mut cache = ConflictVerdictCache::new();
        for v in &self.verdicts {
            cache.insert_verdict(v.to_runtime());
        }
        for tree in &self.verified_trees {
            let _ = cache.mark_verified_tree(tree);
        }
        cache
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandDecisionSummary {
    pub allowed: bool,
    pub proposes: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryBranchItem {
    pub branch: String,
    pub parent_branch: String,
    pub local_oid: String,
    #[serde(default)]
    pub restacked: bool,
    #[serde(default)]
    pub pushed_oid: Option<String>,
    /// `"pending"`, `"pushed"`, `"failed"`.
    pub push_status: String,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_state: Option<String>,
    #[serde(default)]
    pub pr_base: Option<String>,
    #[serde(default)]
    pub desired_base: Option<String>,
    #[serde(default)]
    pub base_updated: bool,
    #[serde(default)]
    pub policy_allowed: bool,
    #[serde(default)]
    pub ci_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryProposalState {
    pub proposal_ref: String,
    pub branch: String,
    pub source_commit_oid: String,
    pub tip_oid: String,
    pub proposal_commit_oid: String,
    pub status: ProposalLifecycleState,
    #[serde(default)]
    pub candidate_tree_oid: Option<String>,
    #[serde(default)]
    pub verified_tree_oid: Option<String>,
    #[serde(default)]
    pub landed_commit_oid: Option<String>,
    #[serde(default)]
    pub conflict_keys: Vec<ConflictFileKey>,
    #[serde(default)]
    pub land_decision: Option<LandDecisionSummary>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryTransaction {
    pub id: String,
    pub adapter_kind: ForgeAdapterKind,
    pub adapter_label: String,
    pub remote: String,
    pub target_branch: String,
    pub status: DeliveryStatus,
    pub current_step: u8,
    pub steps: Vec<DeliveryStepState>,
    pub branches: Vec<DeliveryBranchItem>,
    pub proposals: Vec<DeliveryProposalState>,
    pub verdict_cache: PersistedVerdictCache,
    pub updated_at: i64,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub refs_synced: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeliveryPlanRequest {
    pub target_branch: Option<String>,
    pub remote: Option<String>,
    pub branches: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeliveryApplyRequest {
    /// Optional maximum step number (1..=5) to execute in this call.
    pub max_step: Option<u8>,
    /// Whether to use `--force-with-lease` when pushing branches (default true).
    pub force_with_lease: Option<bool>,
    /// Whether policy allows landing rule-only resolutions without scratch verification.
    pub policy_allows_auto_land: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryApplyOutcome {
    pub transaction: DeliveryTransaction,
    pub steps_executed: Vec<u8>,
    pub policy: PolicyVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalVerifyOutcome {
    pub proposal_ref: String,
    pub candidate_tree_oid: String,
    pub verified_tree_oid: String,
    pub verified: bool,
    pub land_decision: LandDecisionSummary,
    pub policy: PolicyVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalLandOutcome {
    pub proposal_ref: String,
    pub target_branch: String,
    pub candidate_tree_oid: String,
    pub landed_commit_oid: String,
    pub proposal_dropped: bool,
    pub land_decision: LandDecisionSummary,
    pub policy: PolicyVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalDropOutcome {
    pub proposal_ref: String,
    pub dropped: bool,
    pub policy: PolicyVerdict,
}

// ── State File Persistence ───────────────────────────────────────────────────

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn delivery_state_path(repo: &Path) -> Result<PathBuf, CommandError> {
    let common = resolve_git_common_dir(repo)?;
    Ok(common.join(DELIVERY_STATE_DIR).join(DELIVERY_STATE_FILE))
}

fn read_delivery_state(repo: &Path) -> Result<Option<DeliveryTransaction>, CommandError> {
    let path = delivery_state_path(repo)?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Failed reading delivery state metadata: {e}").into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Refusing non-regular or symlinked delivery-state.json".into());
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err("delivery-state.json exceeds maximum allowed size".into());
    }
    let bytes =
        std::fs::read(&path).map_err(|e| format!("Failed reading delivery-state.json: {e}"))?;
    let tx: DeliveryTransaction = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed parsing delivery-state.json: {e}"))?;
    Ok(Some(tx))
}

fn write_delivery_state(repo: &Path, tx: &DeliveryTransaction) -> Result<(), CommandError> {
    let path = delivery_state_path(repo)?;
    let parent = path
        .parent()
        .ok_or("delivery-state.json path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Failed creating gitpulse state directory: {e}"))?;
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Refusing to overwrite symlinked delivery-state.json".into());
        }
    }
    let bytes = serde_json::to_vec_pretty(tx)
        .map_err(|e| format!("Failed serializing delivery-state.json: {e}"))?;
    let tmp_name = format!(
        ".{DELIVERY_STATE_FILE}.tmp-{}-{}",
        std::process::id(),
        now_unix()
    );
    let tmp_path = parent.join(tmp_name);
    std::fs::write(&tmp_path, &bytes)
        .map_err(|e| format!("Failed writing temporary delivery-state.json: {e}"))?;
    std::fs::rename(&tmp_path, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("Failed committing delivery-state.json: {e}")
    })?;
    Ok(())
}

// ── Reconciliation & Decision Helpers ────────────────────────────────────────

fn default_steps(target_branch: &str) -> Vec<DeliveryStepState> {
    vec![
        DeliveryStepState {
            step_number: 1,
            key: "local_restack".to_string(),
            label: "Local Restack".to_string(),
            status: DeliveryStepStatus::Pending,
            detail: None,
        },
        DeliveryStepState {
            step_number: 2,
            key: "force_push".to_string(),
            label: "Force-with-lease Push".to_string(),
            status: DeliveryStepStatus::Pending,
            detail: None,
        },
        DeliveryStepState {
            step_number: 3,
            key: "retarget_prs".to_string(),
            label: "Retarget PR Bases".to_string(),
            status: DeliveryStepStatus::Pending,
            detail: None,
        },
        DeliveryStepState {
            step_number: 4,
            key: "scratch_verify".to_string(),
            label: "Scratch Verify Proposal".to_string(),
            status: DeliveryStepStatus::Pending,
            detail: None,
        },
        DeliveryStepState {
            step_number: 5,
            key: "cas_land".to_string(),
            label: format!("CAS Land to {target_branch}"),
            status: DeliveryStepStatus::Pending,
            detail: None,
        },
    ]
}

fn generate_tx_id(target_branch: &str, now: i64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(target_branch.as_bytes());
    hasher.update(now.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    format!(
        "tx-{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

fn resolve_branch_oid(repo: &Path, branch: &str) -> Option<String> {
    let ref_name = format!("refs/heads/{branch}");
    git_text(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &ref_name],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|oid| land_proposals::is_full_lowercase_oid(oid))
}

fn detect_default_target_branch(repo: &Path) -> String {
    for candidate in ["main", "master"] {
        if resolve_branch_oid(repo, candidate).is_some() {
            return candidate.to_string();
        }
    }
    git_text(repo, &["symbolic-ref", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "main".to_string())
}

/// Evaluates [`land_proposals::decide_land`] for a tracked proposal using the
/// hydrated [`ConflictVerdictCache`].
pub fn evaluate_proposal_land_decision(
    cache: &PersistedVerdictCache,
    proposal: &DeliveryProposalState,
    verify_required: bool,
) -> LandDecisionSummary {
    let mut runtime_cache = cache.to_runtime_cache();
    if !proposal.conflict_keys.is_empty() {
        runtime_cache.set_current(&proposal.conflict_keys);
    }

    let mut verdicts = Vec::new();
    for key in &proposal.conflict_keys {
        if let Some(v) = runtime_cache.get_current(key) {
            verdicts.push(v.clone());
        } else {
            verdicts.push(FileResolutionVerdict::unresolved(
                key.clone(),
                ResolutionOrigin::Model,
            ));
        }
    }

    let answer = if verdicts.is_empty() {
        None
    } else {
        Some(LandAnswer { files: verdicts })
    };

    let candidate = proposal.candidate_tree_oid.as_deref().unwrap_or("");
    let verified = proposal
        .verified_tree_oid
        .as_deref()
        .filter(|oid| runtime_cache.is_tree_verified(oid));

    let decision = land_proposals::decide_land(&LandDecisionInput {
        answer: answer.as_ref(),
        candidate_tree_oid: candidate,
        verified_tree_oid: verified,
        verify_required,
    });

    LandDecisionSummary {
        allowed: decision.allowed,
        proposes: decision.proposes,
        reason: decision.reason_message(),
    }
}

/// Reconciles persisted transaction state against live Git refs and ODB proposals.
pub fn reconcile_transaction(
    repo: &Path,
    tx: &mut DeliveryTransaction,
) -> Result<(), CommandError> {
    // 1. Reconcile local branch OIDs so stale pushed checkpoints never mask new commits.
    for item in &mut tx.branches {
        if let Some(live_oid) = resolve_branch_oid(repo, &item.branch) {
            if item.local_oid != live_oid {
                item.local_oid = live_oid.clone();
                if item.pushed_oid.as_deref() != Some(live_oid.as_str()) {
                    item.push_status = "pending".to_string();
                }
            }
        }
    }

    // 2. Reconcile live ODB proposals under refs/gitpulse/proposals/.
    let live_proposals = land_proposals::list_proposals(repo, None)?;
    let live_by_ref: HashMap<&str, &land_proposals::ProposalSummary> = live_proposals
        .iter()
        .map(|p| (p.ref_name.as_str(), p))
        .collect();

    // Update existing proposals or detect moved proposal commits.
    for existing in &mut tx.proposals {
        if let Some(live) = live_by_ref.get(existing.proposal_ref.as_str()) {
            if existing.proposal_commit_oid != live.proposal_commit_oid
                || existing.tip_oid != live.tip_oid
            {
                existing.proposal_commit_oid = live.proposal_commit_oid.clone();
                existing.tip_oid = live.tip_oid.clone();
                existing.candidate_tree_oid = None;
                existing.verified_tree_oid = None;
                if existing.status != ProposalLifecycleState::Landed {
                    existing.status = ProposalLifecycleState::Pending;
                }
            }
            if existing.conflict_keys.is_empty() {
                if let Ok(keys) = land_proposals::extract_conflict_keys(
                    repo,
                    &live.tip_oid,
                    &live.source_commit_oid,
                ) {
                    existing.conflict_keys = keys;
                }
            }
            existing.land_decision = Some(evaluate_proposal_land_decision(
                &tx.verdict_cache,
                existing,
                true,
            ));
        }
    }

    // Add newly discovered live proposals not yet tracked in this transaction.
    for live in &live_proposals {
        if tx.proposals.iter().any(|p| p.proposal_ref == live.ref_name) {
            continue;
        }
        let conflict_keys =
            land_proposals::extract_conflict_keys(repo, &live.tip_oid, &live.source_commit_oid)
                .unwrap_or_default();
        let mut entry = DeliveryProposalState {
            proposal_ref: live.ref_name.clone(),
            branch: if live.requested_by.is_empty() {
                tx.target_branch.clone()
            } else {
                live.requested_by.clone()
            },
            source_commit_oid: live.source_commit_oid.clone(),
            tip_oid: live.tip_oid.clone(),
            proposal_commit_oid: live.proposal_commit_oid.clone(),
            status: ProposalLifecycleState::Pending,
            candidate_tree_oid: None,
            verified_tree_oid: None,
            landed_commit_oid: None,
            conflict_keys,
            land_decision: None,
            error: None,
        };
        entry.land_decision = Some(evaluate_proposal_land_decision(
            &tx.verdict_cache,
            &entry,
            true,
        ));
        tx.proposals.push(entry);
    }

    // Remove proposals whose ref disappeared unless already landed.
    tx.proposals.retain(|p| {
        p.status == ProposalLifecycleState::Landed
            || live_by_ref.contains_key(p.proposal_ref.as_str())
    });

    tx.refs_synced = true;
    tx.updated_at = now_unix();
    refresh_step_summary(tx);
    Ok(())
}

fn refresh_step_summary(tx: &mut DeliveryTransaction) {
    if tx.steps.len() < 5 {
        tx.steps = default_steps(&tx.target_branch);
    }
    let all_restacked = tx.branches.is_empty() || tx.branches.iter().all(|b| b.restacked);
    let all_pushed = tx.branches.is_empty()
        || tx
            .branches
            .iter()
            .all(|b| b.push_status == "pushed" && b.pushed_oid.as_deref() == Some(&b.local_oid));
    let any_base_needed = tx.branches.iter().any(|b| {
        b.pr_number.is_some()
            && b.desired_base.is_some()
            && b.pr_base != b.desired_base
            && !b.base_updated
    });
    let active_proposals: Vec<&DeliveryProposalState> = tx
        .proposals
        .iter()
        .filter(|p| p.status != ProposalLifecycleState::Landed)
        .collect();
    let all_verified = active_proposals.is_empty()
        || active_proposals
            .iter()
            .all(|p| p.status == ProposalLifecycleState::Verified);
    let all_landed = active_proposals.is_empty();

    if all_restacked && tx.steps[0].status != DeliveryStepStatus::Failed {
        tx.steps[0].status = DeliveryStepStatus::Completed;
    }
    if all_pushed && tx.steps[1].status != DeliveryStepStatus::Failed {
        tx.steps[1].status = DeliveryStepStatus::Completed;
    }
    if !any_base_needed
        && tx.steps[2].status != DeliveryStepStatus::Failed
        && tx.steps[2].status != DeliveryStepStatus::Paused
    {
        if all_pushed {
            tx.steps[2].status = DeliveryStepStatus::Completed;
        }
    }
    if all_verified
        && !active_proposals.is_empty()
        && tx.steps[3].status != DeliveryStepStatus::Failed
    {
        tx.steps[3].status = DeliveryStepStatus::Completed;
    } else if active_proposals.is_empty() && all_pushed && !any_base_needed {
        tx.steps[3].status = DeliveryStepStatus::Completed;
    }
    if all_landed && all_pushed && !any_base_needed {
        tx.steps[4].status = DeliveryStepStatus::Completed;
    }

    if let Some(first_incomplete) = tx
        .steps
        .iter()
        .find(|s| s.status != DeliveryStepStatus::Completed)
    {
        tx.current_step = first_incomplete.step_number;
        if matches!(
            first_incomplete.status,
            DeliveryStepStatus::Paused | DeliveryStepStatus::Failed
        ) {
            tx.status = if first_incomplete.status == DeliveryStepStatus::Failed {
                DeliveryStatus::Failed
            } else {
                DeliveryStatus::Paused
            };
        } else if tx
            .steps
            .iter()
            .any(|s| s.status == DeliveryStepStatus::Completed)
        {
            tx.status = DeliveryStatus::Paused;
        } else {
            tx.status = DeliveryStatus::Planned;
        }
    } else {
        tx.current_step = 5;
        tx.status = DeliveryStatus::Completed;
    }
}

// ── Public Delivery Engine API ───────────────────────────────────────────────

/// Plans and persists a new local delivery transaction under
/// `<git-common-dir>/gitpulse/delivery-state.json`.
pub fn plan_delivery(
    repo_path: &str,
    req: &DeliveryPlanRequest,
) -> Result<DeliveryTransaction, CommandError> {
    let repo = validate_repo(repo_path)?;
    let adapter = detect_adapter(repo_path);
    plan_delivery_with_adapter(repo_path, &repo, adapter.as_ref(), req)
}

pub fn plan_delivery_with_adapter(
    repo_path: &str,
    repo: &Path,
    adapter: &dyn ForgeAdapter,
    req: &DeliveryPlanRequest,
) -> Result<DeliveryTransaction, CommandError> {
    let target_branch = match req.target_branch.as_deref() {
        Some(b) if !b.trim().is_empty() => {
            validate_short_ref_name(b)?;
            b.to_string()
        }
        _ => detect_default_target_branch(repo),
    };
    let remote = req
        .remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("origin")
        .to_string();

    // Preserve any existing verdict cache from a prior transaction in this repo.
    let prior_cache = read_delivery_state(repo)?
        .map(|prev| prev.verdict_cache)
        .unwrap_or_default();

    let stack_meta = GitWriter::read_stack_metadata(repo).unwrap_or_default();
    let open_prs = adapter.list_pull_requests(repo_path).unwrap_or_default();

    let branch_names: Vec<String> = match &req.branches {
        Some(list) if !list.is_empty() => list.clone(),
        _ => {
            let mut names: Vec<String> = stack_meta.keys().cloned().collect();
            names.sort();
            names
        }
    };

    let mut branches = Vec::new();
    for branch in branch_names {
        if validate_short_ref_name(&branch).is_err() {
            continue;
        }
        let Some(local_oid) = resolve_branch_oid(repo, &branch) else {
            continue;
        };
        let parent_branch = stack_meta
            .get(&branch)
            .map(|m| m.parent_branch.clone())
            .unwrap_or_else(|| target_branch.clone());
        let matching_pr = open_prs
            .iter()
            .find(|pr| !pr.is_cross_repository && pr.head_ref == branch);
        let desired_base = Some(parent_branch.clone());
        let pr_base = matching_pr.map(|pr| pr.base_ref.clone());
        let base_updated = matching_pr.is_none() || pr_base == desired_base;
        branches.push(DeliveryBranchItem {
            branch,
            parent_branch,
            local_oid,
            restacked: false,
            pushed_oid: None,
            push_status: "pending".to_string(),
            pr_number: matching_pr.map(|pr| pr.number),
            pr_state: matching_pr.map(|pr| pr.state.clone()),
            pr_base,
            desired_base,
            base_updated,
            policy_allowed: true,
            ci_status: matching_pr.map(|pr| pr.ci_status.clone()),
        });
    }

    let now = now_unix();
    let mut tx = DeliveryTransaction {
        id: generate_tx_id(&target_branch, now),
        adapter_kind: adapter.adapter_kind(),
        adapter_label: adapter.adapter_label().to_string(),
        remote,
        target_branch: target_branch.clone(),
        status: DeliveryStatus::Planned,
        current_step: 1,
        steps: default_steps(&target_branch),
        branches,
        proposals: Vec::new(),
        verdict_cache: prior_cache,
        updated_at: now,
        last_error: None,
        refs_synced: false,
    };

    reconcile_transaction(repo, &mut tx)?;
    write_delivery_state(repo, &tx)?;
    Ok(tx)
}

/// Loads and reconciles the current local delivery transaction state.
/// If no transaction file exists yet, synthesizes a live reconciled snapshot
/// (without mutating disk until planned or mutated).
pub fn status_delivery(repo_path: &str) -> Result<DeliveryTransaction, CommandError> {
    let repo = validate_repo(repo_path)?;
    let adapter = detect_adapter(repo_path);
    match read_delivery_state(&repo)? {
        Some(mut tx) => {
            tx.adapter_kind = adapter.adapter_kind();
            tx.adapter_label = adapter.adapter_label().to_string();
            reconcile_transaction(&repo, &mut tx)?;
            write_delivery_state(&repo, &tx)?;
            Ok(tx)
        }
        None => {
            let target_branch = detect_default_target_branch(&repo);
            let mut tx = DeliveryTransaction {
                id: "tx-idle".to_string(),
                adapter_kind: adapter.adapter_kind(),
                adapter_label: adapter.adapter_label().to_string(),
                remote: "origin".to_string(),
                target_branch: target_branch.clone(),
                status: DeliveryStatus::Planned,
                current_step: 1,
                steps: default_steps(&target_branch),
                branches: Vec::new(),
                proposals: Vec::new(),
                verdict_cache: PersistedVerdictCache::default(),
                updated_at: now_unix(),
                last_error: None,
                refs_synced: false,
            };
            reconcile_transaction(&repo, &mut tx)?;
            Ok(tx)
        }
    }
}

/// Executes or resumes the local delivery transaction idempotently from its
/// persisted checkpoint in `<git-common-dir>/gitpulse/delivery-state.json`.
pub fn apply_delivery(
    repo_path: &str,
    req: &DeliveryApplyRequest,
) -> Result<DeliveryApplyOutcome, CommandError> {
    let adapter = detect_adapter(repo_path);
    apply_delivery_with_adapter(repo_path, adapter.as_ref(), req)
}

pub fn apply_delivery_with_adapter(
    repo_path: &str,
    adapter: &dyn ForgeAdapter,
    req: &DeliveryApplyRequest,
) -> Result<DeliveryApplyOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut tx = match read_delivery_state(&repo)? {
        Some(existing) => existing,
        None => {
            plan_delivery_with_adapter(repo_path, &repo, adapter, &DeliveryPlanRequest::default())?
        }
    };
    tx.adapter_kind = adapter.adapter_kind();
    tx.adapter_label = adapter.adapter_label().to_string();
    reconcile_transaction(&repo, &mut tx)?;

    let max_step = req.max_step.unwrap_or(5).clamp(1, 5);
    let force_with_lease = req.force_with_lease.unwrap_or(true);
    let verify_required = !req.policy_allows_auto_land.unwrap_or(false);
    let mut steps_executed = Vec::new();
    let mut last_policy: Option<PolicyVerdict> = None;

    // Step 1: Local Restack
    if max_step >= 1 && tx.steps[0].status != DeliveryStepStatus::Completed {
        tx.steps[0].status = DeliveryStepStatus::InProgress;
        write_delivery_state(&repo, &tx)?;
        let mut step_err: Option<String> = None;
        for item in &mut tx.branches {
            if item.restacked {
                continue;
            }
            let argv = [
                "git",
                "rebase",
                "--onto",
                &item.parent_branch,
                &item.parent_branch,
                &item.branch,
            ];
            match guard_command(repo_path, &argv) {
                Ok(verdict) => {
                    last_policy = Some(verdict);
                    match GitWriter::execute_restack(
                        &repo,
                        &item.branch,
                        &item.parent_branch,
                        &item.parent_branch,
                    ) {
                        Ok(_) => {
                            item.restacked = true;
                            if let Some(oid) = resolve_branch_oid(&repo, &item.branch) {
                                item.local_oid = oid;
                            }
                        }
                        Err(e) => {
                            step_err = Some(e.into_message());
                            break;
                        }
                    }
                }
                Err(e) => {
                    item.policy_allowed = false;
                    step_err = Some(e);
                    break;
                }
            }
        }
        steps_executed.push(1);
        if let Some(err) = step_err {
            tx.steps[0].status = DeliveryStepStatus::Paused;
            tx.steps[0].detail = Some(err.clone());
            tx.last_error = Some(err);
            tx.status = DeliveryStatus::Paused;
            tx.current_step = 1;
            write_delivery_state(&repo, &tx)?;
            return Err(CommandError::plain(
                tx.last_error
                    .clone()
                    .unwrap_or_else(|| "Step 1 paused".into()),
            ));
        }
        tx.steps[0].status = DeliveryStepStatus::Completed;
        tx.steps[0].detail = None;
        write_delivery_state(&repo, &tx)?;
    }

    // Step 2: Force-with-lease Push
    if max_step >= 2 && tx.steps[1].status != DeliveryStepStatus::Completed {
        tx.steps[1].status = DeliveryStepStatus::InProgress;
        write_delivery_state(&repo, &tx)?;
        let mut step_err: Option<String> = None;
        for item in &mut tx.branches {
            if item.push_status == "pushed" && item.pushed_oid.as_deref() == Some(&item.local_oid) {
                continue;
            }
            match adapter.push_branch(repo_path, &tx.remote, &item.branch, force_with_lease) {
                Ok(res) => {
                    last_policy = Some(res.policy);
                    item.pushed_oid = Some(item.local_oid.clone());
                    item.push_status = "pushed".to_string();
                }
                Err(e) => {
                    item.push_status = "failed".to_string();
                    step_err = Some(e.into_message());
                    break;
                }
            }
        }
        steps_executed.push(2);
        if let Some(err) = step_err {
            tx.steps[1].status = DeliveryStepStatus::Paused;
            tx.steps[1].detail = Some(err.clone());
            tx.last_error = Some(err);
            tx.status = DeliveryStatus::Paused;
            tx.current_step = 2;
            write_delivery_state(&repo, &tx)?;
            return Err(CommandError::plain(
                tx.last_error
                    .clone()
                    .unwrap_or_else(|| "Step 2 paused".into()),
            ));
        }
        tx.steps[1].status = DeliveryStepStatus::Completed;
        tx.steps[1].detail = None;
        write_delivery_state(&repo, &tx)?;
    }

    // Step 3: Retarget PR Bases
    if max_step >= 3 && tx.steps[2].status != DeliveryStepStatus::Completed {
        tx.steps[2].status = DeliveryStepStatus::InProgress;
        write_delivery_state(&repo, &tx)?;
        let mut step_err: Option<String> = None;
        if adapter.capabilities().pull_requests {
            for item in &mut tx.branches {
                let (Some(pr_num), Some(desired)) = (item.pr_number, item.desired_base.clone())
                else {
                    continue;
                };
                if item.base_updated || item.pr_base.as_deref() == Some(desired.as_str()) {
                    item.base_updated = true;
                    continue;
                }
                match adapter.retarget_pull_request_base(repo_path, pr_num, &desired) {
                    Ok(res) => {
                        last_policy = Some(res.policy);
                        item.pr_base = Some(desired);
                        item.base_updated = true;
                        item.policy_allowed = true;
                    }
                    Err(e) => {
                        step_err = Some(e.into_message());
                        break;
                    }
                }
            }
        }
        steps_executed.push(3);
        if let Some(err) = step_err {
            tx.steps[2].status = DeliveryStepStatus::Paused;
            tx.steps[2].detail = Some(err.clone());
            tx.last_error = Some(err);
            tx.status = DeliveryStatus::Paused;
            tx.current_step = 3;
            write_delivery_state(&repo, &tx)?;
            return Err(CommandError::plain(
                tx.last_error
                    .clone()
                    .unwrap_or_else(|| "Step 3 paused".into()),
            ));
        }
        tx.steps[2].status = DeliveryStepStatus::Completed;
        tx.steps[2].detail = None;
        write_delivery_state(&repo, &tx)?;
    }

    // Step 4: Scratch Verify Proposals
    if max_step >= 4 && tx.steps[3].status != DeliveryStepStatus::Completed {
        tx.steps[3].status = DeliveryStepStatus::InProgress;
        write_delivery_state(&repo, &tx)?;
        let refs_to_verify: Vec<(String, String)> = tx
            .proposals
            .iter()
            .filter(|p| {
                p.status == ProposalLifecycleState::Resolved && p.candidate_tree_oid.is_some()
            })
            .filter_map(|p| {
                p.candidate_tree_oid
                    .clone()
                    .map(|oid| (p.proposal_ref.clone(), oid))
            })
            .collect();

        let mut step_err: Option<String> = None;
        for (proposal_ref, candidate_tree_oid) in refs_to_verify {
            match verify_proposal_in_scratch(repo_path, &proposal_ref, Some(&candidate_tree_oid)) {
                Ok(outcome) => {
                    last_policy = Some(outcome.policy);
                }
                Err(e) => {
                    step_err = Some(e.into_message());
                    break;
                }
            }
        }
        // Reload updated state after verify calls.
        if let Some(reloaded) = read_delivery_state(&repo)? {
            tx = reloaded;
        }
        steps_executed.push(4);
        if let Some(err) = step_err {
            tx.steps[3].status = DeliveryStepStatus::Paused;
            tx.steps[3].detail = Some(err.clone());
            tx.last_error = Some(err);
            tx.status = DeliveryStatus::Paused;
            tx.current_step = 4;
            write_delivery_state(&repo, &tx)?;
            return Err(CommandError::plain(
                tx.last_error
                    .clone()
                    .unwrap_or_else(|| "Step 4 paused".into()),
            ));
        }
        tx.steps[3].status = DeliveryStepStatus::Completed;
        tx.steps[3].detail = None;
        write_delivery_state(&repo, &tx)?;
    }

    // Step 5: CAS Land Verified Proposals
    if max_step >= 5 && tx.steps[4].status != DeliveryStepStatus::Completed {
        tx.steps[4].status = DeliveryStepStatus::InProgress;
        write_delivery_state(&repo, &tx)?;
        let target_branch = tx.target_branch.clone();
        let refs_to_land: Vec<(String, String)> = tx
            .proposals
            .iter()
            .filter(|p| {
                matches!(
                    p.status,
                    ProposalLifecycleState::Verified | ProposalLifecycleState::Resolved
                ) && p.candidate_tree_oid.is_some()
            })
            .filter_map(|p| {
                p.candidate_tree_oid
                    .clone()
                    .map(|oid| (p.proposal_ref.clone(), oid))
            })
            .collect();

        let mut step_err: Option<String> = None;
        for (proposal_ref, candidate_tree_oid) in refs_to_land {
            match land_proposal_cas(
                repo_path,
                &proposal_ref,
                &target_branch,
                Some(&candidate_tree_oid),
                verify_required,
            ) {
                Ok(outcome) => {
                    last_policy = Some(outcome.policy);
                }
                Err(e) => {
                    step_err = Some(e.into_message());
                    break;
                }
            }
        }
        if let Some(reloaded) = read_delivery_state(&repo)? {
            tx = reloaded;
        }
        steps_executed.push(5);
        if let Some(err) = step_err {
            tx.steps[4].status = DeliveryStepStatus::Paused;
            tx.steps[4].detail = Some(err.clone());
            tx.last_error = Some(err);
            tx.status = DeliveryStatus::Paused;
            tx.current_step = 5;
            write_delivery_state(&repo, &tx)?;
            return Err(CommandError::plain(
                tx.last_error
                    .clone()
                    .unwrap_or_else(|| "Step 5 paused".into()),
            ));
        }
        tx.steps[4].status = DeliveryStepStatus::Completed;
        tx.steps[4].detail = None;
        tx.last_error = None;
    }

    reconcile_transaction(&repo, &mut tx)?;
    write_delivery_state(&repo, &tx)?;

    let policy = match last_policy {
        Some(p) => p,
        None => guard_command(repo_path, &["git", "status", "--porcelain"])
            .map_err(CommandError::plain)?,
    };

    Ok(DeliveryApplyOutcome {
        transaction: tx,
        steps_executed,
        policy,
    })
}

// ── Proposal Lifecycle Backed by Delivery State & ConflictVerdictCache ───────

/// Resolves an ODB proposal into a candidate Git tree OID, records per-file
/// verdicts into `<git-common-dir>/gitpulse/delivery-state.json`'s
/// [`PersistedVerdictCache`], and evaluates [`land_proposals::decide_land`].
pub fn resolve_proposal(
    repo_path: &str,
    proposal_ref: &str,
    origin: &str,
    hold_reason: Option<&str>,
    resolutions: Vec<ProposalFileResolution>,
) -> Result<(conflict_session::ResolvedProposalTree, LandDecisionSummary), CommandError> {
    let repo = validate_repo(repo_path)?;
    land_proposals::validate_proposal_ref(proposal_ref)?;
    let pkg = land_proposals::read_proposal_by_ref(&repo, proposal_ref)?
        .ok_or_else(|| format!("Proposal ref {proposal_ref} does not exist"))?;

    let effective_resolutions = if resolutions.is_empty() {
        pkg.files
            .iter()
            .map(|f| ProposalFileResolution {
                file_path: f.path.clone(),
                revision: None,
                choice: ProposalResolutionChoice::AcceptProposal,
            })
            .collect()
    } else {
        resolutions
    };

    let resolved = conflict_session::build_resolved_proposal_tree(
        repo_path,
        &BuildProposalTreeRequest {
            proposal_ref: proposal_ref.to_string(),
            expected_proposal_commit_oid: Some(pkg.summary.proposal_commit_oid.clone()),
            target_tip_oid: Some(pkg.summary.tip_oid.clone()),
            resolutions: effective_resolutions,
        },
    )?;

    let mut tx = status_delivery(repo_path)?;
    let normalized_origin = if matches!(origin, "human" | "rule" | "cache") {
        "rule"
    } else {
        "model"
    };
    let normalized_outcome = if normalized_origin == "rule" {
        "resolved"
    } else {
        "proposed"
    };

    for key in &resolved.keys {
        tx.verdict_cache.upsert_verdict(PersistedFileVerdict {
            key: key.clone(),
            origin: normalized_origin.to_string(),
            outcome: normalized_outcome.to_string(),
            hold_reason: hold_reason.map(String::from),
            resolved_mode: Some("100644".to_string()),
        });
    }

    let is_held = hold_reason.is_some_and(|r| !r.trim().is_empty());
    let status = if is_held {
        ProposalLifecycleState::Held
    } else {
        ProposalLifecycleState::Resolved
    };

    if let Some(entry) = tx
        .proposals
        .iter_mut()
        .find(|p| p.proposal_ref == proposal_ref)
    {
        entry.candidate_tree_oid = Some(resolved.tree_oid.clone());
        entry.conflict_keys = resolved.keys.clone();
        entry.status = status;
        entry.error = hold_reason.map(String::from);
        let decision = evaluate_proposal_land_decision(&tx.verdict_cache, entry, true);
        entry.land_decision = Some(decision.clone());
        write_delivery_state(&repo, &tx)?;
        return Ok((resolved, decision));
    }

    let mut entry = DeliveryProposalState {
        proposal_ref: proposal_ref.to_string(),
        branch: pkg.summary.requested_by.clone(),
        source_commit_oid: pkg.summary.source_commit_oid.clone(),
        tip_oid: pkg.summary.tip_oid.clone(),
        proposal_commit_oid: pkg.summary.proposal_commit_oid.clone(),
        status,
        candidate_tree_oid: Some(resolved.tree_oid.clone()),
        verified_tree_oid: None,
        landed_commit_oid: None,
        conflict_keys: resolved.keys.clone(),
        land_decision: None,
        error: hold_reason.map(String::from),
    };
    let decision = evaluate_proposal_land_decision(&tx.verdict_cache, &entry, true);
    entry.land_decision = Some(decision.clone());
    tx.proposals.push(entry);
    refresh_step_summary(&mut tx);
    write_delivery_state(&repo, &tx)?;
    Ok((resolved, decision))
}

/// Verifies a candidate proposal tree OID in scratch (validating the Git tree
/// object and confirming every resolved file blob is free of conflict markers),
/// records `verified_tree_oid` into `ConflictVerdictCache` in
/// `delivery-state.json`, and re-evaluates [`land_proposals::decide_land`].
pub fn verify_proposal_in_scratch(
    repo_path: &str,
    proposal_ref: &str,
    candidate_tree_oid: Option<&str>,
) -> Result<ProposalVerifyOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    land_proposals::validate_proposal_ref(proposal_ref)?;
    let mut tx = status_delivery(repo_path)?;

    let candidate_oid = match candidate_tree_oid {
        Some(oid) if !oid.trim().is_empty() => oid.trim().to_string(),
        _ => tx
            .proposals
            .iter()
            .find(|p| p.proposal_ref == proposal_ref)
            .and_then(|p| p.candidate_tree_oid.clone())
            .ok_or_else(|| {
                format!(
                    "No candidate_tree_oid recorded for {proposal_ref}; resolve the proposal first"
                )
            })?,
    };
    if !land_proposals::is_full_lowercase_oid(&candidate_oid) {
        return Err(format!("Invalid candidate_tree_oid: {candidate_oid:?}").into());
    }

    // Policy-gate the tree verification command before running it.
    let verify_argv = ["git", "ls-tree", "-r", "--name-only", &candidate_oid];
    let policy = guard_command(repo_path, &verify_argv).map_err(CommandError::plain)?;

    // Confirm the object is a valid Git tree in the local ODB.
    let obj_type = git_text(&repo, &["cat-file", "-t", &candidate_oid])?;
    if obj_type.trim() != "tree" {
        return Err(format!(
            "Candidate OID {candidate_oid} is {:?}, expected a Git tree",
            obj_type.trim()
        )
        .into());
    }

    // Check every conflicted path in the candidate tree for leftover conflict markers.
    let conflict_paths: Vec<String> = tx
        .proposals
        .iter()
        .find(|p| p.proposal_ref == proposal_ref)
        .map(|p| p.conflict_keys.iter().map(|k| k.path.clone()).collect())
        .unwrap_or_default();

    for path in &conflict_paths {
        let spec = format!("{candidate_oid}:{path}");
        let blob_run = git_captured(&repo, &["cat-file", "blob", &spec])?
            .require_complete("git cat-file blob")?;
        if blob_run.success {
            let text = String::from_utf8_lossy(&blob_run.stdout);
            if text.contains("<<<<<<< ") || text.contains(">>>>>>> ") {
                return Err(format!(
                    "Scratch verification failed: {path} in tree {candidate_oid} still contains conflict markers"
                )
                .into());
            }
        }
    }

    // Persist verified tree OID into ConflictVerdictCache and proposal state.
    tx.verdict_cache.mark_verified_tree(&candidate_oid)?;
    let decision = if let Some(entry) = tx
        .proposals
        .iter_mut()
        .find(|p| p.proposal_ref == proposal_ref)
    {
        entry.candidate_tree_oid = Some(candidate_oid.clone());
        entry.verified_tree_oid = Some(candidate_oid.clone());
        if entry.status != ProposalLifecycleState::Held {
            entry.status = ProposalLifecycleState::Verified;
        }
        entry.error = None;
        let dec = evaluate_proposal_land_decision(&tx.verdict_cache, entry, true);
        entry.land_decision = Some(dec.clone());
        dec
    } else {
        LandDecisionSummary {
            allowed: false,
            proposes: true,
            reason: Some("proposal ref is not tracked in delivery state".to_string()),
        }
    };

    refresh_step_summary(&mut tx);
    write_delivery_state(&repo, &tx)?;

    Ok(ProposalVerifyOutcome {
        proposal_ref: proposal_ref.to_string(),
        candidate_tree_oid: candidate_oid.clone(),
        verified_tree_oid: candidate_oid,
        verified: true,
        land_decision: decision,
        policy,
    })
}

/// Lands a resolved (and verified when required) ODB conflict proposal onto
/// `target_branch` via atomic CAS `git update-ref --no-deref`, governed by
/// [`land_proposals::decide_land`], and drops the proposal ref on success.
pub fn land_proposal_cas(
    repo_path: &str,
    proposal_ref: &str,
    target_branch: &str,
    candidate_tree_oid: Option<&str>,
    verify_required: bool,
) -> Result<ProposalLandOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    land_proposals::validate_proposal_ref(proposal_ref)?;
    validate_short_ref_name(target_branch)?;

    let pkg = land_proposals::read_proposal_by_ref(&repo, proposal_ref)?
        .ok_or_else(|| format!("Proposal ref {proposal_ref} does not exist"))?;

    let mut tx = status_delivery(repo_path)?;
    let proposal_idx = tx
        .proposals
        .iter()
        .position(|p| p.proposal_ref == proposal_ref)
        .ok_or_else(|| format!("Proposal {proposal_ref} not found in delivery state"))?;

    if let Some(oid) = candidate_tree_oid.filter(|s| !s.trim().is_empty()) {
        tx.proposals[proposal_idx].candidate_tree_oid = Some(oid.trim().to_string());
    }

    let decision = evaluate_proposal_land_decision(
        &tx.verdict_cache,
        &tx.proposals[proposal_idx],
        verify_required,
    );
    tx.proposals[proposal_idx].land_decision = Some(decision.clone());

    if !decision.allowed {
        write_delivery_state(&repo, &tx)?;
        return Err(CommandError::plain(format!(
            "Land gate refused proposal {proposal_ref}: {}",
            decision
                .reason
                .as_deref()
                .unwrap_or("verification required")
        )));
    }

    let tree_oid = tx.proposals[proposal_idx]
        .candidate_tree_oid
        .clone()
        .ok_or_else(|| format!("Missing candidate_tree_oid for {proposal_ref}"))?;

    let target_ref = format!("refs/heads/{target_branch}");
    let expected_tip = resolve_branch_oid(&repo, target_branch)
        .ok_or_else(|| format!("Target branch {target_branch:?} does not exist"))?;

    // Construct the merge commit for the verified tree.
    let message = format!(
        "Land proposal for {} onto {target_branch}\n\nProposal-Ref: {proposal_ref}\nVerified-Tree: {tree_oid}\n",
        pkg.summary.source_commit_oid
    );
    let mut commit_args: Vec<&str> = SNAPSHOT_IDENTITY_ARGS.to_vec();
    commit_args.extend(["commit-tree", &tree_oid, "-p", &expected_tip]);
    if pkg.summary.source_commit_oid != expected_tip {
        commit_args.extend(["-p", &pkg.summary.source_commit_oid]);
    }
    commit_args.extend(["-F", "-"]);

    let commit_run = git_captured_with_stdin(&repo, &commit_args, message.as_bytes())?
        .require_complete("git commit-tree")?;
    if !commit_run.success {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit_run.stderr).trim()
        )
        .into());
    }
    let landed_commit_oid = String::from_utf8_lossy(&commit_run.stdout)
        .trim()
        .to_string();
    if !land_proposals::is_full_lowercase_oid(&landed_commit_oid) {
        return Err(format!("commit-tree returned invalid OID: {landed_commit_oid:?}").into());
    }

    // Policy-gate the exact CAS update-ref argv before touching refs/heads/<target>.
    let cas_argv = [
        "git",
        "update-ref",
        "--no-deref",
        &target_ref,
        &landed_commit_oid,
        &expected_tip,
    ];
    let policy = guard_command(repo_path, &cas_argv).map_err(CommandError::plain)?;

    let update_run = git_captured(&repo, &cas_argv[1..])?.require_complete("git update-ref")?;
    if !update_run.success {
        return Err(format!(
            "CAS ref update failed for {target_ref} (expected {expected_tip}): {}",
            String::from_utf8_lossy(&update_run.stderr).trim()
        )
        .into());
    }

    let proposal_dropped = land_proposals::drop_proposal_by_ref(&repo, proposal_ref)?;

    tx.proposals[proposal_idx].status = ProposalLifecycleState::Landed;
    tx.proposals[proposal_idx].landed_commit_oid = Some(landed_commit_oid.clone());
    tx.proposals[proposal_idx].error = None;
    refresh_step_summary(&mut tx);
    write_delivery_state(&repo, &tx)?;

    Ok(ProposalLandOutcome {
        proposal_ref: proposal_ref.to_string(),
        target_branch: target_branch.to_string(),
        candidate_tree_oid: tree_oid,
        landed_commit_oid,
        proposal_dropped,
        land_decision: decision,
        policy,
    })
}

/// Policy-gated CAS drop of a proposal ref, also updating `delivery-state.json`.
pub fn drop_proposal_guarded(
    repo_path: &str,
    proposal_ref: &str,
) -> Result<(bool, PolicyVerdict), CommandError> {
    let repo = validate_repo(repo_path)?;
    land_proposals::validate_proposal_ref(proposal_ref)?;
    let argv = ["git", "update-ref", "-d", proposal_ref];
    let policy = guard_command(repo_path, &argv).map_err(CommandError::plain)?;
    let dropped = land_proposals::drop_proposal_by_ref(&repo, proposal_ref)?;
    if let Ok(Some(mut tx)) = read_delivery_state(&repo) {
        tx.proposals.retain(|p| p.proposal_ref != proposal_ref);
        refresh_step_summary(&mut tx);
        let _ = write_delivery_state(&repo, &tx);
    }
    Ok((dropped, policy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use crate::forge::GitPushOnlyAdapter;
    use tempfile::TempDir;

    fn init_trusted_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        git_text(p, &["init", "-b", "main"]).unwrap();
        git_text(p, &["config", "user.name", "Test User"]).unwrap();
        git_text(p, &["config", "user.email", "test@example.com"]).unwrap();
        std::fs::write(p.join("file.txt"), "base\n").unwrap();
        git_text(p, &["add", "file.txt"]).unwrap();
        git_text(p, &["commit", "-m", "init"]).unwrap();
        let p_str = p.to_str().unwrap();
        let report = crate::repository_trust::inspect(p_str).unwrap();
        let _ = crate::repository_trust::grant(p_str, &report.identity, false);
        dir
    }

    #[test]
    fn persisted_verdict_cache_feeds_decide_land_and_blocks_unverified_or_held() {
        let key = ConflictFileKey::new(
            "src/mcp/mod.rs",
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "100644",
            "100644",
            "100644",
        );
        let tree_oid = "a".repeat(40);
        let mut cache = PersistedVerdictCache::default();
        cache.upsert_verdict(PersistedFileVerdict {
            key: key.clone(),
            origin: "model".to_string(),
            outcome: "proposed".to_string(),
            hold_reason: None,
            resolved_mode: Some("100644".to_string()),
        });

        let mut proposal = DeliveryProposalState {
            proposal_ref: format!(
                "refs/gitpulse/proposals/{}/{}",
                "0".repeat(16),
                "b".repeat(40)
            ),
            branch: "feat/pr-sync".to_string(),
            source_commit_oid: "b".repeat(40),
            tip_oid: "c".repeat(40),
            proposal_commit_oid: "d".repeat(40),
            status: ProposalLifecycleState::Resolved,
            candidate_tree_oid: Some(tree_oid.clone()),
            verified_tree_oid: None,
            landed_commit_oid: None,
            conflict_keys: vec![key.clone()],
            land_decision: None,
            error: None,
        };

        // Unverified model proposal must be blocked even when verify_required is false.
        let blocked = evaluate_proposal_land_decision(&cache, &proposal, false);
        assert!(!blocked.allowed);
        assert!(blocked.proposes);

        // Once verified tree OID matches candidate tree OID, decide_land allows it.
        cache.mark_verified_tree(&tree_oid).unwrap();
        proposal.verified_tree_oid = Some(tree_oid.clone());
        let allowed = evaluate_proposal_land_decision(&cache, &proposal, true);
        assert!(allowed.allowed);

        // A held verdict must ALWAYS block even when verified.
        cache.upsert_verdict(PersistedFileVerdict {
            key,
            origin: "model".to_string(),
            outcome: "proposed".to_string(),
            hold_reason: Some("dual-model disagreement".to_string()),
            resolved_mode: Some("100644".to_string()),
        });
        let held = evaluate_proposal_land_decision(&cache, &proposal, true);
        assert!(!held.allowed);
        assert!(held
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("dual-model disagreement"));
    }

    #[test]
    fn delivery_plan_persists_and_reconciles_live_refs() {
        let dir = init_trusted_repo();
        let p = dir.path();
        git_text(p, &["checkout", "-b", "feat/a"]).unwrap();
        std::fs::write(p.join("a.txt"), "one\n").unwrap();
        git_text(p, &["add", "a.txt"]).unwrap();
        git_text(p, &["commit", "-m", "feat a"]).unwrap();
        let first_oid = resolve_branch_oid(p, "feat/a").unwrap();

        let adapter = GitPushOnlyAdapter::new();
        let tx = plan_delivery_with_adapter(
            p.to_str().unwrap(),
            p,
            &adapter,
            &DeliveryPlanRequest {
                target_branch: Some("main".to_string()),
                remote: Some("origin".to_string()),
                branches: Some(vec!["feat/a".to_string()]),
            },
        )
        .unwrap();

        assert_eq!(tx.adapter_kind, ForgeAdapterKind::GitPushOnly);
        assert_eq!(tx.branches.len(), 1);
        assert_eq!(tx.branches[0].local_oid, first_oid);
        assert!(delivery_state_path(p).unwrap().exists());

        // Simulate a newer commit on feat/a after a prior push checkpoint.
        let mut stored = read_delivery_state(p).unwrap().unwrap();
        stored.branches[0].push_status = "pushed".to_string();
        stored.branches[0].pushed_oid = Some(first_oid.clone());
        write_delivery_state(p, &stored).unwrap();

        std::fs::write(p.join("a.txt"), "two\n").unwrap();
        git_text(p, &["add", "a.txt"]).unwrap();
        git_text(p, &["commit", "-m", "feat a 2"]).unwrap();
        let second_oid = resolve_branch_oid(p, "feat/a").unwrap();
        assert_ne!(first_oid, second_oid);

        let reconciled = status_delivery(p.to_str().unwrap()).unwrap();
        assert_eq!(reconciled.branches[0].local_oid, second_oid);
        assert_eq!(reconciled.branches[0].push_status, "pending");
    }

    #[test]
    fn proposal_resolve_verify_and_cas_land_round_trip() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let repo_str = p.to_str().unwrap();

        // Create conflicting commits on main and feat/conflict.
        git_text(p, &["checkout", "-b", "feat/conflict"]).unwrap();
        std::fs::write(p.join("file.txt"), "feature change\n").unwrap();
        git_text(p, &["add", "file.txt"]).unwrap();
        git_text(p, &["commit", "-m", "feat change"]).unwrap();
        let source_oid = resolve_branch_oid(p, "feat/conflict").unwrap();

        git_text(p, &["checkout", "main"]).unwrap();
        std::fs::write(p.join("file.txt"), "main change\n").unwrap();
        git_text(p, &["add", "file.txt"]).unwrap();
        git_text(p, &["commit", "-m", "main change"]).unwrap();
        let tip_oid = resolve_branch_oid(p, "main").unwrap();

        let summary = land_proposals::create_proposal(
            p,
            &land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: source_oid.clone(),
                resolver: "test-model".to_string(),
                requested_by: "feat/conflict".to_string(),
                files: vec![land_proposals::ProposedFileInput {
                    path: "file.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"merged cleanly\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        // Resolve as model-originated -> decide_land blocks until verified.
        let (resolved, decision) =
            resolve_proposal(repo_str, &summary.ref_name, "model", None, Vec::new()).unwrap();
        assert!(!decision.allowed);
        assert!(land_proposal_cas(repo_str, &summary.ref_name, "main", None, true).is_err());

        // Scratch verify -> marks tree verified in ConflictVerdictCache -> decide_land allows.
        let verified =
            verify_proposal_in_scratch(repo_str, &summary.ref_name, Some(&resolved.tree_oid))
                .unwrap();
        assert!(verified.verified);
        assert!(verified.land_decision.allowed);

        // CAS land -> advances main and drops proposal ref.
        let landed = land_proposal_cas(repo_str, &summary.ref_name, "main", None, true).unwrap();
        assert!(landed.proposal_dropped);
        assert_ne!(resolve_branch_oid(p, "main").unwrap(), tip_oid);
        assert!(land_proposals::read_proposal_by_ref(p, &summary.ref_name)
            .unwrap()
            .is_none());
    }
}
