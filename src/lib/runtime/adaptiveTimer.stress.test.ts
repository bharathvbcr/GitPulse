import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createAdaptiveTimer,
  REJOIN_SLICE_DELAY_MS,
  REJOIN_SLICE_MAX_TIMERS,
  type AdaptiveHost,
} from "./adaptiveTimer";
import { BLUR_GRACE_MS, resetForegroundFocus } from "./foreground";
import { LAG_HARD_MS, noteEventLoopDelay, resetEventLoopDelay } from "./loadCadence";

function fakeHost(startHidden = false, options: { withClock?: boolean } = {}) {
  let hidden = startHidden;
  const listeners = new Set<() => void>();
  type Job = { handler: () => void; ms: number };
  const jobs: Job[] = [];

  const host: AdaptiveHost = {
    setTimeout(handler, ms) {
      const job = { handler, ms };
      jobs.push(job);
      return job;
    },
    clearTimeout(handle) {
      const index = jobs.indexOf(handle as Job);
      if (index >= 0) jobs.splice(index, 1);
    },
    addEventListener(_type, listener) {
      listeners.add(listener);
    },
    removeEventListener(_type, listener) {
      listeners.delete(listener);
    },
    isHidden: () => hidden,
    ...(options.withClock ? { now: () => Date.now() } : {}),
  };

  return {
    host,
    get pending() {
      return jobs.length;
    },
    delays() {
      return jobs.map((job) => job.ms);
    },
    fireNext() {
      const job = jobs.shift();
      job?.handler();
    },
    fireAll() {
      const due = jobs.splice(0, jobs.length);
      for (const job of due) job.handler();
    },
    setHidden(value: boolean) {
      hidden = value;
      for (const listener of [...listeners]) listener();
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

describe("createAdaptiveTimer", () => {
  afterEach(() => {
    resetEventLoopDelay();
    resetForegroundFocus();
  });

  it("waits one period before the first tick and keeps a single timeout", () => {
    const env = fakeHost();
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 1_000, env.host);
    expect(ticks).toBe(0);
    expect(env.delays()).toEqual([1_000]);
    env.fireNext();
    expect(ticks).toBe(1);
    expect(env.pending).toBe(1);
  });

  it("does not arm while hidden, catches up on a staggered turn on return, and skips when within baseMs", () => {
    vi.useFakeTimers();
    try {
      const env = fakeHost(true, { withClock: true });
      let ticks = 0;
      createAdaptiveTimer(() => (ticks += 1), 1_000, env.host);
      expect(env.pending).toBe(0);
      env.setHidden(false);
      // Overdue catch-up is staggered onto a macrotask slice, not synchronous.
      expect(ticks).toBe(0);
      expect(env.pending).toBe(1);
      env.fireNext();
      expect(ticks).toBe(1);
      expect(env.pending).toBe(1);
      // Hiding and returning immediately (elapsed < baseMs) skips catch-up and re-arms.
      env.setHidden(true);
      expect(env.pending).toBe(0);
      env.setHidden(false);
      expect(ticks).toBe(1);
      expect(env.pending).toBe(1);
      // Hiding and returning after >= baseMs queues one staggered catch-up.
      env.setHidden(true);
      vi.advanceTimersByTime(1_000);
      env.setHidden(false);
      expect(ticks).toBe(1);
      env.fireNext();
      expect(ticks).toBe(2);
      expect(env.pending).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("drains 30 overdue timers across multiple macrotask slices and skips timers within baseMs", () => {
    vi.useFakeTimers();
    try {
      const env = fakeHost(false, { withClock: true });
      const disposes: Array<() => void> = [];
      let overdueTicks = 0;
      let freshTicks = 0;

      // 30 timers with 1s cadence and 5 timers with 60s cadence share one host coordinator.
      for (let i = 0; i < 30; i += 1) {
        disposes.push(createAdaptiveTimer(() => { overdueTicks += 1; }, 1_000, env.host));
      }
      for (let i = 0; i < 5; i += 1) {
        disposes.push(createAdaptiveTimer(() => { freshTicks += 1; }, 60_000, env.host));
      }
      // Shared coordinator binds only ONE foreground listener across all 35 timers.
      expect(env.listenerCount()).toBe(1);

      // Hide for 5 seconds: the 30 1s timers become overdue, while the 5 60s timers stay within baseMs.
      env.setHidden(true);
      expect(env.pending).toBe(0);
      vi.advanceTimersByTime(5_000);

      env.setHidden(false);
      // Zero synchronous ticks in the focus event turn itself; 5 fresh timers re-armed + 1 drain slice = 6 pending.
      expect(overdueTicks).toBe(0);
      expect(freshTicks).toBe(0);
      expect(env.pending).toBe(6);

      for (const dispose of disposes) dispose();
      expect(env.listenerCount()).toBe(0);
      expect(env.pending).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("stretches the next arm when the event loop is hard-late", () => {
    noteEventLoopDelay(LAG_HARD_MS);
    const env = fakeHost();
    createAdaptiveTimer(() => {}, 2_000, env.host);
    expect(env.delays()).toEqual([8_000]);
  });

  it("never arms a zero delay, including for a non-positive base", () => {
    const env = fakeHost();
    createAdaptiveTimer(() => {}, 0, env.host);
    createAdaptiveTimer(() => {}, -5, env.host);
    createAdaptiveTimer(() => {}, Number.NaN, env.host);
    expect(env.pending).toBe(0);
    expect(env.delays().every((ms) => ms > 0)).toBe(true);
  });

  it("does not re-arm when the tick disposes, or when a listener fires after dispose", () => {
    const env = fakeHost();
    let dispose = () => {};
    dispose = createAdaptiveTimer(() => dispose(), 1_000, env.host);
    env.fireNext();
    expect(env.pending).toBe(0);
    env.setHidden(false);
    expect(env.pending).toBe(0);
    expect(env.listenerCount()).toBe(0);
  });

  it("re-arms after a tick that throws, so one bad poll does not kill the loop", () => {
    const env = fakeHost();
    let boom = true;
    createAdaptiveTimer(() => {
      if (boom) {
        boom = false;
        throw new Error("poll failed");
      }
    }, 500, env.host);
    expect(() => env.fireNext()).toThrow(/poll failed/);
    expect(env.pending).toBe(1);
  });

  it("is a no-op without a host", () => {
    expect(() => createAdaptiveTimer(() => {}, 1_000, null)()).not.toThrow();
  });

  it("stays at one armed timeout across a hide/show/lag storm", () => {
    const env = fakeHost();
    let ticks = 0;
    const dispose = createAdaptiveTimer(() => (ticks += 1), 1_000, env.host);
    // Focus, blur, and visibility share one listener on a set-backed host.
    expect(env.listenerCount()).toBe(1);
    const lags = [0, 100, LAG_HARD_MS, 10_000, Number.NaN, 0];
    for (let i = 0; i < 500; i += 1) {
      noteEventLoopDelay(lags[i % lags.length] ?? 0);
      if (i % 7 === 0) env.setHidden(true);
      if (i % 11 === 0) env.setHidden(false);
      if (env.pending > 0 && i % 3 === 0) env.fireNext();
      expect(env.pending, `step ${i}`).toBeLessThanOrEqual(1);
      for (const delay of env.delays()) {
        expect(delay).toBeGreaterThan(0);
        expect(Number.isFinite(delay)).toBe(true);
      }
    }
    dispose();
    env.setHidden(false);
    env.fireAll();
    expect(env.pending).toBe(0);
    expect(ticks).toBeGreaterThan(0);
  });
});

describe("browser adaptive host", () => {
  afterEach(() => {
    resetEventLoopDelay();
    resetForegroundFocus();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  function installBrowser(focused = true) {
    vi.useFakeTimers();
    let hasFocus = focused;
    const doc = new EventTarget() as EventTarget & {
      hidden: boolean;
      visibilityState: string;
      hasFocus: () => boolean;
    };
    doc.hidden = false;
    doc.visibilityState = "visible";
    doc.hasFocus = () => hasFocus;
    const frame = Object.assign(new EventTarget(), {
      setTimeout: (handler: TimerHandler, ms?: number) => globalThis.setTimeout(handler, ms),
      clearTimeout: (handle: ReturnType<typeof setTimeout>) => globalThis.clearTimeout(handle),
    });
    vi.stubGlobal("document", doc);
    vi.stubGlobal("window", frame);
    return {
      doc,
      frame,
      setFocused(value: boolean) { hasFocus = value; },
    };
  }

  it("keeps active timers intact during a brief blur shorter than grace, drops after grace, and hides immediately", () => {
    const env = installBrowser(true);
    let ticks = 0;
    const dispose = createAdaptiveTimer(() => { ticks += 1; }, 5_000);
    expect(vi.getTimerCount()).toBe(1);
    expect(ticks).toBe(0);

    // Brief blur (< BLUR_GRACE_MS) followed by focus leaves the active timer intact.
    env.setFocused(false);
    env.frame.dispatchEvent(new Event("blur"));
    vi.advanceTimersByTime(BLUR_GRACE_MS - 200);
    env.setFocused(true);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(0);
    expect(vi.getTimerCount()).toBe(1);

    // Extended blur (>= BLUR_GRACE_MS) clears the timer; returning after >= baseMs catches up on a staggered slice.
    env.setFocused(false);
    env.frame.dispatchEvent(new Event("blur"));
    vi.advanceTimersByTime(BLUR_GRACE_MS);
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(5_000);
    env.setFocused(true);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(0); // not synchronous
    vi.advanceTimersByTime(REJOIN_SLICE_DELAY_MS);
    expect(ticks).toBe(1);
    expect(vi.getTimerCount()).toBe(1);

    // Hiding the document clears handles immediately without waiting for BLUR_GRACE_MS.
    env.doc.hidden = true;
    env.doc.visibilityState = "hidden";
    env.doc.dispatchEvent(new Event("visibilitychange"));
    expect(vi.getTimerCount()).toBe(0);

    // Returning visibility while still unfocused after an interrupted blur grace does not resume polling.
    env.doc.hidden = false;
    env.doc.visibilityState = "visible";
    env.setFocused(false);
    env.frame.dispatchEvent(new Event("blur"));
    env.doc.hidden = true;
    env.doc.visibilityState = "hidden";
    env.doc.dispatchEvent(new Event("visibilitychange"));
    expect(vi.getTimerCount()).toBe(0);
    env.doc.hidden = false;
    env.doc.visibilityState = "visible";
    env.doc.dispatchEvent(new Event("visibilitychange"));
    expect(vi.getTimerCount()).toBe(0);

    dispose();
  });

  it("drains 30 overdue timers across multiple macrotask turns on browser focus return and skips fresh timers", () => {
    const env = installBrowser(true);
    let overdueTicks = 0;
    let freshTicks = 0;
    const disposes: Array<() => void> = [];

    for (let i = 0; i < 30; i += 1) {
      disposes.push(createAdaptiveTimer(() => { overdueTicks += 1; }, 2_000));
    }
    for (let i = 0; i < 5; i += 1) {
      disposes.push(createAdaptiveTimer(() => { freshTicks += 1; }, 60_000));
    }

    // Extended blur beyond grace + 5s away makes the 30 2s timers overdue, while 5 60s timers stay within baseMs.
    env.setFocused(false);
    env.frame.dispatchEvent(new Event("blur"));
    vi.advanceTimersByTime(BLUR_GRACE_MS + 5_000);
    expect(vi.getTimerCount()).toBe(0);
    expect(overdueTicks).toBe(0);

    env.setFocused(true);
    env.frame.dispatchEvent(new Event("focus"));
    // Zero synchronous burst in the focus event turn.
    expect(overdueTicks).toBe(0);
    expect(freshTicks).toBe(0);

    // Advance one slice at a time and verify bounded per-turn draining across multiple turns.
    const perTurn: number[] = [];
    while (overdueTicks < 30) {
      const before = overdueTicks;
      vi.advanceTimersByTime(REJOIN_SLICE_DELAY_MS);
      const delta = overdueTicks - before;
      if (delta > 0) perTurn.push(delta);
    }

    expect(overdueTicks).toBe(30);
    expect(freshTicks).toBe(0);
    expect(perTurn.length).toBeGreaterThan(1);
    expect(Math.max(...perTurn)).toBeLessThanOrEqual(REJOIN_SLICE_MAX_TIMERS);

    for (const dispose of disposes) dispose();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("throttles staggered rejoin slices when event-loop lag is elevated", () => {
    const env = installBrowser(true);
    let ticks = 0;
    const disposes: Array<() => void> = [];
    for (let i = 0; i < 6; i += 1) {
      disposes.push(createAdaptiveTimer(() => { ticks += 1; }, 1_000));
    }
    env.doc.hidden = true;
    env.doc.visibilityState = "hidden";
    env.doc.dispatchEvent(new Event("visibilitychange"));
    vi.advanceTimersByTime(2_000);

    noteEventLoopDelay(LAG_HARD_MS);
    env.doc.hidden = false;
    env.doc.visibilityState = "visible";
    env.doc.dispatchEvent(new Event("visibilitychange"));
    expect(ticks).toBe(0);

    // Under LAG_HARD_MS, slice delay stretches 4x and runs at most 1 timer per slice.
    vi.advanceTimersByTime(REJOIN_SLICE_DELAY_MS);
    expect(ticks).toBe(0);
    vi.advanceTimersByTime(REJOIN_SLICE_DELAY_MS * 3);
    expect(ticks).toBe(1);

    for (const dispose of disposes) dispose();
  });

  it("does not arm while the webview reports no focus", () => {
    const env = installBrowser(false);
    const dispose = createAdaptiveTimer(() => {}, 1_000);
    expect(vi.getTimerCount()).toBe(0);
    env.setFocused(true);
    expect(vi.getTimerCount()).toBe(0);
    env.frame.dispatchEvent(new Event("focus"));
    expect(vi.getTimerCount()).toBe(1);
    dispose();
  });
});
