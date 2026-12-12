import { describe, expect, it, vi } from "vitest";
import { createResizeLog, RESIZE_CAUSES, RESIZE_LOG_CAPACITY } from "./resizeLog";

function clock(start = 1_000_000) {
  let t = start;
  return {
    now: () => t,
    advance: (ms: number) => {
      t += ms;
    },
  };
}
const grid = (cols: number, rows: number) => ({ cols, rows });

describe("the resize log", () => {
  it("records each resize with its cause, sizes and renderer", () => {
    const c = clock();
    const log = createResizeLog({ now: c.now });
    log.resize({
      sessionId: "s1",
      cause: "reveal",
      from: null,
      to: grid(120, 40),
      renderer: "webgl",
    });
    c.advance(16);
    log.resize({
      sessionId: "s1",
      cause: "swap",
      from: grid(120, 40),
      to: grid(118, 40),
      renderer: "dom",
    });
    const [a, b] = log.entries();
    expect(a).toMatchObject({
      kind: "resize",
      cause: "reveal",
      from: null,
      to: grid(120, 40),
      renderer: "webgl",
    });
    expect(b).toMatchObject({
      kind: "resize",
      cause: "swap",
      from: grid(120, 40),
      to: grid(118, 40),
    });
    expect(b!.at - a!.at).toBe(16);
  });

  it("names every cause the owner asked for", () => {
    for (const cause of [
      "reveal",
      "observer",
      "font",
      "dpr",
      "swap",
      "drag-settle",
      "window-resize",
      "spawn",
      "zoom",
      "unzoom",
      "notice",
      "unknown",
    ]) {
      expect(RESIZE_CAUSES).toContain(cause);
    }
  });

  it("is a bounded ring: the oldest entries go and are counted, never silently", () => {
    const log = createResizeLog({ capacity: 4, now: () => 1 });
    for (let i = 0; i < 10; i++)
      log.resize({
        sessionId: `s${i}`,
        cause: "observer",
        from: null,
        to: grid(80, 24),
        renderer: "dom",
      });
    expect(log.entries()).toHaveLength(4);
    expect(log.entries()[0]).toMatchObject({ sessionId: "s6" });
    expect(log.dropped()).toBe(6);
    expect(log.report()).toContain("6 older entries dropped from a 4-entry ring");
    expect(RESIZE_LOG_CAPACITY).toBe(512);
  });

  it("records renderer swaps and context losses beside the resizes", () => {
    const log = createResizeLog({ now: () => 5 });
    log.renderer({ sessionId: "s1", from: "webgl", to: "reset", reason: "context-loss" });
    log.contextLoss({ sessionId: "s1", renderer: "webgl" });
    expect(log.report()).toContain("renderer s1 webgl -> reset (context-loss)");
    expect(log.report()).toContain("context-loss s1 renderer=webgl");
  });

  it("stamps a flicker marker and reports only the last 60 seconds", () => {
    const c = clock();
    const log = createResizeLog({ now: c.now });
    log.resize({ sessionId: "old", cause: "font", from: null, to: grid(80, 24), renderer: "dom" });
    c.advance(61_000);
    log.resize({
      sessionId: "recent",
      cause: "unzoom",
      from: grid(80, 24),
      to: grid(100, 30),
      renderer: "webgl",
    });
    c.advance(2_000);
    const report = log.markFlicker();
    expect(report).toContain("recent cause=unzoom");
    expect(report).not.toContain("old cause=font");
    expect(report).toContain("FLICKER");
    expect(report).toMatch(/\+-2\.000s resize recent|-2\.000s/);
    expect(log.entries().at(-1)).toMatchObject({ kind: "flicker" });
  });

  it("stamps each sink line with its own millisecond, so the gap between two resizes can be read from the app log", () => {
    // The app log stamps whole seconds, which cannot bound a width -> height gap under a second.
    const sink = vi.fn();
    const c = clock();
    const log = createResizeLog({ now: c.now, sink });
    log.resize({
      sessionId: "s1",
      cause: "observer",
      from: grid(71, 38),
      to: grid(98, 38),
      renderer: "dom",
    });
    c.advance(137);
    log.resize({
      sessionId: "s1",
      cause: "window-resize",
      from: grid(98, 38),
      to: grid(98, 47),
      renderer: "dom",
    });
    const stamps = sink.mock.calls.map(([line]) => Number(/^term@(\d+) /.exec(line as string)![1]));
    expect(stamps).toHaveLength(2);
    expect(stamps[1]! - stamps[0]!).toBe(137);
  });

  it("sends a one-line summary of each event but not the marker to the sink, and survives a throwing sink", () => {
    const sink = vi.fn();
    const log = createResizeLog({ now: () => 1_700_000_000_123, sink });
    log.resize({
      sessionId: "s1",
      cause: "dpr",
      from: grid(1, 1),
      to: grid(2, 2),
      renderer: "dom",
    });
    log.markFlicker();
    expect(sink).toHaveBeenCalledTimes(1);
    expect(sink.mock.calls[0]![0]).toBe(
      "term@1700000000123 resize s1 cause=dpr 1x1 -> 2x2 renderer=dom",
    );
    const bad = createResizeLog({
      now: () => 1,
      sink: () => {
        throw new Error("backend down");
      },
    });
    expect(() =>
      bad.resize({ sessionId: "s", cause: "unknown", from: null, to: grid(1, 1), renderer: "dom" }),
    ).not.toThrow();
    expect(bad.entries()).toHaveLength(1);
  });
});
