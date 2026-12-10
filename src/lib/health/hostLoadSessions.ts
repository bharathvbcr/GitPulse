/**
 * Unified session view and tab-level alert indicators for Health > Host load.
 *
 * Host load used to render three overlapping session/tree tables
 * (`procs.sessions`, `procs.trees`, and `idle.sessions`) stacked vertically.
 * This module joins them into one table keyed by `pid:start_us` and
 * `session.tree`, and computes the persistent header pill counts and per-tab
 * warning flags so inactive tabs never hide active alerts.
 */
import type {
  AgentKind,
  AgentSession,
  HostLoadStatus,
  IdleReport,
  IdleSession,
  LaunchedTree,
  LeaseStatus,
  ProcView,
  Reading,
} from "../stores/hostLoadStore";
import type { ManviStewardStatus } from "../stores/stewardStore";
import { parkOffered } from "./leases";
import { reliefChipInput, type ReliefOutcome } from "./hostRelief";

export type HostLoadTab = "controls" | "sessions" | "diagnostics";

export interface HostLoadTabSpec {
  id: HostLoadTab;
  label: string;
}

export const HOST_LOAD_TABS: readonly HostLoadTabSpec[] = Object.freeze([
  { id: "controls", label: "Controls" },
  { id: "sessions", label: "Sessions" },
  { id: "diagnostics", label: "Diagnostics" },
]);

export interface UnifiedAgentSession {
  /** Stable key `${pid}:${start_us}`. */
  key: string;
  kind: AgentKind;
  pid: number;
  start_us: number;
  cwd: string | null;
  /** Human-readable origin: `task <run_id>`, `Waylode terminal`, or `elsewhere`. */
  startedBy: string;
  footprint: Reading<number>;
  /** Null when the row came only from `idle.sessions` without a matching `procs.sessions` row. */
  writeRate: Reading<number> | null;
  /** Process count from the matched tree (or `procs.sessions` row); null when idle-only. */
  members: number | null;
  unreadableMembers: number;
  tree: LaunchedTree | null;
  idle: IdleSession | null;
  canPark: boolean;
}

export interface MergedHostLoadSessions {
  sessions: UnifiedAgentSession[];
  /** Waylode-launched trees that did not match any `procs.sessions` entry. */
  unmatchedTrees: LaunchedTree[];
}

function sessionKey(pid: number, startUs: number): string {
  return `${pid}:${startUs}`;
}

function formatStartedBy(session: AgentSession): string {
  if (!session.tree) return "elsewhere";
  return session.run_id ? `task ${session.run_id}` : "Waylode terminal";
}

/**
 * Merges `procs.sessions`, `idle.sessions` (by `pid:start_us`), and `procs.trees`
 * (by `session.tree`) into one unified list of agent sessions plus any
 * unmatched Waylode process trees.
 */
