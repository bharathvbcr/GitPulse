import type { BranchInfo } from "../branches/types";
import { hasUnstagedChanges } from "../files/fileStatus";
import type { ActiveTabPayload, FileStatus, SessionSummary } from "./storeTypes";

export const EMPTY_SESSION_SUMMARY: SessionSummary = Object.freeze({
  isDirty: false,
  changedCount: 0,
  conflictedCount: 0,
  stagedCount: 0,
  additions: 0,
  deletions: 0,
  churnPartial: false,
  sync: null,
  stashCount: 0,
});

export function emptyActivePayload(tabId: string): ActiveTabPayload {
  return {
    tabId,
    selectedDiff: null,
    statuses: [],
    branches: [],
    tags: [],
    stashEntries: [],
  };
}

/**
 * Computes the working-tree and index portion of `SessionSummary` in a single
 * pass over `statuses`, so background tabs can drop the status array without
 * losing tab-strip or Fleet indicators.
 */
export function summarizeStatuses(
  statuses: readonly FileStatus[],
): Pick<
  SessionSummary,
  "isDirty" | "changedCount" | "conflictedCount" | "stagedCount" | "additions" | "deletions" | "churnPartial"
> {
  let isDirty = false;
  let conflictedCount = 0;
  let stagedCount = 0;
  let additions = 0;
  let deletions = 0;
  let churnPartial = false;
  const paths = new Set<string>();

  for (const file of statuses) {
    paths.add(file.path);
    if (!isDirty && (hasUnstagedChanges(file) || file.is_conflicted)) {
      isDirty = true;
    }
    if (file.is_conflicted) conflictedCount += 1;
    if (file.is_staged) stagedCount += 1;
    additions += file.additions;
    deletions += file.deletions;
    if (file.warnings && file.warnings.length > 0) churnPartial = true;
  }

  return {
    isDirty,
    changedCount: paths.size,
    conflictedCount,
    stagedCount,
    additions,
    deletions,
    churnPartial,
  };
}

/** Ahead and behind counts of the checked-out branch, or null when unmeasurable. */
export function summarizeBranchSync(
  branches: readonly BranchInfo[],
  currentBranch: string | null,
): { ahead: number; behind: number } | null {
  const current = branches.find((item) => item.is_current || item.name === currentBranch);
  return current
    ? { ahead: current.ahead_count ?? 0, behind: current.behind_count ?? 0 }
    : null;
}

export function sessionSummariesEqual(a: SessionSummary, b: SessionSummary): boolean {
  if (a === b) return true;
  if (
    a.isDirty !== b.isDirty ||
    a.changedCount !== b.changedCount ||
    a.conflictedCount !== b.conflictedCount ||
    a.stagedCount !== b.stagedCount ||
    a.additions !== b.additions ||
    a.deletions !== b.deletions ||
    a.churnPartial !== b.churnPartial ||
    a.stashCount !== b.stashCount
  ) {
    return false;
  }
  if (a.sync === null || b.sync === null) return a.sync === b.sync;
  return a.sync.ahead === b.sync.ahead && a.sync.behind === b.sync.behind;
}
