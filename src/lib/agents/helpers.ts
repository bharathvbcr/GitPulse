/**
 * Lightweight startup helpers shared with the header, stores, and repo tabs.
 *
 * Keeping these pure predicates, constants, and counters out of `agents/plane.ts`
 * prevents the 65 KB plane projection engine from being pulled into startup
 * chunks (`interfaceStore-*.js`, `main-*.js`) before any agents are projected.
 */

import { plural } from "../format";
import { identityKey, type PathIdentityOptions } from "../repos/paths";
import { agentKind } from "../work/agentWorktree";

export { plural };

/** Repositories one sweep will read. The rest are reported as skipped. */
export const MAX_AGENT_REPOS = 64;

export type AgentFilter = "all" | "attention" | "notifications" | "gaps" | "live" | "parallel";

export function isAgentFilter(value: unknown): value is AgentFilter {
  return (
    value === "all" ||
    value === "attention" ||
    value === "notifications" ||
    value === "gaps" ||
    value === "live" ||
    value === "parallel"
  );
}

export type AgentGroupMode = "auto" | "repo" | "flat";

export function isAgentGroupMode(value: unknown): value is AgentGroupMode {
  return value === "auto" || value === "repo" || value === "flat";
}

/**
 * Why a row is on the reader's plate, most urgent first when stored on a row.
 *
 * `dirty` is a change, not a request. Informational notifications (`idle-waiting`,
 * `finished`, `notice`) stay out of `FILTER_ATTENTION` so passive notices do not
 * masquerade as blocking asks. Unknown measurements stay in the attention
 * filter: an unread count is not a zero.
 */
export const ATTENTION_REASONS = [
  "needs-you",
  "error",
  "pending",
  "blocked",
  "collision",
  "disconnected",
  "unstarted",
  "signalled",
  "idle-waiting",
  "finished",
  "notice",
  "unscanned",
  "unprobed",
  "unmeasured",
  "dirty",
] as const;

export type AttentionReason = (typeof ATTENTION_REASONS)[number];

export const LIVE_STATUS = new Set(["starting", "running"]);

/** Where a terminal is: its directory when the OS said, else the tab it was opened from. */
export function knownCwd(terminal: { cwd: string | null }, paths?: PathIdentityOptions): string | null {
  const cwd = terminal.cwd?.trim() ?? "";
  if (!cwd) return null;
  if (paths && !identityKey(cwd, paths)) return null;
  return cwd;
}

/**
 * A terminal this plane should see.
 *
 * A shell the person opened is not an agent. A shell whose directory is an
 * agent checkout is still an occupant of that checkout, which is the fact
 * parallel sessions exist to show. The directory decides when it is known;
 * the tab only when it is not, so a shell that left the checkout is not
 * counted as still in it. Anything else with a launcher name other than
 * Shell is an agent this window started, including one in the main tree.
 */
export function terminalInScope(terminal: { label: string; repoPath: string; cwd: string | null }): boolean {
  if (agentKind(knownCwd(terminal) ?? terminal.repoPath)) return true;
  const label = terminal.label.trim().toLowerCase();
  return label !== "" && label !== "shell";
}

/**
 * Live agent terminals this window started: the one definition the tab chip
 * and the plane's headline both use.
 *
 * A record counts when it is starting or running and in scope, with its
 * directory taken from `directories` (by backend session id) when that is
 * known. A key counts once however many records repeat it.
 */
export function liveAgentCount(
  records: readonly { key?: string; label: string; status: string; repoPath: string; sessionId?: string | null }[],
  directories: ReadonlyMap<string, string> = new Map(),
): number {
  const seen = new Set<string>();
  let count = 0;
  for (const record of records) {
    if (!LIVE_STATUS.has(record.status)) continue;
    const cwd = record.sessionId ? directories.get(record.sessionId) ?? null : null;
    if (!terminalInScope({ label: record.label, repoPath: record.repoPath, cwd })) continue;
    if (record.key) {
      if (seen.has(record.key)) continue;
      seen.add(record.key);
    }
    count += 1;
  }
  return count;
}

/**
 * The rows of one repository, for a view opened from that repository (Fleet's
 * agent count). A row belongs when its repository — or the checkout it sits
 * in — is the scope path under the same identity rule the tab strip uses, so
 * a scope named by any checkout of the repository finds the same rows. A row
 * whose repository was not resolved belongs to no scope. A null scope keeps
 * every row.
 */
export function scopeToRepository<T extends { repoPath: string; checkoutPath: string | null }>(
  rows: readonly T[],
  scope: string | null,
  paths: PathIdentityOptions,
): T[] {
  const key = scope ? identityKey(scope, paths) : null;
  if (!key) return [...rows];
  return rows.filter(
    (row) =>
      (row.repoPath !== "" && identityKey(row.repoPath, paths) === key) ||
      (row.checkoutPath !== null && identityKey(row.checkoutPath, paths) === key),
  );
}
