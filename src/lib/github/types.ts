// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { AutoResolvedFile } from "../branches/types";
import type { ForgeCapabilities, ForgeKind, ForgeRepoRef } from "../forge/client";
import type { IssueInfo, ReleaseInfo } from "../ops/model";

export type { ReleaseInfo };

/**
 * Wire types for GitHub payloads returned by the Tauri commands. These are
 * the serde field names as serialized by src-tauri; do not rename fields.
 */

/**
 * What a run's `status` and `conclusion` mean, decided once in Rust
 * (`github/outcome.rs`) and carried on every run. The renderer reads this and
 * keeps no table of its own: two tables are two chances to disagree about
 * whether a run is red.
 *
 * - `needs_person` is `action_required`: a run held for an approval. Nothing
 *   broke, so it is never `failed`, but someone has to act, so the work view
 *   still marks it as needing attention.
 * - `cancelled` is not `failed`, and no red banner is raised for it; the
 *   delivery timeline still counts it as a bad end (see `runLifecycle.ts`).
 * - `unknown` is everything the rule does not name, including a payload that
 *   carried no outcome at all.
 */
export const RUN_OUTCOMES = ["in_flight", "passed", "failed", "cancelled", "needs_person", "unknown"] as const;
export type RunOutcome = (typeof RUN_OUTCOMES)[number];

/** A wire value as an outcome; anything this build does not name is `unknown`, never a verdict. */
export function asRunOutcome(value: unknown): RunOutcome {
  return RUN_OUTCOMES.find((outcome) => outcome === value) ?? "unknown";
}

export interface WorkflowRunInfo {
  /** See {@link RunOutcome}. */
  outcome: RunOutcome;
  id: number;
  name: string;
  title: string;
  status: string;
  conclusion: string;
  head_branch: string;
  url: string;
  created_at: string;
  /**
   * When the run began executing, which is not when it was created — a run can
   * sit queued for minutes. Empty while it has not started, and that emptiness
   * is what separates "queued" from "started at the epoch", so a duration must
   * never fall back to `created_at`.
   */
  started_at: string;
  /** Last change; for a completed run this is when it settled. */
  updated_at: string;
  /** Commit the run was dispatched against, empty when unreported. */
  head_sha: string;
  /** `push` | `pull_request` | `workflow_dispatch` | …, empty when unreported. */
  event: string;
}

/**
 * Wire shape of `cmd_github_runs` — the narrow listing behind the live poll.
 *
 * `checked` is load-bearing: false means the poll could not run, so `runs`
 * being empty says nothing about the repository. Rendering an unchecked report
 * as an empty list is how stale rows get replaced by a confident "no runs".
 */
export interface GitHubRunsReport {
  available: boolean;
  checked: boolean;
  cli_present: boolean;
  owner: string;
  repo: string;
  runs: WorkflowRunInfo[];
  truncated: boolean;
  error: string | null;
  /**
   * Runs that finished red (`outcome: "failed"`) since the previous look at
   * this repository, decided natively by the same observer the CI watcher
   * uses. Empty on the first look and whenever `checked` is false — which is
   * what says whether "none" means none.
   */
  went_red: WorkflowRunInfo[];
}

/** One Actions workflow from `gh workflow list`. */
export interface WorkflowInfo {
  id: number;
  /** Repository-relative workflow file path; the stable dispatch selector. */
  path: string;
  name: string;
  /** `active` | `disabled_manually` | `disabled_inactivity`. */
  state: string;
}

/** Wire shape of `cmd_github_workflows`. */
export interface WorkflowsReport {
  available: boolean;
  cli_present: boolean;
  workflows: WorkflowInfo[];
  truncated: boolean;
  error: string | null;
}

/** One executed (or skipped) step of a local CI run. */
export interface CiStepResult {
  name: string;
  command: string;
  /** `passed` | `failed` | `skipped`. */
  status: string;
  detail: string;
  duration_ms: number;
}

