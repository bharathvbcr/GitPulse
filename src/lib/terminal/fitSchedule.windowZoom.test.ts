import { describe, expect, it } from "vitest";
import {
  createFitScheduler,
  FIT_BURST_QUIET_MS,
  FIT_MIN_INTERVAL_MS,
  FIT_OBSERVER_DEFER_MS,
  FIT_WINDOW_SETTLE_MS,
} from "./fitSchedule";
import type { ResizeCause } from "./resizeLog";

/**
 * A clock, timers and frames that only move when the test says so, wired as the terminal
 * session wires them: the resize observer's reports are deferred by `FIT_OBSERVER_DEFER_MS`
 * so that a native window resize event right behind one can claim the fit.
 */
function rig() {
  let time = 1000;
  let nextHandle = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const frames = new Map<number, () => void>();
  let box = { cols: 0, rows: 0 };
  let viewport = "1000x800";
  const fits: { cols: number; rows: number; cause: ResizeCause; at: number }[] = [];
  const scheduler = createFitScheduler(
    (cause) => {
      fits.push({ ...box, cause, at: time });
    },
    {
      observedDeferMs: FIT_OBSERVER_DEFER_MS,
      viewport: () => viewport,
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
    const end = time + ms;
    // Timers fire at their own instants, so a timer armed by another one still lands where it should.
    for (;;) {
      const due = [...timers].filter(([, t]) => t.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
      if (!due) break;
      time = Math.max(time, due[1].at);
      timers.delete(due[0]);
      due[1].run();
      paint();
    }
    time = end;
    paint();
  };
  const paint = () => {
    for (const [handle, run] of [...frames]) {
      frames.delete(handle);
      run();
    }
  };
  return {
    scheduler,
    advance,
    fits,
    setViewport: (next: string) => {
      viewport = next;
    },
    setBox: (cols: number, rows: number) => {
      box = { cols, rows };
    },
  };
}

describe("fit scheduler: a discrete window size change is one fit", () => {
  it("keeps fitting a layout change at once after a window zoom (the fitted viewport follows each fit)", () => {
    const r = rig();
    r.setBox(98, 38);
    r.setViewport("1400x900");
    r.scheduler.observed();
    r.advance(6);
    r.setBox(98, 47);
    r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
    r.advance(1000);
    // A sidebar or split toggle in the same window: the viewport is the one the last fit saw.
    r.setBox(80, 47);
    r.scheduler.observed();
    r.advance(1);
    expect(r.fits.map(({ cols }) => cols)).toEqual([98, 80]);
  });
  it("fits once, at the final size, when the observer's report for the new width comes before the window's own event", () => {
    // The order a real window Zoom produced (release build, 71x38 -> 98x38 by the observer, then
    // 98x38 -> 98x47 by the window event): the box is wider at first and taller a moment later.
    const r = rig();
    r.setBox(98, 38);
    r.setViewport("1400x900");
    r.scheduler.observed();
    r.advance(6);
    r.setBox(98, 47);
    r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
    r.advance(1000);
    expect(r.fits.map(({ cols, rows, cause }) => ({ cols, rows, cause }))).toEqual([
      { cols: 98, rows: 47, cause: "window-resize" },
    ]);
  });

  it("does the same when the observer reports again for the height inside the hold", () => {
    const r = rig();
    r.setBox(98, 38);
    r.setViewport("1400x900");
    r.scheduler.observed();
    r.advance(5);
    r.setBox(98, 47);
    r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
    r.scheduler.observed();
    r.advance(1000);
    expect(r.fits.map(({ cols, rows }) => ({ cols, rows }))).toEqual([{ cols: 98, rows: 47 }]);
  });

  it("still fits a lone observer change after a window size change, no later than the defer bound after it", () => {
    const r = rig();
    r.setBox(70, 30);
    r.setViewport("1400x900");
    r.scheduler.observed();
    expect(r.fits).toHaveLength(0);
    r.advance(FIT_OBSERVER_DEFER_MS - 1);
    expect(r.fits).toHaveLength(0);
    r.advance(1);
    expect(r.fits).toHaveLength(1);
    expect(r.fits[0]!.cause).toBe("observer");
    r.advance(1000);
    expect(r.fits).toHaveLength(1);
  });

  it("leaves a window live-resize one fit, after the gesture", () => {
    const r = rig();
    for (let frame = 0; frame < 40; frame++) {
      r.setBox(100 - frame, 40);
      r.setViewport(`${1400 - frame}x900`);
      r.scheduler.observed();
      r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
      r.advance(16);
    }
    expect(r.fits).toHaveLength(0);
    r.advance(FIT_WINDOW_SETTLE_MS);
    expect(r.fits.map(({ cols, cause }) => ({ cols, cause }))).toEqual([
      { cols: 61, cause: "window-resize" },
    ]);
  });

  it("does not defer a reveal's first report or a request: only the observer's first change", () => {
    const r = rig();
    r.scheduler.request("spawn");
    expect(r.fits).toHaveLength(1);
    r.advance(5);
    r.scheduler.observed();
    // The report right after a spawn is not a change and is not deferred; the throttle still applies.
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.fits).toHaveLength(2);
  });

  it("holds a continuing observer burst as before and fits it once", () => {
    const r = rig();
    for (let step = 0; step < 30; step++) {
      r.setBox(100 - step, 40);
      r.scheduler.observed();
      r.advance(16);
    }
    r.advance(FIT_BURST_QUIET_MS + FIT_OBSERVER_DEFER_MS);
    // The first change after the quiet gap, then the burst after it as one fit of its last size.
    expect(r.fits.length).toBeLessThanOrEqual(2);
    expect(r.fits.at(-1)!.cols).toBe(71);
  });

  it("fits once when the window's event lags the observer by up to the whole defer bound", () => {
    for (const gap of [16, 50, 80, FIT_OBSERVER_DEFER_MS - 1]) {
      const r = rig();
      r.setBox(98, 38);
      r.setViewport("1400x900");
      r.scheduler.observed();
      r.advance(gap);
      r.setBox(98, 47);
      r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
      r.advance(1000);
      expect(
        r.fits.map(({ cols, rows }) => ({ cols, rows })),
        `gap ${gap}`,
      ).toEqual([{ cols: 98, rows: 47 }]);
    }
  });

  it("fits a width-only change no later than the defer bound after the first report, however late the window's event comes", () => {
    // The first report already carries the final box (a tile, or a Zoom that keeps the height): the
    // window event's hold must not restart a full quiet window and double the wait.
    for (const gap of [0, 20, 50, 95, FIT_OBSERVER_DEFER_MS - 1]) {
      const r = rig();
      r.setBox(98, 38);
      r.setViewport("1400x900");
      r.scheduler.observed();
      r.advance(gap);
      r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
      r.advance(1000);
      expect(r.fits, `gap ${gap}`).toHaveLength(1);
      expect(r.fits[0]!.cols).toBe(98);
      expect(r.fits[0]!.cause).toBe("window-resize");
      expect(r.fits[0]!.at - 1000, `gap ${gap}`).toBeLessThanOrEqual(FIT_OBSERVER_DEFER_MS);
    }
  });

  it("keeps extending a window live-resize's hold after the first event claimed the wait", () => {
    const r = rig();
    r.setBox(98, 38);
    r.setViewport("1400x900");
    r.scheduler.observed();
    r.advance(95);
    // The first event lands near the end of the wait; the gesture goes on, so no fit may land mid-gesture.
    for (let frame = 0; frame < 10; frame++) {
      r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS);
      r.advance(16);
    }
    expect(r.fits.length).toBeLessThanOrEqual(1);
    r.advance(1000);
    expect(r.fits.length).toBeLessThanOrEqual(2);
  });

  it("fits a layout change inside an unchanged window at once, as before the defer existed", () => {
    // A sidebar or explorer toggle, a split opening: no window event follows, so nothing waits for one.
    const r = rig();
    r.setBox(70, 30);
    r.scheduler.observed();
    expect(r.fits.map(({ cause }) => cause)).toEqual(["observer"]);
    r.advance(FIT_BURST_QUIET_MS + 1);
    // Two steps of one layout change keep their immediate first fit and the trailing fit of the second.
    r.setBox(60, 30);
    r.scheduler.observed();
    expect(r.fits).toHaveLength(2);
    r.advance(16);
    r.setBox(50, 30);
    r.scheduler.observed();
    r.advance(1000);
    expect(r.fits.at(-1)).toMatchObject({ cols: 50 });
  });

  it("leaves a lone first report during a pointer drag to the drag's own settle", () => {
    const r = rig();
    r.scheduler.setDragging(true);
    r.setBox(90, 40);
    r.setViewport("1400x900");
    r.scheduler.observed();
    r.advance(1000);
    // The drag's own trailing settle fits it, sooner than the observer's defer would have.
    expect(r.fits).toHaveLength(1);
    expect(r.fits[0]!.at - 1000).toBeLessThan(FIT_OBSERVER_DEFER_MS);
  });

  it("keeps the defer well under a second and above the throttle", () => {
    expect(FIT_OBSERVER_DEFER_MS).toBeGreaterThanOrEqual(FIT_MIN_INTERVAL_MS);
    expect(FIT_OBSERVER_DEFER_MS).toBeLessThanOrEqual(FIT_BURST_QUIET_MS);
  });
});
