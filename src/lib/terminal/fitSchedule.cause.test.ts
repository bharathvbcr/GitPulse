import { describe, expect, it } from "vitest";
import type { ResizeCause } from "./resizeLog";
import { createFitScheduler, FIT_DRAG_SETTLE_MS, FIT_MIN_INTERVAL_MS } from "./fitSchedule";

function rig() {
  let time = 1000;
  let next = 1;
  const timers = new Map<number, { at: number; run: () => void }>();
  const frames = new Map<number, () => void>();
  const causes: ResizeCause[] = [];
  const scheduler = createFitScheduler(
    (cause) => {
      causes.push(cause);
    },
    {
      now: () => time,
      setTimer: (run, ms) => {
        const h = next++;
        timers.set(h, { at: time + ms, run });
        return h;
      },
      clearTimer: (h) => {
        timers.delete(h as number);
      },
      raf: (cb) => {
        const h = next++;
        frames.set(h, () => cb(time));
        return h;
      },
      caf: (h) => {
        frames.delete(h);
      },
    },
  );
  return {
    scheduler,
    causes,
    advance(ms: number) {
      time += ms;
      for (const [h, t] of [...timers])
        if (t.at <= time) {
          timers.delete(h);
          t.run();
        }
    },
    paint() {
      for (const [h, run] of [...frames]) {
        frames.delete(h);
        run();
      }
    },
  };
}

describe("fit scheduler: the cause of each fit", () => {
  it("tags a layout request as the observer, and a named request as itself", () => {
    const r = rig();
    r.scheduler.request();
    r.advance(FIT_MIN_INTERVAL_MS);
    r.scheduler.request("notice");
    expect(r.causes).toEqual(["observer", "notice"]);
  });

  it("tags a settle with the cause it was given, defaulting to reveal", () => {
    const r = rig();
    r.scheduler.settle(undefined, "font");
    r.paint();
    r.scheduler.settle();
    r.paint();
    expect(r.causes).toEqual(["font", "reveal"]);
  });

  it("a trailing fit after a held drag is a drag-settle, whether it fires by timer or on release", () => {
    const r = rig();
    r.scheduler.setDragging(true);
    r.scheduler.request();
    r.advance(FIT_DRAG_SETTLE_MS);
    r.scheduler.request();
    r.scheduler.setDragging(false);
    r.paint();
    expect(r.causes).toEqual(["drag-settle", "drag-settle"]);
  });

  it("a coalesced burst reports the newest named cause and the cause does not leak into the next fit", () => {
    const r = rig();
    r.scheduler.request();
    r.scheduler.request("unzoom");
    r.advance(FIT_MIN_INTERVAL_MS);
    r.advance(FIT_MIN_INTERVAL_MS);
    r.scheduler.request();
    r.advance(FIT_MIN_INTERVAL_MS);
    expect(r.causes).toEqual(["observer", "unzoom", "observer"]);
  });
});
