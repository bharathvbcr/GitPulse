import type { HarnessKind, ProbeGap, SessionSnapshot } from "../protocol/types";

export type InboxFilter = "all" | "approvals" | "attention" | "gaps" | HarnessKind;

/**
 * Filters inbox sessions accurately for every filter chip, including `"gaps"`:
 * a session matches `"gaps"` when its `repo_path` or `worktree_path` is linked
 * to an active `ProbeGap` OR when any active sub-agent has `attention_observed === false`.
 */
export function filterInboxSessions(
  sessions: readonly SessionSnapshot[],
  probeGaps: readonly ProbeGap[],
  filter: InboxFilter,
): readonly SessionSnapshot[] {
  if (filter === "all") return sessions;
  if (filter === "approvals") {
    return sessions.filter((s) => s.pending_approval_ids.length > 0);
  }
  if (filter === "attention") {
    return sessions.filter(
      (s) => Boolean(s.attention) || s.pending_approval_ids.length > 0,
    );
  }
  if (filter === "gaps") {
    const gapPaths = new Set(probeGaps.map((g) => g.repo_path));
    return sessions.filter(
      (s) =>
        gapPaths.has(s.repo_path) ||
        gapPaths.has(s.worktree_path) ||
        s.active_subagents.some((sub) => sub.attention_observed === false),
    );
  }
  return sessions.filter((s) => s.harness === filter);
}

/**
 * Formats measured `dirty_files` count for session cards.
 * Returns `null` when `dirty_files` was not measured by the host so the UI never guesses.
 */
export function formatDirtyFilesLabel(dirtyFiles: number | undefined): string | null {
  if (dirtyFiles === undefined || !Number.isFinite(dirtyFiles)) {
    return null;
  }
  const count = Math.max(0, Math.floor(dirtyFiles));
  if (count === 0) return "clean";
  if (count === 1) return "1 dirty file";
  return `${count} dirty files`;
}
