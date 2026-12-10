/**
 * Shared, reference-counted, event-driven store of all live (checkout-holding)
 * agent runs and their pending provider decision counts.
 *
 * Replaces per-view 1,500 ms `createBoardAgents()` polling loops across
 * `TaskBoard.svelte`, `AgentsView.svelte`, and `TaskAgentPanel.svelte` with:
 * - One reference-counted subscription to `workbench-changed` (`subscribeWorkbenchChanges`),
 *   paced via `createLiveLoader` so bursts coalesce into at most one `runs.live_snapshot` IPC.
 * - One slow foreground reconciliation timer (`RECONCILE_POLL_MS`) while live runs exist.
 * - One local expiry timer for `prepared` runs so `runHoldsCheckout` flips on time without IPC.
 * - Moderate fallback polling (`FALLBACK_POLL_MS`) if `workbench-changed` is unavailable.
 * - `createBusyGrace` so transient `busy` errors keep the last good snapshot during the grace window.
 */

import { writable, type Readable } from "svelte/store";
import type { BoardAgents } from "./boardAgents";
import { createBusyGrace } from "./busyGrace";
import {
  explainError,
  readLiveRunsSnapshot,
  subscribeWorkbenchChanges,
  type LiveRunsSnapshot,
} from "./client";
import type { WorkbenchSubscriber } from "./changes";
import { createLiveLoader, LIVE_MIN_GAP_MS, LIVE_RETRY_MAX_MS } from "./liveLoader";
import { nextTaskRunPollDelay } from "./runPoll";
import { runHoldsCheckout } from "./taskHandoff";
import { bindForegroundChanges, readBackgroundDocument } from "../runtime/foreground";
import { readEventLoopDelay } from "../runtime/loadCadence";

/** Slow foreground reconciliation period while live runs exist and push events are healthy. */
export const RECONCILE_POLL_MS = 20_000;

/** Moderate foreground fallback period when `workbench-changed` is unavailable. */
export const FALLBACK_POLL_MS = 5_000;

/** Burst coalesce delay for `workbench-changed` events before reading a snapshot. */
export const LIVE_RUNS_DELAY_MS = 150;

export type { BoardAgents };

