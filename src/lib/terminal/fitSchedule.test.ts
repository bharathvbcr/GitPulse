import { describe, expect, it } from "vitest";
import { createFitScheduler, FIT_BURST_QUIET_MS, FIT_DRAG_SETTLE_MS, FIT_MIN_INTERVAL_MS } from "./fitSchedule";

/** A clock, timers and animation frames that only move when the test says so. */
function rig(minIntervalMs?: number) {
  let time = 1000;
  let nextHandle = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const frames = new Map<number, () => void>();
  let runs = 0;
  const scheduler = createFitScheduler(() => { runs++; }, {
    minIntervalMs,
    now: () => time,
    setTimer: (run, ms) => { const handle = nextHandle++; timers.set(handle, { at: time + ms, run }); return handle; },
    clearTimer: (handle) => { timers.delete(handle as number); },
    raf: (callback) => { const handle = nextHandle++; frames.set(handle, () => callback(time)); return handle; },
    caf: (handle) => { frames.delete(handle); },
  });
  const advance = (ms: number) => {
    time += ms;
    for (const [handle, timer] of [...timers]) {
      if (timer.at <= time) { timers.delete(handle); timer.run(); }
    }
  };
  const paint = () => {
    for (const [handle, run] of [...frames]) { frames.delete(handle); run(); }
  };
  return { scheduler, advance, paint, runs: () => runs, pendingTimers: () => timers.size, pendingFrames: () => frames.size };
}

describe("fit scheduler: layout requests", () => {
  it("fits at once when nothing has fitted lately", () => {
    const r = rig();
    r.scheduler.request();
    expect(r.runs()).toBe(1);
  });

  it("coalesces a burst inside the interval into one trailing fit", () => {
    const r = rig();
    r.scheduler.request();
    for (let i = 0; i < 5; i++) { r.advance(4); r.scheduler.request(); }
    expect(r.runs()).toBe(1);
    expect(r.pendingTimers()).toBe(1);
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.runs()).toBe(2);
    expect(r.pendingTimers()).toBe(0);
  });

  it("never fits more often than the interval during a sustained drag", () => {
    const r = rig();
    // 60 frames of 16 ms, a request on each.
    for (let frame = 0; frame < 60; frame++) { r.scheduler.request(); r.advance(16); }
    r.advance(FIT_MIN_INTERVAL_MS);
    const elapsed = 60 * 16;
    expect(r.runs()).toBeLessThanOrEqual(Math.ceil(elapsed / FIT_MIN_INTERVAL_MS) + 1);
    expect(r.runs()).toBeGreaterThanOrEqual(Math.floor(elapsed / (2 * FIT_MIN_INTERVAL_MS)));
  });

  it("always fits once more after the last request of a burst", () => {
    const r = rig();
    r.scheduler.request();
    r.advance(10);
    r.scheduler.request();
    expect(r.runs()).toBe(1);
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.runs()).toBe(2);
    r.advance(1000);
    expect(r.runs()).toBe(2);
  });

  it("fits at once again after a quiet gap", () => {
    const r = rig();
    r.scheduler.request();
    r.advance(500);
    r.scheduler.request();
    expect(r.runs()).toBe(2);
  });
});

describe("fit scheduler: observer-driven size changes", () => {
  it("fits a single discrete change at once", () => {
    const r = rig();
    r.scheduler.observed();
    expect(r.runs()).toBe(1);
  });

  it("fits at once again after a quiet period", () => {
    const r = rig();
    r.scheduler.observed();
    r.advance(FIT_BURST_QUIET_MS + 1);
    r.scheduler.observed();
    expect(r.runs()).toBe(2);
  });

  it("holds a continuing burst and fits it once after it goes quiet", () => {
    const r = rig();
    for (let frame = 0; frame < 50; frame++) { r.scheduler.observed(); r.advance(16); r.paint(); }
    // The first change fitted; the other 49 were held, not throttled into a run every 32 ms.
    expect(r.runs()).toBe(1);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.runs()).toBe(2);
    r.advance(1000);
    r.paint();
    expect(r.runs()).toBe(2);
  });

  it("measures the last size of the burst, not the first", () => {
    const causes: string[] = [];
    let time = 0;
    const timers: Array<{ at: number; run: () => void }> = [];
    let frame: (() => void) | null = null;
    const scheduler = createFitScheduler((cause) => causes.push(cause), {
      now: () => time,
      setTimer: (run, ms) => { const timer = { at: time + ms, run }; timers.push(timer); return timer; },
      clearTimer: (handle) => { timers.splice(timers.indexOf(handle as never), 1); },
      raf: (callback) => { frame = () => callback(time); return 1; },
      caf: () => { frame = null; },
    });
    scheduler.observed(); time += 16; scheduler.observed(); time += 16; scheduler.observed();
    time += FIT_BURST_QUIET_MS;
    for (const timer of [...timers]) timer.run();
    (frame as (() => void) | null)?.();
    expect(causes).toEqual(["observer", "observer"]);
  });

  it("leaves a window live-resize hold in charge of the fit", () => {
    const r = rig();
    r.scheduler.hold("window-resize", FIT_BURST_QUIET_MS);
    r.scheduler.observed();
    r.advance(16);
    r.scheduler.observed();
    expect(r.runs()).toBe(0);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.runs()).toBe(1);
  });

  it("does not let a request elsewhere (spawn, reveal) start a burst", () => {
    const r = rig();
    r.scheduler.request("spawn");
    r.advance(5);
    r.scheduler.observed();
    expect(r.runs()).toBe(1);
    // The throttled run, not a hold: it needs no animation frame.
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.runs()).toBe(2);
  });
});

