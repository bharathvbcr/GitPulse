import { describe, expect, it } from "vitest";
import {
  buildPaneResizePresets,
  clampPaneSize,
  stepPaneSize,
} from "./paneResize";
import {
  findSplitPaneResizeInfo,
  splitBranchRatioForPanePercent,
} from "../terminal/splitPaneResize";
import type { SplitNode } from "../terminal/splitTree";

describe("paneResize helpers", () => {
  it("clamps pane sizes into [min, max] and handles degenerate bounds", () => {
    expect(clampPaneSize(120, 180, 520)).toBe(180);
    expect(clampPaneSize(600, 180, 520)).toBe(520);
    expect(clampPaneSize(248.4, 180, 520)).toBe(248);
    expect(clampPaneSize(Number.NaN, 180, 520)).toBe(180);
    expect(clampPaneSize(300, 200, 160)).toBe(200);
  });

  it("steps smaller and larger within bounds", () => {
    expect(stepPaneSize(248, -1, 24, 180, 520)).toBe(224);
    expect(stepPaneSize(248, 1, 24, 180, 520)).toBe(272);
    expect(stepPaneSize(188, -1, 24, 180, 520)).toBe(180);
    expect(stepPaneSize(510, 1, 24, 180, 520)).toBe(520);
  });

  it("builds Compact, Default, and Wide presets clamped to [min, max]", () => {
    const presets = buildPaneResizePresets({
      min: 180,
      max: 520,
      defaultValue: 260,
    });
    expect(presets.map((p) => p.label)).toEqual(["Compact", "Default", "Wide"]);
    expect(presets[0].value).toBeGreaterThanOrEqual(180);
    expect(presets[0].value).toBeLessThanOrEqual(presets[1].value);
    expect(presets[1].value).toBe(260);
    expect(presets[2].value).toBeGreaterThanOrEqual(presets[1].value);
    expect(presets[2].value).toBeLessThanOrEqual(520);

    const explicit = buildPaneResizePresets({
      min: 25,
      max: 75,
      defaultValue: 50,
      compactValue: 35,
      wideValue: 65,
    });
    expect(explicit.map((p) => p.value)).toEqual([35, 50, 65]);
  });

  it("locates the nearest split branch and side for nested split panes", () => {
    const tree: SplitNode = {
      kind: "branch",
      id: "root",
      direction: "row",
      ratio: 0.4,
      a: { kind: "leaf", paneId: "left" },
      b: {
        kind: "branch",
        id: "right-col",
        direction: "col",
        ratio: 0.6,
        a: { kind: "leaf", paneId: "top-right" },
        b: { kind: "leaf", paneId: "bottom-right" },
      },
    };

    expect(findSplitPaneResizeInfo(tree, "left")).toEqual({
      branchId: "root",
      direction: "row",
      paneFraction: 0.4,
      side: "a",
    });
    expect(findSplitPaneResizeInfo(tree, "top-right")).toEqual({
      branchId: "right-col",
      direction: "col",
      paneFraction: 0.6,
      side: "a",
    });
    expect(findSplitPaneResizeInfo(tree, "bottom-right")).toEqual({
      branchId: "right-col",
      direction: "col",
      paneFraction: 0.4,
      side: "b",
    });
    expect(findSplitPaneResizeInfo(tree, "missing")).toBeNull();
  });

  it("maps desired pane percent back to the branch a-side ratio", () => {
    expect(splitBranchRatioForPanePercent("a", 65)).toBeCloseTo(0.65);
    expect(splitBranchRatioForPanePercent("b", 65)).toBeCloseTo(0.35);
    expect(splitBranchRatioForPanePercent("a", 5)).toBeCloseTo(0.15);
    expect(splitBranchRatioForPanePercent("b", 95)).toBeCloseTo(0.15);
  });
});