/** Wire shape of `cmd_ci_local`. */
export interface CiLocalReport {
  steps: CiStepResult[];
  passed: number;
  failed: number;
  skipped: number;
  total_duration_ms: number;
  /**
   * The commit this run was recorded against, empty when it was not recorded.
   *
   * A run that produced a verification note is a durable, git-native claim
   * that survives a re-clone; a run that did not is a number on a screen. A
   * sha rather than a boolean so the two are never confused.
   */
  recorded_commit: string;
  /**
   * Empty when the run was recorded; otherwise why it was not.
   *
   * Separate from `recorded_commit` so "recorded nothing because the tree was
   * dirty" never reads the same as "recorded nothing because writing the note
   * failed".
   */
  not_recorded_reason: string;
  /**
   * Empty unless this checkout is an agent attempt's worktree and telling its
   * task about the result failed; then why. Separate from `not_recorded_reason`:
   * the git note and the task's notice are two different records.
   */
  signal_error?: string;
  /**
   * How test steps were scoped. A fail-closed full suite must never read as
   * "affected tests passed".
   */
  test_scope?: CiTestScope;
}

/** How CI:local scoped its test steps for one run. */
export interface CiTestScope {
  /** `affected` when path-filtered; `full_suite` otherwise. */
  mode: string;
  reason: string;
  seeds: string[];
  test_files: string[];
  fail_closed: boolean;
}

/**
 * Fields of the `cmd_github_context` payload that more than one panel reads.
 * Panels extend this with their own sections (PRs, issues, …). The optional
 * degradation channels (`*_error`, `warnings`, `*_truncated`) must be
 * surfaced by consumers: "could not fetch" must never render as a clean,
 * complete-looking empty state.
 */
export interface GitHubContextBase {
  available: boolean;
  owner: string;
  repo: string;
  workflow_runs: WorkflowRunInfo[];
  releases: ReleaseInfo[];
  releases_truncated?: boolean;
  releases_error?: string | null;
  error?: string | null;
  /** Set when the workflow-run listing could not run or be parsed. */
  runs_error?: string | null;
  /** True when more workflow runs exist than the display cap kept. */
  runs_truncated?: boolean;
  /**
   * Section-level degradations that did not fail the whole context (e.g. a
   * PR-listing parse failure). Empty while everything fetched cleanly.
   */
  warnings?: string[];
}

/** Mirrors `PullRequestInfo` in src-tauri/src/github/mod.rs field for field. */
export interface PullRequestInfo {
  number: number;
  title: string;
  state: string;
  head_ref: string;
  base_ref: string;
  url: string;
  is_draft: boolean;
  ci_status: string;
  created_at: string;
  updated_at: string;
  review_decision: string;
  /** Empty when nobody has reviewed yet — not a zero-hour review. */
  first_review_at: string;
  /** True when the head branch lives in a fork: `head_ref` then names a
   *  branch of the contributor's repository, not of this one. */
  is_cross_repository?: boolean;
  /** Login of the head repository's owner; empty when gh did not report it. */
  head_owner?: string;
  /** Head commit OID reported by `gh pr list --json headRefOid`; empty when unavailable. */
  head_oid?: string;
  /** Login of the author; empty when gh did not report one (a deleted account). */
  author?: string;
  additions?: number;
  deletions?: number;
  changed_files?: number;
  /** Logins of the accounts it is assigned to; absent from a build older than the field. */
  assignees?: string[];
  /** Label names attached to the pull request. */
  labels?: string[];
  /** Counts of individual checks derived from `statusCheckRollup`. */
  checks_passed?: number;
  checks_failed?: number;
  checks_pending?: number;
  checks_total?: number;
  /** The head has more checks than were read: the counts are of the first ones only. */
  checks_truncated?: boolean;
}

/** Mirrors `PullRequestCheckRun` in src-tauri/src/github/mod.rs. */
export interface PullRequestCheckRun {
  name: string;
  status: string;
  conclusion: string;
  check_run_id: number | null;
  workflow_run_id?: number | null;
  is_actions_job?: boolean;
  details_url: string;
  workflow_name: string;
  bucket: string;
}

/** The file and line to show when an annotation on the overview is followed to the diff. */
export interface DiffJumpTarget {
  path: string;
  line: number;
}

/** Mirrors `CheckRunAnnotation` in src-tauri/src/github/mod.rs. */
export interface CheckRunAnnotation {
  path: string;
  start_line: number;
  end_line: number;
  annotation_level: string;
  title: string;
  message: string;
}

/** Mirrors `CheckRunAnnotationsReport` in src-tauri/src/github/mod.rs. */
export interface CheckRunAnnotationsReport {
  available: boolean;
  check_run_id: number;
  annotations: CheckRunAnnotation[];
  truncated: boolean;
  error: string | null;
}

