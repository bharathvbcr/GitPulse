/**
 * Wire types for the stacked-branch hierarchy.
 *
 * These were declared inside CodeStackViewer under shorter names — StackNode
 * and StackPayload — with the breadcrumb as an anonymous object. Same shapes,
 * different names, so `check:types` had nothing it could pair them with. They
 * now carry their Rust names, which is what puts the payload under contract.
 */

/** One branch in the stack, and its position relative to its parent. */
export interface StackedBranchNode {
  branch_name: string;
  tip_commit_id: string;
  parent_branch_name?: string | null;
  child_branch_names: string[];
  commit_count_ahead_of_parent: number;
}

/** The path from the root branch down to the current one. */
export interface BranchAncestryChain {
  current_branch: string;
  /** Typically "main" or "master". */
  root_branch: string;
  /** e.g. ["main", "feat-auth", "feat-oauth-google"]. */
  breadcrumb_chain: string[];
}

/** Everything the Stack page renders in one IPC round trip. */
export interface StackHierarchyPayload {
  nodes: StackedBranchNode[];
  default_branch: string;
  breadcrumb: BranchAncestryChain;
  /**
   * Branches left parentless because the first-parent pass could not finish
   * (commit cap or deadline), not because they genuinely sit on no other tip.
   */
  unresolved_branches: number;
  /** True when the pass was cut short by its commit cap or deadline. */
  walk_incomplete: boolean;
}

export type ForgeKind = "github" | "gitlab" | "bitbucket";

export interface ForgeRepoRef {
  kind: ForgeKind;
  host: string;
  owner: string;
  name: string;
  full_path: string;
}

export type StackSyncMode = "submit" | "post_merge";

export type StackSyncPhase =
  | "preflight"
  | "restack"
  | "push"
  | "pull_requests"
  | "nav_tables"
  | "cleanup";

export type StackSyncStepKind =
  | { type: "fetch_default"; remote: string; default_branch: string }
  | { type: "restack_branch"; branch: string; onto: string; fork_point?: string | null }
  | { type: "push_branch"; remote?: string | null; branch: string; force_with_lease: boolean }
  | { type: "create_pr"; branch: string; base_branch: string; title: string; draft: boolean }
  | { type: "retarget_pr"; branch: string; pr_number: number; old_base: string; new_base: string }
  | { type: "update_nav_table"; branch: string; pr_number?: number | null }
  | { type: "delete_merged_branch"; branch: string; force: boolean };

export type StackSyncStepStatus =
  | "pending"
  | "running"
  | "completed"
  | "failed"
  | "paused_secret_scan"
  | "skipped";

export interface StackSyncStep {
  id: string;
  phase: StackSyncPhase;
  title: string;
  branch?: string | null;
  kind: StackSyncStepKind;
  status: StackSyncStepStatus;
  error?: string | null;
}

export interface StackSyncBranchItem {
  branch: string;
  base_branch: string;
  depth: number;
  tip_oid: string;
  needs_push: boolean;
  force_with_lease: boolean;
  existing_pr_number?: number | null;
  existing_pr_url?: string | null;
  existing_pr_base?: string | null;
  existing_pr_title?: string | null;
  suggested_title: string;
  merged: boolean;
}

export interface StackSyncReceipt {
  step_id: string;
  completed_at: string;
  push_lease_oid?: string | null;
  pr_number?: number | null;
  pr_url?: string | null;
  retarget_base?: string | null;
  nav_table_updated: boolean;
  deleted_branch?: string | null;
  output: string;
}

export interface StackSyncJournalSummary {
  plan_id: string;
  mode: StackSyncMode;
  forge_kind: ForgeKind;
  updated_at: string;
  completed_steps: number;
  total_steps: number;
  paused_for_secret_scan: boolean;
  paused_step_id?: string | null;
  last_error?: string | null;
}

export interface StackSyncPlanOptions {
  mode?: StackSyncMode;
  target_branch?: string | null;
  draft?: boolean;
  push_branches?: boolean;
  delete_merged_branches?: boolean;
  titles?: Record<string, string>;
}

export interface StackSyncPlan {
  plan_id: string;
  mode: StackSyncMode;
  forge_kind: ForgeKind;
  forge_repo: ForgeRepoRef;
  remote_name: string;
  root_branch: string;
  branches: StackSyncBranchItem[];
  merged_branches: string[];
  steps: StackSyncStep[];
  has_existing_journal: boolean;
  existing_journal?: StackSyncJournalSummary | null;
  warnings: string[];
}

export interface StackSyncExecutionResult {
  plan_id: string;
  mode: StackSyncMode;
  forge_kind: ForgeKind;
  completed: boolean;
  paused_for_secret_scan: boolean;
  paused_step_id?: string | null;
  failed_step_id?: string | null;
  error?: string | null;
  steps: StackSyncStep[];
  receipts: StackSyncReceipt[];
}

export interface StackSyncProgressEvent {
  repo_path: string;
  plan_id: string;
  step_id: string;
  phase: StackSyncPhase;
  status: StackSyncStepStatus;
  message: string;
  receipt?: StackSyncReceipt | null;
}
