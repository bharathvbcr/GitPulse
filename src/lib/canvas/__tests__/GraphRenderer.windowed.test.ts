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

  it("renders bottom-exiting long closing connectors via crossingEdges without duplication and resolves hover hits", () => {
    const renderer = new GraphRenderer({ rowHeight: 32, originX: 16, laneWidth: 16 });
    const rowOffset = 100;
    const sliceLen = 30;
    const sliceEnd = rowOffset + sliceLen;
    const rows = Array.from({ length: sliceLen }, (_, i) => makeSliceRow(rowOffset + i));

    // Commit at abs row 105 (local 5) owns a long closing branch connector on lane 3
    // targeting abs row 200 (span = 95 > LOOKBACK_ROWS = 60, below sliceEnd = 130).
    rows[5].lane = 3;
    rows[5].color_index = 3;
    rows[5].connections = [
      {
        from_lane: 3,
        to_lane: 0,
        to_row_offset: 95,
        color_index: 3,
        is_merge: false,
        is_dangling: false,
      },
    ];

    // Commit at abs row 120 (local 20) owns a short closing connector on lane 4
    // targeting abs row 135 (span = 15 <= LOOKBACK_ROWS, below sliceEnd = 130).
    rows[20].lane = 4;
    rows[20].color_index = 4;
    rows[20].connections = [
      {
        from_lane: 4,
        to_lane: 0,
        to_row_offset: 15,
        color_index: 4,
        is_merge: false,
        is_dangling: false,
      },
    ];

    const crossingEdges: CrossingEdge[] = [
      {
        child_row: 105,
        target_row: 200,
        from_lane: 3,
        to_lane: 0,
        color_index: 3,
        is_merge: false,
      },
      {
        child_row: 120,
        target_row: 135,
        from_lane: 4,
        to_lane: 0,
        color_index: 4,
        is_merge: false,
      },
    ];

    const scrollOffset = rowOffset * 32;

    // 1. drawLongConnectors must render the bottom-exiting long edge (lane 3 -> 0)
    //    and NOT render the short bottom-exiting edge (lane 4 -> 0).
    const longCtx = makeMockCtx();
    renderer.drawLongConnectors(longCtx, rows, rowOffset, sliceEnd, scrollOffset, 960, {
      crossingEdges,
      rowOffset,
      totalRows: 500,
    });
    const longMoveTo = (longCtx.moveTo as ReturnType<typeof vi.fn>).mock.calls;
    const longLane3Starts = longMoveTo.filter(([x]) => x === renderer.getLaneX(3));
    const longLane4Starts = longMoveTo.filter(([x]) => x === renderer.getLaneX(4));
    expect(longLane3Starts).toHaveLength(1);
    expect(longLane4Starts).toHaveLength(0);

    // 2. Static strip render() with skipLongConnectors must draw the short bottom-exiting
    //    edge on lane 4 exactly once (from the row loop, not duplicated via crossingEdges)
    //    and skip the long edge on lane 3.
    const stripCtx = makeMockCtx();
    renderer.render(stripCtx, rows, rowOffset, sliceEnd, scrollOffset, undefined, {
      viewportHeight: 960,
      skipLongConnectors: true,
      crossingEdges,
      rowOffset,
      totalRows: 500,
    });
    const stripMoveTo = (stripCtx.moveTo as ReturnType<typeof vi.fn>).mock.calls;
    expect(stripMoveTo.filter(([x]) => x === renderer.getLaneX(3))).toHaveLength(0);
    expect(stripMoveTo.filter(([x]) => x === renderer.getLaneX(4))).toHaveLength(1);

    // 3. Hover hit testing on lane 3 at abs row 115 (inside (105, 200)) resolves to c105.
    const longHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(3),
      15 * 32 + 16,
      rows,
      rowOffset,
      sliceEnd,
      scrollOffset,
      null,
      rowOffset,
      crossingEdges,
    );
    expect(longHit?.kind).toBe("connector");
    expect(longHit?.row.id).toBe("c105");
    expect(longHit?.connectorTarget).toBeNull();

    // 4. Hover hit testing on lane 4 at abs row 125 (inside (120, 135)) resolves to c120.
    const shortHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(4),
      25 * 32 + 16,
      rows,
      rowOffset,
      sliceEnd,
      scrollOffset,
      null,
      rowOffset,
      crossingEdges,
    );
    expect(shortHit?.kind).toBe("connector");
    expect(shortHit?.row.id).toBe("c120");
    expect(shortHit?.connectorTarget).toBeNull();
  });
});