/** Mirrors `FailedCheckStep` in src-tauri/src/github/pr_coordinator.rs. */
export interface FailedCheckStep {
  name: string;
  error_lines: string[];
}

/** Mirrors `CheckLogStep` in src-tauri/src/github/pr_coordinator.rs. */
export interface CheckLogStep {
  name: string;
  has_error: boolean;
  lines: string[];
  truncated?: boolean;
}

/** Mirrors `CheckRunLogsReport` in src-tauri/src/github/pr_coordinator.rs. */
export interface CheckRunLogsReport {
  available: boolean;
  check_run_id: number;
  head_oid: string;
  cached: boolean;
  failed_steps: FailedCheckStep[];
  steps?: CheckLogStep[];
  /** Steps left out of `steps`. */
  steps_omitted?: number;
  log_tail: string;
  truncated: boolean;
  total_bytes: number;
  error: string | null;
}

/** Mirrors `FailedRunJob` in src-tauri/src/github/actions.rs. */
export interface FailedRunJob {
  /** Also the job's check run id, which its log is read by. */
  id: number;
  name: string;
  conclusion: string;
  failed_steps: string[];
}

/** Mirrors `FailedRunJobsReport` in src-tauri/src/github/actions.rs. */
export interface FailedRunJobsReport {
  available: boolean;
  run_id: number;
  jobs: FailedRunJob[];
  /** Failed jobs in the run; `jobs` holds the first of them. */
  failed_total: number;
  error: string | null;
}

/** Mirrors `PrPreflightCiNote` in src-tauri/src/github/pr_preflight.rs. */
export interface PrPreflightCiNote {
  status: string;
  verdict: string | null;
  checked_by: string | null;
  verified_at: number | null;
  reason: string | null;
}

/** Mirrors `PrPreflightMergeability` in src-tauri/src/github/pr_preflight.rs. */
export interface PrPreflightMergeability {
  state: string;
  conflict_paths: string[];
  conflict_paths_total: number;
  reason: string | null;
}

/** Mirrors `PrPreflightCollisionRadar` in src-tauri/src/github/pr_preflight.rs. */
export interface PrPreflightCollisionRadar {
  state: string;
  odb_conflicts: number;
  claim_conflicts: number;
  semantic_conflicts: number;
  conflict_paths: string[];
  truncated: boolean;
  reason: string | null;
}

/** Mirrors `PrPreflightDevmapBlast` in src-tauri/src/github/pr_preflight.rs. */
export interface PrPreflightDevmapBlast {
  available: boolean;
  changed_files_count: number;
  total_impacted: number;
  affected_tests_count: number;
  truncated: boolean;
  reason: string | null;
}

/** Mirrors `PrBranchProtectionSummary` in src-tauri/src/github/mod.rs. */
export interface PrBranchProtectionSummary {
  available: boolean;
  required_checks: string[];
  required_approving_review_count: number | null;
  approving_review_count: number;
  requires_code_owner_reviews: boolean | null;
  code_owner_approval_satisfied: boolean | null;
  requires_conversation_resolution: boolean | null;
  unresolved_thread_count: number;
  unresolved_threads_truncated: boolean;
  fallback_notice: string | null;
}

/** Mirrors `PrPreflightReport` in src-tauri/src/github/pr_preflight.rs. */
export interface PrPreflightReport {
  verdict: string;
  number: number | null;
  head_ref: string;
  base_ref: string;
  head_oid: string;
  base_oid: string;
  working_tree_clean: boolean;
  dirty_files_count: number;
  ci_note: PrPreflightCiNote;
  mergeability: PrPreflightMergeability;
  collision_radar: PrPreflightCollisionRadar;
  devmap_blast: PrPreflightDevmapBlast;
  ci_status: string;
  failing_checks: PullRequestCheckRun[];
  pending_checks: PullRequestCheckRun[];
  merge_state?: string;
  review_decision?: string;
  branch_protection?: PrBranchProtectionSummary | null;
  /** Whether the repository's gate policy lets auto-merge be turned on from here. */
  auto_merge_allowed?: boolean;
  /** Whether the host's merge gate, under that policy, lets this report through without an override. */
  merge_gate_passes?: boolean;
  /** Whether the host's auto-merge gate, under that policy, lets this report through without an override. */
  auto_merge_gate_passes?: boolean;
  warnings: string[];
  blockers: string[];
}

