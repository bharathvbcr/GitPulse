/**
 * Recognising a worktree an agent created for itself.
 *
 * Coding agents isolate a task in its own git worktree under
 * `<repo>/.<agent>/worktrees/<slug>` — Claude Code uses `.claude/worktrees/`,
 * and the same layout is what Cursor, Codex and others have converged on.
 * Those directories look like any other worktree to git, but they mean
 * something different to a person reading the Work view: this is not a
 * checkout you made and forgot, it is a session that is either running right
 * now or was abandoned mid-change.
 *
 * The distinction earns its place because the two have opposite remedies. A
 * stale hand-made worktree wants pruning; a stale agent worktree wants its
 * branch merged or its session resumed. Labelling them identically is what
 * makes the list unreadable once more than two exist.
 *
 * Detection is deliberately conservative: it matches the directory layout
 * agents actually create (`/.<name>/worktrees/`), and does NOT guess from the
 * branch name. A human can name a branch `claude/anything`, and calling their
 * worktree an agent session because of it would put a wrong label on real
 * work. Git's own metadata store (`.git/worktrees/`) is the same shape and
 * is excluded: that path is not a checkout.
 *
 * # The kind and the slug are one decision, not two
 *
 * Everything below derives from a single left-to-right scan that returns the
 * position it matched at. An earlier version found the kind by locating
 * `/.<name>/worktrees`, then found the slug by independently searching for
 * the first `/worktrees/` in the whole path — two searches for one fact, and
 * they disagreed whenever any ancestor directory happened to be named
 * `worktrees`. `/Users/me/worktrees/app/.claude/worktrees/session-abc` read
 * its slug as `app`, so every session under such a parent collapsed to one
 * label: the exact merging-in-the-reader's-eye the slug exists to prevent.
 * One scan cannot disagree with itself.
 *
 * Both implementations of this rule — this one and `agent_layout` in
 * `src-tauri/src/engine/worktree.rs` — are held to the shared corpus in
 * `agentWorktree.cases.json`, so they cannot drift apart silently.
 */

import {
  agentKind,
  agentKindLabel,
  agentLayout,
  agentSessionSlug,
  isAgentWorktree,
  isGitPulseLane,
  isWaylodeLane,
  type AgentLayout,
} from "@waylode/core/agents/vocabulary";

export {
  agentKind,
  agentKindLabel,
  agentLayout,
  agentSessionSlug,
  isAgentWorktree,
  isGitPulseLane,
  isWaylodeLane,
  type AgentLayout,
};

/** The path segment Claude Code nests its worktrees under. */
export const AGENT_WORKTREE_SEGMENT = ".claude/worktrees/";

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
