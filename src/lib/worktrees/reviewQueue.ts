/**
 * Pure helpers for the WorktreesPanel Multi-Worktree Review Queue Stepper
 * (`[l` / `]l` across dirty worktrees) and Land Queue batch merge selection.
 */

import type { HeldReason, WorktreeInfo } from "../branches/types";
import type {
  WorktreeMergeBatchLane,
  WorktreeMergeBatchOutcome,
  WorktreeMergeBatchResult,
} from "../workbench/attemptWorktree";
import { squashesByDefault } from "../workbench/attemptBranch";

export interface WorktreeScanSummary {
  scanned: number;
  unscanned: number;
  total: number;
}

/**
 * Counts dirty-scan coverage across non-bare worktrees.
 * Bare entries have no working tree to scan, so they are excluded from `total`
 * and never trigger a partial-scan warning.
 */
export function worktreeScanSummary(worktrees: readonly WorktreeInfo[]): WorktreeScanSummary {
  let scanned = 0;
  let unscanned = 0;
  for (const wt of worktrees) {
    if (wt.is_bare) continue;
    if (typeof wt.dirty_files === "number") scanned += 1;
    else unscanned += 1;
  }
  return { scanned, unscanned, total: scanned + unscanned };
}

/** Worktrees with uncommitted changes, in stable listing order. */
export function dirtyReviewQueue(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter((wt) => (wt.dirty_files ?? 0) > 0);
}

/**
 * Steps to the next or previous dirty worktree relative to `currentPath`,
 * wrapping cleanly across the queue.
 */
export function stepReviewQueue(
  queue: readonly WorktreeInfo[],
  currentPath: string | null,
  delta: 1 | -1,
): WorktreeInfo | null {
  if (queue.length === 0) return null;
  const idx = currentPath ? queue.findIndex((wt) => wt.path === currentPath) : -1;
  if (idx < 0) {
    return delta === 1 ? queue[0] : queue[queue.length - 1];
  }
  const nextIdx = (idx + delta + queue.length) % queue.length;
  return queue[nextIdx] ?? null;
}

/**
 * Linked worktrees eligible for batch landing via `cmd_worktree_merge_batch`:
 * non-main, non-bare, checked out on a named branch, not locked, and clean.
 */
export function eligibleLandWorktrees(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter(
    (wt) =>
      !wt.is_main &&
      !wt.is_bare &&
      !wt.is_locked &&
      Boolean(wt.branch) &&
      wt.dirty_files === 0,
  );
}

export function buildBatchMergeLanes(
  worktrees: readonly WorktreeInfo[],
  selectedPaths: ReadonlySet<string>,
  options: { squashOverride?: boolean | null; verifyInScratch?: boolean } = {},
): WorktreeMergeBatchLane[] {
  const out: WorktreeMergeBatchLane[] = [];
  for (const wt of worktrees) {
    if (!selectedPaths.has(wt.path) || !wt.branch || wt.is_main) continue;
    out.push({
      worktree_path: wt.path,
      branch: wt.branch,
      source_oid: wt.head || null,
      squash:
        options.squashOverride !== undefined && options.squashOverride !== null
          ? options.squashOverride
          : squashesByDefault(wt.branch),
      commit_message: null,
      hot_files: null,
      verify_in_scratch: options.verifyInScratch ?? false,
    });
  }
  return out;
}

const RESERVED_WORKTREE_MARKER = "/.gitpulse/worktrees";

/**
 * Strips any `.gitpulse/worktrees/...` suffix from a path so default sibling
 * suggestions are always anchored next to the real repository checkout, never
 * inside GitPulse's internal task-attempt container.
 */
function anchorRepoPath(repoPath: string): { root: string; sep: "/" | "\\" } {
  const trimmed = repoPath.trim();
  const sep: "/" | "\\" = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/";
  const posix = trimmed.replace(/\\/g, "/").replace(/\/+$/, "");
  const lower = posix.toLowerCase();
  const markerIdx = lower.indexOf(RESERVED_WORKTREE_MARKER);
  const root = markerIdx >= 0 ? posix.slice(0, markerIdx) : posix;
  return { root, sep };
}