describe("fit scheduler: settling on show", () => {
  it("fits on the next animation frame, not in the caller's tick", () => {
    const r = rig();
    r.scheduler.settle();
    expect(r.runs()).toBe(0);
    r.paint();
    expect(r.runs()).toBe(1);
  });

  it("is one fit however many things settle in the same frame", () => {
    const r = rig();
    r.scheduler.settle();
    r.scheduler.settle();
    r.scheduler.settle();
    r.paint();
    expect(r.runs()).toBe(1);
  });

  it("absorbs a throttled run that was waiting", () => {
    const r = rig();
    r.scheduler.request();
    r.advance(5);
    r.scheduler.request();
    expect(r.pendingTimers()).toBe(1);
    r.scheduler.settle();
    expect(r.pendingTimers()).toBe(0);
    r.paint();
    expect(r.runs()).toBe(2);
    r.advance(1000);
    expect(r.runs()).toBe(2);
  });

  it("runs `after` once, after the fit", () => {
    const order: string[] = [];
    let time = 0;
    const frames: Array<() => void> = [];
    const scheduler = createFitScheduler(() => order.push("fit"), {
      now: () => time,
      raf: (callback) => { frames.push(() => callback(time)); return frames.length; },
      caf: () => {},
    });
    const after = () => order.push("after");
    scheduler.settle(after);
    scheduler.settle(after);
    time += 1;
    for (const frame of frames.splice(0)) frame();
    expect(order).toEqual(["fit", "after"]);
  });
});

describe("fit scheduler: teardown", () => {
  it("cancels a pending trailing fit and a pending frame", () => {
    const r = rig();
    r.scheduler.request();
    r.advance(5);
    r.scheduler.request();
    r.scheduler.settle(() => { throw new Error("after must not run"); });
    r.scheduler.cancel();
    expect(r.pendingTimers()).toBe(0);
    expect(r.pendingFrames()).toBe(0);
    r.advance(1000);
    r.paint();
    expect(r.runs()).toBe(1);
  });
});

describe("fit scheduler: active drag hysteresis", () => {
  it("debounces SIGWINCH resize storms while dragging and settles on the next frame when the drag ends", () => {
    const r = rig();
    r.scheduler.setDragging(true);
    // 20 rapid pointermove layout observations spaced 16 ms apart (320 ms total):
    // trailing debounce resets on each move so zero fits happen while moving!
    for (let i = 0; i < 20; i++) {
      r.scheduler.request();
      r.advance(16);
    }
    expect(r.runs()).toBe(0);
    expect(r.pendingTimers()).toBe(1);

    // Pausing pointer movement for FIT_DRAG_SETTLE_MS mid-drag fits once so a user
    // holding still can inspect layout without releasing the sash.
    r.advance(FIT_DRAG_SETTLE_MS);
    expect(r.runs()).toBe(1);

    // Resuming motion holds off again until release, then setDragging(false) settles on rAF.
    r.scheduler.request();
    r.advance(20);
    r.scheduler.request();
    expect(r.runs()).toBe(1);

    r.scheduler.setDragging(false);
    expect(r.pendingTimers()).toBe(0);
    expect(r.pendingFrames()).toBe(1);
    r.paint();
    expect(r.runs()).toBe(2);
  });

  it("setDragging(false) when no request arrived during the drag does not schedule an unnecessary fit", () => {
    const r = rig();
    r.scheduler.setDragging(true);
    r.scheduler.setDragging(false);
    expect(r.pendingFrames()).toBe(0);
    expect(r.runs()).toBe(0);
  });
});
