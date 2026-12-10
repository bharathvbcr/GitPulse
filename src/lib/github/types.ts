import type { IssueInfo, ReleaseInfo } from "../ops/model";
import type {
  ForgeCapabilities,
  ForgePipelineRun,
  ForgeRepoRef,
  NamedForgeRemote,
} from "../forge/client";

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
  host?: string;
  owner: string;
  repo: string;
  runs: WorkflowRunInfo[];
  truncated: boolean;
  total_count?: number | null;
  has_more?: boolean;
  next_cursor?: string | null;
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
  total_count?: number | null;
  has_more?: boolean;
  next_cursor?: string | null;
  error: string | null;
}

/** One cursor-paginated page of open pull requests (`cmd_github_prs_page`). */
export interface PullRequestsPage {
  items: PullRequestInfo[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
  warning?: string | null;
}

/** One cursor-paginated page of open issues (`cmd_github_issues_page`). */
export interface IssuesPage {
  items: IssueInfo[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
  warning?: string | null;
}

/** One cursor-paginated page of releases (`cmd_github_releases_page`). */
export interface ReleasesPage {
  items: ReleaseInfo[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
  warning?: string | null;
}

/** One cursor-paginated page of GitHub Actions workflows (`cmd_github_workflows_page`). */
export interface WorkflowsPage {
  items: WorkflowInfo[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
  warning?: string | null;
}

/** One cursor-paginated page of workflow runs (`cmd_github_runs_page`). */
export interface WorkflowRunsPage {
  items: WorkflowRunInfo[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
  warning?: string | null;
}

/** One repository returned by `gh repo list` for the clone picker. */
export interface GitHubRepoItem {
  name_with_owner: string;
  description: string;
  url: string;
  ssh_url: string;
  is_private: boolean;
  updated_at: string;
}

/** Wire shape of `cmd_github_list_repos`. */
export interface GitHubRepoListReport {
  cli_present: boolean;
  repos: GitHubRepoItem[];
  error: string | null;
}

/** Bounded, sanitized failure log payload from `gh run view <id> --log-failed`. */
export interface WorkflowRunLog {
  run_id: number;
  log: string;
  truncated: boolean;
  total_bytes: number;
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
  releases_total_count?: number | null;
  releases_has_more?: boolean;
  releases_next_cursor?: string | null;
  releases_error?: string | null;
  error?: string | null;
  /** Set when the workflow-run listing could not run or be parsed. */
  runs_error?: string | null;
  /** True when more workflow runs exist than the display cap kept. */
  runs_truncated?: boolean;
  runs_total_count?: number | null;
  runs_has_more?: boolean;
  runs_next_cursor?: string | null;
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
}

/** Mirrors `PullRequestCommit` in src-tauri/src/github/mod.rs (`gh pr view --json commits`). */
export interface PullRequestCommit {
  oid: string;
  message_headline: string;
  author: string;
  committed_at: string;
}

/** One CI check row from `statusCheckRollup` (`CheckRun` or `StatusContext`). */
export interface PullRequestCheck {
  name: string;
  workflow_name: string;
  /** Normalized status: `failure` | `pending` | `success` | `neutral` | `unknown`. */
  status: string;
  /** Raw uppercase conclusion/state from GitHub. */
  conclusion: string;
  url: string;
  /** Parsed GitHub Actions run ID when `url` points to an Actions run; `null` for external checks. */
  run_id: number | null;
  /** Parsed GitHub Actions job ID when `url` points to `.../job/<id>`; opens the job step inspector. */
  job_id: number | null;
}

/** One top-level pull request conversation comment. */
export interface PullRequestComment {
  author: string;
  body: string;
  created_at: string;
  url: string;
}

/** One submitted pull request review summary. */
export interface PullRequestReview {
  author: string;
  state: string;
  body: string;
  submitted_at: string;
  url: string;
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
  commits: PullRequestCommit[];
  checks: PullRequestCheck[];
  checks_truncated: boolean;
  comments: PullRequestComment[];
  comments_truncated: boolean;
  reviews: PullRequestReview[];
  reviews_truncated: boolean;
}

/** Mirrors `PullRequestDiff` in src-tauri/src/github/mod.rs (`gh pr diff`). */
export interface PullRequestDiff {
  number: number;
  patch: string;
  truncated: boolean;
  total_bytes: number;
}

/** Diff side for an inline GitHub pull request review comment or thread. */
export type PrReviewCommentSide = "LEFT" | "RIGHT";

/** Mirrors `PullRequestReviewComment` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewComment {
  id: string;
  database_id: number | null;
  author: string;
  avatar_url: string;
  body: string;
  created_at: string;
  url: string;
}

/** Mirrors `PullRequestReviewThread` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewThread {
  id: string;
  path: string;
  line: number | null;
  original_line: number | null;
  side: PrReviewCommentSide;
  is_resolved: boolean;
  is_outdated: boolean;
  comments: PullRequestReviewComment[];
}

/** Mirrors `PullRequestReviewThreads` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewThreads {
  number: number;
  threads: PullRequestReviewThread[];
}

/** Mirrors `PrThreadAction` in src-tauri/src/github/mod.rs. */
export type PrThreadAction =
  | { kind: "reply"; thread_id: string; body: string }
  | { kind: "resolve"; thread_id: string }
  | { kind: "unresolve"; thread_id: string };

/** Mirrors `PrReviewInlineComment` in src-tauri/src/github/mod.rs. */
export interface PrReviewInlineComment {
  path: string;
  line: number;
  side: PrReviewCommentSide;
  start_line?: number;
  start_side?: PrReviewCommentSide;
  body: string;
}

/** Mirrors `PullRequestFileEntry` in src-tauri/src/github/mod.rs. */
export interface PullRequestFileEntry {
  filename: string;
  previous_filename: string | null;
  status: string;
  additions: number;
  deletions: number;
  changes: number;
  patch: string | null;
}

/** Mirrors `PullRequestFilesPage` in src-tauri/src/github/mod.rs. */
export interface PullRequestFilesPage {
  number: number;
  page: number;
  per_page: number;
  files: PullRequestFileEntry[];
  has_next_page: boolean;
}

/** Mirrors `PullRequestFilePatch` in src-tauri/src/github/mod.rs. */
export interface PullRequestFilePatch {
  number: number;
  filename: string;
  patch: string;
  truncated: boolean;
  total_bytes: number;
}

/** Mirrors `PendingReviewComment` in src-tauri/src/github/pr_review.rs. */
export interface PendingReviewComment {
  id: string;
  body: string;
  author: string;
  created_at: string;
  updated_at: string;
  url: string;
  state: string;
  path: string;
  line: number | null;
  original_line: number | null;
  start_line: number | null;
  /** Diff side normalized to `old` (LEFT) or `new` (RIGHT). */
  side: string;
  outdated: boolean;
  viewer_did_author: boolean;
  review_id: string | null;
  reply_to_id: string | null;
}

/** Mirrors `PendingPullRequestReview` in src-tauri/src/github/pr_review.rs. */
export interface PendingPullRequestReview {
  id: string;
  body: string;
  commit_oid: string;
  author: string;
  comments: PendingReviewComment[];
}

/** Mirrors `PullRequestReviewState` in src-tauri/src/github/pr_review.rs. */
export interface PullRequestReviewState {
  pull_request_id: string;
  head_oid: string;
  viewer_login: string;
  pending_review: PendingPullRequestReview | null;
}

/** Mirrors `PrReviewMutation` in src-tauri/src/github/pr_review.rs. */
export type PrReviewMutation =
  | { kind: "start_pending_review"; pull_request_id: string; commit_oid: string | null; body: string }
  | {
      kind: "add_pending_thread";
      pull_request_id: string;
      review_id: string;
      path: string;
      line: number;
      side: string;
      body: string;
    }
  | { kind: "update_pending_comment"; comment_id: string; body: string }
  | { kind: "delete_pending_comment"; comment_id: string }
  | { kind: "submit_pending_review"; review_id: string; verdict: PrReviewVerdict; body: string }
  | { kind: "discard_pending_review"; review_id: string };

/** Mirrors `PrReviewMutationResult` in src-tauri/src/github/pr_review.rs. */
export interface PrReviewMutationResult {
  review_id: string | null;
  thread_id: string | null;
  comment_id: string | null;
  is_resolved: boolean | null;
  body: string | null;
  state: string | null;
  message: string;
}

/** Mirrors `PullRequestTimelineItem` in src-tauri/src/github/mod.rs. */
export interface PullRequestTimelineItem {
  id: string;
  /** `"comment"` or `"review"`. */
  kind: string;
  author: string;
  state: string;
  body: string;
  body_truncated: boolean;
  created_at: string;
  url: string;
  commit_oid: string;
  is_minimized: boolean;
}

/** Mirrors `PullRequestReviewer` in src-tauri/src/github/mod.rs. */
export interface PullRequestReviewer {
  name: string;
  /** `"user"` | `"team"` | `"bot"`. */
  kind: string;
}

/** Mirrors `PullRequestTimelinePage` in src-tauri/src/github/mod.rs (`cmd_github_pr_timeline`). */
export interface PullRequestTimelinePage {
  number: number;
  items: PullRequestTimelineItem[];
  requested_reviewers: PullRequestReviewer[];
  total_count: number;
  has_next_page: boolean;
  end_cursor: string | null;
}

/** Mirrors `WorkflowJobStep` in src-tauri/src/github/actions.rs. */
export interface WorkflowJobStep {
  number: number;
  name: string;
  status: string;
  conclusion: string;
  outcome: RunOutcome;
  started_at: string;
  completed_at: string;
}

/** Mirrors `WorkflowJobInfo` in src-tauri/src/github/actions.rs. */
export interface WorkflowJobInfo {
  id: number;
  name: string;
  status: string;
  conclusion: string;
  outcome: RunOutcome;
  url: string;
  started_at: string;
  completed_at: string;
  steps: WorkflowJobStep[];
}

/** Mirrors `WorkflowRunJobs` in src-tauri/src/github/actions.rs (`cmd_github_run_jobs`). */
export interface WorkflowRunJobs {
  run_id: number;
  jobs: WorkflowJobInfo[];
}

/** Mirrors `WorkflowJobLog` in src-tauri/src/github/actions.rs (`cmd_github_job_log`). */
export interface WorkflowJobLog {
  job_id: number;
  content: string;
  truncated: boolean;
  total_bytes: number;
  notice: string;
}

export type PrReviewVerdict = "approve" | "request_changes" | "comment";
export type PrMergeMethod = "merge" | "squash" | "rebase";

/** Mirrors the `PrAction` enum `cmd_github_pr_action` and `cmd_forge_pr_action` take. */
export type PrAction =
  | { kind: "create"; title: string; body: string; base: string; draft: boolean }
  | { kind: "edit"; number: number; base?: string | null; body?: string | null }
  | {
      kind: "review";
      number: number;
      verdict: PrReviewVerdict;
      body: string;
      head_oid?: string;
      comments?: PrReviewInlineComment[];
    }
  | { kind: "merge"; number: number; method: PrMergeMethod; delete_branch: boolean; head_oid: string };

/** Pending-review lifecycle actions routed through `confirmAndRunPrAction`. */
export type PrPendingReviewAction =
  | {
      kind: "submit_pending_review";
      number: number;
      review_id: string;
      verdict: PrReviewVerdict;
      body: string;
      pending_count: number;
    }
  | {
      kind: "discard_pending_review";
      number: number;
      review_id: string;
      pending_count: number;
    };
/** One discovered trusted GitHub fetch remote. Mirrors `GitHubRemoteOption` in src-tauri/src/github/mod.rs. */
export interface GitHubRemoteOption {
  name: string;
  host: string;
  owner: string;
  repo: string;
  html_url: string;
  is_default: boolean;
}

/**
 * The full GitHub context payload. Kept for backward compatibility and
 * Rust `GitHubContext` wire parity.
 */
export interface GitHubContext extends GitHubContextBase {
  cli_present: boolean;
  host: string;
  html_url: string;
  /** Git remote name that produced this context (e.g. `upstream`, `origin`). */
  remote_name?: string;
  /** All trusted GitHub fetch remotes discovered for this repository. */
  remotes?: GitHubRemoteOption[];
  pull_requests: PullRequestInfo[];
  /** True when more open PRs exist than the display cap kept. */
  prs_truncated?: boolean;
  prs_total_count?: number | null;
  prs_has_more?: boolean;
  prs_next_cursor?: string | null;
  /** Set when the pull-request listing could not run or be parsed. */
  prs_error?: string | null;
  issues: IssueInfo[];
  /** True when more open issues exist than the display cap kept. */
  issues_truncated: boolean;
  issues_total_count?: number | null;
  issues_has_more?: boolean;
  issues_next_cursor?: string | null;
  issues_error?: string | null;
}

/**
 * Forge-agnostic Remote payload returned by `cmd_remote_context`.
 * Mirrors `RemoteContext` in `src-tauri/src/github/forge/mod.rs`.
 */
export interface RemoteContext extends GitHubContextBase {
  cli_present: boolean;
  forge: ForgeRepoRef | null;
  remote_name: string | null;
  available_remotes: NamedForgeRemote[];
  /** The remote chosen when none is requested (`gh-resolved = base`, then `upstream`, `origin`, first listed). */
  default_remote?: string | null;
  capabilities: ForgeCapabilities;
  host: string;
  html_url: string;
  pull_requests: PullRequestInfo[];
  prs_truncated?: boolean;
  prs_total_count?: number | null;
  prs_has_more?: boolean;
  prs_next_cursor?: string | null;
  prs_error?: string | null;
  issues: IssueInfo[];
  issues_truncated: boolean;
  issues_total_count?: number | null;
  issues_has_more?: boolean;
  issues_next_cursor?: string | null;
  issues_error?: string | null;
  pipelines: ForgePipelineRun[];
  pipelines_truncated: boolean;
  pipelines_error: string | null;
}
