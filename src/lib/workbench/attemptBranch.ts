/**
 * What an agent attempt's branch looks like and how it is landed.
 *
 * Its own module, like `liveRun.ts`, because the Worktrees panel (mounted at
 * startup) needs only this and importing `attemptWorktree.ts` would put that
 * module, and the task board's `taskSessions.ts` behind it, in the entry chunk.
 */

/** Branches the host cuts for an agent attempt (Workbench and Mavi). */
export const ATTEMPT_BRANCH_PREFIXES = ["gitpulse/", "mavi/"] as const;

/** Primary workbench attempt branch prefix. */
export const ATTEMPT_BRANCH_PREFIX = ATTEMPT_BRANCH_PREFIXES[0];

/** True when `branch` is a host-managed attempt branch (`gitpulse/` or `mavi/`). */
export function isAttemptBranch(branch: string | null | undefined): branch is string {
  if (!branch) return false;
  return ATTEMPT_BRANCH_PREFIXES.some((prefix) => branch.startsWith(prefix));
}

/**
 * An attempt's branch is a scratch lane: its commits are the agent's working
 * steps, so landing it as one commit is the default. Any other branch keeps
 * the history it has unless the reader asks otherwise.
 */
export function squashesByDefault(branch: string | null | undefined): boolean {
  return isAttemptBranch(branch);
}
