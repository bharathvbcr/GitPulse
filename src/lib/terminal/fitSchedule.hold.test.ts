import { describe, expect, it } from "vitest";
import type { ResizeCause } from "./resizeLog";
import {
  createFitScheduler, createMoveCoalescer, FIT_FONT_SETTLE_MS, FIT_UNZOOM_SETTLE_MS, FIT_WINDOW_SETTLE_MS, LAYOUT_HOLD_CAUSES,
} from "./fitSchedule";

function rig() {
  let time = 1000;
  let next = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const frames = new Map<number, () => void>();
  const fits: Array<{ cause: ResizeCause; at: number }> = [];
  const scheduler = createFitScheduler((cause) => { fits.push({ cause, at: time }); }, {
    now: () => time,
    setTimer: (run, ms) => { const h = next++; timers.set(h, { at: time + ms, run }); return h; },
    clearTimer: (h) => { timers.delete(h as number); },
    raf: (cb) => { const h = next++; frames.set(h, () => cb(time)); return h; },
    caf: (h) => { frames.delete(h); },
  });
  const advance = (ms: number) => {
    // Step in 1 ms so timers and frames interleave the way they would.
    for (let i = 0; i < ms; i++) {
      time += 1;
      for (const [h, t] of [...timers]) if (t.at <= time) { timers.delete(h); t.run(); }
      if (time % 16 === 0) for (const [h, run] of [...frames]) { frames.delete(h); run(); }
    }
  };
  return { scheduler, fits, advance, pendingTimers: () => timers.size };
}

describe("fit scheduler: trailing gestures", () => {
  it("treats a native window live-resize as a drag: no fit during it, one after it settles", () => {
    const r = rig();
    // 3 s of window resize events at 60 Hz, each followed by the observer's layout request.
    for (let i = 0; i < 180; i++) { r.scheduler.hold("window-resize", FIT_WINDOW_SETTLE_MS); r.scheduler.request(); r.advance(16); }
    expect(r.fits).toEqual([]);
    r.advance(FIT_WINDOW_SETTLE_MS + 40);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["window-resize"]);
  });

  it("fits once if the user pauses mid-gesture, then once more at the end", () => {
    const r = rig();
    for (let i = 0; i < 20; i++) { r.scheduler.hold("window-resize"); r.scheduler.request(); r.advance(16); }
    r.advance(400);
    for (let i = 0; i < 20; i++) { r.scheduler.hold("window-resize"); r.scheduler.request(); r.advance(16); }
    r.advance(400);
    expect(r.fits).toHaveLength(2);
    expect(r.fits.every((fit) => fit.cause === "window-resize")).toBe(true);
  });

  it("sends a font slider's ten steps as one fit, after the last", () => {
    const r = rig();
    for (let step = 0; step < 10; step++) { r.scheduler.hold("font", FIT_FONT_SETTLE_MS); r.advance(30); }
    expect(r.fits).toEqual([]);
    r.advance(FIT_FONT_SETTLE_MS + 40);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["font"]);
  });

  it("fits a held layout once even when no layout request arrived (a font change moves no box)", () => {
    const r = rig();
    r.scheduler.hold("font", FIT_FONT_SETTLE_MS);
    r.advance(FIT_FONT_SETTLE_MS + 40);
    expect(r.fits).toHaveLength(1);
  });

  it("coalesces the fits a burst of unzoomed panes would each make into one per pane", () => {
    const r = rig();
    r.scheduler.hold("unzoom", FIT_UNZOOM_SETTLE_MS);
    // The pane's observer asks twice as the layout settles; neither runs inside the hold.
    r.advance(16); r.scheduler.request();
    r.advance(16); r.scheduler.request();
    expect(r.fits).toEqual([]);
    r.advance(FIT_UNZOOM_SETTLE_MS + 40);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["unzoom"]);
  });

  it("keeps a pointer drag's release from fitting while a hold is still running", () => {
    const r = rig();
    r.scheduler.setDragging(true);
    r.scheduler.request();
    r.scheduler.hold("window-resize");
    r.scheduler.setDragging(false);
    r.advance(50);
    expect(r.fits).toEqual([]);
    r.advance(FIT_WINDOW_SETTLE_MS);
    expect(r.fits).toHaveLength(1);
  });

  it("does not hold a reveal: showing a pane still fits on the next frame", () => {
    const r = rig();
    r.scheduler.hold("window-resize");
    expect(r.scheduler.isHeld()).toBe(true);
    expect(r.scheduler.isHeld(LAYOUT_HOLD_CAUSES)).toBe(false);
    r.scheduler.settle(undefined, "reveal");
    r.advance(20);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["reveal"]);
  });

  it("blocks intermediate settle() during an unzoom hold and runs queued afterFit callbacks when it settles", () => {
    const r = rig();
    let afterCalls = 0;
    r.scheduler.hold("unzoom", FIT_UNZOOM_SETTLE_MS);
    expect(r.scheduler.isHeld()).toBe(true);
    expect(r.scheduler.isHeld(LAYOUT_HOLD_CAUSES)).toBe(true);
    r.scheduler.settle(() => { afterCalls += 1; }, "reveal");
    r.advance(40);
    expect(r.fits).toEqual([]);
    expect(afterCalls).toBe(0);
    r.advance(FIT_UNZOOM_SETTLE_MS);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["unzoom"]);
    expect(afterCalls).toBe(1);
    expect(r.scheduler.isHeld()).toBe(false);
  });

  it("blocks intermediate settle() during a split hold and fits once with cause=split after settle", () => {
    const r = rig();
    let afterCalls = 0;
    r.scheduler.hold("split", FIT_UNZOOM_SETTLE_MS);
    expect(r.scheduler.isHeld(LAYOUT_HOLD_CAUSES)).toBe(true);
    r.scheduler.request("observer");
    r.scheduler.settle(() => { afterCalls += 1; }, "reveal");
    r.advance(50);
    expect(r.fits).toEqual([]);
    expect(afterCalls).toBe(0);
    r.advance(FIT_UNZOOM_SETTLE_MS);
    expect(r.fits.map((fit) => fit.cause)).toEqual(["split"]);
    expect(afterCalls).toBe(1);
    expect(r.scheduler.isHeld()).toBe(false);
  });

  it("cancels a hold with the scheduler", () => {
    const r = rig();
    r.scheduler.hold("font");
    r.scheduler.cancel();
    r.advance(500);
    expect(r.fits).toEqual([]);
    expect(r.pendingTimers()).toBe(0);
  });
});

