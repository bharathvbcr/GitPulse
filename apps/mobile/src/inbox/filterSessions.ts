import {
  getSessionDirtyFileCount,
  type InboxFilter,
  type ProbeGap,
  type SessionSnapshot,
} from "../protocol/types";

export type { InboxFilter };

/**
 * Returns true when a session has any observability gap:
 * 1. A matching `ProbeGap` for its `repo_path` or `worktree_path`,
 * 2. Unmeasured dirty files (no `dirty_files` and no `workspace_summary`), or
 * 3. An active sub-agent whose attention state is unobserved (`attention_observed === false`).
 */
export function sessionHasObservabilityGap(
  session: SessionSnapshot,
  probeGaps: readonly ProbeGap[],
): boolean {
  if (getSessionDirtyFileCount(session) === undefined) {
    return true;
  }
  if (session.active_subagents.some((sub) => sub.attention_observed === false)) {
    return true;
  }
  return probeGaps.some(
    (gap) => gap.repo_path === session.repo_path || gap.repo_path === session.worktree_path,
  );
}

/**
 * Filters inbox sessions for the selected chip.
 * Fixes the `"gaps"` filter so it returns only sessions with a matching `ProbeGap`,
 * unmeasured `dirty_files`, or an unobserved sub-agent.
 */
export function filterInboxSessions(
  sessions: readonly SessionSnapshot[],
  probeGaps: readonly ProbeGap[],
  filter: InboxFilter,
): readonly SessionSnapshot[] {
  if (filter === "all") return sessions;
  if (filter === "gaps") {
    return sessions.filter((s) => sessionHasObservabilityGap(s, probeGaps));
  }
  if (filter === "approvals") {
    return sessions.filter((s) => s.pending_approval_ids.length > 0);
  }
  if (filter === "attention") {
    return sessions.filter(
      (s) => Boolean(s.attention) || s.pending_approval_ids.length > 0,
    );
  }
  return sessions.filter((s) => s.harness === filter);
}

export interface DirtyFilesBadge {
  readonly label: string;
  readonly tone: "clean" | "dirty" | "unmeasured";
}

/**
 * Formats a session's `dirty_files` count for honest mobile inbox display.
 */
export function formatDirtyFilesBadge(dirtyFiles: number | undefined): DirtyFilesBadge {
  if (dirtyFiles === undefined) {
    return { label: "Dirty: unmeasured", tone: "unmeasured" };
  }
  if (dirtyFiles === 0) {
    return { label: "Clean tree", tone: "clean" };
  }
  return {
    label: dirtyFiles === 1 ? "1 dirty file" : `${dirtyFiles} dirty files`,
    tone: "dirty",
  };
}
