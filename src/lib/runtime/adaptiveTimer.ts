/**
 * Adaptive timer: runs a callback on a cadence that stretches under load and
 * stops while the page is in the background.
 */

import {
  addForegroundListener,
  readBackgroundDocument,
  removeForegroundListener,
} from "./foreground";
import { decideCadence, readEventLoopDelay } from "./loadCadence";

export interface AdaptiveHost {
  setTimeout(handler: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
  /** True while background work should stop. */
  isHidden(): boolean;
}

/** The real browser host. A DOM-free caller gets null and the timer no-ops. */
export function browserAdaptiveHost(): AdaptiveHost | null {
  if (typeof window === "undefined" || typeof document === "undefined") return null;
  return {
    setTimeout: (handler, ms) => window.setTimeout(handler, ms),
    clearTimeout: (handle) => window.clearTimeout(handle as number),
    addEventListener: (type, listener) => addForegroundListener(document, window, type, listener),
    removeEventListener: (type, listener) => removeForegroundListener(type, listener),
    isHidden: () => readBackgroundDocument(),
  };
}

export interface AdaptiveTimerOptions {
  maxMs?: number;
  /** Defaults to the process-wide sample the responsiveness probe writes. */
  readLag?: () => number;
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    value !== null &&
    (typeof value === "object" || typeof value === "function") &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

function createPerTimerAdaptiveLoop(
  tick: () => unknown,
  baseMs: number,
  host: AdaptiveHost,
  options: AdaptiveTimerOptions = {},
): () => void {
  const readLag = options.readLag ?? readEventLoopDelay;
  let handle: unknown = null;
  let disposed = false;
  let inFlight = false;

  const clear = () => {
    if (handle === null) return;
    host.clearTimeout(handle);
    handle = null;
  };

  const arm = () => {
    if (disposed || inFlight || handle !== null || host.isHidden()) return;
    const decision = decideCadence({
      baseMs,
      maxMs: options.maxMs,
      lagMs: readLag(),
      paused: false,
    });
    // A refused decision must not become a zero-delay timeout. Those spin.
    if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) return;
    handle = host.setTimeout(() => {
      handle = null;
      if (disposed || host.isHidden()) return;
      runTick();
    }, decision.delayMs);
  };

  const runTick = () => {
    if (disposed || inFlight) return;
    inFlight = true;
    let asyncInFlight = false;
    try {
      const result = tick();
      if (isPromiseLike(result)) {
        asyncInFlight = true;
        // Catch before `.finally()` so a rejected async poll never surfaces as an
        // unhandled rejection, while still clearing `inFlight` and re-arming.
        Promise.resolve(result)
          .catch(() => {})
          .finally(() => {
            inFlight = false;
            if (!disposed) arm();
          });
      }
    } finally {
      if (!asyncInFlight) {
        inFlight = false;
        if (!disposed) arm();
      }
    }
  };

  const onForeground = () => {
    if (disposed) return;
    if (host.isHidden()) {
      clear();
      return;
    }
    // Hide clears the handle, so the show or focus that follows still ticks
    // once. A focus event that arrives while the timer is already armed or an
    // async tick is still in flight must not catch up a second time.
    if (handle !== null || inFlight) return;
    runTick();
  };

  if (!host.isHidden()) arm();
  host.addEventListener("visibilitychange", onForeground);
  host.addEventListener("focus", onForeground);
  host.addEventListener("blur", onForeground);
  return () => {
    disposed = true;
    clear();
    host.removeEventListener("visibilitychange", onForeground);
    host.removeEventListener("focus", onForeground);
    host.removeEventListener("blur", onForeground);
  };
}

/**
 * Runs `tick` on a cadence that stretches under load and stops in the background.
 * When `tick` returns a PromiseLike, the next timeout is deferred until it
 * settles and foreground returns do not stack a second in-flight call.
 * Each timer runs its own loop (`createPerTimerAdaptiveLoop`) on the host it is
 * given; there is no shared dispatcher.
 */
export function createAdaptiveTimer(
  tick: () => unknown,
  baseMs: number,
  host: AdaptiveHost | null = browserAdaptiveHost(),
  options: AdaptiveTimerOptions = {},
): () => void {
  if (!host) return () => {};
  return createPerTimerAdaptiveLoop(tick, baseMs, host, options);
}