/** Mirrors `PrConflictPair` in src-tauri/src/github/pr_order.rs. */
export interface PrConflictPair {
  pr_a: number;
  pr_b: number;
  state: string;
  paths: string[];
  paths_total: number;
  reason: string | null;
}

/** Mirrors `PrDependencyEdge` in src-tauri/src/github/pr_order.rs. */
export interface PrDependencyEdge {
  upstream_pr: number;
  downstream_pr: number;
  basis: string;
  evidence: string[];
}

/** Mirrors `PrOrderEntry` in src-tauri/src/github/pr_order.rs. */
export interface PrOrderEntry {
  number: number;
  title: string;
  head_ref: string;
  base_ref: string;
  head_oid: string;
  url: string;
  is_draft: boolean;
  rank: number;
  depends_on: number[];
  conflicts_with: number[];
  changed_files_count: number;
  unindexed_files_count: number;
  in_cycle: boolean;
  fetch_error: string | null;
}

/** Mirrors `PrOrderReport` in src-tauri/src/github/pr_order.rs. */
export interface PrOrderReport {
  ok: boolean;
  available: boolean;
  error: string | null;
  prs_total: number;
  prs_analyzed: number;
  pairs_total: number;
  pairs_checked: number;
  truncated: boolean;
  devmap_available: boolean;
  order: PrOrderEntry[];
  conflicts: PrConflictPair[];
  dependencies: PrDependencyEdge[];
  cycles: number[][];
  unindexed_files: string[];
  warnings: string[];
  from_cache: boolean;
}

/** Mirrors `PullRequestDetail` in src-tauri/src/github/mod.rs (`gh pr view`). */
export interface PullRequestDetail {
  number: number;
  title: string;
  state: string;
  url: string;
  is_draft: boolean;
  author: string;
  head_ref: string;
  base_ref: string;
  /** The head a merge is pinned to with `--match-head-commit`. */
  head_oid: string;
  body: string;
  body_truncated: boolean;
  additions: number;
  deletions: number;
  changed_files: number;
  mergeable: string;
  merge_state: string;
  review_decision: string;
  ci_status: string;
  /** True when the head branch lives in a fork: `head_ref` then names a
   *  branch of the contributor's repository, not of this one. */
  is_cross_repository?: boolean;
  /** Login of the head repository's owner; empty when gh did not report it. */
  head_owner?: string;
  /** Individual Check Runs and Status Contexts from `statusCheckRollup`. */
  checks?: PullRequestCheckRun[];
  /** RFC 3339; empty when gh did not report it. */
  created_at?: string;
  updated_at?: string;
  /** The repository this was read from, as `repositoryRef` names it. Actions pass it back. */
  repository: string;
  /** True when GitHub auto-merge is currently enabled on this pull request. */
  auto_merge_enabled?: boolean;
  /** Structured branch-protection and review-thread summary fetched via read-only GraphQL. */
}

/** Mirrors `PullRequestReviewComment` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewComment {
  id: string;
  author: string;
  body: string;
  body_truncated: boolean;
  path: string;
  line: number | null;
  created_at: string;
  url: string;
}

/** Mirrors `PullRequestTimelineItem` in src-tauri/src/github/mod.rs. */
export interface PullRequestTimelineItem {
  id: string;
  /** `"issue_comment"` or `"review"`. */
  kind: string;
  author: string;
  body: string;
  body_truncated: boolean;
  created_at: string;
  url: string;
  /** GitHub's OWNER / MEMBER / COLLABORATOR / CONTRIBUTOR / NONE; empty for a review. */
  author_association: string;
  /** A comment changed after it was written. */
  edited: boolean;
  /** Why GitHub hides the comment (`outdated`, `spam`), `hidden` without a reason; empty when it does not. */
  minimized_reason: string;
  /** Review verdict (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`); empty for issue comments. */
  state: string;
  review_comments: PullRequestReviewComment[];
  review_comments_truncated: boolean;
}

/** Mirrors `PullRequestTimelinePage` in src-tauri/src/github/mod.rs. */
export interface PullRequestTimelinePage {
  number: number;
  items: PullRequestTimelineItem[];
  total_count: number;
  has_next_page: boolean;
  end_cursor: string | null;
}

