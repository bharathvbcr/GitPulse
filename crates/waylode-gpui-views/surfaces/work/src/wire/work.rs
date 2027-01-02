// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the dashboard reads in one call (`work_snapshot.rs`), and collisions.

use std::collections::{BTreeMap, HashMap};

use super::worktree::WorktreeInfo;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OperationsFacet {
    pub by_path: HashMap<String, Option<RepoOperation>>,
    pub failed: usize,
    pub first_error: Option<String>,
    pub total_candidates: usize,
    pub probed: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BindingsFacet {
    pub by_path: HashMap<String, String>,
    pub failed: usize,
    pub first_error: Option<String>,
    pub total_worktrees: usize,
    pub looked_up: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopesFacet {
    pub items: Vec<TaskScope>,
    pub total_task_ids: usize,
    pub requested: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkSnapshotTruncation {
    pub operations_truncated: bool,
    pub operations_probed: usize,
    pub operations_total: usize,
    pub bindings_truncated: bool,
    pub bindings_looked_up: usize,
    pub bindings_total: usize,
    pub titles_truncated: bool,
    pub titles_loaded: usize,
    pub titles_total: usize,
    pub ledger_limit: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkSnapshot {
    pub tasks: FacetResult<TaskView>,
    pub worktrees: FacetResult<Vec<WorktreeInfo>>,
    pub operations: FacetResult<OperationsFacet>,
    pub bindings: FacetResult<BindingsFacet>,
    pub scopes: FacetResult<ScopesFacet>,
    pub ledger: FacetResult<Vec<LedgerEvent>>,
    pub grants: FacetResult<GrantView>,
    pub collisions: FacetResult<CollisionRisk>,
    pub truncation: WorkSnapshotTruncation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskLease {
    pub task_id: String,
    pub owner: String,
    pub agent: Option<String>,
    pub branch: Option<String>,
    pub status: String,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub expiry_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskEvidence {
    pub id: i64,
    pub kind: String,
    pub task_id: Option<String>,
    pub requirement_id: Option<String>,
    pub acceptance_criterion_id: Option<String>,
    pub data_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskGap {
    pub id: String,
    pub severity: String,
    pub gap_type: String,
    pub requirement_id: Option<String>,
    pub task_id: Option<String>,
    pub description: String,
    pub evidence_json: String,
    pub recommended_fix: String,
    pub blocking: bool,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub suggested_command: Option<String>,
    pub acceptance_criterion_id: Option<String>,
    pub expected_verification_method: Option<String>,
    pub stdout_path: Option<String>,
    pub stderr_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevCouncilRun {
    pub id: String,
    pub task_id: String,
    pub sandbox: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub commands_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskView {
    pub available: bool,
    pub store_path: String,
    pub leases: Vec<TaskLease>,
    pub evidence: Vec<TaskEvidence>,
    pub evidence_truncated: bool,
    pub gaps: Vec<TaskGap>,
    pub gaps_truncated: bool,
    pub runs: Vec<DevCouncilRun>,
    pub runs_truncated: bool,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskScope {
    pub id: String,
    pub title: String,
    pub status: String,
    pub planned_files: Vec<String>,
    pub agent_appended_files: Vec<String>,
    pub planned_symbols: Vec<String>,
    pub agent_appended_symbols: Vec<String>,
    pub forbidden_changes: Vec<String>,
    pub allowed_commands: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grantor {
    pub authority: String,
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GrantScope {
    pub task_id: String,
    pub rules: Vec<String>,
    pub paths: Vec<String>,
    pub once: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    pub id: String,
    pub grantor: Grantor,
    pub reason: String,
    pub scope: GrantScope,
    pub issued_at: String,
    pub expires_at: String,
    pub consumed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GrantView {
    pub available: bool,
    pub path: String,
    pub grants: Vec<Grant>,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollisionParty {
    pub path: String,
    pub branch: Option<String>,
    pub agent_kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntityCollisionVerdict {
    pub path: String,
    pub kind: EntityCollisionKind,
    pub reason: String,
    pub shared_symbols: Vec<String>,
    pub contended_lines: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollisionItem {
    pub path: String,
    pub worktrees: Vec<CollisionParty>,
    pub entity: Option<EntityCollisionVerdict>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveSession {
    pub kind: String,
    pub pid: u32,
    pub entrypoint: String,
    pub status: String,
    pub cwd: String,
    pub tree: Option<String>,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
    pub is_caller: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharedWorktree {
    pub path: String,
    pub branch: Option<String>,
    pub sessions: Vec<LiveSession>,
    pub files: Vec<String>,
    pub scanned: bool,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileClaim {
    pub source: ClaimSource,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub path: String,
    pub worktree: String,
    pub ts_ms: u64,
    pub cwd: Option<String>,
    pub claimed_symbols: Vec<String>,
    pub file_symbols: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollisionRisk {
    pub ok: bool,
    pub error: String,
    pub overlapping_files: u32,
    pub worktrees_involved: u32,
    pub scanned_worktrees: u32,
    pub unscanned_worktrees: u32,
    pub failed_worktrees: u32,
    pub missing_worktrees: Vec<String>,
    pub truncated: bool,
    pub items: Vec<CollisionItem>,
    pub shared_worktree_files: u32,
    pub shared_worktrees: Vec<SharedWorktree>,
    pub sessions_ok: bool,
    pub sessions_error: String,
    pub file_claims: Vec<FileClaim>,
    pub claims_error: String,
    pub claims_total: u32,
    pub claims_truncated: bool,
    pub truncated_worktrees: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LedgerEvent {
    pub id: i64,
    pub ulid: String,
    pub ts_utc: String,
    pub schema_version: i64,
    pub repo_path: String,
    pub worktree_path: Option<String>,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub action: String,
    pub object: Option<String>,
    pub argv_json: Option<String>,
    pub outcome: String,
    pub verdict_json: Option<String>,
    pub before_ref: Option<String>,
    pub after_ref: Option<String>,
    pub duration_ms: Option<i64>,
    pub detail_json: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileStatus {
    pub path: String,
    pub old_path: Option<String>,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    pub additions: usize,
    pub deletions: usize,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubmoduleInfo {
    pub name: String,
    pub path: String,
    pub url: Option<String>,
    pub oid: Option<String>,
    pub described: Option<String>,
    pub state: SubmoduleState,
    pub orphaned: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubmoduleList {
    pub submodules: Vec<SubmoduleInfo>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalRunResult {
    pub command: String,
    pub gated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub exit_code: Option<i32>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchCleanupCandidate {
    pub name: String,
    pub tip_commit_id: String,
    pub last_summary: String,
    pub last_author: String,
    pub last_commit_timestamp: i64,
    pub upstream_gone: bool,
    pub merged_by_tree: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchCleanupPlan {
    pub default_branch: String,
    pub current_branch: String,
    pub total_local_branches: usize,
    pub protected_branches: usize,
    pub unmerged_branches: usize,
    pub unchecked_branches: usize,
    pub unchecked_reason: Option<String>,
    pub candidates: Vec<BranchCleanupCandidate>,
}

/// What `cmd_deadbranch_clean` did, by branch name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeadbranchCleanResult {
    pub deleted: Vec<String>,
    pub failed: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagCleanupEntry {
    pub name: String,
    pub commit_id: String,
    pub summary: String,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagCleanupPlan {
    pub compared_to: Option<String>,
    pub total_tags: usize,
    pub uncompared_tags: usize,
    pub retained_count: usize,
    pub deletable_count: usize,
    pub retained: Vec<TagCleanupEntry>,
    pub candidates: Vec<TagCleanupEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoOperation {
    pub kind: OperationKind,
    pub current_step: Option<usize>,
    pub total_steps: Option<usize>,
    pub head_ref: Option<String>,
    pub incoming_ref: Option<String>,
    pub conflicted_paths: Vec<String>,
    pub conflicted_total: usize,
    pub available: Vec<OperationAction>,
    pub pause_reason: Option<PauseReason>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FacetResult<T> {
    pub ok: bool,
    pub value: Option<T>,
    #[serde(default)]
    pub error: Option<String>,
}

impl<T> Default for FacetResult<T> {
    fn default() -> Self {
        Self {
            ok: false,
            value: None,
            error: None,
        }
    }
}

impl<T> FacetResult<T> {
    pub fn ok(value: T) -> Self {
        Self {
            ok: true,
            value: Some(value),
            error: None,
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            value: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationAction {
    #[default]
    Abort,
    Continue,
    Skip,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationKind {
    #[default]
    Merge,
    SquashMerge,
    Rebase,
    RebaseApply,
    ApplyMailbox,
    CherryPick,
    Revert,
    Bisect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PauseReason {
    #[default]
    Conflict,
    Edit,
    ExecFailed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityCollisionKind {
    SharedSymbol,
    ContendedLine,
    DisjointSymbols,
    /// The default claims nothing about which symbols are involved.
    #[default]
    FileLevel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSource {
    Declared,
    #[default]
    Observed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubmoduleState {
    #[default]
    Uninitialized,
    UpToDate,
    CommitDiffers,
    Conflicted,
}

/// The model the person chose for the small AI features.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiModel {
    /// Neither is set when the configured one is used.
    pub base_url: Option<String>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiGeneration {
    pub text: String,
    pub reasoning: String,
    pub model: String,
    pub base_url: String,
    pub context_window: i64,
    pub context_source: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub truncated: bool,
    pub diff_truncated: bool,
    pub diff_used_bytes: i64,
    pub diff_total_bytes: i64,
    /// `BudgetReport`; nothing here reads it.
    pub budget: serde_json::Value,
    pub warnings: Vec<String>,
    pub elapsed_ms: u64,
}
