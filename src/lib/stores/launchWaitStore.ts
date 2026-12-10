import { writable, type Readable } from "svelte/store";
import {
  hostLoadPulse,
  startHostLoad,
  type HostLoadPulse,
} from "./hostLoadStore";
import { bindingLabel, levelLabel } from "../health/hostLoad";
import type { RunPreparation } from "../workbench/client";

/**
 * Frontend auto-retry queue for interactive task handoffs refused with
 * `HOST_PRESSURE_REFUSAL`.
 *
 * Keeps the exact `RunPreparation` (`id` and `request_id`) so replays stay
 * idempotent, subscribes to `host-load-pulse` via `hostLoadStore`, and drains
 * waiting forms serially with a short stagger delay once admission opens
 * (`pulse.governor.admit` or `pulse.governor.overridden`).
 */

/** Short delay between consecutive waiting forms replaying in the same window. */
export const REPLAY_STAGGER_MS = 350;

export interface LaunchWaitEntry {
  /** Stable preparation id (`RunPreparation.id`), also the queue key. */
  id: string;
  /** Task id this waiting preparation belongs to. */
  taskId: string;
  /** Exact `RunPreparation` payload to replay (preserves `id` and `request_id`). */
  preparation: RunPreparation;
  /** Task revision the form was loaded at, re-checked before replay. */
  expectedRevision: number;
  /** Epoch ms when waiting began (for the elapsed timer). */
  startedAt: number;
  /** Refusal message from the initial `host_pressure` error. */
  refusalMessage: string;
  /** Callback invoked when admission opens to replay this form's launch. */
  onReplay: (preparation: RunPreparation) => void | Promise<void>;
}

interface InternalEntry extends LaunchWaitEntry {
  /** Pulse sequence number at enqueue time; only newer pulses may drain it. */
  enqueuedAtPulseSeq: number;
}

export interface EnqueueLaunchWaitInput {
  preparation: RunPreparation;
  expectedRevision: number;
  refusalMessage: string;
  startedAt?: number;
  onReplay: (preparation: RunPreparation) => void | Promise<void>;
}

/** Whether a `host-load-pulse` reports that agent launches are currently admitted. */
export function isAdmissionOpen(pulse: HostLoadPulse | null): boolean {
  return pulse !== null && (pulse.governor.admit || pulse.governor.overridden);
}

/**
 * Short live cause phrase for the waiting banner, e.g.
 * `"memory pressure: critical"` or `"swap"`, or `null` when no pulse has
 * arrived yet.
 */
export function formatWaitCause(pulse: HostLoadPulse | null): string | null {
  if (!pulse) return null;
  const { binding } = pulse.governor;
  if (binding === "memory_pressure" || (binding === null && (pulse.level === "critical" || pulse.level === "warn"))) {
    return `memory pressure: ${levelLabel(pulse.level)}`;
  }
  if (binding !== null) {
    return bindingLabel(binding);
  }
  return null;
}