/** Mirrors `PullRequestReviewThread` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewThread {
  id: string;
  path: string;
  /** Line in the current diff; null when the thread is outdated or on the whole file. */
  line: number | null;
  original_line: number | null;
  start_line: number | null;
  /** `"LEFT"` (the old side) or `"RIGHT"`. */
  diff_side: string;
  is_resolved: boolean;
  is_outdated: boolean;
  /** Empty when the thread is open or GitHub does not say. */
  resolved_by: string;
  /** The end of the hunk the thread was written on. */
  diff_hunk: string;
  comments: PullRequestReviewComment[];
  comments_truncated: boolean;
}

/** Mirrors `PullRequestThreadsReport` in src-tauri/src/github/mod.rs. */
export interface PullRequestThreadsReport {
  number: number;
  threads: PullRequestReviewThread[];
  total_count: number;
  /** GitHub has threads that are not in `threads`. */
  truncated: boolean;
  /** The head the threads' lines are placed on, read with them. */
  head_oid: string;
}

/** Mirrors `PullRequestDiff` in src-tauri/src/github/mod.rs (`gh pr diff`). */
export interface PullRequestDiff {
  number: number;
  patch: string;
  truncated: boolean;
  total_bytes: number;
  /**
   * The head the patch was read at, asked for after the patch; empty when it
   * could not be read. A diff from a newer head than the detail's must not
   * carry inline comments onto the detail's commit.
   */
  head_oid?: string;
}

/** Mirrors `PullRequestFileEntry` in src-tauri/src/github/mod.rs. */
export interface PullRequestFileEntry {
  /** Git blob SHA of the file revision, used for content-hash viewed tracking and blob loading. */
  sha?: string;
  filename: string;
  previous_filename: string | null;
  status: string;
  additions: number;
  deletions: number;
  /** `null` when GitHub left it out: a binary file or a large diff. */
  patch: string | null;
}

/** Mirrors `PullRequestCommit` in src-tauri/src/github/mod.rs. */
export interface PullRequestCommit {
  sha: string;
  short_sha: string;
  message_subject: string;
  author_name: string;
  author_login: string;
  authored_at: string;
  parents: string[];
}

/** Mirrors `PullRequestCommitsReport` in src-tauri/src/github/mod.rs. */
export interface PullRequestCommitsReport {
  number: number;
  commits: PullRequestCommit[];
  truncated: boolean;
}

/** Mirrors `PullRequestCompare` in src-tauri/src/github/mod.rs. */
export interface PullRequestCompare {
  base_sha: string;
  head_sha: string;
  total_commits: number;
  ahead_by: number;
  behind_by: number;
  files: PullRequestFileEntry[];
  truncated: boolean;
}

/** Mirrors `PullRequestFileContent` in src-tauri/src/github/mod.rs. */
export interface PullRequestFileContent {
  path: string;
  ref_name: string;
  sha: string;
  content: string;
  size: number;
  truncated: boolean;
  is_binary: boolean;
}

/** Mirrors `PullRequestFilesPage` in src-tauri/src/github/mod.rs. */
export interface PullRequestFilesPage {
  number: number;
  page: number;
  has_more: boolean;
  files: PullRequestFileEntry[];
}

/** Mirrors `PullRequestFileDiff` in src-tauri/src/github/mod.rs. */
export interface PullRequestFileDiff {
  number: number;
  file_path: string;
  patch: string;
  truncated: boolean;
  total_bytes: number;
  found: boolean;
}

export type PrReviewVerdict = "approve" | "request_changes" | "comment";
export type PrMergeMethod = "merge" | "squash" | "rebase";

/** Mirrors `PrDependencyPolicy` in src-tauri/src/github/orchestrate.rs. */
export type PrDependencyPolicy = "strict" | "stacked_only";

/** Mirrors `PrPlanActionKind` in src-tauri/src/github/orchestrate.rs. */
export type PrPlanActionKind =
  | "merge"
  | "close_duplicate"
  | "skip_conflict"
  | "skip_dependency"
  | "skip_cycle"
  | "skip_empty"
  | "skip_unknown";

/** Mirrors `PrRefusalCode` in src-tauri/src/github/orchestrate.rs. */
export type PrRefusalCode =
  | "missing_approval_receipt"
  | "invalid_approval_receipt"
  | "missing_plan_hash"
  | "plan_hash_mismatch"
  | "stale_head_sha"
  | "unpinned_head_sha"
  | "dependency_order_violation"
  | "command_gate_refused"
  | "manvi_refused"
  | "preflight_gate_refused"
  | "admin_bypass_forbidden"
  | "locked_branch_deletion_forbidden"
  | "empty_plan"
  | "forge_unavailable"
  | "rate_limited"
  | "execution_failed";

