// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { GraphRenderer, type VisualCommitRow } from "../GraphRenderer";
import type { CrossingEdge } from "../../stores/graphStore";
import { makeRecordingCtx } from "./recordingCtx";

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

  it("draws and hit-tests bottom-exiting long and closing connectors on a 250-row initial slice when crossingEdges is empty", () => {
    const renderer = new GraphRenderer({ rowHeight: 32, originX: 16, laneWidth: 16 });
    const totalRows = 500;
    const initialLen = 250;
    const rows = Array.from({ length: initialLen }, (_, i) => makeSliceRow(i));

    // Bottom-exiting LONG (>60 rows) closing connector: row 200 (lane 2) -> row 320 (lane 0), span = 120.
    rows[200].lane = 2;
    rows[200].color_index = 2;
    rows[200].active_lanes = [0, 2];
    rows[200].active_lane_colors = [0, 2];
    rows[200].connections = [
      {
        from_lane: 2,
        to_lane: 0,
        to_row_offset: 120,
        color_index: 2,
        is_merge: false,
        is_dangling: false,
      },
    ];

    // Bottom-exiting LONG (>60 rows) merge connector: row 180 (lane 0) -> row 310 (lane 3), span = 130.
    rows[180].is_merge = true;
    rows[180].connections.push({
      from_lane: 0,
      to_lane: 3,
      to_row_offset: 130,
      color_index: 3,
      is_merge: true,
      is_dangling: false,
    });

    // Bottom-exiting SHORT (<=60 rows) closing connector: row 240 (lane 4) -> row 260 (lane 0), span = 20.
    rows[240].lane = 4;
    rows[240].color_index = 4;
    rows[240].active_lanes = [0, 4];
    rows[240].active_lane_colors = [0, 4];
    rows[240].connections = [
      {
        from_lane: 4,
        to_lane: 0,
        to_row_offset: 20,
        color_index: 4,
        is_merge: false,
        is_dangling: false,
      },
    ];

    const startIndex = 175;
    const endIndex = 250;
    const scrollOffset = startIndex * 32;
    const viewHeight = (endIndex - startIndex) * 32;

    // 1. drawLongConnectors with crossingEdges: [] must draw BOTH bottom-exiting long edges
    //    (lane 2 -> 0 and lane 0 -> 3) and skip the short bottom-exiting edge (lane 4 -> 0).
    const longCtx = makeMockCtx();
    renderer.drawLongConnectors(longCtx, rows, startIndex, endIndex, scrollOffset, viewHeight, {
      crossingEdges: [],
      rowOffset: 0,
      totalRows,
    });
    const longMoveTo = (longCtx.moveTo as ReturnType<typeof vi.fn>).mock.calls;
    expect(longMoveTo.filter(([x]) => x === renderer.getLaneX(2))).toHaveLength(1);
    expect(longMoveTo.filter(([x]) => x === renderer.getLaneX(0))).toHaveLength(1);
    expect(longMoveTo.filter(([x]) => x === renderer.getLaneX(4))).toHaveLength(0);

    // 2. Hit-testing the bottom-exiting long closing connector (lane 2 at row 220) with crossingEdges: []
    const longClosingHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(2),
      (220 - startIndex) * 32 + 16,
      rows,
      startIndex,
      endIndex,
      scrollOffset,
      null,
      0,
      [],
      totalRows,
    );
    expect(longClosingHit?.kind).toBe("connector");
    expect(longClosingHit?.row.id).toBe("c200");
    expect(longClosingHit?.connectorTarget).toBeNull();

    // 3. Hit-testing the bottom-exiting short closing connector (lane 4 at row 245) with crossingEdges: []
    const shortClosingHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(4),
      (245 - startIndex) * 32 + 16,
      rows,
      startIndex,
      endIndex,
      scrollOffset,
      null,
      0,
      [],
      totalRows,
    );
    expect(shortClosingHit?.kind).toBe("connector");
    expect(shortClosingHit?.row.id).toBe("c240");
    expect(shortClosingHit?.connectorTarget).toBeNull();
  });

  it("deduplicates bottom-exiting long edges on scrolled slices while preserving top-crossing edges", () => {
    const renderer = new GraphRenderer({ rowHeight: 32, originX: 16, laneWidth: 16 });
    const rowOffset = 200;
    const sliceLen = 100;
    const sliceEnd = rowOffset + sliceLen;
    const totalRows = 500;
    const rows = Array.from({ length: sliceLen }, (_, i) => makeSliceRow(rowOffset + i));

    // Bottom-exiting long edge starting at abs row 220 (local 20) -> abs row 350 (span = 130).
    rows[20].lane = 2;
    rows[20].color_index = 2;
    rows[20].connections = [
      {
        from_lane: 2,
        to_lane: 0,
        to_row_offset: 130,
        color_index: 2,
        is_merge: false,
        is_dangling: false,
      },
    ];

    // Server-populated crossingEdges includes BOTH a top-crossing edge (abs 40 -> abs 260)
    // AND the same bottom-exiting long edge (abs 220 -> abs 350).
    const crossingEdges: CrossingEdge[] = [
      {
        child_row: 40,
        target_row: 260,
        from_lane: 5,
        to_lane: 0,
        color_index: 5,
        is_merge: false,
      },
      {
        child_row: 220,
        target_row: 350,
        from_lane: 2,
        to_lane: 0,
        color_index: 2,
        is_merge: false,
      },
    ];

    const scrollOffset = rowOffset * 32;
    const viewHeight = sliceLen * 32;
    const longCtx = makeMockCtx();
    renderer.drawLongConnectors(longCtx, rows, rowOffset, sliceEnd, scrollOffset, viewHeight, {
      crossingEdges,
      rowOffset,
      totalRows,
    });

    const moveToCalls = (longCtx.moveTo as ReturnType<typeof vi.fn>).mock.calls;
    // Bottom-exiting edge (lane 2 -> 0) must be stroked ONCE, never double-stroked.
    expect(moveToCalls.filter(([x]) => x === renderer.getLaneX(2))).toHaveLength(1);
    // Top-crossing edge (lane 5 -> 0) must still be stroked ONCE from crossingEdges.
    expect(moveToCalls.filter(([x]) => x === renderer.getLaneX(5))).toHaveLength(1);

    // Hit-testing the bottom-exiting closing connector (lane 2 at abs row 250) still works.
    const bottomHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(2),
      (250 - rowOffset) * 32 + 16,
      rows,
      rowOffset,
      sliceEnd,
      scrollOffset,
      null,
      rowOffset,
      crossingEdges,
      totalRows,
    );
    expect(bottomHit?.kind).toBe("connector");
    expect(bottomHit?.row.id).toBe("c220");
    expect(bottomHit?.connectorTarget).toBeNull();

    // Hit-testing the node where the top-crossing edge lands (abs row 260, lane 0) resolves cleanly.
    const topTargetHit = renderer.getGraphHitAtPoint(
      renderer.getLaneX(0),
      (260 - rowOffset) * 32 + 16,
      rows,
      rowOffset,
      sliceEnd,
      scrollOffset,
      null,
      rowOffset,
      crossingEdges,
      totalRows,
    );
    expect(topTargetHit?.kind).toBe("node");
    expect(topTargetHit?.row.id).toBe("c260");
  });

  it("matches full-graph rendering for initial and scrolled slices and satisfies graph invariants", () => {
    const renderer = new GraphRenderer({ rowHeight: 32, originX: 16, laneWidth: 16 });
    const totalRows = 400;

    // Build a deterministic 400-row full graph with:
    // - Trunk staying in lane 0
    // - Long closing edge: row 20 (lane 1) -> row 280 (lane 0), span 260 (exits 250-row initial slice, crosses scrolled slice [150..300))
    // - Long merge edge: row 190 (lane 0) -> row 320 (lane 2), span 130 (exits 250-row initial slice, exits scrolled slice [150..300))
    // - Short closing edge: row 240 (lane 3) -> row 255 (lane 0), span 15 (exits 250-row initial slice)
    const fullRows: VisualCommitRow[] = Array.from({ length: totalRows }, (_, i) => {
      const isRoot = i === totalRows - 1;
      return {
        ...makeSliceRow(i),
        active_lanes: [0],
        active_lane_colors: [0],
        parent_ids: isRoot ? [] : [`c${i + 1}`],
        connections: isRoot
          ? []
          : [
              {
                from_lane: 0,
                to_lane: 0,
                to_row_offset: 1,
                color_index: 0,
                is_merge: false,
                is_dangling: false,
              },
            ],
        is_root: isRoot,
      };
    });

    // Row 20: closing branch on lane 1 -> row 280 (lane 0)
    fullRows[20].lane = 1;
    fullRows[20].color_index = 1;
    fullRows[20].is_mainline = false;
    fullRows[20].active_lanes = [0, 1];
    fullRows[20].active_lane_colors = [0, 1];
    fullRows[20].parent_ids = ["c280"];
    fullRows[20].connections = [
      {
        from_lane: 1,
        to_lane: 0,
        to_row_offset: 260,
        color_index: 1,
        is_merge: false,
        is_dangling: false,
      },
    ];

    // Row 190: merge commit on lane 0 -> lane 0 (row 191) and lane 2 (row 320)
    fullRows[190].is_merge = true;
    fullRows[190].parent_ids = ["c191", "c320"];
    fullRows[190].connections.push({
      from_lane: 0,
      to_lane: 2,
      to_row_offset: 130,
      color_index: 2,
      is_merge: true,
      is_dangling: false,
    });

    // Row 240: short closing branch on lane 3 -> row 255 (lane 0)
    fullRows[240].lane = 3;
    fullRows[240].color_index = 3;
    fullRows[240].is_mainline = false;
    fullRows[240].active_lanes = [0, 3];
    fullRows[240].active_lane_colors = [0, 3];
    fullRows[240].parent_ids = ["c255"];
    fullRows[240].connections = [
      {
        from_lane: 3,
        to_lane: 0,
        to_row_offset: 15,
        color_index: 3,
        is_merge: false,
        is_dangling: false,
      },
    ];

    // Property checks on the solved graph:
    // 1. Trunk (is_mainline) stays in lane 0.
    for (const r of fullRows) {
      if (r.is_mainline) {
        expect(r.lane).toBe(0);
      }
    }
    // 2. No shared cells: every commit occupies a distinct (row, lane) cell.
    const occupiedCells = new Set<string>();
    for (let i = 0; i < fullRows.length; i++) {
      const cell = `${i}:${fullRows[i].lane}`;
      expect(occupiedCells.has(cell)).toBe(false);
      occupiedCells.add(cell);
    }

    const extractStrokes = (calls: Array<Record<string, unknown>>) => {
      const strokes: Array<{ startX: number; startY: number; style: unknown }> = [];
      let lastMove: { x: number; y: number } | null = null;
      for (const c of calls) {
        if (c.op === "beginPath") {
          lastMove = null;
        } else if (c.op === "moveTo") {
          lastMove = { x: c.x as number, y: c.y as number };
        } else if (c.op === "stroke" && lastMove) {
          strokes.push({ startX: lastMove.x, startY: lastMove.y, style: c.style });
        }
      }
      return strokes;
    };

    const renderWindow = (
      sliceRows: VisualCommitRow[],
      winStart: number,
      winEnd: number,
      rowOffset: number,
      crossingEdges: CrossingEdge[],
    ) => {
      const scrollOffset = winStart * 32;
      const viewHeight = (winEnd - winStart) * 32;
      const stripRec = makeRecordingCtx(viewHeight);
      renderer.render(stripRec.ctx, sliceRows, winStart, winEnd, scrollOffset, undefined, {
        viewportHeight: viewHeight,
        skipLongConnectors: true,
        crossingEdges,
        rowOffset,
        totalRows,
      });
      const longRec = makeRecordingCtx(viewHeight);
      renderer.drawLongConnectors(longRec.ctx, sliceRows, winStart, winEnd, scrollOffset, viewHeight, {
        crossingEdges,
        rowOffset,
        totalRows,
      });
      return {
        stripCalls: stripRec.calls,
        longCalls: longRec.calls,
        longStrokes: extractStrokes(longRec.calls),
      };
    };

    // Parity 1: Initial 250-row slice with crossingEdges: [] vs full-graph render on [180..245)
    // (leaving 5 rows for render()'s bottom fudge band while still covering rows 20, 190, and 240).
    const initialSlice = fullRows.slice(0, 250);
    const fullInitialWin = renderWindow(fullRows, 180, 245, 0, []);
    const slicedInitialWin = renderWindow(initialSlice, 180, 245, 0, []);
    expect(slicedInitialWin.longCalls).toEqual(fullInitialWin.longCalls);
    expect(slicedInitialWin.stripCalls).toEqual(fullInitialWin.stripCalls);
    // Both long edges (row 20 -> 280 and row 190 -> 320) are drawn in the overlay.
    expect(slicedInitialWin.longStrokes).toHaveLength(2);

    // Parity 2: Scrolled slice [150..300) with server-provided crossingEdges vs full-graph render on [180..260)
    const scrolledOffset = 150;
    const scrolledSlice = fullRows.slice(scrolledOffset, 300);
    const scrolledCrossingEdges: CrossingEdge[] = [
      // Top-crossing: row 20 -> 280
      { child_row: 20, target_row: 280, from_lane: 1, to_lane: 0, color_index: 1, is_merge: false },
      // Bottom-exiting long: row 190 -> 320 (also present in scrolledSlice[40].connections)
      { child_row: 190, target_row: 320, from_lane: 0, to_lane: 2, color_index: 2, is_merge: true },
    ];
    const fullScrolledWin = renderWindow(fullRows, 180, 260, 0, []);
    const slicedScrolledWin = renderWindow(
      scrolledSlice,
      180,
      260,
      scrolledOffset,
      scrolledCrossingEdges,
    );
    expect(slicedScrolledWin.longCalls).toEqual(fullScrolledWin.longCalls);
    expect(slicedScrolledWin.longStrokes).toHaveLength(2);

    // Determinism: repeated renders produce byte-identical call logs.
    const repeatInitialWin = renderWindow(initialSlice, 180, 245, 0, []);
    expect(repeatInitialWin.longCalls).toEqual(slicedInitialWin.longCalls);
    expect(repeatInitialWin.stripCalls).toEqual(slicedInitialWin.stripCalls);
  });
});