/** Formats elapsed waiting time as `M:SS` (e.g. `0:14`, `1:05`). */
export function formatElapsed(elapsedMs: number): string {
  const totalSeconds = Math.max(0, Math.floor(elapsedMs / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

/**
 * Verifies that a saved task's revision has not moved since the waiting
 * preparation was created. Throws if the task is dirty or its revision changed,
 * preventing stale task edits from ever being launched on auto-retry.
 */
export async function verifyRevisionForReplay(input: {
  taskId: string;
  expectedRevision: number;
  sourceRevision: number;
  dirty: boolean;
  readTask: (taskId: string) => Promise<{ revision: number }>;
}): Promise<void> {
  if (input.dirty) {
    throw new Error("Save your task edits before running an agent.");
  }
  const latest = await input.readTask(input.taskId);
  if (latest.revision !== input.expectedRevision || latest.revision !== input.sourceRevision) {
    throw new Error("This task changed since it was loaded. Refresh the saved task and run its latest revision.");
  }
}

const entries = new Map<string, InternalEntry>();
const entriesStore = writable<ReadonlyMap<string, LaunchWaitEntry>>(new Map());

let pulseSeq = 0;
let latestPulse: HostLoadPulse | null = null;
let draining = false;
let drainTimer: ReturnType<typeof setTimeout> | null = null;
let initialized = false;

function publishSnapshot(): void {
  const next = new Map<string, LaunchWaitEntry>();
  for (const [id, entry] of entries) {
    next.set(id, {
      id: entry.id,
      taskId: entry.taskId,
      preparation: entry.preparation,
      expectedRevision: entry.expectedRevision,
      startedAt: entry.startedAt,
      refusalMessage: entry.refusalMessage,
      onReplay: entry.onReplay,
    });
  }
  entriesStore.set(next);
}

function clearDrainTimer(): void {
  if (drainTimer !== null) {
    clearTimeout(drainTimer);
    drainTimer = null;
  }
}

function nextEligibleEntry(targetPulseSeq: number): InternalEntry | null {
  for (const entry of entries.values()) {
    if (entry.enqueuedAtPulseSeq < targetPulseSeq) {
      return entry;
    }
  }
  return null;
}

async function drainNext(): Promise<void> {
  if (!isAdmissionOpen(latestPulse)) {
    draining = false;
    return;
  }
  const entry = nextEligibleEntry(pulseSeq);
  if (!entry) {
    draining = false;
    return;
  }
  entries.delete(entry.id);
  publishSnapshot();
  try {
    await entry.onReplay(clonePreparation(entry.preparation));
  } catch {
    // Individual form errors are surfaced inside that form; never stall later waiters.
  }
  if (!isAdmissionOpen(latestPulse) || !nextEligibleEntry(pulseSeq)) {
    draining = false;
    return;
  }
  clearDrainTimer();
  drainTimer = setTimeout(() => {
    drainTimer = null;
    void drainNext();
  }, REPLAY_STAGGER_MS);
}

function handlePulse(pulse: HostLoadPulse | null): void {
  latestPulse = pulse;
  pulseSeq += 1;
  if (!isAdmissionOpen(pulse)) {
    clearDrainTimer();
    draining = false;
    return;
  }
  if (draining) return;
  if (!nextEligibleEntry(pulseSeq)) return;
  draining = true;
  void drainNext();
}

function ensureSubscribed(): void {
  if (initialized) return;
  initialized = true;
  let initial = true;
  hostLoadPulse.subscribe((pulse) => {
    if (initial) {
      initial = false;
      latestPulse = pulse;
      return;
    }
    handlePulse(pulse);
  });
}

/** Reactive map of all currently waiting handoff preparations in this window. */
export const waitingLaunches: Readable<ReadonlyMap<string, LaunchWaitEntry>> = {
  subscribe: entriesStore.subscribe,
};

function clonePreparation(prep: RunPreparation): RunPreparation {
  return {
    ...prep,
    ...(prep.model_choice ? { model_choice: { ...prep.model_choice } } : {}),
  };
}

/**
 * Enqueues a refused `RunPreparation` to auto-replay on the next
 * `host-load-pulse` that reports admission is open.
 */
export function enqueueLaunchWait(input: EnqueueLaunchWaitInput): LaunchWaitEntry {
  ensureSubscribed();
  startHostLoad();
  const cloned = clonePreparation(input.preparation);
  const entry: InternalEntry = {
    id: cloned.id,
    taskId: cloned.task_id,
    preparation: cloned,
    expectedRevision: input.expectedRevision,
    startedAt: input.startedAt ?? Date.now(),
    refusalMessage: input.refusalMessage,
    onReplay: input.onReplay,
    enqueuedAtPulseSeq: pulseSeq,
  };
  entries.delete(entry.id);
  entries.set(entry.id, entry);
  publishSnapshot();
  return {
    id: entry.id,
    taskId: entry.taskId,
    preparation: entry.preparation,
    expectedRevision: entry.expectedRevision,
    startedAt: entry.startedAt,
    refusalMessage: entry.refusalMessage,
    onReplay: entry.onReplay,
  };
}

/** Cancels a waiting handoff preparation so it will not auto-replay. */
export function cancelLaunchWait(id: string): boolean {
  const removed = entries.delete(id);
  if (removed) {
    publishSnapshot();
    if (entries.size === 0) {
      clearDrainTimer();
      draining = false;
    }
  }
  return removed;
}

/** Returns the waiting entry for `id`, or `null` if none is waiting. */
export function getLaunchWait(id: string): LaunchWaitEntry | null {
  const entry = entries.get(id);
  if (!entry) return null;
  return {
    id: entry.id,
    taskId: entry.taskId,
    preparation: clonePreparation(entry.preparation),
    expectedRevision: entry.expectedRevision,
    startedAt: entry.startedAt,
    refusalMessage: entry.refusalMessage,
    onReplay: entry.onReplay,
  };
}

/** Test seam: clears all waiting entries and timers between tests. */
export function resetLaunchWaitForTests(): void {
  clearDrainTimer();
  draining = false;
  entries.clear();
  publishSnapshot();
}