/**
 * Default parent folder for a new linked worktree: the parent directory of the
 * repository checkout (never inside `.gitpulse/worktrees/`).
 */
export function defaultWorktreeParentDir(repoPath: string | null | undefined): string {
  if (!repoPath || !repoPath.trim()) return "";
  const { root, sep } = anchorRepoPath(repoPath);
  if (!root || root === "/") return "";
  const lastSlash = root.lastIndexOf("/");
  if (lastSlash < 0) return "";
  const parent = lastSlash === 0 ? "/" : root.slice(0, lastSlash);
  return sep === "\\" ? parent.replace(/\//g, "\\") : parent;
}

/**
 * Converts a branch name into a filesystem-safe folder suffix.
 */
export function sanitizeWorktreeBranchSlug(branch: string): string {
  return branch
    .trim()
    .replace(/[^A-Za-z0-9._-]+/g, "-")
    .replace(/-{2,}/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
}

/**
 * Generates an editable sibling worktree path from the repository path,
 * optional branch name, and optional parent folder override.
 * Never suggests a path inside `.gitpulse/worktrees/`.
 */
export function suggestWorktreePath(
  repoPath: string | null | undefined,
  branch: string,
  parentDir?: string | null,
): string {
  const trimmedParent = parentDir?.trim() ?? "";
  const rawParent = trimmedParent || defaultWorktreeParentDir(repoPath);
  if (!rawParent) return "";

  const sep: "/" | "\\" =
    rawParent.includes("\\") && !rawParent.includes("/")
      ? "\\"
      : repoPath && repoPath.includes("\\") && !repoPath.includes("/")
        ? "\\"
        : "/";

  const { root } = repoPath ? anchorRepoPath(repoPath) : { root: "" };
  const lastSlash = root.lastIndexOf("/");
  const repoLeaf = lastSlash >= 0 ? root.slice(lastSlash + 1) : root;
  const slug = sanitizeWorktreeBranchSlug(branch);
  const folderName = repoLeaf
    ? `${repoLeaf}-${slug || "worktree"}`
    : slug || "worktree";

  const cleanParent = rawParent.replace(/[\\/]+$/, "");
  if (!cleanParent) return `${sep}${folderName}`;
  return `${cleanParent}${sep}${folderName}`;
}

/** Plain-language explanation for a Land Queue `HeldReason`. */
export function describeHeldReason(reason: HeldReason): string {
  switch (reason) {
    case "checkout_dirty":
      return "The target branch is checked out in a worktree with uncommitted changes. Commit, stash, or discard those changes before landing.";
    case "checkout_unreadable":
      return "The target checkout couldn't be inspected cleanly. Check directory permissions or git status before retrying.";
    case "checkout_locked":
      return "The target checkout is locked by another Git process or worktree lock. Wait for it to finish or unlock the worktree.";
    case "commit_hooks":
      return "Active Git commit hooks would be bypassed by an object-database merge. Land this worktree interactively or adjust hook policy.";
  }
}

/** Whether a batch merge outcome carries a teardown or policy warning notice. */
export function outcomeHasTeardownNotice(outcome: WorktreeMergeBatchOutcome): boolean {
  return Boolean(
    outcome.removal_error ||
      outcome.branch_error ||
      outcome.checkout_note ||
      outcome.would_refuse,
  );
}

export interface BatchResultSummary {
  total: number;
  landed: number;
  failed: number;
  noticeCount: number;
  /** True when any lane failed/held or reported teardown/policy warnings. */
  hasIssues: boolean;
}

/** Summarizes a `WorktreeMergeBatchResult` for the sidebar status pill and auto-open rule. */
export function summarizeBatchResult(result: WorktreeMergeBatchResult): BatchResultSummary {
  let landed = 0;
  let failed = 0;
  let noticeCount = 0;
  for (const outcome of result.outcomes) {
    if (outcome.ok) landed += 1;
    else failed += 1;
    if (outcomeHasTeardownNotice(outcome)) noticeCount += 1;
  }
  return {
    total: result.outcomes.length,
    landed,
    failed,
    noticeCount,
    hasIssues: failed > 0 || noticeCount > 0,
  };
}