/** Mirrors `PrExecutionRefusal` in src-tauri/src/github/orchestrate.rs. */
export interface PrExecutionRefusal {
  code: PrRefusalCode;
  message: string;
  pr_number?: number;
  expected_plan_hash?: string;
  actual_plan_hash?: string;
}

/** Mirrors `PrSyncResult` in src-tauri/src/github/orchestrate.rs. */
export interface PrSyncResult {
  ok: boolean;
  repo_path: string;
  remote: string;
  offline: boolean;
  forge: ForgeRepoRef | null;
  synced_prs: number[];
  total_local_refs: number;
  warnings: string[];
}

/** Mirrors `PrRefEntry` in src-tauri/src/github/orchestrate.rs. */
export interface PrRefEntry {
  number: number;
  ref_name: string;
  head_sha: string;
  base_ref: string;
  merge_base: string;
  title: string;
  author: string;
  committed_at: string;
  changed_files: number;
  stacked_on: number | null;
  is_locked_in: boolean;
}

/** Mirrors `PrListResult` in src-tauri/src/github/orchestrate.rs. */
export interface PrListResult {
  ok: boolean;
  repo_path: string;
  base_ref: string;
  total: number;
  prs: PrRefEntry[];
}

/** Mirrors `PrClusterMatchKind` in src-tauri/src/github/orchestrate.rs. */
export type PrClusterMatchKind = "patch_id" | "ast_type1_exact";

/** Mirrors `PrAdvisoryMatchKind` in src-tauri/src/github/orchestrate.rs. */
export type PrAdvisoryMatchKind = "ast_type2_structural" | "ast_type3_near_clone";

/** Mirrors `PrAdvisoryCluster` in src-tauri/src/github/orchestrate.rs. */
export interface PrAdvisoryCluster {
  match_kind: PrAdvisoryMatchKind;
  similarity: number;
  canonical_pr: number;
  related_prs: number[];
  fingerprint_hash: string;
  reason: string;
}

/** Mirrors `PrPatchCluster` in src-tauri/src/github/orchestrate.rs. */
export interface PrPatchCluster {
  patch_id: string;
  is_empty_diff: boolean;
  canonical_pr: number;
  duplicate_prs: number[];
  members: PrRefEntry[];
  match_kind: PrClusterMatchKind;
  ast_type1_hash?: string;
}

/** Mirrors `PrClusterResult` in src-tauri/src/github/orchestrate.rs. */
export interface PrClusterResult {
  ok: boolean;
  repo_path: string;
  base_ref: string;
  total_prs: number;
  unique_clusters: number;
  duplicate_count: number;
  clusters: PrPatchCluster[];
  advisory_clusters: PrAdvisoryCluster[];
}

/** Mirrors `PrPlanAction` in src-tauri/src/github/orchestrate.rs. */
export interface PrPlanAction {
  order: number;
  pr_number: number;
  action: PrPlanActionKind;
  head_sha: string;
  base_ref: string;
  merge_method: PrMergeMethod;
  stacked_on: number | null;
  duplicate_of: number | null;
  patch_id: string;
  has_conflicts: boolean;
  conflict_files: string[];
  /** The conflicted files, when rules would settle all of them; it is skipped all the same. */
  auto_resolvable?: AutoResolvedFile[];
  is_locked_in: boolean;
  delete_branch: boolean;
  reason: string;
  depends_on: number[];
  conflicts_with: number[];
  in_cycle: boolean;
  blocked_by: number[];
  ignored_dependencies: number[];
}

/** Mirrors `PrDryRunPlan` in src-tauri/src/github/orchestrate.rs. */
export interface PrDryRunPlan {
  ok: boolean;
  repo_path: string;
  base_ref: string;
  base_sha: string;
  merge_method: PrMergeMethod;
  dependency_policy: PrDependencyPolicy;
  plan_hash: string;
  total_prs: number;
  ready_to_merge: number;
  duplicate_closures: number;
  skipped: number;
  actions: PrPlanAction[];
  devmap_available: boolean;
  dependencies: PrDependencyEdge[];
  conflicts: PrConflictPair[];
  cycles: number[][];
  truncated: boolean;
  warnings: string[];
  order_from_cache: boolean;
}

