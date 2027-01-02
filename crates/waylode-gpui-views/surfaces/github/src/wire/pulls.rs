// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pull requests, runs, checks and the repository context, as `src-tauri/src/github` sends them.

use super::{AutoResolvedFile, ForgeRepoRef, IssueInfo, ReleaseInfo, RunOutcome};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrReviewVerdict {
    #[default]
    Approve,
    RequestChanges,
    Comment,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrMergeMethod {
    #[default]
    Merge,
    Squash,
    Rebase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrDependencyPolicy {
    #[default]
    Strict,
    StackedOnly,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrPlanActionKind {
    #[default]
    Merge,
    CloseDuplicate,
    SkipConflict,
    SkipDependency,
    SkipCycle,
    SkipEmpty,
    SkipUnknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrRefusalCode {
    #[default]
    MissingApprovalReceipt,
    InvalidApprovalReceipt,
    MissingPlanHash,
    PlanHashMismatch,
    StaleHeadSha,
    UnpinnedHeadSha,
    DependencyOrderViolation,
    CommandGateRefused,
    ManviRefused,
    PreflightGateRefused,
    AdminBypassForbidden,
    LockedBranchDeletionForbidden,
    EmptyPlan,
    ForgeUnavailable,
    RateLimited,
    ExecutionFailed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrClusterMatchKind {
    #[default]
    PatchId,
    #[serde(rename = "ast_type1_exact")]
    AstType1Exact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrAdvisoryMatchKind {
    #[default]
    #[serde(rename = "ast_type2_structural")]
    AstType2Structural,
    #[serde(rename = "ast_type3_near_clone")]
    AstType3NearClone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrReviewCommentSide {
    #[default]
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossRepoInboxScope {
    #[default]
    Authored,
    ReviewRequested,
    Involves,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunInfo {
    pub outcome: RunOutcome,
    pub id: u64,
    pub name: String,
    pub title: String,
    pub status: String,
    pub conclusion: String,
    pub head_branch: String,
    pub url: String,
    pub created_at: String,
    pub started_at: String,
    pub updated_at: String,
    pub head_sha: String,
    pub event: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRunsReport {
    pub available: bool,
    pub checked: bool,
    pub cli_present: bool,
    pub owner: String,
    pub repo: String,
    pub runs: Vec<WorkflowRunInfo>,
    pub truncated: bool,
    pub error: Option<String>,
    pub went_red: Vec<WorkflowRunInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowInfo {
    pub id: u64,
    pub path: String,
    pub name: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowsReport {
    pub available: bool,
    pub cli_present: bool,
    pub workflows: Vec<WorkflowInfo>,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CiStepResult {
    pub name: String,
    pub command: String,
    pub status: String,
    pub detail: String,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CiLocalReport {
    pub steps: Vec<CiStepResult>,
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub total_duration_ms: u64,
    pub recorded_commit: String,
    pub not_recorded_reason: String,
    #[serde(default)]
    pub signal_error: String,
    #[serde(default)]
    pub test_scope: CiTestScope,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CiTestScope {
    pub mode: String,
    pub reason: String,
    pub seeds: Vec<String>,
    pub test_files: Vec<String>,
    pub fail_closed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub is_draft: bool,
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
    pub review_decision: String,
    pub first_review_at: String,
    #[serde(default)]
    pub is_cross_repository: bool,
    #[serde(default)]
    pub head_owner: String,
    #[serde(default)]
    pub head_oid: String,
    #[serde(default)]
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<u64>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_passed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_failed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_pending: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_total: Option<u64>,
    #[serde(default)]
    pub checks_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestCheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub check_run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<u64>,
    #[serde(default)]
    pub is_actions_job: bool,
    pub details_url: String,
    pub workflow_name: String,
    pub bucket: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiffJumpTarget {
    pub path: String,
    pub line: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckRunAnnotation {
    pub path: String,
    pub start_line: u64,
    pub end_line: u64,
    pub annotation_level: String,
    pub title: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckRunAnnotationsReport {
    pub available: bool,
    pub check_run_id: u64,
    pub annotations: Vec<CheckRunAnnotation>,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FailedCheckStep {
    pub name: String,
    pub error_lines: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckLogStep {
    pub name: String,
    pub has_error: bool,
    pub lines: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckRunLogsReport {
    pub available: bool,
    pub check_run_id: u64,
    pub head_oid: String,
    pub cached: bool,
    pub failed_steps: Vec<FailedCheckStep>,
    #[serde(default)]
    pub steps: Vec<CheckLogStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps_omitted: Option<u64>,
    pub log_tail: String,
    pub truncated: bool,
    pub total_bytes: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FailedRunJob {
    pub id: u64,
    pub name: String,
    pub conclusion: String,
    pub failed_steps: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FailedRunJobsReport {
    pub available: bool,
    pub run_id: u64,
    pub jobs: Vec<FailedRunJob>,
    pub failed_total: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPreflightCiNote {
    pub status: String,
    pub verdict: Option<String>,
    pub checked_by: Option<String>,
    pub verified_at: Option<i64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPreflightMergeability {
    pub state: String,
    pub conflict_paths: Vec<String>,
    pub conflict_paths_total: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPreflightCollisionRadar {
    pub state: String,
    pub odb_conflicts: u64,
    pub claim_conflicts: u64,
    pub semantic_conflicts: u64,
    pub conflict_paths: Vec<String>,
    pub truncated: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPreflightDevmapBlast {
    pub available: bool,
    pub changed_files_count: u64,
    pub total_impacted: u64,
    pub affected_tests_count: u64,
    pub truncated: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrBranchProtectionSummary {
    pub available: bool,
    pub required_checks: Vec<String>,
    pub required_approving_review_count: Option<u64>,
    pub approving_review_count: u64,
    pub requires_code_owner_reviews: Option<bool>,
    pub code_owner_approval_satisfied: Option<bool>,
    pub requires_conversation_resolution: Option<bool>,
    pub unresolved_thread_count: u64,
    pub unresolved_threads_truncated: bool,
    pub fallback_notice: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPreflightReport {
    pub verdict: String,
    pub number: Option<u64>,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub base_oid: String,
    pub working_tree_clean: bool,
    pub dirty_files_count: u64,
    pub ci_note: PrPreflightCiNote,
    pub mergeability: PrPreflightMergeability,
    pub collision_radar: PrPreflightCollisionRadar,
    pub devmap_blast: PrPreflightDevmapBlast,
    pub ci_status: String,
    pub failing_checks: Vec<PullRequestCheckRun>,
    pub pending_checks: Vec<PullRequestCheckRun>,
    #[serde(default)]
    pub merge_state: String,
    #[serde(default)]
    pub review_decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_protection: Option<PrBranchProtectionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge_allowed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_gate_passes: Option<bool>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrConflictPair {
    pub pr_a: u64,
    pub pr_b: u64,
    pub state: String,
    pub paths: Vec<String>,
    pub paths_total: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrDependencyEdge {
    pub upstream_pr: u64,
    pub downstream_pr: u64,
    pub basis: String,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrOrderEntry {
    pub number: u64,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub url: String,
    pub is_draft: bool,
    pub rank: u64,
    pub depends_on: Vec<u64>,
    pub conflicts_with: Vec<u64>,
    pub changed_files_count: u64,
    pub unindexed_files_count: u64,
    pub in_cycle: bool,
    pub fetch_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrOrderReport {
    pub ok: bool,
    pub available: bool,
    pub error: Option<String>,
    pub prs_total: u64,
    pub prs_analyzed: u64,
    pub pairs_total: u64,
    pub pairs_checked: u64,
    pub truncated: bool,
    pub devmap_available: bool,
    pub order: Vec<PrOrderEntry>,
    pub conflicts: Vec<PrConflictPair>,
    pub dependencies: Vec<PrDependencyEdge>,
    pub cycles: Vec<Vec<u64>>,
    pub unindexed_files: Vec<String>,
    pub warnings: Vec<String>,
    pub from_cache: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestDetail {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub body: String,
    pub body_truncated: bool,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub mergeable: String,
    pub merge_state: String,
    pub review_decision: String,
    pub ci_status: String,
    #[serde(default)]
    pub is_cross_repository: bool,
    #[serde(default)]
    pub head_owner: String,
    #[serde(default)]
    pub checks: Vec<PullRequestCheckRun>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    pub repository: String,
    #[serde(default)]
    pub auto_merge_enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestReviewComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub body_truncated: bool,
    pub path: String,
    pub line: Option<u64>,
    pub created_at: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestTimelineItem {
    pub id: String,
    pub kind: String,
    pub author: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub url: String,
    pub author_association: String,
    pub edited: bool,
    pub minimized_reason: String,
    pub state: String,
    pub review_comments: Vec<PullRequestReviewComment>,
    pub review_comments_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestTimelinePage {
    pub number: u64,
    pub items: Vec<PullRequestTimelineItem>,
    pub total_count: u64,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub start_line: Option<u64>,
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub resolved_by: String,
    pub diff_hunk: String,
    pub comments: Vec<PullRequestReviewComment>,
    pub comments_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestThreadsReport {
    pub number: u64,
    pub threads: Vec<PullRequestReviewThread>,
    pub total_count: u64,
    pub truncated: bool,
    pub head_oid: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestDiff {
    pub number: u64,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: u64,
    #[serde(default)]
    pub head_oid: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFileEntry {
    #[serde(default)]
    pub sha: String,
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub patch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestCommit {
    pub sha: String,
    pub short_sha: String,
    pub message_subject: String,
    pub author_name: String,
    pub author_login: String,
    pub authored_at: String,
    pub parents: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestCommitsReport {
    pub number: u64,
    pub commits: Vec<PullRequestCommit>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestCompare {
    pub base_sha: String,
    pub head_sha: String,
    pub total_commits: u64,
    pub ahead_by: u64,
    pub behind_by: u64,
    pub files: Vec<PullRequestFileEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFileContent {
    pub path: String,
    pub ref_name: String,
    pub sha: String,
    pub content: String,
    pub size: u64,
    pub truncated: bool,
    pub is_binary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFilesPage {
    pub number: u64,
    pub page: u64,
    pub has_more: bool,
    pub files: Vec<PullRequestFileEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFileDiff {
    pub number: u64,
    pub file_path: String,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: u64,
    pub found: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrExecutionRefusal {
    pub code: PrRefusalCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub expected_plan_hash: Option<String>,
    #[serde(default)]
    pub actual_plan_hash: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrSyncResult {
    pub ok: bool,
    pub repo_path: String,
    pub remote: String,
    pub offline: bool,
    pub forge: Option<ForgeRepoRef>,
    pub synced_prs: Vec<u64>,
    pub total_local_refs: u64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrRefEntry {
    pub number: u64,
    pub ref_name: String,
    pub head_sha: String,
    pub base_ref: String,
    pub merge_base: String,
    pub title: String,
    pub author: String,
    pub committed_at: String,
    pub changed_files: u64,
    pub stacked_on: Option<u64>,
    pub is_locked_in: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrListResult {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub total: u64,
    pub prs: Vec<PrRefEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrAdvisoryCluster {
    pub match_kind: PrAdvisoryMatchKind,
    pub similarity: f64,
    pub canonical_pr: u64,
    pub related_prs: Vec<u64>,
    pub fingerprint_hash: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPatchCluster {
    pub patch_id: String,
    pub is_empty_diff: bool,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub members: Vec<PrRefEntry>,
    pub match_kind: PrClusterMatchKind,
    #[serde(default)]
    pub ast_type1_hash: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrClusterResult {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub total_prs: u64,
    pub unique_clusters: u64,
    pub duplicate_count: u64,
    pub clusters: Vec<PrPatchCluster>,
    pub advisory_clusters: Vec<PrAdvisoryCluster>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrPlanAction {
    pub order: u64,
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
    #[serde(default)]
    pub auto_resolvable: Vec<AutoResolvedFile>,
    pub is_locked_in: bool,
    pub delete_branch: bool,
    pub reason: String,
    pub depends_on: Vec<u64>,
    pub conflicts_with: Vec<u64>,
    pub in_cycle: bool,
    pub blocked_by: Vec<u64>,
    pub ignored_dependencies: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrDryRunPlan {
    pub ok: bool,
    pub repo_path: String,
    pub base_ref: String,
    pub base_sha: String,
    pub merge_method: PrMergeMethod,
    pub dependency_policy: PrDependencyPolicy,
    pub plan_hash: String,
    pub total_prs: u64,
    pub ready_to_merge: u64,
    pub duplicate_closures: u64,
    pub skipped: u64,
    pub actions: Vec<PrPlanAction>,
    pub devmap_available: bool,
    pub dependencies: Vec<PrDependencyEdge>,
    pub conflicts: Vec<PrConflictPair>,
    pub cycles: Vec<Vec<u64>>,
    pub truncated: bool,
    pub warnings: Vec<String>,
    pub order_from_cache: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrExecutedAction {
    pub pr_number: u64,
    pub action: PrPlanActionKind,
    pub head_sha: String,
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrExecuteResult {
    pub ok: bool,
    pub repo_path: String,
    pub plan_hash: String,
    pub approval_receipt: String,
    pub executed_count: u64,
    pub skipped_count: u64,
    pub actions: Vec<PrExecutedAction>,
    #[serde(default)]
    pub refusal: Option<PrExecutionRefusal>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrReviewComment {
    pub path: String,
    pub line: u64,
    pub side: PrReviewCommentSide,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(default)]
    pub start_side: Option<PrReviewCommentSide>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrTemplateInfo {
    pub name: String,
    pub path: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrDraftSuggestion {
    pub title: String,
    pub body: String,
    pub commit_count: u64,
    pub truncated: bool,
    pub provider: String,
    pub fallback: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CrossRepoPrItem {
    pub repo_slug: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub is_draft: bool,
    pub author: String,
    pub updated_at: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CrossRepoPrInbox {
    pub scope: CrossRepoInboxScope,
    pub items: Vec<CrossRepoPrItem>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IssueTextInfo {
    pub number: u64,
    pub body: String,
    pub body_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestPage {
    pub pull_requests: Vec<PullRequestInfo>,
    pub has_next_page: bool,
    #[serde(default)]
    pub end_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<u64>,
    pub state: PrState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestSearch {
    pub pull_requests: Vec<PullRequestInfo>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewRequest {
    pub repo_slug: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub is_draft: bool,
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewRequestInbox {
    pub pull_requests: Vec<ReviewRequest>,
    pub total_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubWriteTarget {
    pub repository: String,
    pub apart_from_origin: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFileViewed {
    pub path: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullRequestViewedFiles {
    pub number: u64,
    pub pull_request_id: String,
    pub files: Vec<PullRequestFileViewed>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRemoteOption {
    pub name: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubContext {
    pub available: bool,
    pub owner: String,
    pub repo: String,
    pub workflow_runs: Vec<WorkflowRunInfo>,
    pub releases: Vec<ReleaseInfo>,
    #[serde(default)]
    pub releases_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub releases_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_error: Option<String>,
    #[serde(default)]
    pub runs_truncated: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub cli_present: bool,
    pub host: String,
    pub html_url: String,
    #[serde(default)]
    pub remote_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_login: Option<String>,
    pub pull_requests: Vec<PullRequestInfo>,
    #[serde(default)]
    pub prs_truncated: bool,
    #[serde(default)]
    pub prs_end_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prs_total_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prs_error: Option<String>,
    pub issues: Vec<IssueInfo>,
    pub issues_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_error: Option<String>,
    #[serde(default)]
    pub remotes: Vec<GitHubRemoteOption>,
}
