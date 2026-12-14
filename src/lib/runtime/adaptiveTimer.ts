/**
 * Adaptive timer: runs a callback on a cadence that stretches under load and
 * stops while the page is in the background.
 */

import {
  addForegroundListener,
  BLUR_GRACE_MS,
  readBackgroundDocument,
  readHiddenDocument,
  removeForegroundListener,
} from "./foreground";
import { decideCadence, LAG_HARD_MS, LAG_STRETCH_MS, readEventLoopDelay } from "./loadCadence";

export interface AdaptiveHost {
  setTimeout(handler: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
  /** True while background work should stop. */
  isHidden(): boolean;
  /**
   * Optional monotonic/wall clock in milliseconds for overdue detection on
   * custom hosts. Defaults to `Date.now()` on the browser host; when omitted
   * on a custom host, rejoin cannot assume `Date.now()` tracks the host's
   * virtual clock.
   */
  now?: () => number;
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
  const readNow = host.now ?? (isDefaultBrowserHost ? () => Date.now() : null);
  const useStaggeredRejoin = isDefaultBrowserHost || host.now !== undefined;
  let drainHandle: unknown = null;
  let blurGraceHandle: unknown = null;
  let bound = false;

  const cancelBlurGrace = () => {
    if (blurGraceHandle !== null) {
      host.clearTimeout(blurGraceHandle);
      blurGraceHandle = null;
    }
  };

  const isEffectivelyHidden = () => (blurGraceHandle !== null ? readHiddenDocument() : host.isHidden());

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
    if (entry.disposed || entry.handle !== null || entry.queued || isEffectivelyHidden()) return;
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
      if (entry.disposed || isEffectivelyHidden()) return;
      try {
        entry.tick();
      } finally {
        entry.lastTickAt = readNow ? readNow() : null;
        if (!entry.disposed && !isEffectivelyHidden()) arm(entry);
      }
    }, delayMs);
  };

  const scheduleDrain = () => {
    if (drainHandle !== null || rejoinQueue.length === 0 || isEffectivelyHidden()) return;
    const { delayMs } = sliceLimitsForLag(readEventLoopDelay());
    drainHandle = host.setTimeout(() => {
      drainHandle = null;
      if (isEffectivelyHidden()) {
        clearDrain();
        return;
      }
      const { maxTimers } = sliceLimitsForLag(readEventLoopDelay());
      const sliceStart = readNow ? readNow() : Date.now();
      let ran = 0;
      try {
        while (rejoinQueue.length > 0 && ran < maxTimers) {
          if (ran > 0 && (readNow ? readNow() : Date.now()) - sliceStart >= REJOIN_SLICE_BUDGET_MS) break;
          if (isEffectivelyHidden()) {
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
            entry.lastTickAt = readNow ? readNow() : null;
            if (!entry.disposed && !isEffectivelyHidden()) arm(entry);
          }
        }
      } finally {
        if (rejoinQueue.length > 0 && !isEffectivelyHidden()) scheduleDrain();
      }
    }, delayMs);
  };

  const onForeground = () => {
    if (entries.size === 0) return;
    if (isEffectivelyHidden()) {
      clearDrain();
      for (const entry of entries) clearEntryHandle(entry);
      return;
    }
    if (!useStaggeredRejoin) {
      for (const entry of entries) {
        if (entry.disposed || entry.handle !== null || entry.queued) continue;
        const decision = decideCadence({
          baseMs: entry.baseMs,
          maxMs: entry.maxMs,
          lagMs: entry.readLag(),
          paused: false,
        });
        if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) continue;
        try {
          entry.tick();
        } finally {
          if (!entry.disposed && !isEffectivelyHidden()) arm(entry);
        }
      }
      return;
    }
    const now = readNow!();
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

  const onVisibilityChange = () => {
    if (readHiddenDocument()) cancelBlurGrace();
    onForeground();
  };

  const onFocus = () => {
    cancelBlurGrace();
    onForeground();
  };

  const onBlur = () => {
    if (entries.size === 0) return;
    if (readHiddenDocument()) {
      cancelBlurGrace();
      clearDrain();
      for (const entry of entries) clearEntryHandle(entry);
      return;
    }
    // Keep active timers intact during a brief unfocused-but-visible blur so
    // transient Cmd+Tab / OS popup flickers do not tear down and re-arm every
    // active timer. Hidden-document transitions stay immediate.
    if (blurGraceHandle === null) {
      blurGraceHandle = host.setTimeout(() => {
        blurGraceHandle = null;
        if (host.isHidden()) {
          clearDrain();
          for (const entry of entries) clearEntryHandle(entry);
        }
      }, BLUR_GRACE_MS);
    }
  };

  const bind = () => {
    if (bound) return;
    bound = true;
    if (isDefaultBrowserHost) {
      if (typeof document !== "undefined") {
        const frame = typeof window === "undefined" ? null : window;
        addForegroundListener(document, frame, "visibilitychange", onVisibilityChange);
        addForegroundListener(document, frame, "focus", onFocus);
        addForegroundListener(document, frame, "blur", onBlur);
      }
    } else {
      host.addEventListener("visibilitychange", onForeground);
      host.addEventListener("focus", onForeground);
      host.addEventListener("blur", onForeground);
    }
  };

  const unbind = () => {
    if (!bound) return;
    bound = false;
    cancelBlurGrace();
    clearDrain();
    if (isDefaultBrowserHost) {
      removeForegroundListener("visibilitychange", onVisibilityChange);
      removeForegroundListener("focus", onFocus);
      removeForegroundListener("blur", onBlur);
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
      if (!isEffectivelyHidden()) {
        entry.lastTickAt = readNow ? readNow() : null;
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