/** Mirrors `PrExecutedAction` in src-tauri/src/github/orchestrate.rs. */
export interface PrExecutedAction {
  pr_number: number;
  action: PrPlanActionKind;
  head_sha: string;
  status: string;
  detail: string;
}

/** Mirrors `PrExecuteResult` in src-tauri/src/github/orchestrate.rs. */
export interface PrExecuteResult {
  ok: boolean;
  repo_path: string;
  plan_hash: string;
  approval_receipt: string;
  executed_count: number;
  skipped_count: number;
  actions: PrExecutedAction[];
  refusal?: PrExecutionRefusal;
}

/** Mirrors `PrReviewCommentSide` in src-tauri/src/github/mod.rs. */
export type PrReviewCommentSide = "left" | "right";

/** Mirrors `PrReviewComment` in src-tauri/src/github/mod.rs. */
export interface PrReviewComment {
  path: string;
  line: number;
  side: PrReviewCommentSide;
  body: string;
  start_line?: number;
  start_side?: PrReviewCommentSide;
}

/** Mirrors `PrState` in src-tauri/src/github/mod.rs. */
export type PrState = "open" | "closed" | "merged" | "all";

/** Mirrors `PrTemplateInfo` in src-tauri/src/github/mod.rs (`cmd_github_pr_templates`). */
export interface PrTemplateInfo {
  name: string;
  path: string;
  content: string;
}

/** Mirrors `PrDraftSuggestion` in src-tauri/src/github/mod.rs. */
export interface PrDraftSuggestion {
  title: string;
  body: string;
  commit_count: number;
  /** There are more commits: the text is from the newest `commit_count`. */
  truncated: boolean;
  provider: string;
  fallback: boolean;
  warnings: string[];
}

/** Mirrors `CrossRepoInboxScope` in src-tauri/src/github/mod.rs. */
export type CrossRepoInboxScope = "authored" | "review_requested" | "involves";

/** Mirrors `CrossRepoPrItem` in src-tauri/src/github/mod.rs. */
export interface CrossRepoPrItem {
  repo_slug: string;
  number: number;
  title: string;
  state: string;
  is_draft: boolean;
  author: string;
  updated_at: string;
  url: string;
}

/** Mirrors `CrossRepoPrInbox` in src-tauri/src/github/mod.rs (`cmd_github_cross_repo_inbox`). */
export interface CrossRepoPrInbox {
  scope: CrossRepoInboxScope;
  items: CrossRepoPrItem[];
  truncated: boolean;
}

/** Mirrors `IssueTextInfo` in src-tauri/src/github/mod.rs (`cmd_github_issue_texts`). */
export interface IssueTextInfo {
  number: number;
  /** Written by whoever filed the issue: untrusted text. */
  body: string;
  body_truncated: boolean;
}

/** Mirrors `PullRequestPage` in src-tauri/src/github/mod.rs (`cmd_github_pr_page`). */
export interface PullRequestPage {
  pull_requests: PullRequestInfo[];
  has_next_page: boolean;
  end_cursor?: string;
  total_count?: number;
  state: PrState;
}

/** Mirrors `PullRequestSearch` in src-tauri/src/github/mod.rs (`cmd_github_pr_search`). */
export interface PullRequestSearch {
  pull_requests: PullRequestInfo[];
  /** More matched than were read. */
  truncated: boolean;
}

/** Mirrors `ReviewRequest` in src-tauri/src/github/inbox_sync.rs. */
export interface ReviewRequest {
  /** `owner/name` of the repository it is in. */
  repo_slug: string;
  number: number;
  title: string;
  url: string;
  /** Empty when the account that opened it is gone. */
  author: string;
  is_draft: boolean;
  /** `success` | `failure` | `pending` | `unknown` | `none`. */
  ci_status: string;
  created_at: string;
  updated_at: string;
}

/** Mirrors `ReviewRequestInbox` in src-tauri/src/github/inbox_sync.rs (`cmd_github_review_requests`). */
export interface ReviewRequestInbox {
  pull_requests: ReviewRequest[];
  /** Every match on GitHub, including those past the ones listed. */
  total_count: number;
  /** Set when GitHub left something out: the list is then not the whole answer. */
  warning?: string | null;
}

/** Mirrors `GitHubWriteTarget`. */
export interface GitHubWriteTarget {
  repository: string;
  apart_from_origin: boolean;
}

