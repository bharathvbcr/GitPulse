/**
 * Pure frontend join for the Health > Host load `Agent sessions` table.
 *
 * `procs.sessions` (4 s poll), `procs.trees` (4 s poll), and `idle.sessions`
 * (10 s poll) describe overlapping views of the same running agent sessions.
 * Joining them here lets the UI render one consolidated table keyed by
 * `pid:start_us` while handling mismatched poll timestamps honestly: a newly
 * launched session that has not yet appeared in `idle.sessions` reads as
 * "Checking idle state" rather than active or idle.
 */
import type {
  AgentKind,
  HostLoadStatus,
  IdleReport,
  IdleSession,
  LaunchedTree,
  ProcView,
  Reading,
} from "../stores/hostLoadStore";
import { describeReading } from "./hostLoad";
import { activityLine, parkOffered } from "./leases";

export interface UnifiedAgentSession {
  /** Stable row key: `${pid}:${start_us}`. */
  key: string;
  kind: AgentKind;
  pid: number;
  start_us: number;
  cwd: string | null;
  /** Where the session was started ("task <id>", "Waylode terminal", or "elsewhere"). */
  startedBy: string;
  footprint: Reading<number>;
  /** Disk write rate floor when known from `procs.sessions`; null for idle-only rows. */
  writeRate: Reading<number> | null;
  unreadableMembers: number;
  /** Matched launched process tree, if `session.tree` matched an entry in `procs.trees`. */
  tree: LaunchedTree | null;
  /** Matched idle classification, if `pid:start_us` matched an entry in `idle.sessions`. */
  idle: IdleSession | null;
  /** Human-readable idle/activity state, or "Checking idle state" when poll timestamps lag. */
  stateText: string;
  /** Reason an idle session cannot be parked, if any. */
  parkBlocked: string | null;
  /** Whether the inline Park action is offered for this row. */
  canPark: boolean;
  /** Terminal session id passed to `parkSession` when `canPark` is true. */
  terminalSession: string | null;
}

export interface MergedHostSessions {
  sessions: UnifiedAgentSession[];
  /** Launched process trees in `procs.trees` not linked to any row in `procs.sessions`. */
  unmatchedTrees: LaunchedTree[];
}

export function sessionKey(pid: number, startUs: number): string {
  return `${pid}:${startUs}`;
}

/**
 * Merges `procs.sessions`, `idle.sessions` (by `pid:start_us`), and
 * `procs.trees` (by `session.tree`) into a single list of unified agent
 * sessions plus any unmatched launched process trees.
 */
export function mergeHostLoadSessions(
  procs: ProcView | null,
  idle: IdleReport | null,
): MergedHostSessions {
  const treesById = new Map<string, LaunchedTree>();
  for (const tree of procs?.trees ?? []) {
    treesById.set(tree.tree, tree);
  }

  const idleByKey = new Map<string, IdleSession>();
  for (const idleSession of idle?.sessions ?? []) {
    idleByKey.set(sessionKey(idleSession.pid, idleSession.start_us), idleSession);
  }

  const matchedTreeIds = new Set<string>();
  const matchedIdleKeys = new Set<string>();
  const sessions: UnifiedAgentSession[] = [];

  for (const session of procs?.sessions ?? []) {
    const key = sessionKey(session.pid, session.start_us);
    const idleMatch = idleByKey.get(key) ?? null;
    if (idleMatch) matchedIdleKeys.add(key);

    const treeMatch = session.tree ? (treesById.get(session.tree) ?? null) : null;
    if (treeMatch && session.tree) matchedTreeIds.add(session.tree);

    const stateText = idleMatch
      ? activityLine(idleMatch)
      : idle?.error
        ? "Idle state unavailable"
        : "Checking idle state";

    sessions.push({
      key,
      kind: session.kind,
      pid: session.pid,
      start_us: session.start_us,
      cwd: session.cwd ?? idleMatch?.cwd ?? null,
      startedBy: session.tree
        ? (session.run_id ? `task ${session.run_id}` : "Waylode terminal")
        : "elsewhere",
      footprint: session.footprint,
      writeRate: session.write_rate,
      unreadableMembers: session.unreadable_members,
      tree: treeMatch,
      idle: idleMatch,
      stateText,
      parkBlocked:
        idleMatch && idleMatch.activity.state === "idle" ? idleMatch.park_blocked : null,
      canPark: Boolean(idleMatch && idle && parkOffered(idleMatch, idle)),
      terminalSession: idleMatch?.terminal_session ?? null,
    });
  }

  // Include idle sessions that were not in `procs.sessions` (for example on a
  // reader instance where `procs` is null, when `procs.sessions` is truncated,
  // or when the idle poll saw a newly launched session first).
  for (const idleSession of idle?.sessions ?? []) {
    const key = sessionKey(idleSession.pid, idleSession.start_us);
    if (matchedIdleKeys.has(key)) continue;

    sessions.push({
      key,
      kind: idleSession.kind,
      pid: idleSession.pid,
      start_us: idleSession.start_us,
      cwd: idleSession.cwd,
      startedBy: idleSession.terminal_session ? "Waylode terminal" : "elsewhere",
      footprint: idleSession.footprint,
      writeRate: null,
      unreadableMembers: 0,
      tree: null,
      idle: idleSession,
      stateText: activityLine(idleSession),
      parkBlocked:
        idleSession.activity.state === "idle" ? idleSession.park_blocked : null,
      canPark: Boolean(idle && parkOffered(idleSession, idle)),
      terminalSession: idleSession.terminal_session,
    });
  }

  const unmatchedTrees = (procs?.trees ?? []).filter((tree) => !matchedTreeIds.has(tree.tree));

  return { sessions, unmatchedTrees };
}

/**
 * Compact headline value for the `Agent sessions` slot in the 6-item strip.
 * Uses `procs` when this Waylode is the writer, and falls back to snapshot
 * session counts on a reader.
 */
export function agentSessionsSummary(
  status: Pick<HostLoadStatus, "snapshot" | "procs">,
): string {
  const { procs, snapshot } = status;
  if (procs) {
    if (!procs.ok) return "unknown";
    const launched = procs.claude.launched + procs.codex.launched + procs.other.launched;
    const observed = procs.claude.observed + procs.codex.observed + procs.other.observed;
    const total = procs.sessions.length;
    const countLabel = procs.sessions_truncated ? `${total}+` : `${total}`;
    if (total === 0) return "0 running";
    return `${countLabel} (${launched} started here · ${observed} other)`;
  }

  if (!snapshot) return "unknown";
  const claude = snapshot.claude;
  const codex = snapshot.codex;
  if (claude.status === "value" && codex.status === "value") {
    const launched = claude.value.launched + codex.value.launched;
    const observed = claude.value.observed + codex.value.observed;
    const total = launched + observed;
    if (total === 0) return "0 running";
    return `${total} (${launched} started here · ${observed} other)`;
  }
  if (claude.status === "value") {
    const total = claude.value.launched + claude.value.observed;
    return `${total} Claude`;
  }
  if (codex.status === "value") {
    const total = codex.value.launched + codex.value.observed;
    return `${total} Codex`;
  }
  return describeReading(snapshot.claude, (c) => `${c.launched + c.observed}`);
}
