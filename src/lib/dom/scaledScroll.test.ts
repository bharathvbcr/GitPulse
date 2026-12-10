import { describe, expect, it } from "vitest";
import {
  MAX_VIRTUAL_SCROLL_HEIGHT,
  computeScaledScroll,
  computeWindow,
  rowIndexToScrollTop,
  windowTranslateY,
} from "./virtualWindow";

describe("scaled virtual scroll geometry", () => {
  it("keeps ordinary lists unscaled (1:1 pixel mapping)", () => {
    const geom = computeScaledScroll(2_000, 600, 5_000, 20);
    expect(geom.scaled).toBe(false);
    expect(geom.spacerHeight).toBe(100_000);
    expect(geom.logicalScrollTop).toBe(2_000);
    expect(windowTranslateY(90, 20, 2_000, geom)).toBe(1_800);
    expect(rowIndexToScrollTop(500, 5_000, 20, 600)).toBe(10_000);
  });

  it("scales 1,000,000-row lists cleanly within browser CSS height ceilings", () => {
    const totalRows = 1_000_000;
    const rowHeight = 24;
    const viewportHeight = 600;
    const maxDomScroll = MAX_VIRTUAL_SCROLL_HEIGHT - viewportHeight;

    // Top of list
    const topGeom = computeScaledScroll(0, viewportHeight, totalRows, rowHeight);
    expect(topGeom.scaled).toBe(true);
    expect(topGeom.spacerHeight).toBe(MAX_VIRTUAL_SCROLL_HEIGHT);
    expect(topGeom.logicalScrollTop).toBe(0);

    // Middle of list
    const midDomScroll = maxDomScroll / 2;
    const midGeom = computeScaledScroll(midDomScroll, viewportHeight, totalRows, rowHeight);
    const midWin = computeWindow(midGeom.logicalScrollTop, viewportHeight, totalRows, rowHeight, 10);
    expect(midWin.start).toBeGreaterThan(490_000);
    expect(midWin.start).toBeLessThan(510_000);
    const midTranslate = windowTranslateY(midWin.start, rowHeight, midDomScroll, midGeom);
    // Translated block must stay within the visible DOM viewport band near midDomScroll.
    expect(Math.abs(midTranslate - midDomScroll)).toBeLessThan(rowHeight * 20);

    // Bottom of list
    const bottomGeom = computeScaledScroll(maxDomScroll, viewportHeight, totalRows, rowHeight);
    const bottomWin = computeWindow(bottomGeom.logicalScrollTop, viewportHeight, totalRows, rowHeight, 10);
    expect(bottomWin.end).toBe(totalRows);

    // Jump to row 750,000 maps back to ~row 750,000
    const jumpScrollTop = rowIndexToScrollTop(750_000, totalRows, rowHeight, viewportHeight);
    expect(jumpScrollTop).toBeGreaterThan(0);
    expect(jumpScrollTop).toBeLessThanOrEqual(maxDomScroll);
    const jumpGeom = computeScaledScroll(jumpScrollTop, viewportHeight, totalRows, rowHeight);
    const landedRow = Math.round(jumpGeom.logicalScrollTop / rowHeight);
    expect(Math.abs(landedRow - 750_000)).toBeLessThanOrEqual(2);
  });
});
