// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { GraphRenderer, type VisualCommitRow } from "../GraphRenderer";
import type { CrossingEdge } from "../../stores/graphStore";

function makeMockCtx() {
  return {
    save: vi.fn(),
    restore: vi.fn(),
    beginPath: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    bezierCurveTo: vi.fn(),
    arc: vi.fn(),
    stroke: vi.fn(),
    fill: vi.fn(),
    clip: vi.fn(),
    fillText: vi.fn(),
    drawImage: vi.fn(),
    lineWidth: 2,
    lineCap: "round",
    lineJoin: "round",
    imageSmoothingEnabled: true,
    strokeStyle: "",
    fillStyle: "",
    globalAlpha: 1,
    globalCompositeOperation: "source-over",
    font: "",
    textAlign: "center",
    textBaseline: "middle",
    canvas: { width: 300, height: 600 },
  } as unknown as CanvasRenderingContext2D;
}

function makeSliceRow(absIndex: number): VisualCommitRow {
  return {
    id: `c${absIndex}`,
    parent_ids: [`c${absIndex + 1}`],
    summary: `commit ${absIndex}`,
    author_name: "Ada",
    author_email: "ada@example.com",
    timestamp: 1_700_000_000 - absIndex,
    lane: 0,
    color_index: 0,
    active_lanes: [0, 1],
    active_lane_colors: [0, 1],
    connections: [
      {
        from_lane: 0,
        to_lane: 0,
        to_row_offset: 1,
        color_index: 0,
        is_merge: false,
        is_dangling: false,
      },
    ],
    is_merge: false,
    is_root: false,
    is_mainline: true,
  };
}

describe("GraphRenderer windowed slice support", () => {
  it("renders crossingEdges and hit-tests accurately when rowOffset > 0", () => {
    const renderer = new GraphRenderer({ rowHeight: 32, originX: 16, laneWidth: 16 });
    const rowOffset = 1000;
    const rows = Array.from({ length: 30 }, (_, i) => makeSliceRow(rowOffset + i));
    const crossingEdges: CrossingEdge[] = [
      {
        child_row: 50,
        target_row: 1015,
        from_lane: 2,
        to_lane: 0,
        color_index: 2,
        is_merge: false,
      },
    ];
    const scrollOffset = rowOffset * 32;
    const ctx = makeMockCtx();

    renderer.render(ctx, rows, 1000, 1020, scrollOffset, undefined, {
      viewportHeight: 600,
      crossingEdges,
      rowOffset,
      totalRows: 5000,
    });

    // Crossing edge from lane 2 (x = 48) should be stroked into lane 0 (x = 16).
    const moveToCalls = (ctx.moveTo as ReturnType<typeof vi.fn>).mock.calls;
    expect(moveToCalls.some(([x]) => x === renderer.getLaneX(2))).toBe(true);

    // Hit testing row 1005 at y = 5 * 32 + 16 should resolve to c1005.
    const hit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(0),
      5 * 32 + 16,
      rows,
      1000,
      1020,
      scrollOffset,
      null,
      rowOffset,
    );
    expect(hit?.kind).toBe("node");
    expect(hit?.row.id).toBe("c1005");
  });

  it("uses knownMaxLane in measureWidth so gutter width stays stable across slices", () => {
    const renderer = new GraphRenderer({ originX: 16, laneWidth: 16, nodeRadius: 4 });
    const rows = [makeSliceRow(0)];
    expect(renderer.measureWidth(rows, 5)).toBe(16 + 5 * 16 + 4 + 16);
  });
});