/** Mirrors the `PrAction` enum `cmd_github_pr_action` takes. */
export type PrAction =
  | {
      kind: "create";
      title: string;
      body: string;
      base: string;
      draft: boolean;
      override_preflight?: boolean;
      override_reason?: string;
      head?: string;
      /** The remote `head` is pushed to just before, as the person confirmed. */
      head_remote?: string;
      reviewers?: string[];
      labels?: string[];
      assignees?: string[];
    }
  | {
      kind: "review";
      number: number;
      verdict: PrReviewVerdict;
      body: string;
      commit_id?: string;
      comments?: PrReviewComment[];
    }
  | {
      kind: "merge";
      number: number;
      method: PrMergeMethod;
      delete_branch: boolean;
      head_oid: string;
      override_preflight?: boolean;
      override_reason?: string;
    }
  | { kind: "comment"; number: number; body: string }
  | {
      kind: "toggle_checklist_item";
      number: number;
      item_index: number;
      expected_checked: boolean;
      expected_body: string;
      item_label: string;
    }
  | { kind: "reply_thread"; number: number; thread_id: string; body: string }
  | { kind: "resolve_thread"; number: number; thread_id: string; resolved: boolean }
  /** Out of draft, or back into it with `undo`. */
  | { kind: "ready"; number: number; undo?: boolean }
  /** Only the fields that are set change. `body` needs the `expected_body` it was edited from. */
  | { kind: "edit"; number: number; title?: string; body?: string; expected_body?: string; base?: string }
  | { kind: "close"; number: number }
  | { kind: "reopen"; number: number }
  | { kind: "update_branch"; number: number; rebase?: boolean }
  /** Refused until the repository's gate policy allows it, and then held to the gate of a merge. */
  | {
      kind: "enable_auto_merge";
      number: number;
      method: PrMergeMethod;
      head_oid: string;
      override_preflight?: boolean;
      override_reason?: string;
    }
  | { kind: "disable_auto_merge"; number: number }
  /** The reader's own mark, which only they see: the one action that is not confirmed. */
  | { kind: "set_file_viewed"; number: number; pull_request_id: string; path: string; viewed: boolean };

/** Mirrors `PullRequestFileViewed` in src-tauri/src/github/mod.rs. */
export interface PullRequestFileViewed {
  path: string;
  /** "VIEWED", "UNVIEWED", or "DISMISSED": viewed, and changed since. */
  state: string;
}

/** Mirrors `PullRequestViewedFiles` in src-tauri/src/github/mod.rs. */
export interface PullRequestViewedFiles {
  number: number;
  /** GraphQL node ID, which `set_file_viewed` needs. */
  pull_request_id: string;
  files: PullRequestFileViewed[];
  truncated: boolean;
}

/** Mirrors `GitHubRemoteOption` in src-tauri/src/github/remote_choice.rs. */
export interface GitHubRemoteOption {
  /** The git remote's name. */
  name: string;
  host: string;
  owner: string;
  repo: string;
  /** The remote every GitHub feature uses now. */
  selected: boolean;
}

/**
 * The full context payload. Declared inside GitHubPanel until `check:types`
 * grew `extends` resolution and could read it here, next to the base whose
 * fields it inherits.
 */
export interface GitHubContext extends GitHubContextBase {
  cli_present: boolean;
  host: string;
  html_url: string;
  /** Which forge backs this context (`git_hub`, `git_lab`, `bitbucket`). */
  forge_kind?: ForgeKind;
  /** Capability matrix declared by the active forge provider. */
  capabilities?: ForgeCapabilities;
  /** The Git remote the repository was found on (`origin`); empty when there is none. */
  remote_name?: string;
  /** Login `gh` is signed in as; null when it could not be read, which is "unknown", not "nobody". */
  viewer_login?: string | null;
  pull_requests: PullRequestInfo[];
  /** True when more open PRs exist than the first page returned. */
  prs_truncated?: boolean;
  /** Cursor for requesting the next page of open PRs via `cmd_github_pr_page`. */
  prs_end_cursor?: string;
  /** Total open PR count reported by the forge, when known. */
  prs_total_count?: number;
  /** Set when the pull-request listing could not run or be parsed. */
  prs_error?: string | null;
  issues: IssueInfo[];
  /** True when more open issues exist than the display cap kept. */
  issues_truncated: boolean;
  issues_error?: string | null;
  /** The remotes to choose from; absent unless they name two or more repositories. */
  remotes?: GitHubRemoteOption[];
}