describe("move coalescer", () => {
  function frameRig() {
    let next = 1;
    const frames = new Map<number, () => void>();
    const applied: number[] = [];
    const coalescer = createMoveCoalescer<number>((value) => applied.push(value),
      (cb) => { const h = next++; frames.set(h, () => cb(0)); return h; },
      (h) => { frames.delete(h); });
    return { coalescer, applied, paint: () => { for (const [h, run] of [...frames]) { frames.delete(h); run(); } }, pending: () => frames.size };
  }

  it("applies only the newest of many events, once per frame", () => {
    const r = frameRig();
    for (let i = 1; i <= 100; i++) r.coalescer.push(i);
    expect(r.applied).toEqual([]);
    r.paint();
    expect(r.applied).toEqual([100]);
    r.coalescer.push(101);
    r.coalescer.push(102);
    r.paint();
    expect(r.applied).toEqual([100, 102]);
  });

  it("flush applies the pending value now and leaves no frame behind", () => {
    const r = frameRig();
    r.coalescer.push(7);
    r.coalescer.flush();
    expect(r.applied).toEqual([7]);
    expect(r.pending()).toBe(0);
    r.coalescer.flush();
    expect(r.applied).toEqual([7]);
  });

  it("cancel drops the pending value", () => {
    const r = frameRig();
    r.coalescer.push(7);
    r.coalescer.cancel();
    r.paint();
    expect(r.applied).toEqual([]);
  });
});

describe("fit scheduler: a hold that expires during a drag", () => {
  it("still owes the fit, which the end of the drag settles", () => {
    const r = rig();
    r.scheduler.hold("font", FIT_FONT_SETTLE_MS);
    r.scheduler.setDragging(true);
    r.advance(FIT_FONT_SETTLE_MS + 40);
    expect(r.fits).toEqual([]);
    r.scheduler.setDragging(false);
    r.advance(60);
    expect(r.fits).toHaveLength(1);
  });
});
