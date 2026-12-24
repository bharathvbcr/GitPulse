// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { GraphRenderer, type SupernodeMetadata } from "../GraphRenderer";
import { makeRecordingCtx, row } from "./recordingCtx";

function makePillCtx() {
  const { ctx, calls } = makeRecordingCtx(400);
  const raw = ctx as unknown as Record<string, unknown>;
  raw.arcTo = (x1: number, y1: number, x2: number, y2: number, r: number) => {
    calls.push({ op: "arcTo", x1, y1, x2, y2, r });
  };
  raw.closePath = () => {
    calls.push({ op: "closePath" });
  };
  return { ctx, calls };
}

function supernodeMeta(overrides: Partial<SupernodeMetadata> = {}): SupernodeMetadata {
  return {
    span_id: "span:lin:0123456789abcdef",
    kind: "linear_run",
    commit_count: 14,
    head_commit_id: "c1",
    tail_commit_id: "c14",
    ...overrides,
  };
}

describe("GraphRenderer supernode pills", () => {
  it("draws a +N pill centered on the backend-assigned lane coordinate without inventing lanes", () => {
    const renderer = new GraphRenderer();
    const { ctx, calls } = makePillCtx();
    const rows = [
      row({
        id: "c0",
        lane: 0,
        parent_ids: ["c1"],
        connections: [{ from_lane: 0, to_lane: 0, to_row_offset: 1, is_merge: false, color_index: 0 }],
      }),
      row({
        id: "c1",
        lane: 2,
        color_index: 2,
        active_lanes: [0, 2],
        active_lane_colors: [0, 2],
        parent_ids: ["c15"],
        connections: [{ from_lane: 2, to_lane: 0, to_row_offset: 1, is_merge: false, color_index: 2 }],
        supernode: supernodeMeta({ commit_count: 14 }),
      }),
      row({ id: "c15", lane: 0, is_root: true }),
    ];

    renderer.render(ctx, rows, 0, rows.length, 0, undefined, { viewportHeight: 400 });

    const textCall = calls.find((c) => c.op === "fillText" && c.text === "+14");
    expect(textCall).toBeDefined();
    expect(textCall?.x).toBe(renderer.getLaneX(2));
    const { rowHeight } = renderer.getConfig();
    expect(Number(textCall?.y)).toBeCloseTo(1 * rowHeight + rowHeight / 2, 0);
  });

  it("hit-tests across the full supernode pill width", () => {
    const renderer = new GraphRenderer();
    const rows = [
      row({
        id: "c1",
        lane: 1,
        color_index: 1,
        active_lanes: [0, 1],
        active_lane_colors: [0, 1],
        supernode: supernodeMeta({ commit_count: 120 }),
      }),
    ];

    const centerX = renderer.getLaneX(1);
    const centerY = renderer.getConfig().rowHeight / 2;

    // A normal commit dot only hits within ~nodeRadius + 4 (~8px); a "+120" pill
    // is wider and should hit near its right edge too.
    const edgeHit = renderer.getGraphHitAtPoint(centerX + 12, centerY, rows, 0, rows.length);
    expect(edgeHit?.kind).toBe("node");
    expect(edgeHit?.row.id).toBe("c1");
    expect(edgeHit?.row.supernode?.span_id).toBe("span:lin:0123456789abcdef");
  });

  it("accounts for supernode pill half-width in measureWidth", () => {
    const renderer = new GraphRenderer();
    const plain = [row({ id: "c0", lane: 0 })];
    const withPill = [
      row({
        id: "c0",
        lane: 0,
        supernode: supernodeMeta({ commit_count: 999 }),
      }),
    ];

    expect(renderer.measureWidth(withPill)).toBeGreaterThanOrEqual(renderer.measureWidth(plain));
  });
});
