import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { nextPrewarm, PREWARM_MAX, whenIdle } from "./prewarm";

const order = ["a", "b", "c", "d", "e"];

describe("nextPrewarm", () => {
  it("picks the deferred tab nearest the active one, the earlier of two equally near", () => {
    expect(nextPrewarm({ order, activeId: "c", deferred: new Set(["a", "b", "d", "e"]), warmed: 0, busy: false })).toBe("b");
    expect(nextPrewarm({ order, activeId: "a", deferred: new Set(["c", "e"]), warmed: 0, busy: false })).toBe("c");
  });
  it("starts from the front of the strip when nothing is active", () => {
    expect(nextPrewarm({ order, activeId: null, deferred: new Set(["d", "b"]), warmed: 0, busy: false })).toBe("b");
  });
  it("warms one at a time: nothing while a warmed tab is still starting", () => {
    expect(nextPrewarm({ order, activeId: "a", deferred: new Set(["b"]), warmed: 1, busy: true })).toBeNull();
  });
  it("is bounded: a page warms at most PREWARM_MAX tabs", () => {
    expect(nextPrewarm({ order, activeId: "a", deferred: new Set(["b"]), warmed: PREWARM_MAX, busy: false })).toBeNull();
    expect(nextPrewarm({ order, activeId: "a", deferred: new Set(["b"]), warmed: PREWARM_MAX - 1, busy: false })).toBe("b");
  });
  it("has nothing to do without deferred tabs", () => {
    expect(nextPrewarm({ order, activeId: "a", deferred: new Set(), warmed: 0, busy: false })).toBeNull();
  });
});

describe("whenIdle", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });
  it("waits the delay, then the idle callback, and never runs once cancelled", () => {
    let idle: (() => void) | null = null;
    vi.stubGlobal("requestIdleCallback", (fn: () => void) => { idle = fn; return 1; });
    vi.stubGlobal("cancelIdleCallback", () => { idle = null; });
    const run = vi.fn();
    whenIdle(run, 100);
    vi.advanceTimersByTime(99);
    expect(idle).toBeNull();
    vi.advanceTimersByTime(1);
    expect(run).not.toHaveBeenCalled();
    idle!();
    expect(run).toHaveBeenCalledTimes(1);

    const cancelled = vi.fn();
    const cancel = whenIdle(cancelled, 100);
    cancel();
    vi.advanceTimersByTime(500);
    expect(cancelled).not.toHaveBeenCalled();
  });
  it("runs after the delay where there is no idle callback", () => {
    vi.stubGlobal("requestIdleCallback", undefined);
    const run = vi.fn();
    whenIdle(run, 50);
    vi.advanceTimersByTime(50);
    expect(run).toHaveBeenCalledTimes(1);
  });
});
