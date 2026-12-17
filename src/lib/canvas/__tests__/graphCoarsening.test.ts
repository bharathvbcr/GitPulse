import { describe, expect, it } from "vitest";
import {
  GraphRenderer,
  type SupernodeMeta,
  type VisualCommitRow,
} from "../GraphRenderer";

interface RecordedCall {
  op: string;
  args: unknown[];
}

function recordingContext() {
  const calls: RecordedCall[] = [];
  const ctx: Record<string, unknown> = {
    canvas: { height: 600, width: 400 },
    lineWidth: 2,
    lineCap: "round",
    lineJoin: "round",
    imageSmoothingEnabled: true,
    strokeStyle: "",
    fillStyle: "",
    globalAlpha: 1,
    globalCompositeOperation: "source-over",
    font: "",
    textAlign: "left",
    textBaseline: "alphabetic",
    save: () => calls.push({ op: "save", args: [] }),
    restore: () => calls.push({ op: "restore", args: [] }),
    beginPath: () => calls.push({ op: "beginPath", args: [] }),
    closePath: () => calls.push({ op: "closePath", args: [] }),
    moveTo: (...args: unknown[]) => calls.push({ op: "moveTo", args }),
    lineTo: (...args: unknown[]) => calls.push({ op: "lineTo", args }),
    bezierCurveTo: (...args: unknown[]) => calls.push({ op: "bezierCurveTo", args }),
    arc: (...args: unknown[]) => calls.push({ op: "arc", args }),
    fill: () => calls.push({ op: "fill", args: [] }),
    stroke: () => calls.push({ op: "stroke", args: [] }),
    fillText: (...args: unknown[]) => calls.push({ op: "fillText", args }),
  };
  return { ctx: ctx as unknown as CanvasRenderingContext2D, calls };
}

function makeRow(id: string, partial: Partial<VisualCommitRow> = {}): VisualCommitRow {
  return {
    id,
    parent_ids: [],
    summary: id,
    author_name: "Ada",
    author_email: "ada@example.com",
    timestamp: 1_700_000_000,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: false,
    is_mainline: true,
    ...partial,
  };
}

describe("GraphRenderer feature-gated supernode coarsening", () => {
  const rows: VisualCommitRow[] = [
    makeRow("m0", {
      parent_ids: ["c1"],
      is_merge: true,
      connections: [
        { from_lane: 0, to_lane: 0, to_row_offset: 1, is_merge: false, color_index: 0 },
      ],
    }),
    makeRow("c1", {
      parent_ids: ["c5"],
      connections: [
        { from_lane: 0, to_lane: 0, to_row_offset: 1, is_merge: false, color_index: 0 },
      ],
    }),
    makeRow("c5", { is_root: true }),
  ];

  const supernodes = new Map<string, SupernodeMeta>([
    [
      "m0",
      {
        id: "m0",
        kind: "squash_merge_bubble",
        head_id: "m0",
        tail_id: "f1",
        commit_count: 6,
        oldest_timestamp: 1_700_000_100,
        newest_timestamp: 1_700_000_600,
        merge_commit_id: "m0",
        branch_label: "feat/csm",
      },
    ],
    [
      "c1",
      {
        id: "c1",
        kind: "linear_chain",
        head_id: "c1",
        tail_id: "c4",
        commit_count: 4,
        oldest_timestamp: 1_700_000_010,
        newest_timestamp: 1_700_000_040,
      },
    ],
  ]);

  it("does not mutate default rendering or hit-testing when coarseningEnabled is disabled", () => {
    const renderer = new GraphRenderer();
    const baseline = recordingContext();
    renderer.render(baseline.ctx, rows, 0, rows.length, 0);

    const disabledWithMeta = recordingContext();
    renderer.render(disabledWithMeta.ctx, rows, 0, rows.length, 0, undefined, {
      coarseningEnabled: false,
      supernodes,
    });

    expect(disabledWithMeta.calls).toEqual(baseline.calls);
    expect(
      renderer.getSupernodeAtPoint(
        renderer.getLaneX(0),
        renderer.getRowY(0, 0),
        rows,
        0,
        rows.length,
        0,
        { coarseningEnabled: false, supernodes },
      ),
    ).toBeNull();
  });

  it("renders supernode count badges when coarseningEnabled is true", () => {
    const renderer = new GraphRenderer();
    const enabled = recordingContext();
    renderer.render(enabled.ctx, rows, 0, rows.length, 0, undefined, {
      coarseningEnabled: true,
      supernodes,
    });

    const texts = enabled.calls
      .filter((c) => c.op === "fillText")
      .map((c) => c.args[0]);
    expect(texts).toContain("+6");
    expect(texts).toContain("4");
  });

  it("supports interactive per-supernode expand and collapse in place", () => {
    const renderer = new GraphRenderer();
    const hit0 = renderer.getSupernodeAtPoint(
      renderer.getLaneX(0),
      renderer.getRowY(0, 0),
      rows,
      0,
      rows.length,
      0,
      { coarseningEnabled: true, supernodes },
    );
    expect(hit0?.supernode.id).toBe("m0");
    expect(hit0?.expanded).toBe(false);

    // Expand only m0; c1 stays collapsed.
    expect(renderer.toggleSupernode("m0")).toBe(true);
    expect(renderer.isSupernodeExpanded("m0")).toBe(true);
    expect(renderer.isSupernodeExpanded("c1")).toBe(false);

    const afterExpand = recordingContext();
    renderer.render(afterExpand.ctx, rows, 0, rows.length, 0, undefined, {
      coarseningEnabled: true,
      supernodes,
    });
    const textsAfterExpand = afterExpand.calls
      .filter((c) => c.op === "fillText")
      .map((c) => c.args[0]);
    expect(textsAfterExpand).not.toContain("+6");
    expect(textsAfterExpand).toContain("4");

    // Collapse m0 back to its CSM bubble.
    expect(renderer.collapseSupernode("m0")).toBe(true);
    expect(renderer.collapseSupernode("m0")).toBe(false);
    expect(renderer.isSupernodeExpanded("m0")).toBe(false);
  });
});