export function mergeHostLoadSessions(
  procs: ProcView | null,
  idle: IdleReport | null,
): MergedHostLoadSessions {
  const idleByKey = new Map<string, IdleSession>();
  if (idle) {
    for (const entry of idle.sessions) {
      idleByKey.set(sessionKey(entry.pid, entry.start_us), entry);
    }
  }

  const treeById = new Map<string, LaunchedTree>();
  if (procs) {
    for (const tree of procs.trees) {
      treeById.set(tree.tree, tree);
    }
  }

  const matchedIdleKeys = new Set<string>();
  const matchedTreeIds = new Set<string>();
  const sessions: UnifiedAgentSession[] = [];

  if (procs) {
    for (const session of procs.sessions) {
      const key = sessionKey(session.pid, session.start_us);
      const matchedIdle = idleByKey.get(key) ?? null;
      if (matchedIdle) matchedIdleKeys.add(key);

      const matchedTree = session.tree ? (treeById.get(session.tree) ?? null) : null;
      if (matchedTree) matchedTreeIds.add(matchedTree.tree);

      sessions.push({
        key,
        kind: session.kind,
        pid: session.pid,
        start_us: session.start_us,
        cwd: session.cwd ?? matchedIdle?.cwd ?? null,
        startedBy: formatStartedBy(session),
        footprint: session.footprint,
        writeRate: session.write_rate,
        members: matchedTree ? matchedTree.members : session.members,
        unreadableMembers: matchedTree ? matchedTree.unreadable_members : session.unreadable_members,
        tree: matchedTree,
        idle: matchedIdle,
        canPark: matchedIdle !== null && idle !== null && parkOffered(matchedIdle, idle),
      });
    }
  }

  // Include idle-only rows (e.g., on a reader instance where `procs` is null
  // or when `procs.sessions` was truncated) so Park actions are never hidden.
  if (idle) {
    for (const entry of idle.sessions) {
      const key = sessionKey(entry.pid, entry.start_us);
      if (matchedIdleKeys.has(key)) continue;
      sessions.push({
        key,
        kind: entry.kind,
        pid: entry.pid,
        start_us: entry.start_us,
        cwd: entry.cwd,
        startedBy: entry.terminal_session ? "Waylode terminal" : "elsewhere",
        footprint: entry.footprint,
        writeRate: null,
        members: null,
        unreadableMembers: 0,
        tree: null,
        idle: entry,
        canPark: parkOffered(entry, idle),
      });
    }
  }

  const unmatchedTrees: LaunchedTree[] = procs
    ? procs.trees.filter((tree) => !matchedTreeIds.has(tree.tree))
    : [];

  return { sessions, unmatchedTrees };
}

/** Counts idle sessions that currently qualify for the inline Park action. */
export function countParkableSessions(idle: IdleReport | null): number {
  if (!idle) return 0;
  let count = 0;
  for (const session of idle.sessions) {
    if (parkOffered(session, idle)) count += 1;
  }
  return count;
}

export interface HostLoadIndicatorsInput {
  status: HostLoadStatus;
  leases: LeaseStatus | null;
  leasesError: boolean;
  idle: IdleReport | null;
  relief: ReliefOutcome | null;
  steward: Pick<ManviStewardStatus, "critical_throttle_active">;
}

export interface HostLoadIndicators {
  /** Persistent header pill counts. */
  paused: number;
  reliefUnverified: boolean;
  orphans: number;
  idleCount: number;
  parkableIdle: number;
  warnings: number;
  /** Per-tab warning counts for inactive tab badges. */
  tabWarnings: Record<HostLoadTab, number>;
}

/**
 * Computes persistent status-bar badge counts and per-tab warning counts so
 * inactive tabs surface a warning indicator whenever an alert lives inside them.
 */
