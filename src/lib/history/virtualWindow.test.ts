import { describe, expect, it } from "vitest";
import { computeVirtualWindow, isNearBottom } from "./virtualWindow";

describe("computeVirtualWindow", () => {
  it("returns an empty window when totalCount is 0", () => {
    expect(
      computeVirtualWindow({
        totalCount: 0,
        itemHeight: 32,
        viewportHeight: 320,
        scrollTop: 0,
      }),
    ).toEqual({
      startIndex: 0,
      endIndex: 0,
      topSpacerHeight: 0,
      bottomSpacerHeight: 0,
      totalHeight: 0,
    });
  });

  it("bounds mounted rows to the viewport plus overscan on large lists", () => {
    const win = computeVirtualWindow({
      totalCount: 2000,
      itemHeight: 32,
      viewportHeight: 320,
      scrollTop: 3200,
      overscan: 4,
    });

    // firstVisible = 100, visibleCount = 10, overscan = 4 -> [96, 114)
    expect(win.startIndex).toBe(96);
    expect(win.endIndex).toBe(114);
    expect(win.endIndex - win.startIndex).toBe(18);
    expect(win.topSpacerHeight).toBe(96 * 32);
    expect(win.bottomSpacerHeight).toBe((2000 - 114) * 32);
    expect(win.totalHeight).toBe(2000 * 32);
  });

  it("clamps cleanly at the top and bottom of the list", () => {
    const top = computeVirtualWindow({
      totalCount: 50,
      itemHeight: 30,
      viewportHeight: 150,
      scrollTop: 0,
      overscan: 3,
    });
    expect(top.startIndex).toBe(0);
    expect(top.endIndex).toBe(8);
    expect(top.topSpacerHeight).toBe(0);

    const bottom = computeVirtualWindow({
      totalCount: 50,
      itemHeight: 30,
      viewportHeight: 150,
      scrollTop: 1350,
      overscan: 3,
    });
    expect(bottom.startIndex).toBe(42);
    expect(bottom.endIndex).toBe(50);
    expect(bottom.bottomSpacerHeight).toBe(0);
  });

  it("uses a bounded fallback viewport height before layout measurement", () => {
    const win = computeVirtualWindow({
      totalCount: 500,
      itemHeight: 32,
      viewportHeight: 0,
      scrollTop: 0,
      overscan: 4,
    });
    expect(win.startIndex).toBe(0);
    expect(win.endIndex).toBeGreaterThan(0);
    expect(win.endIndex).toBeLessThan(40);
  });
});

describe("isNearBottom", () => {
  it("returns true when scroll position reaches within threshold of bottom", () => {
    expect(isNearBottom(0, 300, 1000, 120)).toBe(false);
    expect(isNearBottom(580, 300, 1000, 120)).toBe(true);
    expect(isNearBottom(700, 300, 1000, 120)).toBe(true);
  });

  it("returns false when container has not been laid out", () => {
    expect(isNearBottom(0, 0, 0, 120)).toBe(false);
  });
});
