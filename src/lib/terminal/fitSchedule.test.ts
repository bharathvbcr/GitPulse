import { describe, expect, it } from "vitest";
import {
  createFitScheduler,
  FIT_BURST_MAX_WAIT_MS,
  FIT_BURST_QUIET_MS,
  FIT_DRAG_SETTLE_MS,
  FIT_MIN_INTERVAL_MS,
} from "./fitSchedule";

/** A clock, timers and animation frames that only move when the test says so. */
function rig(minIntervalMs?: number) {
  let time = 1000;
  let nextHandle = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const frames = new Map<number, () => void>();
  let runs = 0;
  // The size of the box right now, and the size each fit measured: a fit reads the
  // box when it runs, so these say which size the PTY was told, not just that it was.
  let size = 0;
  const fitted: number[] = [];
  const fitTimes: number[] = [];
  const scheduler = createFitScheduler(
    () => {
      runs++;
      fitted.push(size);
      fitTimes.push(time);
    },
    {
      minIntervalMs,
      now: () => time,
      setTimer: (run, ms) => {
        const handle = nextHandle++;
        timers.set(handle, { at: time + ms, run });
        return handle;
      },
      clearTimer: (handle) => {
        timers.delete(handle as number);
      },
      raf: (callback) => {
        const handle = nextHandle++;
        frames.set(handle, () => callback(time));
        return handle;
      },
      caf: (handle) => {
        frames.delete(handle);
      },
    },
  );
  const advance = (ms: number) => {
    time += ms;
    for (const [handle, timer] of [...timers]) {
      if (timer.at <= time) {
        timers.delete(handle);
        timer.run();
      }
    }
  };
  const paint = () => {
    for (const [handle, run] of [...frames]) {
      frames.delete(handle);
      run();
    }
  };
  const resize = (next: number) => {
    size = next;
    scheduler.observed();
  };
  return {
    scheduler,
    advance,
    paint,
    resize,
    fitted,
    fitTimes,
    runs: () => runs,
    pendingTimers: () => timers.size,
    pendingFrames: () => frames.size,
  };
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
    for (let i = 0; i < 5; i++) {
      r.advance(4);
      r.scheduler.request();
    }
    expect(r.runs()).toBe(1);
    expect(r.pendingTimers()).toBe(1);
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.runs()).toBe(2);
    expect(r.pendingTimers()).toBe(0);
  });

  it("never fits more often than the interval during a sustained drag", () => {
    const r = rig();
    // 60 frames of 16 ms, a request on each.
    for (let frame = 0; frame < 60; frame++) {
      r.scheduler.request();
      r.advance(16);
    }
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
    for (let frame = 0; frame < 50; frame++) {
      r.scheduler.observed();
      r.advance(16);
      r.paint();
    }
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
    const r = rig();
    // Sizes 1..7 arrive 16 ms apart, then an eighth 20 ms after the seventh, 116 ms after the
    // burst's second change: the hold must run to the end of the burst, not to the quiet
    // interval after its second change, or the PTY is told size 7 and then size 8.
    r.resize(1);
    for (let size = 2; size <= 7; size++) {
      r.advance(16);
      r.resize(size);
    }
    r.advance(20);
    r.paint();
    r.resize(8);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    // The first change was fitted at once; the burst after it is one fit, of the last size.
    expect(r.fitted).toEqual([1, 8]);
  });

  it("does not hold a real resize because the observer's first notification just ran", () => {
    const r = rig();
    // The terminal spawns and fits, the observer's initial notification follows, and
    // the box then really changes while the pane is still settling (a split child).
    r.scheduler.request("spawn");
    r.advance(16);
    r.resize(1); // the initial notification: nothing changed
    r.advance(44);
    r.resize(2); // t = 60 ms: the real change
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.fitted).toEqual([0, 1, 2]);
    // Fitted by the throttle within one interval of the change, not held to ~160 ms.
    expect(r.fitTimes.at(-1)! - 1000).toBeLessThanOrEqual(60 + FIT_MIN_INTERVAL_MS);
    expect(r.pendingTimers()).toBe(0);
    expect(r.pendingFrames()).toBe(0);
  });

  it("still holds a burst that follows the first notification", () => {
    const r = rig();
    r.scheduler.request("spawn");
    r.advance(16);
    r.resize(1);
    for (let size = 2; size <= 20; size++) {
      r.advance(16);
      r.resize(size);
      r.paint();
    }
    expect(r.runs()).toBeLessThanOrEqual(4);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.fitted.at(-1)).toBe(20);
  });

  it("does not hold a real resize because the observer's first notification follows a reveal", () => {
    const r = rig();
    r.scheduler.settle(undefined, "reveal");
    r.paint();
    r.advance(16);
    r.resize(1); // the initial notification after the tab is shown
    r.advance(44);
    r.resize(2); // t = 60 ms after the reveal: a real change
    r.advance(FIT_MIN_INTERVAL_MS);
    r.paint();
    expect(r.fitted).toEqual([0, 1, 2]);
  });

  it("counts a change that comes well after a spawn as a burst's first change", () => {
    const r = rig();
    r.scheduler.request("spawn");
    r.advance(150); // the observer reported nothing; this is no initial report
    r.resize(1);
    // Past the throttle (32 ms) and inside the burst window: the second change is
    // held for the burst's quiet period, not fitted and not merely throttled.
    r.advance(60);
    r.resize(2);
    r.advance(10);
    r.paint();
    expect(r.fitted).toEqual([0, 1]);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.fitted).toEqual([0, 1, 2]);
  });

  it("treats a first report up to just under FIT_BURST_QUIET_MS after a spawn as the initial one", () => {
    const r = rig();
    r.scheduler.request("spawn");
    r.advance(FIT_BURST_QUIET_MS - 1);
    r.resize(1); // the initial notification, late
    r.advance(FIT_MIN_INTERVAL_MS + 8);
    r.resize(2); // a real change: fitted at once, not held
    r.advance(FIT_MIN_INTERVAL_MS + 8);
    r.paint();
    expect(r.fitted).toEqual([0, 1, 2]);
  });

  it("counts a first report FIT_BURST_QUIET_MS after a spawn as a burst's first change", () => {
    const r = rig();
    r.scheduler.request("spawn");
    r.advance(FIT_BURST_QUIET_MS);
    r.resize(1);
    r.advance(60);
    r.resize(2); // held for the burst's quiet period, not fitted
    r.advance(10);
    r.paint();
    expect(r.fitted).toEqual([0, 1]);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.fitted).toEqual([0, 1, 2]);
  });

  it("fits a burst that starts well after a spawn once at its start and once at its end", () => {
    for (const frameMs of [16, 33]) {
      const r = rig();
      r.scheduler.request("spawn");
      r.advance(150);
      for (let size = 1; size <= 30; size++) {
        r.resize(size);
        r.advance(frameMs);
        r.paint();
      }
      r.advance(FIT_BURST_QUIET_MS * 2);
      r.paint();
      expect(r.fitted, `frame ${frameMs} ms`).toEqual([0, 1, 30]);
    }
  });

  it("tells the PTY twice for a drag no event announces, at 30 Hz as at 60 Hz", () => {
    // The WebKit harness runs rAF at 33 ms: 51 frames take 1.7 s, then the final jump.
    for (const frameMs of [16, 33]) {
      const r = rig();
      for (let frame = 0; frame < 51; frame++) {
        r.resize(1300 - frame * 12);
        r.advance(frameMs);
        r.paint();
      }
      r.resize(560);
      r.advance(400);
      r.paint();
      expect(r.fitted, `frame ${frameMs} ms`).toEqual([1300, 560]);
    }
  });

  it("ends a drag no event announces at a frame stalled past FIT_BURST_QUIET_MS: two fits more", () => {
    // What the harness's drag check allows for: a runner that stalls one frame past
    // the quiet interval splits the drag into two gestures, each fitted at its start
    // and its end.
    const width = (frame: number) => 1300 - frame * 12;
    for (const stalls of [[20], [15, 35]]) {
      const r = rig();
      for (let frame = 0; frame < 51; frame++) {
        r.resize(width(frame));
        r.advance(stalls.includes(frame) ? FIT_BURST_QUIET_MS + 50 : 33);
        r.paint();
      }
      r.resize(560);
      r.advance(400);
      r.paint();
      expect(r.fitted, `stalls at ${stalls.join(", ")}`).toEqual([
        1300,
        ...stalls.flatMap((at) => [width(at), width(at + 1)]),
        560,
      ]);
    }
  });

  it("fits a long unannounced burst about every FIT_BURST_MAX_WAIT_MS, and the last size at its end", () => {
    const r = rig();
    // One change every 50 ms for 10 s: nothing announces it (no drag, no window event).
    const changes = 201;
    for (let step = 0; step < changes; step++) {
      r.resize(step + 1);
      r.advance(50);
      r.paint();
    }
    const burstEnd = 1000 + changes * 50;
    const during = r.fitTimes.filter((at) => at < burstEnd);
    // The first change fits at once; then the burst is fitted each time the cap runs out,
    // not only at its two ends...
    expect(during.length).toBeGreaterThanOrEqual(3);
    // ...but never faster than the cap, so a normal drag is still not a stream of resizes.
    expect(during.length).toBeLessThanOrEqual(
      2 + Math.floor((changes * 50) / FIT_BURST_MAX_WAIT_MS),
    );
    for (let i = 2; i < during.length; i++) {
      expect(during[i] - during[i - 1]).toBeGreaterThanOrEqual(FIT_BURST_MAX_WAIT_MS);
    }
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.fitted.at(-1)).toBe(changes);
    r.advance(5000);
    r.paint();
    expect(r.fitted.at(-1)).toBe(changes);
  });

  it("does not cap a burst that is shorter than FIT_BURST_MAX_WAIT_MS", () => {
    const r = rig();
    for (let step = 0; step < 40; step++) {
      r.resize(step + 1);
      r.advance(16);
      r.paint();
    }
    expect(r.fitted).toEqual([1]);
    r.advance(FIT_BURST_QUIET_MS);
    r.paint();
    expect(r.fitted).toEqual([1, 40]);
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
      raf: (callback) => {
        frames.push(() => callback(time));
        return frames.length;
      },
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
    r.scheduler.settle(() => {
      throw new Error("after must not run");
    });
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
