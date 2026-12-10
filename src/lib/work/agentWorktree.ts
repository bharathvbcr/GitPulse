/**
 * Recognising a worktree an agent created for itself.
 *
 * Core layout detection lives in `@waylode/core/vocabulary` so desktop and
 * mobile share one implementation; this module re-exports those helpers, keeps
 * `isGitPulseLane` as an alias for `isWaylodeLane`, and retains the desktop-only
 * `AGENT_WORKTREE_SEGMENT` constant and `agentKindsOn` helper.
 */

import {
  agentKind,
  agentKindLabel,
  agentLayout,
  agentSessionSlug,
  isAgentWorktree,
  isWaylodeLane,
  type AgentLayout,
} from "@waylode/core/vocabulary";

/** The path segment Claude Code nests its worktrees under. */
export const AGENT_WORKTREE_SEGMENT = ".claude/worktrees/";

export {
  agentKind,
  agentKindLabel,
  agentLayout,
  agentSessionSlug,
  isAgentWorktree,
  isWaylodeLane as isGitPulseLane,
  type AgentLayout,
};

/**
 * Distinct agent kinds on a set of worktree paths, in first-seen order.
 *
 * A task row can hold worktrees from more than one agent; showing the same
 * chip twice is noise, and dropping one of them hides a session.
 */
export function agentKindsOn(paths: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const path of paths) {
    const kind = agentKind(path);
    if (!kind || seen.has(kind)) continue;
    seen.add(kind);
    out.push(kind);
  }
  return out;
}
