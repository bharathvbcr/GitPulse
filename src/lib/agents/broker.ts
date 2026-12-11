/**
 * Frontend client and wire types for the localhost telemetry broker
 * (`src-tauri/src/telemetry_broker/mod.rs`).
 */
import { invoke } from "../ipc/invoke";
import type { MaviHunk, MaviPlanStatus, MaviPlanStep } from "../mavi/types";
import { identityKey, type PathIdentityOptions } from "../repos/paths";

export type BrokerPlanStatus = MaviPlanStatus;
export type BrokerPlanStep = MaviPlanStep;

export interface BrokerFileDiff {
  readonly path: string;
  readonly added: number;
  readonly removed: number;
  readonly binary: boolean;
  readonly hunks: readonly MaviHunk[];
  readonly updatedAtMs: number;
  readonly source: string;
}

export interface BrokerSessionSnapshot {
  readonly key: string;
  readonly kind: string;
  readonly pid?: number | null;
  readonly sessionId?: string | null;
  readonly cwd?: string | null;
  readonly entrypoint?: string | null;
  /** `"working"`, `"needs_you"`, `"idle"`, `"done"`, or `"unknown"`. */
  readonly state: string;
  readonly startedAtMs: number;
  readonly updatedAtMs: number;
  readonly plan: readonly BrokerPlanStep[];
  readonly files: readonly BrokerFileDiff[];
  readonly addedLines: number;
  readonly removedLines: number;
}

export interface BrokerSnapshot {
  readonly live: boolean;
  readonly updatedAtMs: number;
  readonly sessions: readonly BrokerSessionSnapshot[];
}

export const EMPTY_BROKER_SNAPSHOT: BrokerSnapshot = {
  live: false,
  updatedAtMs: 0,
  sessions: [],
};

/**
 * Reads the current localhost telemetry broker snapshot.
 * Degrades cleanly to `EMPTY_BROKER_SNAPSHOT` if the host command is unavailable.
 */
export async function fetchTelemetryBrokerSnapshot(): Promise<BrokerSnapshot> {
  try {
    const snap = await invoke<BrokerSnapshot>("cmd_telemetry_broker_snapshot");
    if (!snap || !Array.isArray(snap.sessions)) return EMPTY_BROKER_SNAPSHOT;
    return snap;
  } catch {
    return EMPTY_BROKER_SNAPSHOT;
  }
}

function sameOrNestedPath(a: string, b: string, paths: PathIdentityOptions): boolean {
  const ka = identityKey(a, paths);
  const kb = identityKey(b, paths);
  if (!ka || !kb) return false;
  if (ka === kb) return true;
  return (
    (kb.startsWith(ka) && kb[ka.length] === "/") ||
    (ka.startsWith(kb) && ka[kb.length] === "/")
  );
}

/**
 * Joins an agent row or child process to its best matching broker session.
 * Priority: exact `pid` -> exact `sessionId`/`providerSessionId` -> unique `(kind, worktreePath)`.
 */
export function matchBrokerSession(
  broker: BrokerSnapshot | null | undefined,
  query: {
    kind: string;
    pid?: number | null;
    sessionId?: string | null;
    providerSessionId?: string | null;
    worktreePath?: string | null;
  },
  paths: PathIdentityOptions,
): BrokerSessionSnapshot | null {
  if (!broker || broker.sessions.length === 0) return null;
  const kind = query.kind.trim().toLowerCase();

  if (typeof query.pid === "number" && query.pid > 0) {
    const byPid = broker.sessions.find((s) => s.pid === query.pid && (!kind || s.kind.toLowerCase() === kind));
    if (byPid) return byPid;
  }

  const sids = [query.providerSessionId, query.sessionId]
    .map((v) => v?.trim())
    .filter((v): v is string => Boolean(v));
  for (const sid of sids) {
    const bySid = broker.sessions.find((s) => s.sessionId === sid);
    if (bySid) return bySid;
  }

  const wt = query.worktreePath?.trim();
  if (wt) {
    const byKindAndPath = broker.sessions.filter(
      (s) =>
        (!kind || s.kind.toLowerCase() === kind) &&
        Boolean(s.cwd) &&
        sameOrNestedPath(s.cwd!, wt, paths),
    );
    if (byKindAndPath.length >= 1) {
      return byKindAndPath[0]!;
    }
  }

  return null;
}
