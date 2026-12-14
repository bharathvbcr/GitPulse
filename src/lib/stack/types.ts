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

export type ForgeKind = "git_hub" | "git_lab" | "bitbucket";
export type StackPrSyncAction = "create" | "update_base" | "in_sync";

/** Mirrors `StackPrRef` in src-tauri/src/stack/submit_sync.rs. */
export interface StackPrRef {
  number: number;
  title: string;
  state: string;
  head_ref: string;
  base_ref: string;
  url: string;
  is_draft: boolean;
}

/** Mirrors `StackSubmitPlanItem` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSubmitPlanItem {
  branch: string;
  base_branch: string;
  depth: number;
  commit_count_ahead: number;
  existing_pr: StackPrRef | null;
  action: StackPrSyncAction;
  needs_push: boolean;
  force_push: boolean;
  suggested_title: string;
}

/** Mirrors `StackSubmitPlan` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSubmitPlan {
  root_branch: string;
  forge_kind: ForgeKind | null;
  items: StackSubmitPlanItem[];
  warnings: string[];
}

/** Mirrors `StackSubmitOptions` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSubmitOptions {
  branch?: string | null;
  draft: boolean;
  push_before_create: boolean;
  titles: Record<string, string>;
  allow_secrets: boolean;
}

/** Mirrors `StackCompletedStep` in src-tauri/src/stack/submit_sync.rs. */
export interface StackCompletedStep {
  kind: string;
  branch: string;
  detail: string;
}

/** Mirrors `StackStepProgress` in src-tauri/src/stack/submit_sync.rs. */
export interface StackStepProgress {
  phase: string;
  branch: string | null;
  message: string;
  completed: number;
  total: number;
}

/** Mirrors `StackSubmitResult` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSubmitResult {
  ok: boolean;
  root_branch: string;
  pushed_count: number;
  created_count: number;
  retargeted_count: number;
  backfilled_count: number;
  completed_steps: StackCompletedStep[];
  pr_links: Record<string, StackPrRef>;
  failed_branch: string | null;
  error: string | null;
  secret_scan_blocked: boolean;
}

/** Mirrors `StackRetargetStep` in src-tauri/src/stack/submit_sync.rs. */
export interface StackRetargetStep {
  branch: string;
  pr_number: number | null;
  old_base: string;
  new_base: string;
  reason: string;
}

/** Mirrors `StackRestackStep` in src-tauri/src/stack/submit_sync.rs. */
export interface StackRestackStep {
  branch: string;
  onto: string;
}

/** Mirrors `StackPushStep` in src-tauri/src/stack/submit_sync.rs. */
export interface StackPushStep {
  branch: string;
  force_push: boolean;
}

/** Mirrors `StackSyncPlan` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSyncPlan {
  root_branch: string;
  forge_kind: ForgeKind | null;
  merged_branches: string[];
  retargets: StackRetargetStep[];
  restacks: StackRestackStep[];
  pushes: StackPushStep[];
  table_refreshes: StackPrRef[];
  warnings: string[];
}

/** Mirrors `StackSyncOptions` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSyncOptions {
  branch?: string | null;
  allow_secrets: boolean;
}

/** Mirrors `StackSyncResult` in src-tauri/src/stack/submit_sync.rs. */
export interface StackSyncResult {
  ok: boolean;
  root_branch: string;
  merged_branches: string[];
  retargeted_count: number;
  restacked_count: number;
  pushed_count: number;
  backfilled_count: number;
  completed_steps: StackCompletedStep[];
  failed_branch: string | null;
  error: string | null;
  secret_scan_blocked: boolean;
}