export function computeHostLoadIndicators(input: HostLoadIndicatorsInput): HostLoadIndicators {
  const { status, leases, leasesError, idle, relief, steward } = input;
  const reliefChip = reliefChipInput(relief);
  const reliefFailures =
    relief && (relief.state === "fresh" || relief.state === "stale") ? relief.status.failures.length : 0;

  const orphans = status.procs?.orphans.length ?? 0;
  const idleCount = idle?.idle ?? 0;
  const parkableIdle = countParkableSessions(idle);

  const governorRefusing = !status.governor.verdict.admit && status.governor.override_remaining_s === null;
  const sensorUnavailable = status.governor.verdict.reason === "sensor_unavailable";

  // Controls tab warnings: relief paused/unverified/failures, governor refusal/unavailable,
  // steward critical throttle, lease directory errors/refusals/missing links, and orphans.
  let controlsWarnings = 0;
  if (reliefChip.paused > 0) controlsWarnings += reliefChip.paused;
  if (reliefChip.unverified) controlsWarnings += 1;
  if (reliefFailures > 0) controlsWarnings += reliefFailures;
  if (governorRefusing) controlsWarnings += 1;
  if (sensorUnavailable) controlsWarnings += 1;
  if (steward.critical_throttle_active) controlsWarnings += 1;
  if (leasesError) controlsWarnings += 1;
  if (leases?.error) controlsWarnings += 1;
  if (leases?.capacity.refuses) controlsWarnings += 1;
  if (leases?.links_missing) controlsWarnings += 1;
  if (leases && leases.unreadable.length > 0) controlsWarnings += leases.unreadable.length;
  if (orphans > 0) controlsWarnings += orphans;

  // Sessions tab warnings: parkable idle sessions, process-table read failure,
  // truncated session scan, or idle classifier error.
  let sessionsWarnings = 0;
  if (parkableIdle > 0) sessionsWarnings += parkableIdle;
  if (status.procs && !status.procs.ok) sessionsWarnings += 1;
  if (status.procs?.sessions_truncated) sessionsWarnings += 1;
  if (idle?.error) sessionsWarnings += 1;

  // Diagnostics tab warnings: memguard warnings, sampler problems, sensor reason,
  // previous-boot trace errors/drops, and unleased/missed build lease counters.
  let diagnosticsWarnings = 0;
  if (status.procs?.memguard.warn) {
    diagnosticsWarnings += Math.max(1, status.procs.memguard.warnings.length);
  }
  diagnosticsWarnings += status.problems.length;
  if (status.sensor.reason) diagnosticsWarnings += 1;
  if (status.previous_boot?.error) diagnosticsWarnings += 1;
  else if ((status.previous_boot?.dropped ?? 0) > 0) diagnosticsWarnings += 1;
  if (leases && (leases.misses === null || leases.misses > 0)) diagnosticsWarnings += 1;
  if (leases && (leases.unleased_running === null || leases.unleased_running > 0)) diagnosticsWarnings += 1;

  // Aggregate warning count for the persistent header pill (excluding paused and orphans,
  // which have their own dedicated pills, and excluding non-parkable idle sessions).
  const headerWarnings =
    (reliefChip.unverified ? 1 : 0) +
    reliefFailures +
    (governorRefusing ? 1 : 0) +
    (sensorUnavailable ? 1 : 0) +
    (steward.critical_throttle_active ? 1 : 0) +
    (leasesError ? 1 : 0) +
    (leases?.error ? 1 : 0) +
    (leases?.capacity.refuses ? 1 : 0) +
    (leases?.links_missing ? 1 : 0) +
    (leases?.unreadable.length ?? 0) +
    (status.procs && !status.procs.ok ? 1 : 0) +
    (status.procs?.sessions_truncated ? 1 : 0) +
    (idle?.error ? 1 : 0) +
    diagnosticsWarnings;

  return {
    paused: reliefChip.paused,
    reliefUnverified: reliefChip.unverified,
    orphans,
    idleCount,
    parkableIdle,
    warnings: headerWarnings,
    tabWarnings: {
      controls: controlsWarnings,
      sessions: sessionsWarnings,
      diagnostics: diagnosticsWarnings,
    },
  };
}

/** Compact governor verdict label for the persistent status bar. */
export function governorBadge(status: HostLoadStatus): { label: string; tone: "ok" | "warn" | "danger" | "neutral" } {
  const { verdict } = status.governor;
  if (verdict.reason === "not_governed" || verdict.reason === "switched_off") {
    return { label: "Governor: off", tone: "neutral" };
  }
  if (verdict.reason === "sensor_unavailable") {
    return { label: "Governor: ungoverned", tone: "warn" };
  }
  if (!verdict.admit && status.governor.override_remaining_s === null) {
    return { label: "Governor: refusing launches", tone: "danger" };
  }
  if (!verdict.admit && status.governor.override_remaining_s !== null) {
    return { label: `Governor: override (${status.governor.override_remaining_s} s)`, tone: "warn" };
  }
  if (verdict.shed.background || verdict.shed.reactive) {
    return { label: "Governor: shedding", tone: "warn" };
  }
  return { label: "Governor: clear", tone: "ok" };
}
