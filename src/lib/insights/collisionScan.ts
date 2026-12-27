// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { CollisionRisk } from "./types";

/** The fields that say what an overlap scan found and how much it read. */
export type CollisionCoverage = Pick<
  CollisionRisk,
  | "overlapping_files"
  | "scanned_worktrees"
  | "unscanned_worktrees"
  | "failed_worktrees"
  | "truncated"
  | "truncated_worktrees"
  | "shared_worktrees"
>;

const worktreeCount = (risk: CollisionCoverage) =>
  risk.scanned_worktrees + risk.unscanned_worktrees + risk.failed_worktrees;

/**
 * True when the scan may have missed a file two worktrees share:
 * `overlapping_files` is then a floor, and 0 is not none there. `ok` does not
 * say this; it stays true when worktrees past the scan's cap were left out or a
 * file list was cut.
 */
export function overlapScanIncomplete(risk: CollisionCoverage): boolean {
  // A lone worktree has nothing to overlap with, however long its file list.
  if (worktreeCount(risk) <= 1) return false;
  if (risk.unscanned_worktrees > 0 || risk.failed_worktrees > 0 || (risk.truncated_worktrees?.length ?? 0) > 0) {
    return true;
  }
  // `truncated` alone means that only the list of overlaps was cut, after they
  // were counted. With none counted there was no list to cut.
  return risk.truncated && risk.overlapping_files === 0;
}

/**
 * True when `shared_worktree_files` is a floor: a worktree two sessions share
 * was not read, or its file list was cut. Other worktrees do not matter to it.
 */
export function sharedScanIncomplete(risk: Pick<CollisionRisk, "shared_worktrees">): boolean {
  return risk.shared_worktrees.some((worktree) => !worktree.scanned || worktree.truncated);
}

/** What an incomplete scan left out, or null when it left nothing out. */
export function overlapScanGap(risk: CollisionCoverage): string | null {
  if (!overlapScanIncomplete(risk) && !sharedScanIncomplete(risk)) return null;
  const total = worktreeCount(risk);
  const cut = risk.truncated_worktrees?.length ?? 0;
  const parts: string[] = [];
  if (risk.scanned_worktrees < total) parts.push(`${risk.scanned_worktrees} of ${total} worktrees checked`);
  if (cut > 0) parts.push(`${cut} ${cut === 1 ? "worktree has" : "worktrees have"} too many changed files to check them all`);
  return parts.join("; ") || "Not every changed file was checked";
}

/** The answer that stands for a scan whose request failed: nothing was read, so nothing is known to be clear. */
export function failedCollisionScan(error: string): CollisionRisk {
  return {
    ok: false,
    error,
    overlapping_files: 0,
    worktrees_involved: 0,
    scanned_worktrees: 0,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    truncated: false,
    items: [],
    shared_worktree_files: 0,
    shared_worktrees: [],
    sessions_ok: false,
    sessions_error: error,
  };
}
