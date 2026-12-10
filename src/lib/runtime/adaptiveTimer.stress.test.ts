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

  it("does not arm while hidden, catches up once on return, and does not stack", () => {
    const env = fakeHost(true);
    let ticks = 0;
    createAdaptiveTimer(() => (ticks += 1), 1_000, env.host);
    expect(env.pending).toBe(0);
    env.setHidden(false);
    expect(ticks).toBe(1);
    expect(env.pending).toBe(1);
    env.setHidden(true);
    expect(env.pending).toBe(0);
    env.setHidden(false);
    expect(ticks).toBe(2);
    expect(env.pending).toBe(1);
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

describe("createAdaptiveTimer async single-flight", () => {
  afterEach(() => {
    resetEventLoopDelay();
    resetForegroundFocus();
  });

  function deferred() {
    let resolve!: () => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<void>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  }

  async function flushMicrotasks(turns = 6) {
    for (let i = 0; i < turns; i += 1) {
      await Promise.resolve();
    }
  }

  it("benchmarks slow async ticks + 10 hide/show focus cycles: before (void) stacks O(ticks+focus), after (returned promise) stays at 1", async () => {
    const FOCUS_CYCLES = 10;
    const BASE_MS = 100;

    // Baseline ("before"): caller discards the promise (`void`), matching sync re-arm behavior.
    const beforeEnv = fakeHost();
    let beforeActive = 0;
    let beforePeak = 0;
    let beforeStarted = 0;
    const beforePending: Array<ReturnType<typeof deferred>> = [];
    const disposeBefore = createAdaptiveTimer(() => {
      void (() => {
        const d = deferred();
        beforePending.push(d);
        beforeStarted += 1;
        beforeActive += 1;
        beforePeak = Math.max(beforePeak, beforeActive);
        return d.promise.finally(() => {
          beforeActive -= 1;
        });
      })();
    }, BASE_MS, beforeEnv.host);

    // 3 timer ticks while slow work is still pending + 10 hide/show focus cycles.
    for (let i = 0; i < 3; i += 1) beforeEnv.fireNext();
    for (let i = 0; i < FOCUS_CYCLES; i += 1) {
      beforeEnv.setHidden(true);
      beforeEnv.setHidden(false);
    }
    disposeBefore();
    for (const d of beforePending) d.resolve();
    await flushMicrotasks();

    // Fixed ("after"): caller returns the promise so createAdaptiveTimer awaits settlement.
    const afterEnv = fakeHost();
    let afterActive = 0;
    let afterPeak = 0;
    let afterStarted = 0;
    const afterPending: Array<ReturnType<typeof deferred>> = [];
    const disposeAfter = createAdaptiveTimer(() => {
      const d = deferred();
      afterPending.push(d);
      afterStarted += 1;
      afterActive += 1;
      afterPeak = Math.max(afterPeak, afterActive);
      return d.promise.finally(() => {
        afterActive -= 1;
      });
    }, BASE_MS, afterEnv.host);

    // First timer tick launches one slow request; no new timeout is armed until it settles.
    afterEnv.fireNext();
    expect(afterEnv.pending).toBe(0);
    // 10 hide/show focus cycles while the first request is in flight launch zero duplicates.
    for (let i = 0; i < FOCUS_CYCLES; i += 1) {
      afterEnv.setHidden(true);
      afterEnv.setHidden(false);
      // Even attempting to fire a pending timer does nothing because none is armed.
      afterEnv.fireNext();
    }
    expect(afterStarted).toBe(1);
    expect(afterPeak).toBe(1);

    // Once settled, the timer re-arms and subsequent ticks still run single-flight.
    afterPending.shift()!.resolve();
    await flushMicrotasks();
    expect(afterEnv.pending).toBe(1);
    afterEnv.fireNext();
    expect(afterStarted).toBe(2);
    expect(afterPeak).toBe(1);
    afterPending.shift()!.resolve();
    await flushMicrotasks();
    disposeAfter();

    // Before-and-after metrics assertion.
    expect(beforePeak).toBe(3 + FOCUS_CYCLES);
    expect(beforePeak).toBeGreaterThan(1);
    expect(afterPeak).toBe(1);
  });

  it("enforces single-flight across PromiseLike thenables (regression guard for async-await gate)", async () => {
    const env = fakeHost();
    let active = 0;
    let peak = 0;
    let started = 0;
    let finish: (() => void) | null = null;

    const dispose = createAdaptiveTimer(() => {
      started += 1;
      active += 1;
      peak = Math.max(peak, active);
      const thenable: PromiseLike<void> = {
        then<TResult1 = void, TResult2 = never>(
          onfulfilled?: ((value: void) => TResult1 | PromiseLike<TResult1>) | null,
          onrejected?: ((reason: unknown) => TResult2 | PromiseLike<TResult2>) | null,
        ): PromiseLike<TResult1 | TResult2> {
          return new Promise<TResult1 | TResult2>((resolve, reject) => {
            finish = () => {
              active -= 1;
              try {
                if (onfulfilled) {
                  resolve(onfulfilled(undefined));
                } else {
                  resolve(undefined as unknown as TResult1);
                }
              } catch (err) {
                if (onrejected) {
                  resolve(onrejected(err));
                } else {
                  reject(err);
                }
              }
            };
          });
        },
      };
      return thenable;
    }, 100, env.host);

    env.fireNext();
    expect(started).toBe(1);
    expect(env.pending, "must not re-arm while PromiseLike tick is in flight").toBe(0);
    // Promise.resolve(thenable) invokes thenable.then in a microtask.
    await flushMicrotasks();

    // Focus churn must not launch a second tick while inFlight is true.
    env.setHidden(true);
    env.setHidden(false);
    expect(started).toBe(1);
    expect(peak).toBe(1);
    expect(finish).not.toBeNull();

    finish!();
    await flushMicrotasks();
    expect(env.pending, "must re-arm once the PromiseLike tick settles").toBe(1);
    dispose();
  });

  it("clears inFlight, emits no unhandled rejection, and re-arms after a rejected async tick", async () => {
    const env = fakeHost();
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => {
      unhandled.push(reason);
    };
    process.on("unhandledRejection", onUnhandled);
    try {
      let attempt = 0;
      const first = deferred();
      const second = deferred();
      const dispose = createAdaptiveTimer(() => {
        attempt += 1;
        return attempt === 1 ? first.promise : second.promise;
      }, 250, env.host);

      env.fireNext();
      expect(attempt).toBe(1);
      expect(env.pending).toBe(0);

      first.reject(new Error("ipc timeout"));
      await flushMicrotasks();
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(unhandled).toEqual([]);
      expect(env.pending, "loop re-arms after rejection").toBe(1);

      // Subsequent tick runs normally because inFlight was cleared.
      env.fireNext();
      expect(attempt).toBe(2);
      expect(env.pending).toBe(0);
      second.resolve();
      await flushMicrotasks();
      expect(env.pending).toBe(1);
      dispose();
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }
  });

  it("does not re-arm if disposed while an async tick is in flight (resolve or reject)", async () => {
    for (const mode of ["resolve", "reject"] as const) {
      const env = fakeHost();
      const d = deferred();
      const dispose = createAdaptiveTimer(() => d.promise, 250, env.host);

      env.fireNext();
      expect(env.pending).toBe(0);

      dispose();
      if (mode === "resolve") d.resolve();
      else d.reject(new Error("cancelled"));
      await flushMicrotasks();

      expect(env.pending, `must stay unarmed after dispose (${mode})`).toBe(0);
      env.setHidden(false);
      expect(env.pending, `foreground after dispose must not arm (${mode})`).toBe(0);
    }
  });

  it("does not re-arm if hidden before settlement, then catches up once on return", async () => {
    const env = fakeHost();
    const d = deferred();
    let calls = 0;
    const dispose = createAdaptiveTimer(() => {
      calls += 1;
      return calls === 1 ? d.promise : Promise.resolve();
    }, 250, env.host);

    env.fireNext();
    expect(calls).toBe(1);
    env.setHidden(true);
    d.resolve();
    await flushMicrotasks();
    expect(env.pending, "hidden timer stays unarmed after settlement").toBe(0);

    env.setHidden(false);
    expect(calls).toBe(2);
    await flushMicrotasks();
    expect(env.pending).toBe(1);
    dispose();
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

  it("drops the timer on window blur and catches up once on focus", () => {
    const env = installBrowser(true);
    let ticks = 0;
    const dispose = createAdaptiveTimer(() => { ticks += 1; }, 1_000);
    expect(vi.getTimerCount()).toBe(1);
    expect(ticks).toBe(0);
    env.frame.dispatchEvent(new Event("blur"));
    expect(vi.getTimerCount()).toBe(0);
    expect(ticks).toBe(0);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(1);
    expect(vi.getTimerCount()).toBe(1);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(1);
    expect(vi.getTimerCount()).toBe(1);
    dispose();
    expect(vi.getTimerCount()).toBe(0);
    env.frame.dispatchEvent(new Event("focus"));
    expect(ticks).toBe(1);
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
