// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Worktrees, landing and what follows it (`engine/worktree.rs`, `commands/worktrees.rs`).

use super::policy::PolicyVerdict;
use super::restack::{AutoResolvedFile, PostLandRestackStep};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeDiffStat {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeDivergence {
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeRouteInfo {
    pub hostname: String,
    pub port: u16,
    pub url: String,
    pub is_portless: bool,
    pub is_listening: bool,
    pub pid: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeInfo {
    pub path: String,
    pub name: String,
    pub head: String,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_main: bool,
    pub is_locked: bool,
    pub lock_reason: Option<String>,
    pub is_prunable: bool,
    pub prunable_reason: Option<String>,
    pub dirty_files: Option<usize>,
    pub diff_stat: Option<WorktreeDiffStat>,
    pub main_divergence: Option<WorktreeDivergence>,
    pub active_routes: Vec<WorktreeRouteInfo>,
    pub scan_note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LowDisk {
    pub cause: LowDiskCause,
    pub free_bytes: Option<u64>,
    pub floor_bytes: u64,
    pub cap_bytes: Option<u64>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeCreated {
    pub path: String,
    pub cache_error: Option<String>,
    pub low_disk: Option<LowDisk>,
    pub disk_unknown: bool,
    pub clone_budget: Option<String>,
    pub hook_error: Option<String>,
    pub hook_notice: Option<String>,
    pub devmap: DevmapOutcome,
    pub branch: Option<String>,
    pub head_oid: Option<String>,
    pub carried_uncommitted: bool,
}

/// What the create form sends; the arguments of `cmd_add_worktree`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddWorktree {
    pub target_path: String,
    pub new_branch: Option<String>,
    pub start_point: Option<String>,
    pub detach: bool,
    pub cow_caches: bool,
    pub run_hooks: bool,
    pub zero_copy_devmap: Option<bool>,
    pub seed_devmap: Option<bool>,
    pub sparse_paths: Option<Vec<String>>,
    pub fork_from: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeRemoval {
    pub cleanup_error: Option<String>,
    pub sweep_problems: Vec<String>,
    pub hook_error: Option<String>,
    pub hook_notice: Option<String>,
}

/// The repository's own hook stopped an unforced removal. The host tells it from
/// other failures by its kind, `pre_remove_hook_failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreRemoveHookFailed {
    pub message: String,
}

/// The fields of a recorded run that a worktree's row needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaneRun {
    pub id: String,
    pub task_id: String,
    pub task_title: String,
    pub state: String,
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeTeardownResult {
    pub merged: bool,
    pub merged_branch: String,
    pub target_branch: String,
    pub commits_merged: usize,
    pub before_oid: String,
    pub after_oid: Option<String>,
    pub base_oid: Option<String>,
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_error: Option<String>,
    pub hook_error: Option<String>,
    pub hook_notice: Option<String>,
    pub cleanup_error: Option<String>,
    pub sweep_problems: Vec<String>,
    pub candidate_oid: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_fallback: bool,
    pub checkout_note: Option<String>,
    pub scan_note: Option<String>,
    pub auto_resolved: Vec<AutoResolvedFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReflinkResult {
    pub source: String,
    pub destination: String,
    pub files_cloned: usize,
    pub bytes_cloned: u64,
    pub is_cow: bool,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepairPreview {
    pub gets_git_file: Vec<String>,
    pub link_gets_absolute: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MovedByHand {
    pub recorded: String,
    pub now_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MovedPlace {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotFollowed {
    pub what: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relocation {
    pub moved: Vec<MovedPlace>,
    pub not_followed: Vec<NotFollowed>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeHooksConfig {
    pub post_create: Vec<String>,
    pub pre_merge: Vec<String>,
    pub post_merge: Vec<String>,
    pub pre_remove: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeHooksPreview {
    pub file: String,
    pub content: String,
    pub config: WorktreeHooksConfig,
    pub approved: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LandQueueTrainSlot {
    pub slot_index: usize,
    pub branches: Vec<String>,
    pub state: String,
    pub base_tip: Option<String>,
    pub candidate_tip: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LandQueueStatusSnapshot {
    pub repo_path: String,
    pub repo_key: String,
    pub target_branch: String,
    pub active: bool,
    pub transition: String,
    pub effective_depth: usize,
    pub configured_depth: usize,
    pub governor_clamp_reason: Option<String>,
    pub speculative_train_hits: usize,
    pub train_invalidations: usize,
    pub bisection_steps: usize,
    pub tree_verify_cache_hits: usize,
    pub cas_attempts: usize,
    pub slots: Vec<LandQueueTrainSlot>,
    pub post_land_restack_mode: String,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeMergeBatchLane {
    pub worktree_path: Option<String>,
    pub branch: String,
    pub source_oid: Option<String>,
    pub squash: Option<bool>,
    pub commit_message: Option<String>,
    pub hot_files: Option<Vec<String>>,
    pub verify_in_scratch: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeMergeBatchOutcome {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub ok: bool,
    pub already_landed: bool,
    pub source_oid: Option<String>,
    pub landed_oid: Option<String>,
    pub before_oid: Option<String>,
    pub batch_tip: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub green_ref_note: Option<String>,
    pub would_refuse: Option<String>,
    pub scan_note: Option<String>,
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_error: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub conflict_paths: Vec<String>,
    pub held_reason: Option<HeldReason>,
    pub plan_batch_index: Option<usize>,
    pub plan_degraded_reason: Option<String>,
    pub proposal_ref: Option<String>,
    pub auto_resolved: Vec<AutoResolvedFile>,
    pub speculative_train_hits: usize,
    pub train_invalidations: usize,
    pub bisection_steps: usize,
    pub bisection_depth: usize,
    pub tree_verify_cache_hits: usize,
    pub cas_attempts: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeMergeBatchResult {
    pub target_branch: String,
    pub before_oid: Option<String>,
    pub after_oid: Option<String>,
    pub policy: PolicyVerdict,
    pub plan_applied: bool,
    pub plan_degraded_reason: Option<String>,
    pub effective_speculative_depth: usize,
    pub governor_clamp_reason: Option<String>,
    pub post_land_restack_mode: String,
    pub restack_steps: Vec<PostLandRestackStep>,
    pub restack_id: Option<String>,
    pub restack_note: Option<String>,
    pub outcomes: Vec<WorktreeMergeBatchOutcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeQueueTargetRisk {
    pub target: String,
    pub merge_base: Option<String>,
    pub risk_score: u64,
    pub risk_tier: String,
    pub blast_radius: usize,
    pub conflict_degree: usize,
    pub touched_symbols: usize,
    pub hot_file_overlap: usize,
    pub batch_index: usize,
    pub rank: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompatibleBatch {
    pub batch_index: usize,
    pub targets: Vec<String>,
    pub max_risk_score: u64,
    pub total_risk_score: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeQueuePlanReport {
    pub status: String,
    pub verified: bool,
    pub csr_graph_available: bool,
    pub csr_generation: Option<u64>,
    pub base_head_sha: Option<String>,
    pub degraded_reason: Option<String>,
    pub diagnostic_note: Option<String>,
    pub has_conflicts: Option<bool>,
    pub targets_requested: usize,
    pub targets_analyzed: usize,
    pub truncated: bool,
    pub targets: Vec<MergeQueueTargetRisk>,
    pub recommended_order: Vec<String>,
    pub compatible_batches: Vec<CompatibleBatch>,
}

/// The part of `LandQueueSettings` the panel shows and changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LandQueueSettings {
    pub speculative_train_enabled: bool,
    pub speculative_train_depth: usize,
    pub post_land_restack: super::restack::PostLandRestackMode,
    pub auto_resolve_conflicts: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolConfig {
    pub land_queue: LandQueueSettings,
}

/// The part of `ToolConfigView` the panel reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolConfigView {
    pub config: ToolConfig,
    pub path: String,
    pub auto_resolve_unavailable: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowDiskCause {
    #[default]
    BelowFloor,
    ByteCap,
    HeadroomReserved,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanDepth {
    Listing,
    Dirty,
    #[default]
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldReason {
    #[default]
    CheckoutDirty,
    CheckoutUnreadable,
    CheckoutLocked,
    CommitHooks,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DevmapOutcome {
    #[default]
    NotRequested,
    Provisioned {
        zero_copy: bool,
    },
    Skipped {
        reason: String,
    },
    Failed {
        error: String,
    },
}

/// Why a merge with teardown did not happen. Nothing was removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum MergeTeardownError {
    Conflict {
        message: String,
        paths: Vec<String>,
        total: usize,
        rolled_back: bool,
        rollback_error: Option<String>,
        #[serde(default)]
        candidate: Option<String>,
    },
    Moved {
        message: String,
        branch: String,
        expected: String,
        actual: String,
    },
    BaseMismatch {
        message: String,
        base_branch: String,
        target_branch: String,
        base_oid: String,
    },
    SquashParked {
        message: String,
    },
    Refused {
        message: String,
    },
    CandidateFailed {
        message: String,
        candidate: String,
    },
    Held {
        reason: HeldReason,
        message: String,
        path: Option<String>,
    },
    WriteTreeUnavailable {
        message: String,
    },
}

impl MergeTeardownError {
    pub fn message(&self) -> &str {
        match self {
            Self::Conflict { message, .. }
            | Self::Moved { message, .. }
            | Self::BaseMismatch { message, .. }
            | Self::SquashParked { message }
            | Self::Refused { message }
            | Self::CandidateFailed { message, .. }
            | Self::Held { message, .. }
            | Self::WriteTreeUnavailable { message } => message,
        }
    }
}
