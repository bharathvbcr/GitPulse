/**
 * Post-boot, load-governed background warming for restored workspace tabs.
 *
 * `restoreWorkspace` seeds all persisted tabs synchronously as parked shells
 * and hydrates only the active tab on the critical boot path. Once the active
 * tab has presented, this controller gradually warms a small, priority-ordered
 * slice of background tabs (pinned first, then most recently used, strictly
 * below `WATCH_POOL_SIZE`) one at a time during idle windows.
 *
 * Guardrails:
 * - Never starts a resolve, watch, or hydrate while `hostPressure` reports
 *   `"warn"` or `"critical"`; automatically resumes when pressure clears.
 * - Yields immediately to any interactive `activateTab` call and removes the
 *   activated tab from the pending queue.
 * - Cancels cleanly on workspace re-restore, tab close, or app teardown so
 *   stale session generations are never touched.
 * - Skips tabs marked `trustRequired`, `missing`, `error`, or already hydrated.
 */

import { get, type Readable } from "svelte/store";
import { scheduleWhenIdle } from "../async/idle";
import { hostPressure, type PressureInput } from "../stores/hostLoadStore";
import { identityKey, type PathIdentityOptions } from "./paths";
import type { RepoSession } from "./storeTypes";
import type { TabRecord } from "./tabModel";
import { WATCH_POOL_SIZE } from "./watchPool";

/**
 * Default maximum number of background tabs to warm after startup.
 * Kept strictly below `WATCH_POOL_SIZE` (24) so foreground tab switches always
 * retain ample free watch-pool headroom without evicting warm tabs.
 */
export const DEFAULT_WARM_BUDGET = 8;

/** Quiet delay after active-tab restore before warming the first background tab. */
export const WARM_START_DELAY_MS = 250;

/** Minimum pacing gap between consecutive background tab warm steps. */
export const WARM_STEP_GAP_MS = 120;

/** Maximum time an idle callback may be deferred before running anyway. */
export const WARM_IDLE_TIMEOUT_MS = 1_500;

export type WarmStepResult = "done" | "paused" | "cancelled";

export interface WarmStepGuard {
  /** True when the warming run was cancelled or this tab was removed/preempted. */
  isCancelled(): boolean;
  /** True when host pressure is currently `"warn"` or `"critical"`. */
  isPausedByPressure(): boolean;
  /** True while an interactive `activateTab` call is in progress on any tab. */
  isPreempted(): boolean;
}

export type IdleScheduler = (run: () => void, delayMs: number) => () => void;

export function isPressurePaused(pressure: PressureInput): boolean {
  return pressure === "warn" || pressure === "critical";
}

/** Runs `run` after `delayMs` and an idle callback (when available); returns a cancel fn. */
export function defaultScheduleIdle(run: () => void, delayMs: number): () => void {
  return scheduleWhenIdle(run, delayMs, WARM_IDLE_TIMEOUT_MS);
}

export interface SelectWarmingQueueInput {
  readonly tabs: readonly TabRecord[];
  readonly activeId: string | null;
  readonly recents: readonly string[];
  readonly sessions: Readonly<Record<string, RepoSession>>;
  readonly options: PathIdentityOptions;
  readonly maxTabs?: number;
}

/**
 * Computes the bounded priority queue of background tabs eligible for warming:
 * pinned tabs first, then most recently used tabs (falling back to strip order),
 * capped strictly below `WATCH_POOL_SIZE`.
 */
export function selectWarmingQueue(input: SelectWarmingQueueInput): string[] {
  const requested = input.maxTabs ?? DEFAULT_WARM_BUDGET;
  const cap = Math.max(0, Math.min(Math.trunc(requested), WATCH_POOL_SIZE - 1));
  if (cap === 0) return [];

  const recentRank = new Map<string, number>();
  input.recents.forEach((path, index) => {
    const key = identityKey(path, input.options);
    if (key && !recentRank.has(key)) {
      recentRank.set(key, index);
    }
  });

  const candidates: Array<{
    id: string;
    pinned: boolean;
    rank: number;
    stripIndex: number;
  }> = [];

  input.tabs.forEach((tab, stripIndex) => {
    if (tab.id === input.activeId) return;
    const session = input.sessions[tab.id];
    if (
      !session ||
      session.hasHydrated ||
      session.trustRequired ||
      session.missing ||
      session.error !== null
    ) {
      return;
    }
    const key = identityKey(tab.path, input.options);
    const rank = (key ? recentRank.get(key) : undefined) ?? Number.POSITIVE_INFINITY;
    candidates.push({
      id: tab.id,
      pinned: tab.pinned === true,
      rank,
      stripIndex,
    });
  });

  candidates.sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    if (a.rank !== b.rank) return a.rank - b.rank;
    return a.stripIndex - b.stripIndex;
  });

  return candidates.slice(0, cap).map((entry) => entry.id);
}

export interface BackgroundWarmingDeps {
  warmTab(id: string, guard: WarmStepGuard): Promise<WarmStepResult>;
  pressure?: Readable<PressureInput>;
  scheduleIdle?: IdleScheduler;
  startDelayMs?: number;
  stepGapMs?: number;
}

