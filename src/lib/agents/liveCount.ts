import { agentKind } from "../work/agentWorktree";

export const LIVE_STATUS: ReadonlySet<string> = new Set(["starting", "running"]);

/**
 * A terminal the Agents plane should see.
 *
 * A shell the person opened is not an agent. A shell whose directory is an
 * agent checkout is still an occupant of that checkout, which is the fact
 * parallel sessions exist to show. The directory decides when it is known;
 * the tab only when it is not, so a shell that left the checkout is not
 * counted as still in it. Anything else with a launcher name other than
 * Shell is an agent this window started, including one in the main tree.
 */
export function terminalInScope(terminal: { label: string; repoPath: string; cwd: string | null }): boolean {
  const cwd = terminal.cwd?.trim() ?? "";
  if (agentKind(cwd || terminal.repoPath)) return true;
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
