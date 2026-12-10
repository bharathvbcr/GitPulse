/**
 * Pure helpers for the WorktreesPanel Multi-Worktree Review Queue Stepper
 * (`[l` / `]l` across dirty worktrees) and Land Queue batch merge selection.
 */

import type { WorktreeInfo } from "../branches/types";
import type { WorktreeMergeBatchLane } from "../workbench/attemptWorktree";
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
