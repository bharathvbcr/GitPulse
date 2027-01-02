// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  DEFAULT_VIEWPORT_HEIGHT_PX,
  VirtualTimelineIndex,
  estimateRowHeight,
} from "./virtualTimeline";
import type { Row } from "./rows";

function makeRows(count: number): Row[] {
  const rows: Row[] = [];
  for (let i = 0; i < count; i++) {
    const mod = i % 4;
    if (mod === 0) {
      rows.push({
        kind: "item",
        key: `u-${i}`,
        item: { kind: "user", id: `u-${i}`, turn: Math.floor(i / 4) + 1, text: `Prompt ${i}`, at: null },
      });
    } else if (mod === 1) {
      rows.push({
        kind: "item",
        key: `th-${i}`,
        item: { kind: "thinking", id: `th-${i}`, turn: Math.floor(i / 4) + 1, messageId: `m-${i}`, text: "Thought", streaming: false, final: true },
      });
    } else if (mod === 2) {
      rows.push({
        kind: "item",
        key: `a-${i}`,
        item: { kind: "assistant", id: `a-${i}`, turn: Math.floor(i / 4) + 1, messageId: `m-${i}`, text: `Reply ${i}`, streaming: false, final: true },
      });
    } else {
      rows.push({
        kind: "item",
        key: `end-${i}`,
        item: { kind: "turn_end", id: `end-${i}`, turn: Math.floor(i / 4) + 1, ok: true, subtype: "success", interrupted: false, history: false, durationMs: 100, costUsd: 0.01, summary: null },
      });
    }
  }
  return rows;
}

describe("VirtualTimelineIndex", () => {
  it("bounds rendered rows strictly under 80 across 3,800 rows at top, middle, and bottom", () => {
    const rows = makeRows(3800);
    const index = new VirtualTimelineIndex();
    index.syncRows(rows);

    const viewport = 800;
    const overscan = 400;
    const totalHeight = index.totalHeight();
    expect(totalHeight).toBeGreaterThan(100_000);

    for (const scrollTop of [0, Math.floor(totalHeight / 2), Math.max(0, totalHeight - viewport)]) {
      const slice = index.slice(scrollTop, viewport, overscan);
      const renderedCount = slice.end - slice.start;
      expect(renderedCount).toBeGreaterThan(0);
      expect(renderedCount).toBeLessThan(80);
      expect(slice.topSpacerPx).toBeGreaterThanOrEqual(0);
      expect(slice.bottomSpacerPx).toBeGreaterThanOrEqual(0);
      expect(slice.topSpacerPx + slice.renderedHeightPx + slice.bottomSpacerPx).toBeCloseTo(totalHeight, 3);
    }
  });

  it("reports height delta and scrollTop compensation only for rows above the viewport anchor", () => {
    const rows = makeRows(200);
    const index = new VirtualTimelineIndex();
    index.syncRows(rows);

    const anchorIndex = 100;
    const anchorOffset = index.offsetOf(anchorIndex);

    // Row above viewport grows (e.g., async MarkdownBody render settling)
    const aboveKey = rows[20]!.key;
    const estAbove = estimateRowHeight(rows[20]!);
    const aboveResult = index.measure(aboveKey, estAbove + 120);
    expect(aboveResult.delta).toBe(120);
    expect(aboveResult.offsetBefore).toBeLessThan(anchorOffset);
    expect(index.scrollAdjustmentForMeasure(aboveResult, anchorOffset, false)).toBe(120);

    // When pinned to bottom, no manual upward scrollTop adjustment is returned (toBottom handles pinning)
    expect(index.scrollAdjustmentForMeasure(aboveResult, anchorOffset, true)).toBe(0);

    // Row below viewport grows: should NOT shift scrollTop
    const belowKey = rows[150]!.key;
    const estBelow = estimateRowHeight(rows[150]!);
    const belowResult = index.measure(belowKey, estBelow + 80);
    expect(belowResult.delta).toBe(80);
    expect(index.scrollAdjustmentForMeasure(belowResult, anchorOffset, false)).toBe(0);
  });

  it("computes centered scroll offsets for unmounted rows and refines after measurement", () => {
    const rows = makeRows(1000);
    const index = new VirtualTimelineIndex();
    index.syncRows(rows);

    const targetKey = rows[500]!.key;
    const targetOffset = index.offsetOf(500);
    const targetHeight = index.heightOf(500);
    const centered = index.scrollOffsetForRowKey(targetKey, DEFAULT_VIEWPORT_HEIGHT_PX);
    expect(centered).not.toBeNull();
    expect(centered!).toBeCloseTo(Math.max(0, targetOffset - (DEFAULT_VIEWPORT_HEIGHT_PX - targetHeight) / 2), 3);

    // After measuring the target row as much taller, its center moves further down
    index.measure(targetKey, 300);
    const refined = index.scrollOffsetForRowKey(targetKey, DEFAULT_VIEWPORT_HEIGHT_PX);
    expect(refined).not.toBeNull();
    expect(refined!).toBeGreaterThan(centered!);
  });

  it("preserves measured heights across tail appends and TRIM_CHUNK head trims", () => {
    const rows = makeRows(400);
    const index = new VirtualTimelineIndex();
    index.syncRows(rows);

    const keepKey = rows[250]!.key;
    index.measure(keepKey, 240);
    expect(index.heightOf(250)).toBe(240);

    // Simulate TRIM_CHUNK = 200 head trim + tail append
    const trimmed = [...rows.slice(200), ...makeRows(10).map((r, i) => ({ ...r, key: `tail-${i}` }))];
    index.syncRows(trimmed);
    expect(index.indexOfKey(keepKey)).toBe(50);
    expect(index.heightOf(50)).toBe(240);
    expect(index.indexOfKey(rows[0]!.key)).toBe(-1);
  });
});
