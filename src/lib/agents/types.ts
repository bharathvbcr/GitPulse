/**
 * Lightweight startup types, guards, constants, and pure helpers for the Agents subsystem.
 *
 * Kept separate from `./plane` (65 KB) and `./viewModel` (8 KB) so startup
 * stores (`interfaceStore`, `agents/store`, `RepoTabBar`, `ViewBar`,
 * `repoAttention`) do not pull the full Agents plane projector into the
 * initial bundle.
 */
import { plural } from "../format";
import { identityKey, type PathIdentityOptions } from "../repos/paths";
import { agentKind } from "../work/agentWorktree";
import type { AgentRow } from "./plane";

export { plural };

/** Maximum repositories scanned by one agent-plane sweep. */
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

const LIVE_STATUS = new Set(["starting", "running"]);

function knownCwd(terminal: { cwd: string | null }): string | null {
  if (!terminal.cwd) return null;
  const trimmed = terminal.cwd.trim();
  return trimmed ? trimmed : null;
}

export function terminalInScope(terminal: { label: string; repoPath: string; cwd: string | null }): boolean {
  if (agentKind(knownCwd(terminal) ?? terminal.repoPath)) return true;
  const label = terminal.label.trim().toLowerCase();
  return label !== "" && label !== "shell";
}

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

export function scopeToRepository(
  rows: readonly AgentRow[],
  scope: string | null,
  paths: PathIdentityOptions,
): AgentRow[] {
  const key = scope ? identityKey(scope, paths) : null;
  if (!key) return [...rows];
  return rows.filter(
    (row) =>
      (row.repoPath !== "" && identityKey(row.repoPath, paths) === key) ||
      (row.checkoutPath !== null && identityKey(row.checkoutPath, paths) === key),
  );
}
