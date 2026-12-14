/**
 * Adaptive timer: runs a callback on a cadence that stretches under load and
 * stops while the page is in the background.
 */

import {
  addForegroundListener,
  createForegroundBinding,
  readBackgroundDocument,
  removeForegroundListener,
  type ForegroundBinding,
} from "./foreground";
import { decideCadence, LAG_HARD_MS, LAG_STRETCH_MS, readEventLoopDelay } from "./loadCadence";

export interface AdaptiveHost {
  setTimeout(handler: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
  /** True while background work should stop. */
  isHidden(): boolean;
}

/** Maximum overdue timers executed in one staggered focus-rejoin slice when quiet. */
export const REJOIN_SLICE_MAX_TIMERS = 4;
/** Maximum wall-clock milliseconds spent per staggered focus-rejoin slice. */
export const REJOIN_SLICE_BUDGET_MS = 8;
/** Delay between staggered rejoin macrotask slices when quiet (positive to avoid zero-delay spin). */
export const REJOIN_SLICE_DELAY_MS = 16;

let cachedBrowserDoc: Document | null = null;
let cachedBrowserWin: Window | null = null;
let cachedBrowserHost: AdaptiveHost | null = null;

/** The real browser host. A DOM-free caller gets null and the timer no-ops. */
export function browserAdaptiveHost(): AdaptiveHost | null {
  if (typeof window === "undefined" || typeof document === "undefined") return null;
  if (cachedBrowserHost && cachedBrowserDoc === document && cachedBrowserWin === window) {
    return cachedBrowserHost;
  }
  cachedBrowserDoc = document;
  cachedBrowserWin = window;
  cachedBrowserHost = {
    setTimeout: (handler, ms) => window.setTimeout(handler, ms),
    clearTimeout: (handle) => window.clearTimeout(handle as number),
    addEventListener: (type, listener) => addForegroundListener(document, window, type, listener),
    removeEventListener: (type, listener) => removeForegroundListener(type, listener),
    isHidden: () => readBackgroundDocument(),
  };
  return cachedBrowserHost;
}

export interface AdaptiveTimerOptions {
  maxMs?: number;
  /** Defaults to the process-wide sample the responsiveness probe writes. */
  readLag?: () => number;
}

interface ManagedTimer {
  tick: () => void;
  baseMs: number;
  maxMs?: number;
  readLag: () => number;
  handle: unknown;
  /** Timestamp of last tick (or registration when visible); null when registered while hidden. */
  lastTickAt: number | null;
  queued: boolean;
  disposed: boolean;
}

interface HostCoordinator {
  add(entry: ManagedTimer): void;
  remove(entry: ManagedTimer): void;
}

const coordinators = new WeakMap<AdaptiveHost, HostCoordinator>();

function sliceLimitsForLag(lagMs: number): { maxTimers: number; delayMs: number } {
  if (!Number.isFinite(lagMs) || lagMs < 0 || lagMs >= LAG_HARD_MS) {
    return { maxTimers: 1, delayMs: REJOIN_SLICE_DELAY_MS * 4 };
  }
  if (lagMs >= LAG_STRETCH_MS) {
    return { maxTimers: 2, delayMs: REJOIN_SLICE_DELAY_MS * 2 };
  }
  return { maxTimers: REJOIN_SLICE_MAX_TIMERS, delayMs: REJOIN_SLICE_DELAY_MS };
}

function createHostCoordinator(host: AdaptiveHost, isDefaultBrowserHost: boolean): HostCoordinator {
  const entries = new Set<ManagedTimer>();
  const rejoinQueue: ManagedTimer[] = [];
  let drainHandle: unknown = null;
  let bound = false;
  let foregroundBinding: ForegroundBinding | null = null;

  const clearEntryHandle = (entry: ManagedTimer) => {
    if (entry.handle === null) return;
    host.clearTimeout(entry.handle);
    entry.handle = null;
  };

  const clearDrain = () => {
    if (drainHandle !== null) {
      host.clearTimeout(drainHandle);
      drainHandle = null;
    }
    for (const entry of rejoinQueue) entry.queued = false;
    rejoinQueue.length = 0;
  };

  const arm = (entry: ManagedTimer, minRemainingMs?: number) => {
    if (entry.disposed || entry.handle !== null || entry.queued || host.isHidden()) return;
    const decision = decideCadence({
      baseMs: entry.baseMs,
      maxMs: entry.maxMs,
      lagMs: entry.readLag(),
      paused: false,
    });
    // A refused decision must not become a zero-delay timeout. Those spin.
    if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) return;
    const delayMs =
      minRemainingMs !== undefined && Number.isFinite(minRemainingMs) && minRemainingMs > 0
        ? Math.min(decision.delayMs, Math.max(1, minRemainingMs))
        : decision.delayMs;
    entry.handle = host.setTimeout(() => {
      entry.handle = null;
      if (entry.disposed || host.isHidden()) return;
      try {
        entry.tick();
      } finally {
        entry.lastTickAt = Date.now();
        if (!entry.disposed && !host.isHidden()) arm(entry);
      }
    }, delayMs);
  };