export interface LiveRunsDeps {
  readSnapshot: () => Promise<LiveRunsSnapshot>;
  subscribeChanges: (subscriber: WorkbenchSubscriber) => () => void;
  bindForeground: (onChange: () => void) => () => void;
  clock: () => number;
  background: () => boolean;
  lag: () => number;
  setTimer: (run: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer: (handle: ReturnType<typeof setTimeout>) => void;
  delayMs: number;
  minGapMs: number;
}

const DEFAULTS: LiveRunsDeps = {
  readSnapshot: readLiveRunsSnapshot,
  subscribeChanges: subscribeWorkbenchChanges,
  bindForeground: (onChange) =>
    typeof document === "undefined"
      ? () => {}
      : bindForegroundChanges(document, typeof window === "undefined" ? null : window, onChange),
  clock: () => Date.now(),
  background: readBackgroundDocument,
  lag: readEventLoopDelay,
  setTimer: (run, ms) => setTimeout(run, ms),
  clearTimer: (handle) => clearTimeout(handle),
  delayMs: LIVE_RUNS_DELAY_MS,
  minGapMs: LIVE_MIN_GAP_MS,
};

const EMPTY: BoardAgents = Object.freeze({
  runs: [],
  complete: true,
  pending: new Map(),
  readAt: null,
  error: null,
});

export interface LiveRunsStore extends Readable<BoardAgents> {
  /** Acquires the shared store; starts watching on 0 -> 1, stops on 1 -> 0. */
  acquire(): () => void;
  /** Explicit immediate refresh, coalesced with any read in flight. */
  refresh(): Promise<void>;
  /** Foreground state changed; refreshes on return or pauses polling in background. */
  wake(): void;
}

export function createLiveRunsStore(overrides: Partial<LiveRunsDeps> = {}): LiveRunsStore {
  const deps: LiveRunsDeps = { ...DEFAULTS, ...overrides };
  const store = writable<BoardAgents>(EMPTY);
  let state: BoardAgents = EMPTY;
  let refCount = 0;
  let eventsUnavailable = false;
  let unsubChanges: (() => void) | null = null;
  let unsubForeground: (() => void) | null = null;
  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  let expiryTimer: ReturnType<typeof setTimeout> | null = null;
  const grace = createBusyGrace(deps.clock);

  function clearPoll() {
    if (pollTimer !== null) {
      deps.clearTimer(pollTimer);
      pollTimer = null;
    }
  }

  function clearExpiry() {
    if (expiryTimer !== null) {
      deps.clearTimer(expiryTimer);
      expiryTimer = null;
    }
  }

  function schedulePoll() {
    clearPoll();
    if (refCount === 0) return;
    const baseMs = eventsUnavailable ? FALLBACK_POLL_MS : RECONCILE_POLL_MS;
    const shouldPoll = eventsUnavailable || state.runs.length > 0;
    const delay = nextTaskRunPollDelay({
      baseMs,
      lagMs: deps.lag(),
      background: deps.background(),
      live: shouldPoll,
      active: true,
    });
    if (delay === null) return;
    pollTimer = deps.setTimer(() => {
      pollTimer = null;
      void loader.load();
    }, delay);
  }

  function pruneExpiredPrepared() {
    if (refCount === 0) return;
    const now = deps.clock();
    const nextRuns = state.runs.filter((run) => runHoldsCheckout(run, now));
    const liveIds = new Set(nextRuns.map((run) => run.id));
    const nextPending = new Map([...state.pending.entries()].filter(([runId]) => liveIds.has(runId)));
    state = { ...state, runs: nextRuns, pending: nextPending, readAt: now };
    store.set(state);
    scheduleTimers();
  }

  function scheduleExpiry() {
    clearExpiry();
    if (refCount === 0) return;
    let earliestMs = Infinity;
    for (const run of state.runs) {
      if (run.state !== "prepared") continue;
      const expiresAtMs = Number(run.expires_at) * 1000;
      if (Number.isFinite(expiresAtMs) && expiresAtMs < earliestMs) {
        earliestMs = expiresAtMs;
      }
    }
    if (!Number.isFinite(earliestMs)) return;
    const waitMs = Math.max(0, earliestMs - deps.clock());
    expiryTimer = deps.setTimer(() => {
      expiryTimer = null;
      pruneExpiredPrepared();
    }, waitMs);
  }

  function scheduleTimers() {
    schedulePoll();
    scheduleExpiry();
  }

  const loader = createLiveLoader({
    canRun: () => refCount > 0,
    delayMs: deps.delayMs,
    minGapMs: deps.minGapMs,
    retry: { baseMs: deps.minGapMs, maxMs: LIVE_RETRY_MAX_MS },
    read: async (_mode, isCurrent) => {
      try {
        const snapshot = await deps.readSnapshot();
        if (!isCurrent()) return;
        const readAt = deps.clock();
        const live = snapshot.runs.filter((run) => runHoldsCheckout(run, readAt));
        const liveIds = new Set(live.map((run) => run.id));
        const pending = new Map([...snapshot.pending.entries()].filter(([runId]) => liveIds.has(runId)));
        state = { runs: live, complete: snapshot.complete, pending, readAt, error: null };
        grace.succeeded();
        store.set(state);
        scheduleTimers();
      } catch (cause) {
        if (!isCurrent()) return;
        if (grace.failed(cause)) {
          scheduleTimers();
          return "failed";
        }
        state = { ...EMPTY, error: explainError(cause) };
        store.set(state);
        clearExpiry();
        if (eventsUnavailable) schedulePoll();
        else clearPoll();
      }
    },
    onError: () => {},
  });

  function wake() {
    if (refCount === 0) return;
    if (deps.background()) {
      clearPoll();
      return;
    }
    void loader.load();
  }

  function start() {
    eventsUnavailable = false;
    unsubChanges = deps.subscribeChanges({
      changed: () => {
        if (refCount > 0) loader.schedule();
      },
      unavailable: () => {
        if (refCount === 0) return;
        eventsUnavailable = true;
        schedulePoll();
      },
    });
    unsubForeground = deps.bindForeground(wake);
    void loader.load();
  }

  function stop() {
    eventsUnavailable = false;
    unsubChanges?.();
    unsubChanges = null;
    unsubForeground?.();
    unsubForeground = null;
    clearPoll();
    clearExpiry();
    loader.reset();
    grace.forget();
  }

  return {
    subscribe: store.subscribe,
    acquire() {
      refCount += 1;
      if (refCount === 1) start();
      let released = false;
      return () => {
        if (released) return;
        released = true;
        refCount = Math.max(0, refCount - 1);
        if (refCount === 0) stop();
      };
    },
    refresh: () => loader.load(),
    wake,
  };
}

/** Singleton shared live-runs store used by TaskBoard, AgentsView, and TaskAgentPanel. */
export const liveRunsStore = createLiveRunsStore();
