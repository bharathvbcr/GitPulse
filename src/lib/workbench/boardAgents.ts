/**
 * Which tasks on the board have agents working on them, and whether any of
 * those agents needs the reader.
 *
 * The task sheet's Agents pane says this for one task (`TaskAgentPanel`). The
 * board says it for all of them, from the same reads and the same judgement
 * (`taskSessions.ts::taskAgentSummaries` over `monitorAttempt`), so a card
 * that says "needs you" opens on a pane that says the same.
 *
 * One read per holding state across every task (`listAllLiveRuns`), then the
 * pending requests of each managed attempt with a live session. It polls only
 * while some attempt holds a checkout and the window is in front; otherwise a
 * store write (`workbench-changed`) or the window coming forward wakes it.
 */

import { writable, type Readable } from "svelte/store";
import { explainError, listAllLiveRuns, listPendingDecisions, subscribeWorkbenchChanges, type TaskRun, type WorkbenchSubscriber } from "./client";
import { createBusyGrace } from "./busyGrace";
import { createLiveLoader, LIVE_MIN_GAP_MS } from "./liveLoader";
import { readPendingRequests, type PendingRequests } from "./taskSessions";
import { runHoldsCheckout } from "./taskHandoff";
import { TASK_RUN_FALLBACK_POLL_MS, TASK_RUN_POLL_MS, nextTaskRunPollDelay } from "./runPoll";
import { readEventLoopDelay } from "../runtime/loadCadence";
import { bindForegroundChanges, readBackgroundDocument } from "../runtime/foreground";

export interface BoardAgents {
  /** Attempts holding a checkout as of `readAt`. */
  runs: readonly TaskRun[];
  /** False when a state had more than one page: every count is a floor. */
  complete: boolean;
  pending: ReadonlyMap<string, PendingRequests>;
  /** The instant the runs were judged against; null before the first read. */
  readAt: number | null;
  /**
   * Why the last read failed. The runs are then cleared rather than kept:
   * a card still marked from an old read would claim an agent nobody checked.
   * The one exception is the host refusing the read as busy: that says the
   * store is loaded, not that the marks are wrong, so the last reading is
   * kept for a bounded grace (`busyGrace.ts`) and `error` stays null.
   */
  error: string | null;
}

