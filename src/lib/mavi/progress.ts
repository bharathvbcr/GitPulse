// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a thread has under way that a turn's own rows do not show: the plan
 * the agent keeps, subagents still working, and the background tasks Claude
 * Code lists.
 *
 * The list is for the strip above the composer (`MaviProgress`). A thread
 * fanning out to dozens of subagents is a normal case here, so the strip
 * shows the oldest few and says how many more there are, with both numbers;
 * nothing below caps what is counted.
 *
 * Times are the host's (`MaviEntry.at_ms`), so an elapsed time survives a
 * reload. A row with no known start (an older host) shows no time rather
 * than a wrong one.
 */
import { limitName } from "./reduce";
import type { PlanStep, ThreadState } from "./types";

export type RunningKind = "subagent" | "background";

export interface RunningWork {
  readonly id: string;
  readonly kind: RunningKind;
  readonly label: string;
  /** Host time it started (Unix ms), or null when unknown. */
  readonly since: number | null;
}

export interface ThreadProgress {
  /** Every running item, oldest first (unknown starts last). */
  readonly items: readonly RunningWork[];
  readonly subagents: number;
  readonly background: number;
  /** The agent's plan while any of it is left to do, else empty. */
  readonly plan: readonly PlanStep[];
}

/** How many rows the strip lists before "and N more". */
export const PROGRESS_ROWS = 5;

const EMPTY: ThreadProgress = { items: [], subagents: 0, background: 0, plan: [] };

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value.trim() : null;
}

function backgroundLabel(description: string, type: string): string {
  if (type === "local_agent" || type === "remote_agent") return `Agent: ${description}`;
  return description;
}

/**
 * The running work in `state`. A subagent is a `Task`/`Agent` call still
 * running in the foreground; one sent to the background is listed once, as
 * the background task Claude Code reports for it. Nothing runs once the
 * agent has ended.
 */
export function threadProgress(state: Pick<ThreadState, "items" | "backgroundTasks" | "plan" | "ended"> | null): ThreadProgress {
  if (!state || state.ended) return EMPTY;
  const items: RunningWork[] = [];
  let subagents = 0;
  for (const item of state.items) {
    if (item.kind !== "tool" || item.status !== "running" || item.background) continue;
    if (item.name !== "Task" && item.name !== "Agent") continue;
    subagents++;
    items.push({
      id: item.id,
      kind: "subagent",
      label: text(item.input.description) ?? text(item.input.subagent_type) ?? "Subagent",
      since: item.startedAt,
    });
  }
  for (const task of state.backgroundTasks) {
    items.push({ id: `bg:${task.id}`, kind: "background", label: backgroundLabel(task.description, task.type), since: task.since });
  }
  const plan = state.plan.some((step) => step.status !== "completed") ? state.plan : [];
  if (items.length === 0 && plan.length === 0) return EMPTY;
  items.sort((a, b) => (a.since ?? Number.POSITIVE_INFINITY) - (b.since ?? Number.POSITIVE_INFINITY));
  return { items, subagents, background: state.backgroundTasks.length, plan };
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** "3 subagents and 1 background task running", or "" when nothing runs. */
export function progressHeadline(progress: ThreadProgress): string {
  const parts: string[] = [];
  if (progress.subagents) parts.push(plural(progress.subagents, "subagent", "subagents"));
  if (progress.background) parts.push(plural(progress.background, "background task", "background tasks"));
  return parts.length ? `${parts.join(" and ")} running` : "";
}

/** "Plan: 2 of 5 steps done". */
export function planHeadline(plan: readonly PlanStep[]): string {
  const done = plan.filter((step) => step.status === "completed").length;
  return `Plan: ${done} of ${plural(plan.length, "step", "steps")} done`;
}

/** The steps the strip lists: the next few to do, since the headline counts the done ones, or all of them. */
export function planRows(plan: readonly PlanStep[], all: boolean): readonly PlanStep[] {
  return all ? plan : plan.filter((step) => step.status !== "completed").slice(0, PROGRESS_ROWS);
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

export interface TurnWait {
  readonly label: string;
  /** The turn's running time, or the time left until a usage limit resets; "" when unknown. */
  readonly timer: string;
  /** Not the agent's own work: a compaction or a usage limit, said even beside a running call. */
  readonly held: boolean;
  readonly limited: boolean;
}

/** What the working chip says about the turn now running. A limit whose reset has passed is over. */
export function turnWait(
  state: Pick<ThreadState, "activity" | "compacting" | "usageLimit" | "turnStartedAt">,
  now: number,
): TurnWait {
  const limit = state.usageLimit;
  if (limit && (limit.resetsAt === null || limit.resetsAt > now)) {
    const label = `Waiting: the ${limitName(limit.type)}usage limit was reached`;
    return { label, timer: limit.resetsAt === null ? "" : `resets in ${elapsed(now, limit.resetsAt)}`, held: true, limited: true };
  }
  const label = state.compacting ? "Compacting the conversation…" : (state.activity ?? "Working…");
  return { label, timer: elapsed(state.turnStartedAt, now), held: state.compacting, limited: false };
}
