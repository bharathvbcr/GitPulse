// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure helpers for the WorktreesPanel Multi-Worktree Review Queue Stepper
 * (`[l` / `]l` across worktrees with work to review) and Land Queue batch merge selection.
 */

import type { BranchInfo, WorktreeInfo } from "../branches/types";
import type { WorktreeMergeBatchLane } from "../workbench/attemptWorktree";
import { squashesByDefault } from "../workbench/attemptBranch";

/** Worktrees with uncommitted changes, in stable listing order. */
export function dirtyReviewQueue(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter((wt) => (wt.dirty_files ?? 0) > 0);
}

/**
 * A clean lane whose branch has commits the default branch does not: work an
 * agent committed, read as a range from the merge base. A lane whose dirty
 * count is not known is not called clean.
 */
export function isCleanAheadWorktree(wt: WorktreeInfo): boolean {
  return (
    !wt.is_main &&
    !wt.is_bare &&
    Boolean(wt.branch) &&
    wt.dirty_files === 0 &&
    (wt.main_divergence?.ahead ?? 0) > 0
  );
}

/** Every worktree with something to review, uncommitted or committed, in listing order. */
export function worktreeReviewQueue(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter((wt) => (wt.dirty_files ?? 0) > 0 || isCleanAheadWorktree(wt));
}

/**
 * The ref a committed lane is read from: the branch its commits were counted
 * against, or its remote-tracking ref in a checkout that has no local copy of
 * it. `defaultBranch` names the base only when git measured none. Null rather
 * than another branch, which would show the wrong commits as the lane's.
 */
export function laneReviewBase(
  branches: readonly BranchInfo[],
  lane: string,
  defaultBranch: string | null,
): string | null {
  const name = branches.find((b) => !b.is_remote && b.name === lane)?.compared_to ?? defaultBranch;
  if (!name) return null;
  if (branches.some((b) => !b.is_remote && b.name === name)) return name;
  return branches.find((b) => b.is_remote && b.remote_name && b.name === `${b.remote_name}/${name}`)?.name ?? null;
}

/**
 * Steps to the next or previous worktree of a queue relative to `currentPath`,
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