export interface BoardAgentsDeps {
  listRuns: () => Promise<{ runs: TaskRun[]; complete: boolean }>;
  listPending: (runId: string) => Promise<{ items: readonly { state: string; actionable: boolean }[]; has_more: boolean }>;
  subscribeChanges: (subscriber: WorkbenchSubscriber) => () => void;
  bindForeground: (onChange: () => void) => () => void;
  clock: () => number;
  background: () => boolean;
  lag: () => number;
  setTimer: (run: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer: (handle: ReturnType<typeof setTimeout>) => void;
}

const DEFAULTS: BoardAgentsDeps = {
  listRuns: listAllLiveRuns,
  listPending: listPendingDecisions,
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
};

const EMPTY: BoardAgents = Object.freeze({ runs: [], complete: true, pending: new Map(), readAt: null, error: null });
/** Maximum safe 32-bit signed timeout delay in JS engines. */
const MAX_TIMER_MS = 2_147_483_647;

export interface BoardAgentsWatch extends Readable<BoardAgents> {
  /** Reads now and keeps reading while anything is live. Idempotent. */
  start(): void;
  /** Stops reading; a read in flight is discarded. */
  stop(): void;
  /** Something changed (a store write): read again, coalesced with any read in flight. */
  refresh(): Promise<void>;
  /** The window came forward or went back. */
  wake(): void;
}

function createBoardAgentsInstance(overrides: Partial<BoardAgentsDeps> = {}): BoardAgentsWatch {
  const deps: BoardAgentsDeps = { ...DEFAULTS, ...overrides };
  const store = writable<BoardAgents>(EMPTY);
  let state: BoardAgents = EMPTY;
  let started = false;
  let changesUnavailable = false;
  let unsubChanges: (() => void) | null = null;
  let unbindForeground: (() => void) | null = null;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let expiryTimer: ReturnType<typeof setTimeout> | null = null;
  const grace = createBusyGrace(deps.clock);

  const clearFallback = () => {
    if (fallbackTimer !== null) {
      deps.clearTimer(fallbackTimer);
      fallbackTimer = null;
    }
  };

  const clearExpiry = () => {
    if (expiryTimer !== null) {
      deps.clearTimer(expiryTimer);
      expiryTimer = null;
    }
  };

  function scheduleFallback() {
    clearFallback();
    if (!started) return;
    const delay = nextTaskRunPollDelay({
      baseMs: changesUnavailable ? TASK_RUN_FALLBACK_POLL_MS : TASK_RUN_POLL_MS,
      lagMs: deps.lag(),
      background: deps.background(),
      live: state.runs.length > 0,
      active: true,
    });
    if (delay === null) return;
    fallbackTimer = deps.setTimer(() => {
      fallbackTimer = null;
      void loader.load();
    }, delay);
  }

  function scheduleExpiry() {
    clearExpiry();
    if (!started || deps.background()) return;
    let earliestMs = Number.POSITIVE_INFINITY;
    for (const run of state.runs) {
      if (run.state !== "prepared") continue;
      const expiresMs = Number(run.expires_at) * 1000;
      if (Number.isFinite(expiresMs) && expiresMs < earliestMs) earliestMs = expiresMs;
    }
    if (!Number.isFinite(earliestMs)) return;
    const waitMs = Math.min(MAX_TIMER_MS, Math.max(0, earliestMs - deps.clock()));
    expiryTimer = deps.setTimer(() => {
      expiryTimer = null;
      if (!started) return;
      const now = deps.clock();
      const remaining = state.runs.filter((run) => runHoldsCheckout(run, now));
      if (remaining.length !== state.runs.length) {
        const liveIds = new Set(remaining.map((run) => run.id));
        const pending = new Map([...state.pending].filter(([id]) => liveIds.has(id)));
        state = { ...state, runs: remaining, pending, readAt: now };
        store.set(state);
        scheduleFallback();
      }
      scheduleExpiry();
    }, waitMs);
  }

  async function readOnce(isCurrent: () => boolean): Promise<void> {
    try {
      const { runs, complete } = await deps.listRuns();
      const readAt = deps.clock();
      const live = runs.filter((run) => runHoldsCheckout(run, readAt));
      const pending = await readPendingRequests(live, deps.listPending);
      if (!isCurrent()) return;
      state = { runs: live, complete, pending, readAt, error: null };
      grace.succeeded();
    } catch (cause) {
      if (!isCurrent()) return;
      if (grace.failed(cause)) return;
      state = { ...EMPTY, error: explainError(cause) };
    } finally {
      if (isCurrent() && started) {
        scheduleFallback();
        scheduleExpiry();
      }
    }
    store.set(state);
  }

  const loader = createLiveLoader({
    canRun: () => started,
    read: async (_mode, isCurrent) => {
      await readOnce(isCurrent);
    },
    onError: () => {},
    delayMs: 200,
    minGapMs: LIVE_MIN_GAP_MS,
  });

  function wake() {
    if (!started) return;
    if (deps.background()) {
      clearFallback();
      clearExpiry();
      return;
    }
    void loader.load();
  }

  return {
    subscribe: store.subscribe,
    start() {
      if (started) return;
      started = true;
      changesUnavailable = false;
      unsubChanges = deps.subscribeChanges({
        changed: () => {
          if (!started || deps.background()) return;
          loader.schedule();
        },
        unavailable: () => {
          if (!started) return;
          changesUnavailable = true;
          scheduleFallback();
        },
      });
      unbindForeground = deps.bindForeground(wake);
      void loader.load();
    },
    stop() {
      if (!started) return;
      started = false;
      changesUnavailable = false;
      unsubChanges?.();
      unsubChanges = null;
      unbindForeground?.();
      unbindForeground = null;
      loader.reset();
      grace.forget();
      clearFallback();
      clearExpiry();
    },
    refresh() {
      return loader.load();
    },
    wake,
  };
}

/**
 * Creates a reference-counted singleton factory over `BoardAgentsWatch`.
 * Each consumer receives a handle whose `start()` and `stop()` are idempotent;
 * the underlying watch starts when the first consumer starts and stops only
 * when the last active consumer stops.
 */
export function createSharedBoardAgents(
  factory: () => BoardAgentsWatch = () => createBoardAgentsInstance(),
): () => BoardAgentsWatch {
  let instance: BoardAgentsWatch | null = null;
  let activeConsumers = 0;

  function ensure(): BoardAgentsWatch {
    if (!instance) instance = factory();
    return instance;
  }

  return function acquire(): BoardAgentsWatch {
    let consumerActive = false;
    return {
      subscribe(run, invalidate) {
        return ensure().subscribe(run, invalidate);
      },
      start() {
        if (consumerActive) return;
        consumerActive = true;
        activeConsumers += 1;
        if (activeConsumers === 1) ensure().start();
      },
      stop() {
        if (!consumerActive) return;
        consumerActive = false;
        activeConsumers = Math.max(0, activeConsumers - 1);
        if (activeConsumers === 0) instance?.stop();
      },
      refresh() {
        return ensure().refresh();
      },
      wake() {
        ensure().wake();
      },
    };
  };
}

/**
 * Shared reference-counted live-runs store used by `TaskBoard.svelte`,
 * `AgentsView.svelte`, and `TaskAgentPanel.svelte`.
 */
export const acquireBoardAgents: () => BoardAgentsWatch = createSharedBoardAgents(() => createBoardAgentsInstance());

/**
 * Returns a reference-counted handle to the shared live-runs store when called
 * without overrides, or an isolated instance when custom `overrides` are passed
 * (e.g. in unit tests).
 */
export function createBoardAgents(overrides?: Partial<BoardAgentsDeps>): BoardAgentsWatch {
  if (!overrides || Object.keys(overrides).length === 0) {
    return acquireBoardAgents();
  }
  return createBoardAgentsInstance(overrides);
}
