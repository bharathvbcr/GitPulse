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
  /** Clock in milliseconds used to measure elapsed time across blur/focus cycles. Defaults to `Date.now`. */
  now?: () => number;
  /**
   * Maximum stagger jitter in milliseconds for overdue focus-return catch-up.
   * Defaults to `Math.min(250, Math.floor(baseMs * 0.1))`.
   */
  focusJitterMs?: number;
}

function createPerTimerAdaptiveLoop(
  tick: () => void,
  baseMs: number,
  host: AdaptiveHost,
  options: AdaptiveTimerOptions = {},
): () => void {
  const readLag = options.readLag ?? readEventLoopDelay;
  const now = options.now ?? Date.now;
  let handle: unknown = null;
  let lastTickAt: number | null = null;
  let disposed = false;

  const clear = () => {
    if (handle === null) return;
    host.clearTimeout(handle);
    handle = null;
  };

  const resolveDecision = () =>
    decideCadence({
      baseMs,
      maxMs: options.maxMs,
      lagMs: readLag(),
      paused: false,
    });

  const scheduleTick = (delayMs: number) => {
    if (disposed || handle !== null || host.isHidden()) return;
    if (!Number.isFinite(delayMs) || delayMs <= 0) return;
    handle = host.setTimeout(() => {
      handle = null;
      if (disposed || host.isHidden()) return;
      lastTickAt = now();
      try {
        tick();
      } finally {
        if (!disposed) arm();
      }
    }, delayMs);
  };

  const arm = () => {
    if (disposed || handle !== null || host.isHidden()) return;
    const decision = resolveDecision();
    // A refused decision must not become a zero-delay timeout. Those spin.
    if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) return;
    if (lastTickAt === null) lastTickAt = now();
    scheduleTick(decision.delayMs);
  };

  const onForeground = () => {
    if (disposed) return;
    if (host.isHidden()) {
      clear();
      return;
    }
    // A focus event that arrives while the timer is already armed must
    // not catch up a second time.
    if (handle !== null) return;
    const decision = resolveDecision();
    if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) return;
    if (lastTickAt !== null) {
      const rawElapsed = now() - lastTickAt;
      const elapsed = Number.isFinite(rawElapsed) ? Math.max(0, rawElapsed) : 0;
      if (elapsed < decision.delayMs) {
        scheduleTick(Math.max(1, decision.delayMs - elapsed));
        return;
      }
    }
    // Overdue (or started hidden with no prior tick): stagger catch-up
    // asynchronously instead of firing synchronously inside the focus event.
    const maxJitter =
      options.focusJitterMs !== undefined
        ? Number.isFinite(options.focusJitterMs) && options.focusJitterMs >= 0
          ? options.focusJitterMs
          : 0
        : Math.min(250, Math.floor(baseMs * 0.1));
    const jitter = maxJitter > 0 ? Math.floor(Math.random() * (maxJitter + 1)) : 0;
    scheduleTick(Math.max(1, jitter));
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
 * Each timer runs its own loop (`createPerTimerAdaptiveLoop`) on the host it is
 * given; on the browser host, foreground DOM events are multiplexed through the
 * shared dispatcher in `foreground.ts` and focus wakeups are elapsed-gated and
 * staggered asynchronously.
 */
export function createAdaptiveTimer(
  tick: () => void,
  baseMs: number,
  host: AdaptiveHost | null = browserAdaptiveHost(),
  options: AdaptiveTimerOptions = {},
): () => void {
  if (!host) return () => {};
  return createPerTimerAdaptiveLoop(tick, baseMs, host, options);
}
