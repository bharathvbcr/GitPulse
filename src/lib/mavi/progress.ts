/**
 * Unified live progress model for the docked status strip (`MaviProgress`)
 * above the composer: active wait phases (compaction, retry backoff, rate
 * limit reset), unexplained stall detection (after 30s), running foreground
 * tools, running `Task`/`Agent` subagents, and background tasks.
 *
 * Times are the host's (`MaviEntry.at_ms`), so elapsed timers survive a
 * reload. A row with no known start (an older host) shows no time rather
 * than a wrong one. Completed tools are never included here.
 */
import { describeTool } from "./rows";
import type { ThreadState, TurnWaitState } from "./types";

export type RunningKind = "tool" | "subagent" | "background";

export interface RunningWork {
  readonly id: string;
  readonly kind: RunningKind;
  readonly label: string;
  /** Host time it started (Unix ms), or null when unknown. */
  readonly since: number | null;
}

export interface ThreadProgress {
  /** Every running item, oldest first (unknown starts last, deterministic tie-break). */
  readonly items: readonly RunningWork[];
  readonly tools: number;
  readonly subagents: number;
  readonly background: number;
  readonly wait: TurnWaitState | null;
  readonly turnStartedAt: number | null;
  readonly lastEventAt: number | null;
  readonly activity: string | null;
  /** True when the docked strip should be visible (active wait, running work, or working turn). */
  readonly active: boolean;
}

export interface ThreadProgressOptions {
  readonly working?: boolean;
  readonly root?: string | null;
}

/** How many rows the strip lists before "and N more". */
export const PROGRESS_ROWS = 5;

/** Seconds of unexplained silence during an active turn before showing a stall badge. */
export const STALL_WARN_SECS = 30;

const EMPTY: ThreadProgress = {
  items: [],
  tools: 0,
  subagents: 0,
  background: 0,
  wait: null,
  turnStartedAt: null,
  lastEventAt: null,
  activity: null,
  active: false,
};

const KIND_ORDER: Record<RunningKind, number> = {
  tool: 0,
  subagent: 1,
  background: 2,
};

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value.trim() : null;
}

function backgroundLabel(description: string, type: string): string {
  if (type === "local_agent" || type === "remote_agent") return `Agent: ${description}`;
  return description;
}

type ProgressThreadInput = Pick<ThreadState, "items" | "backgroundTasks" | "ended"> &
  Partial<Pick<ThreadState, "wait" | "turnStartedAt" | "lastEventAt" | "activity">>;

/**
 * The running work and active wait phase in `state`.
 * - Foreground tools: non-`Task`/`Agent` running tools not sent to background.
 * - Subagents: running `Task`/`Agent` calls in the foreground.
 * - Background tasks: Claude Code's `background_tasks_changed` list.
 * Completed tools are excluded. Nothing runs once the agent has ended.
 */
