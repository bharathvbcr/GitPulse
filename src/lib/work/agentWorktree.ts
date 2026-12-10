/**
 * Recognising a worktree an agent created for itself.
 *
 * Canonical pure layout/provider helpers live in `@waylode/core/vocabulary`
 * and are held to `agentWorktree.cases.json` alongside `src-tauri/src/engine/worktree.rs`.
 */

import {
  agentKind,
  agentKindLabel,
  agentLayout,
  agentSessionSlug,
  isAgentWorktree,
  isWaylodeLane as isGitPulseLane,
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
  isGitPulseLane,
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