export interface BackgroundWarmingController {
  /** Replaces any prior warming run with a fresh bounded queue. */
  schedule(tabIds: readonly string[]): void;
  /**
   * Yields warming immediately for an interactive `activateTab` call on `tabId`.
   * Removes `tabId` from the pending queue, cancels any armed timer, and holds
   * warming until the returned release callback runs.
   */
  preempt(tabId: string): () => void;
  /** Removes a closed or already-opened tab from the queue and cancels it if in flight. */
  remove(tabId: string): void;
  /** Updates a queued or in-flight tab id when a restored alias resolves to a canonical id. */
  rekey(oldId: string, newId: string): void;
  /** Cancels all pending and in-flight warming work and unsubscribes from host pressure. */
  cancel(): void;
  /** Remaining queued tab ids (for tests and diagnostics). */
  pending(): string[];
  /** Whether warming is currently paused due to elevated host pressure. */
  isPaused(): boolean;
}

export function createBackgroundWarmingController(
  deps: BackgroundWarmingDeps,
): BackgroundWarmingController {
  const pressureStore = deps.pressure ?? hostPressure;
  const scheduleIdle = deps.scheduleIdle ?? defaultScheduleIdle;
  const startDelayMs = deps.startDelayMs ?? WARM_START_DELAY_MS;
  const stepGapMs = deps.stepGapMs ?? WARM_STEP_GAP_MS;

  let runEpoch = 0;
  let queue: string[] = [];
  let inFlightId: string | null = null;
  let inFlightCancelled = false;
  let activatingCount = 0;
  let cancelTimer: (() => void) | null = null;
  let unsubPressure: (() => void) | null = null;
  let currentPressure: PressureInput = get(pressureStore);

  function clearTimer(): void {
    if (cancelTimer !== null) {
      cancelTimer();
      cancelTimer = null;
    }
  }

  function detachPressure(): void {
    if (unsubPressure !== null) {
      unsubPressure();
      unsubPressure = null;
    }
  }

  function maybeCleanup(): void {
    if (queue.length === 0 && inFlightId === null) {
      clearTimer();
      detachPressure();
    }
  }

  function armNext(delayMs: number): void {
    if (cancelTimer !== null || inFlightId !== null) return;
    if (queue.length === 0) {
      detachPressure();
      return;
    }
    if (activatingCount > 0 || isPressurePaused(currentPressure)) return;
    const epoch = runEpoch;
    cancelTimer = scheduleIdle(() => {
      cancelTimer = null;
      if (epoch !== runEpoch) return;
      void runStep(epoch);
    }, delayMs);
  }

  async function runStep(epoch: number): Promise<void> {
    if (epoch !== runEpoch || inFlightId !== null || activatingCount > 0) return;
    if (isPressurePaused(currentPressure)) return;
    const nextId = queue.shift();
    if (!nextId) {
      maybeCleanup();
      return;
    }
    inFlightId = nextId;
    inFlightCancelled = false;
    const guard: WarmStepGuard = {
      isCancelled: () => epoch !== runEpoch || inFlightCancelled,
      isPausedByPressure: () => isPressurePaused(currentPressure),
      isPreempted: () => activatingCount > 0,
    };
    let result: WarmStepResult = "done";
    try {
      result = await deps.warmTab(nextId, guard);
    } catch {
      result = "done";
    } finally {
      if (epoch === runEpoch && inFlightId !== null) {
        const settledId = inFlightId;
        const wasCancelled = inFlightCancelled;
        inFlightId = null;
        inFlightCancelled = false;
        if (result === "paused" && !wasCancelled && !queue.includes(settledId)) {
          queue.unshift(settledId);
        }
        if (queue.length > 0) {
          armNext(stepGapMs);
        } else {
          maybeCleanup();
        }
      }
    }
  }

  function ensurePressureSubscription(epoch: number): void {
    if (unsubPressure !== null) return;
    let initial = true;
    unsubPressure = pressureStore.subscribe((value) => {
      currentPressure = value;
      if (initial || epoch !== runEpoch) return;
      if (isPressurePaused(value)) {
        clearTimer();
        return;
      }
      if (queue.length > 0 && inFlightId === null && activatingCount === 0) {
        armNext(stepGapMs);
      }
    });
    initial = false;
  }

  function cancel(): void {
    runEpoch += 1;
    queue = [];
    inFlightId = null;
    inFlightCancelled = true;
    clearTimer();
    detachPressure();
  }

  function schedule(tabIds: readonly string[]): void {
    cancel();
    if (tabIds.length === 0) return;
    const epoch = runEpoch;
    queue = [...tabIds];
    currentPressure = get(pressureStore);
    ensurePressureSubscription(epoch);
    armNext(startDelayMs);
  }

  function remove(tabId: string): void {
    if (queue.length > 0) {
      queue = queue.filter((id) => id !== tabId);
    }
    if (inFlightId === tabId) {
      inFlightCancelled = true;
    }
    maybeCleanup();
  }

  function rekey(oldId: string, newId: string): void {
    if (oldId === newId) return;
    if (queue.length > 0) {
      const seen = new Set<string>();
      const nextQueue: string[] = [];
      for (const item of queue) {
        const mapped = item === oldId ? newId : item;
        if (seen.has(mapped)) continue;
        seen.add(mapped);
        nextQueue.push(mapped);
      }
      queue = nextQueue;
    }
    if (inFlightId === oldId) {
      inFlightId = newId;
      if (queue.length > 0) {
        queue = queue.filter((id) => id !== newId);
      }
    }
  }

  function preempt(tabId: string): () => void {
    remove(tabId);
    clearTimer();
    activatingCount += 1;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      activatingCount = Math.max(0, activatingCount - 1);
      if (activatingCount === 0 && queue.length > 0) {
        armNext(stepGapMs);
      }
    };
  }

  return {
    schedule,
    preempt,
    remove,
    rekey,
    cancel,
    pending: () => [...queue],
    isPaused: () => isPressurePaused(currentPressure),
  };
}