export function threadProgress(state: ProgressThreadInput | null, options: ThreadProgressOptions = {}): ThreadProgress {
  if (!state || state.ended) return EMPTY;
  const working = options.working === true;
  const root = options.root ?? null;
  const items: RunningWork[] = [];
  let tools = 0;
  let subagents = 0;

  for (const item of state.items) {
    if (item.kind !== "tool" || item.status !== "running" || item.background) continue;
    if (item.name === "Task" || item.name === "Agent") {
      subagents++;
      items.push({
        id: item.id,
        kind: "subagent",
        label: text(item.input.description) ?? text(item.input.subagent_type) ?? "Subagent",
        since: item.startedAt,
      });
    } else {
      tools++;
      const desc = describeTool(item, root);
      items.push({
        id: item.id,
        kind: "tool",
        label: desc ? `${item.name}: ${desc}` : item.name,
        since: item.startedAt,
      });
    }
  }

  for (const task of state.backgroundTasks) {
    items.push({
      id: `bg:${task.id}`,
      kind: "background",
      label: backgroundLabel(task.description, task.type),
      since: task.since,
    });
  }

  items.sort((a, b) => {
    const timeDiff = (a.since ?? Number.POSITIVE_INFINITY) - (b.since ?? Number.POSITIVE_INFINITY);
    if (timeDiff !== 0) return timeDiff;
    const kindDiff = KIND_ORDER[a.kind] - KIND_ORDER[b.kind];
    if (kindDiff !== 0) return kindDiff;
    return a.id.localeCompare(b.id);
  });

  const wait = state.wait ?? null;
  const turnStartedAt = state.turnStartedAt ?? null;
  const lastEventAt = state.lastEventAt ?? null;
  const activity = state.activity ?? null;
  const active = working || items.length > 0 || wait !== null;

  if (!active) return EMPTY;
  return {
    items,
    tools,
    subagents,
    background: state.backgroundTasks.length,
    wait,
    turnStartedAt,
    lastEventAt,
    activity,
    active,
  };
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** "1 tool, 3 subagents and 1 background task running", or "" when nothing runs. */
export function progressHeadline(progress: ThreadProgress): string {
  const parts: string[] = [];
  if (progress.tools) parts.push(plural(progress.tools, "tool", "tools"));
  if (progress.subagents) parts.push(plural(progress.subagents, "subagent", "subagents"));
  if (progress.background) parts.push(plural(progress.background, "background task", "background tasks"));
  if (parts.length === 0) return "";
  if (parts.length === 1) return `${parts[0]} running`;
  if (parts.length === 2) return `${parts[0]} and ${parts[1]} running`;
  return `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]} running`;
}

/** Remaining countdown in seconds for a wait's `until` timestamp, or null when none/expired. */
export function remainingSecs(until: number | null, now: number): number | null {
  if (until === null || !Number.isFinite(until) || !Number.isFinite(now)) return null;
  const diff = Math.ceil((until - now) / 1000);
  return diff > 0 ? diff : null;
}

/**
 * Unexplained silence duration (in seconds) once it reaches `STALL_WARN_SECS` (30s),
 * or null when silent wait is expected (compaction, retry backoff, rate limit reset)
 * or the turn is not actively working.
 */
export function unexplainedStallSecs(progress: ThreadProgress, working: boolean, now: number): number | null {
  if (!working || !Number.isFinite(now)) return null;
  const wait = progress.wait;
  if (wait?.expected) {
    if (wait.until === null) return null;
    const overdue = Math.floor((now - wait.until) / 1000);
    return overdue >= STALL_WARN_SECS ? overdue : null;
  }
  const since = progress.lastEventAt ?? progress.turnStartedAt;
  if (since === null || !Number.isFinite(since)) return null;
  const silent = Math.floor((now - since) / 1000);
  return silent >= STALL_WARN_SECS ? silent : null;
}

/**
 * Primary status strip header text:
 * - Wait phases: "Compacting context", "Retrying in 14s (2/4)", "Rate limited · resets in 42s"
 * - Active work: "1 tool and 2 subagents running"
 * - Working turn fallback: thread activity or "Working…"
 */
export function formatPhaseHeader(progress: ThreadProgress, working: boolean, now: number): string {
  const wait = progress.wait;
  if (wait) {
    const rem = remainingSecs(wait.until, now);
    if (wait.kind === "compacting") {
      return wait.detail ? `${wait.label} · ${wait.detail}` : wait.label;
    }
    if (wait.kind === "retrying") {
      const attempt =
        wait.attempt !== null && wait.maxAttempts !== null
          ? ` (${wait.attempt}/${wait.maxAttempts})`
          : wait.attempt !== null
            ? ` (attempt ${wait.attempt})`
            : "";
      if (rem !== null) return `Retrying in ${elapsed(now - rem * 1000, now)}${attempt}`;
      return `Retrying${attempt}`;
    }
    if (wait.kind === "rate_limited") {
      if (rem !== null) return `Rate limited · resets in ${elapsed(now - rem * 1000, now)}`;
      return wait.detail ? `Rate limited · ${wait.detail}` : "Rate limited";
    }
    return wait.detail ? `${wait.label} · ${wait.detail}` : wait.label;
  }
  const headline = progressHeadline(progress);
  if (headline) return headline;
  if (working) return progress.activity ?? "Working…";
  return "";
}

/** Elapsed time for a row: "45s", "3m 05s", "1h 02m"; "" when the start is unknown. */
export function elapsed(since: number | null, now: number): string {
  if (since === null || !Number.isFinite(since) || !Number.isFinite(now)) return "";
  const seconds = Math.max(0, Math.floor((now - since) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, "0")}s`;
  return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, "0")}m`;
}