  const scheduleDrain = () => {
    if (drainHandle !== null || rejoinQueue.length === 0 || host.isHidden()) return;
    const { delayMs } = sliceLimitsForLag(readEventLoopDelay());
    drainHandle = host.setTimeout(() => {
      drainHandle = null;
      if (host.isHidden()) {
        clearDrain();
        return;
      }
      const { maxTimers } = sliceLimitsForLag(readEventLoopDelay());
      const sliceStart = Date.now();
      let ran = 0;
      try {
        while (rejoinQueue.length > 0 && ran < maxTimers) {
          if (ran > 0 && Date.now() - sliceStart >= REJOIN_SLICE_BUDGET_MS) break;
          if (host.isHidden()) {
            clearDrain();
            return;
          }
          const entry = rejoinQueue.shift()!;
          entry.queued = false;
          if (entry.disposed) continue;
          const decision = decideCadence({
            baseMs: entry.baseMs,
            maxMs: entry.maxMs,
            lagMs: entry.readLag(),
            paused: false,
          });
          if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) continue;
          ran += 1;
          try {
            entry.tick();
          } finally {
            entry.lastTickAt = Date.now();
            if (!entry.disposed && !host.isHidden()) arm(entry);
          }
        }
      } finally {
        if (rejoinQueue.length > 0 && !host.isHidden()) scheduleDrain();
      }
    }, delayMs);
  };

  const onForeground = () => {
    if (entries.size === 0) return;
    if (host.isHidden()) {
      clearDrain();
      for (const entry of entries) clearEntryHandle(entry);
      return;
    }
    const now = Date.now();
    for (const entry of entries) {
      if (entry.disposed || entry.handle !== null || entry.queued) continue;
      const decision = decideCadence({
        baseMs: entry.baseMs,
        maxMs: entry.maxMs,
        lagMs: entry.readLag(),
        paused: false,
      });
      if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) continue;
      if (entry.lastTickAt !== null) {
        const elapsed = now - entry.lastTickAt;
        if (elapsed < entry.baseMs) {
          arm(entry, Math.max(1, entry.baseMs - elapsed));
          continue;
        }
      }
      entry.queued = true;
      rejoinQueue.push(entry);
    }
    if (rejoinQueue.length > 0) scheduleDrain();
  };

  const bind = () => {
    if (bound) return;
    bound = true;
    if (isDefaultBrowserHost) {
      foregroundBinding = createForegroundBinding(onForeground);
      foregroundBinding.bind();
    } else {
      host.addEventListener("visibilitychange", onForeground);
      host.addEventListener("focus", onForeground);
      host.addEventListener("blur", onForeground);
    }
  };

  const unbind = () => {
    if (!bound) return;
    bound = false;
    clearDrain();
    if (foregroundBinding) {
      foregroundBinding.unbind();
      foregroundBinding = null;
    } else {
      host.removeEventListener("visibilitychange", onForeground);
      host.removeEventListener("focus", onForeground);
      host.removeEventListener("blur", onForeground);
    }
  };

  return {
    add(entry) {
      if (entries.size === 0) bind();
      entries.add(entry);
      if (!host.isHidden()) {
        entry.lastTickAt = Date.now();
        arm(entry);
      }
    },
    remove(entry) {
      entry.disposed = true;
      clearEntryHandle(entry);
      if (entry.queued) {
        entry.queued = false;
        const idx = rejoinQueue.indexOf(entry);
        if (idx >= 0) rejoinQueue.splice(idx, 1);
      }
      entries.delete(entry);
      if (entries.size === 0) {
        unbind();
        coordinators.delete(host);
      }
    },
  };
}

function coordinatorFor(host: AdaptiveHost): HostCoordinator {
  let coordinator = coordinators.get(host);
  if (!coordinator) {
    const isDefaultBrowserHost = host === cachedBrowserHost;
    coordinator = createHostCoordinator(host, isDefaultBrowserHost);
    coordinators.set(host, coordinator);
  }
  return coordinator;
}

/**
 * Runs `tick` on a cadence that stretches under load and stops in the background.
 * Timers on the same host share one coordinator and one foreground subscription;
 * on focus return, non-overdue timers are skipped and overdue timers drain in
 * staggered macrotask slices bounded by a per-slice budget and event-loop lag.
 */
export function createAdaptiveTimer(
  tick: () => void,
  baseMs: number,
  host: AdaptiveHost | null = browserAdaptiveHost(),
  options: AdaptiveTimerOptions = {},
): () => void {
  if (!host) return () => {};
  const coordinator = coordinatorFor(host);
  const entry: ManagedTimer = {
    tick,
    baseMs,
    maxMs: options.maxMs,
    readLag: options.readLag ?? readEventLoopDelay,
    handle: null,
    lastTickAt: null,
    queued: false,
    disposed: false,
  };
  coordinator.add(entry);
  return () => {
    if (entry.disposed) return;
    coordinator.remove(entry);
  };
}
