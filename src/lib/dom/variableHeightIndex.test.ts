import { describe, expect, it } from "vitest";
import { VariableHeightIndex } from "./variableHeightIndex";

describe("VariableHeightIndex", () => {
  it("matches uniform fixed-height geometry when no rows are measured", () => {
    const idx = new VariableHeightIndex(1_000, 20);
    expect(idx.totalHeight()).toBe(20_000);
    expect(idx.offsetOf(0)).toBe(0);
    expect(idx.offsetOf(50)).toBe(1_000);
    expect(idx.offsetOf(1_000)).toBe(20_000);
    expect(idx.indexAtOffset(0)).toBe(0);
    expect(idx.indexAtOffset(19.9)).toBe(0);
    expect(idx.indexAtOffset(20)).toBe(1);
    expect(idx.indexAtOffset(1_005)).toBe(50);
    expect(idx.indexAtOffset(99_999)).toBe(999);
  });

  it("updates prefix sums and binary-lifting lookups accurately on variable heights", () => {
    const idx = new VariableHeightIndex(5, 20);
    // Row heights: [40, 20, 60, 20, 80]
    // Offsets:     [0,  40, 60, 120, 140], total = 220
    expect(idx.setHeight(0, 40)).toBe(20);
    expect(idx.setHeight(2, 60)).toBe(40);
    expect(idx.setHeight(4, 80)).toBe(60);

    expect(idx.totalHeight()).toBe(220);
    expect(idx.offsetOf(0)).toBe(0);
    expect(idx.offsetOf(1)).toBe(40);
    expect(idx.offsetOf(2)).toBe(60);
    expect(idx.offsetOf(3)).toBe(120);
    expect(idx.offsetOf(4)).toBe(140);
    expect(idx.offsetOf(5)).toBe(220);

    expect(idx.indexAtOffset(0)).toBe(0);
    expect(idx.indexAtOffset(39)).toBe(0);
    expect(idx.indexAtOffset(40)).toBe(1);
    expect(idx.indexAtOffset(59)).toBe(1);
    expect(idx.indexAtOffset(60)).toBe(2);
    expect(idx.indexAtOffset(119)).toBe(2);
    expect(idx.indexAtOffset(120)).toBe(3);
    expect(idx.indexAtOffset(139)).toBe(3);
    expect(idx.indexAtOffset(140)).toBe(4);
    expect(idx.indexAtOffset(219)).toBe(4);

    // Updating an already-measured row adjusts delta cleanly
    expect(idx.setHeight(2, 20)).toBe(-40);
    expect(idx.totalHeight()).toBe(180);
    expect(idx.offsetOf(3)).toBe(80);
  });

  it("computes scroll-top anchor compensation only for rows above the viewport", () => {
    const idx = new VariableHeightIndex(100, 20);
    // Viewport scrolled to 400px (row 20 at top)
    // Row 5 (offset 100 < 400) expands from 20px to 60px -> +40px scroll compensation
    const above = idx.measureRow(5, 60, 400);
    expect(above).toEqual({ changed: true, scrollDelta: 40 });

    // Row 25 (offset 540 > 440) expands from 20px to 80px -> 0px scroll compensation
    const below = idx.measureRow(25, 80, 440);
    expect(below).toEqual({ changed: true, scrollDelta: 0 });

    // Sub-pixel jitter <= 0.5px is ignored
    const jitter = idx.measureRow(25, 80.3, 440);
    expect(jitter).toEqual({ changed: false, scrollDelta: 0 });
  });

  it("keeps mounted row count bounded on 100,000+ rows with wrapped heights", () => {
    const started = performance.now();
    const idx = new VariableHeightIndex(120_000, 20);
    for (let i = 0; i < 120_000; i += 250) {
      idx.setHeight(i, 60 + (i % 5) * 20);
    }
    const win = idx.computeWindow(1_200_000, 800, 12);
    const elapsed = performance.now() - started;

    const mounted = win.end - win.start;
    expect(mounted).toBeGreaterThan(0);
    expect(mounted).toBeLessThan(100);
    expect(win.translateY).toBe(idx.offsetOf(win.start));
    expect(win.totalHeight).toBe(idx.totalHeight());
    expect(elapsed).toBeLessThan(500);
  });
});
