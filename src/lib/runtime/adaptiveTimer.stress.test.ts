import { afterEach, describe, expect, it, vi } from "vitest";
import { createAdaptiveTimer, type AdaptiveHost } from "./adaptiveTimer";
import { resetForegroundFocus } from "./foreground";
import { LAG_HARD_MS, noteEventLoopDelay, resetEventLoopDelay } from "./loadCadence";

function fakeHost(startHidden = false) {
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

  it("does not arm while hidden, catches up asynchronously on return, and does not stack", () => {
    let clock = 10_000;
    const env = fakeHost(true);
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 1_000, env.host, {
      now: () => clock,
      focusJitterMs: 50,
    });
    expect(env.pending).toBe(0);
    env.setHidden(false);
    // Focus return never ticks synchronously; it schedules a staggered catch-up.
    expect(ticks).toBe(0);
    expect(env.pending).toBe(1);
    expect(env.delays()[0]).toBeGreaterThanOrEqual(1);
    expect(env.delays()[0]).toBeLessThanOrEqual(50);
    env.fireNext();
    expect(ticks).toBe(1);
    expect(env.pending).toBe(1);
    expect(env.delays()).toEqual([1_000]);

    // Hide and return after a full period has elapsed: schedules staggered catch-up again.
    env.setHidden(true);
    expect(env.pending).toBe(0);
    clock += 1_500;
    env.setHidden(false);
    expect(ticks).toBe(1);
    expect(env.pending).toBe(1);
    expect(env.delays()[0]).toBeGreaterThanOrEqual(1);
    expect(env.delays()[0]).toBeLessThanOrEqual(50);
    env.fireNext();
    expect(ticks).toBe(2);
    expect(env.pending).toBe(1);
  });

  it("suppresses focus catch-up on quick blur/focus and re-arms for the remaining period", () => {
    let clock = 5_000;
    const env = fakeHost(false);
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 1_000, env.host, { now: () => clock });
    expect(env.delays()).toEqual([1_000]);

    // Blur at +200ms, focus back at +350ms: 650ms remains, no tick yet.
    clock += 200;
    env.setHidden(true);
    expect(env.pending).toBe(0);
    clock += 150;
    env.setHidden(false);
    expect(ticks).toBe(0);
    expect(env.delays()).toEqual([650]);

    // Firing the remaining timeout ticks once and re-arms for the full period.
    clock += 650;
    env.fireNext();
    expect(ticks).toBe(1);
    expect(env.delays()).toEqual([1_000]);
  });

  it("clamps backward clock jumps to zero elapsed so the timer never stalls or goes negative", () => {
    let clock = 10_000;
    const env = fakeHost(false);
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 1_000, env.host, { now: () => clock });
    env.setHidden(true);
    clock -= 5_000;
    env.setHidden(false);
    expect(ticks).toBe(0);
    expect(env.delays()).toEqual([1_000]);
  });

  it("bounds default overdue focus stagger jitter to min(250, floor(baseMs * 0.1))", () => {
    let clock = 0;
    const env = fakeHost(false);
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 10_000, env.host, { now: () => clock });
    for (let i = 0; i < 50; i += 1) {
      env.setHidden(true);
      clock += 15_000;
      env.setHidden(false);
      expect(env.pending).toBe(1);
      const delay = env.delays()[0]!;
      expect(delay).toBeGreaterThanOrEqual(1);
      expect(delay).toBeLessThanOrEqual(250);
      env.fireNext();
    }
    expect(ticks).toBe(50);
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
      frame,
      setFocused(value: boolean) { hasFocus = value; },
    };
  }

  it("drops the timer on window blur, suppresses quick focus bursts, and catches up after an overdue blur", () => {
    const env = installBrowser(true);
    let ticks = 0;
    const dispose = createAdaptiveTimer(() => { ticks += 1; }, 1_000, undefined, { focusJitterMs: 50 });
    expect(vi.getTimerCount()).toBe(1);
    expect(ticks).toBe(0);

    // Quick blur/focus after 200ms: no immediate tick, re-armed for remaining 800ms.
    env.frame.dispatchEvent(new Event("blur"));
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(200);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(0);
    expect(vi.getTimerCount()).toBe(1);
    // Duplicate focus while already armed does not stack or tick.
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(0);
    expect(vi.getTimerCount()).toBe(1);

    // Remaining 800ms elapses -> ticks once.
    vi.advanceTimersByTime(800);
    expect(ticks).toBe(1);
    expect(vi.getTimerCount()).toBe(1);

    // Overdue blur (2000ms > 1000ms) -> focus schedules staggered async catch-up.
    env.frame.dispatchEvent(new Event("blur"));
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(2_000);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(1);
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(50);
    expect(ticks).toBe(2);
    expect(vi.getTimerCount()).toBe(1);

    dispose();
    expect(vi.getTimerCount()).toBe(0);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(2);
    expect(vi.getTimerCount()).toBe(0);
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
