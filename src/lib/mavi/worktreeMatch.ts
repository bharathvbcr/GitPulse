import type { ThreadRecord } from "./threads";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";

/**
 * Matches a worktree checkout path against local Mavi thread records.
 *
 * When multiple threads have run in the same worktree (for example, an older
 * ended thread and a newer active one), prefers the live session and then the
 * most recently active record.
 */
export function maviThreadForWorktree(
  worktreePath: string,
  records: readonly ThreadRecord[],
  options: { caseInsensitive?: boolean } = {},
): ThreadRecord | undefined {
  const opts = { caseInsensitive: options.caseInsensitive ?? isCaseInsensitiveFs() };
  let best: ThreadRecord | undefined;
  for (const rec of records) {
    if (rec.target.kind !== "local") continue;
    if (!sameRepo(rec.target.root, worktreePath, opts)) continue;
    if (!best) {
      best = rec;
      continue;
    }
    const recLive = rec.sessionId !== null;
    const bestLive = best.sessionId !== null;
    if (recLive && !bestLive) {
      best = rec;
    } else if (recLive === bestLive && rec.lastActivityAt > best.lastActivityAt) {
      best = rec;
    }
  }
  return best;
}
