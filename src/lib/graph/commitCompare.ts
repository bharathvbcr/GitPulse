import { sameCommit } from "../diff/historyRail";

export interface CompareWithHeadState {
  disabled: boolean;
  reason: string | null;
}

/**
 * Decides whether "Compare with HEAD" is available for `rowId`.
 *
 * Disabled with an explicit reason when HEAD is missing, detached, or already
 * points at the clicked commit so the menu never offers a broken or no-op diff.
 */
export function compareWithHeadState(
  rowId: string,
  headId: string | null,
  isDetachedHead: boolean,
): CompareWithHeadState {
  if (!headId) {
    return { disabled: true, reason: "HEAD commit is unavailable" };
  }
  if (isDetachedHead) {
    return { disabled: true, reason: "HEAD is detached" };
  }
  if (sameCommit(rowId, headId)) {
    return { disabled: true, reason: "This commit is already HEAD" };
  }
  return { disabled: false, reason: null };
}
