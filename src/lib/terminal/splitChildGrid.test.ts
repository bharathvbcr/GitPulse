import { describe, expect, it } from "vitest";
import {
  nextSplitChildGrid,
  ownGrid,
  readFitMetrics,
  SPLIT_PANE_HEADER_PX,
  type FitMetrics,
  type Grid,
} from "./splitChildGrid";
import {
  computeSplitLayout,
  leafPaneIds,
  MAX_SPLIT_PANES,
  minimumSplitHeight,
  planChildSplit,
  type SplitNode,
} from "./splitTree";

/** What the panel's CSS lays out, written out independently of the code under test. */
const CELL = { width: 8.4, height: 17 };
const PANE_PADDING = 16; // `p-2` around the terminal host
const FIT_INSET = { width: 4 + 14, height: 4 }; // terminal padding plus scrollbar

interface Shown {
  /** The dock's pane area, and the width a classic scrollbar takes from it once its canvas is taller. */
  canvas: { width: number; height: number };
  areaHeight: number;
  scrollbar?: number;
}

/** The canvas a tree is laid out on: as tall as its panes need, and narrower by the scrollbar it makes the area show. */
function canvasOf(tree: SplitNode | null, shown: Shown) {
  const height = Math.max(shown.areaHeight, minimumSplitHeight(tree, "p", null));
  return { width: shown.canvas.width - (height > shown.areaHeight ? (shown.scrollbar ?? 0) : 0), height };
}

/** The terminal a pane really holds: its host box, and the grid `FitAddon` floors out of it. */
function terminalIn(tree: SplitNode | null, id: string, shown: Shown): FitMetrics {
  const canvas = canvasOf(tree, shown);
  const canvasHeight = canvas.height;
  const box = computeSplitLayout(tree, id, null).panes[id]!;
  const hostWidth = box.width * canvas.width - PANE_PADDING;
  const hostHeight = box.height * canvasHeight - (tree ? SPLIT_PANE_HEADER_PX : 0) - PANE_PADDING;
  const metrics: FitMetrics = {
    rows: 0,
    cols: 0,
    cellWidth: CELL.width,
    cellHeight: CELL.height,
    hostWidth,
    hostHeight,
    insetWidth: FIT_INSET.width,
    insetHeight: FIT_INSET.height,
  };
  const grid = ownGrid(metrics);
  return { ...metrics, ...grid };
}

/** The hint for the next child of `parent`, and the grid that child really has once adopted. */
function hintAndActual(tree: SplitNode | null, parent: string, child: string, shown: Shown) {
  const canvas = canvasOf(tree, shown);
  const hint = nextSplitChildGrid({
    parentTree: tree,
    parentPaneId: parent,
    canvas,
    areaHeight: shown.areaHeight,
    scrollbarWidth: shown.scrollbar ?? 0,
    metrics: terminalIn(tree, parent, shown),
  });
  const next = planChildSplit(tree, parent, child, canvas.width, canvas.height);
  const actual: Grid | null = next ? gridOf(terminalIn(next, child, shown)) : null;
  return { hint, actual, next };
}

const gridOf = (m: FitMetrics): Grid => ({ rows: m.rows, cols: m.cols });

describe("nextSplitChildGrid", () => {
  for (const [label, shown] of [
    ["a tall dock", { canvas: { width: 1403, height: 0 }, areaHeight: 783 }],
    ["a compact dock", { canvas: { width: 1177, height: 0 }, areaHeight: 412 }],
    ["a wide short dock", { canvas: { width: 1920, height: 0 }, areaHeight: 321 }],
    ["a short dock whose area then scrolls under a classic scrollbar", { canvas: { width: 1403, height: 0 }, areaHeight: 300, scrollbar: 15 }],
    ["a tall dock with overlay scrollbars", { canvas: { width: 1403, height: 0 }, areaHeight: 300, scrollbar: 0 }],
  ] as [string, Shown][]) {
    it(`gives the 1st, 2nd and 3rd split child the grid it is adopted at (${label})`, () => {
      let tree: SplitNode | null = null;
      const seen: Grid[] = [];
      for (const child of ["c1", "c2", "c3", "c4"]) {
        const { hint, actual, next } = hintAndActual(tree, "p", child, shown);
        expect(actual, `${child} is split in`).not.toBeNull();
        expect(hint, `the grid of ${child}'s pane`).toEqual(actual);
        seen.push(hint!);
        tree = next;
      }
      // The hint tracks the layout: each added pane changes what the next one gets.
      expect(new Set(seen.map((g) => `${g.rows}x${g.cols}`)).size).toBeGreaterThan(1);
    });
  }

  it("reproduces the parent's own grid from its own box (the formula against the fit)", () => {
    const m = terminalIn(null, "p", { canvas: { width: 1403, height: 0 }, areaHeight: 783 });
    expect(ownGrid(m)).toEqual({ rows: m.rows, cols: m.cols });
  });

  it("answers none when the area is too narrow to split (the child becomes a tab)", () => {
    const shown = { canvas: { width: 700, height: 0 }, areaHeight: 600 };
    const { hint, actual } = hintAndActual(null, "p", "c1", shown);
    expect(actual).toBeNull();
    expect(hint).toBeNull();
  });

  it("answers none once the split is full", () => {
    const shown = { canvas: { width: 1920, height: 0 }, areaHeight: 1000 };
    let tree: SplitNode | null = null;
    for (let i = 1; i < MAX_SPLIT_PANES; i++) tree = planChildSplit(tree, "p", `c${i}`, 1920, 1000);
    expect(leafPaneIds(tree)).toHaveLength(MAX_SPLIT_PANES);
    const { hint, actual } = hintAndActual(tree, "p", "late", shown);
    expect(actual).toBeNull();
    expect(hint).toBeNull();
  });

  it("answers none for a terminal that has not been measured or an area with no box", () => {
    const shown = { canvas: { width: 1403, height: 783 }, areaHeight: 783 };
    const input = { parentTree: null, parentPaneId: "p", canvas: shown.canvas, areaHeight: 783 };
    expect(nextSplitChildGrid({ ...input, metrics: null })).toBeNull();
    const m = terminalIn(null, "p", { canvas: { width: 1403, height: 0 }, areaHeight: 783 });
    expect(nextSplitChildGrid({ ...input, canvas: { width: 0, height: 0 }, metrics: m })).toBeNull();
  });
});

describe("readFitMetrics", () => {
  /** Plain objects standing in for the DOM: the reads are `getComputedStyle` on the host and the terminal element. */
  const source = (overrides: Record<string, unknown> = {}) => {
    const hostStyle = { width: "600.5px", height: "300px" };
    const elementStyle = { paddingLeft: "3px", paddingRight: "3px", paddingTop: "2px", paddingBottom: "2px" };
    const element: { parentElement?: unknown } = {};
    const host = {
      ownerDocument: { defaultView: { getComputedStyle: (el: unknown) => (el === element ? elementStyle : hostStyle) } },
    };
    element.parentElement = host;
    return {
      element,
      options: {},
      dimensions: { css: { cell: { width: 8, height: 16 } } },
      rows: 18,
      cols: 72,
      ...overrides,
    } as unknown as Parameters<typeof readFitMetrics>[0];
  };

  it("reads the box, the padding and the default scrollbar the way FitAddon does", () => {
    expect(readFitMetrics(source())).toEqual({
      rows: 18,
      cols: 72,
      cellWidth: 8,
      cellHeight: 16,
      hostWidth: 600.5,
      hostHeight: 300,
      insetWidth: 3 + 3 + 14,
      insetHeight: 4,
    });
  });

  it("takes no scrollbar off a terminal without scrollback or with the bar hidden", () => {
    for (const options of [{ scrollback: 0 }, { scrollbar: { showScrollbar: false } }]) {
      expect(readFitMetrics(source({ options }))?.insetWidth).toBe(6);
    }
    expect(readFitMetrics(source({ options: { scrollbar: { width: 10 } } }))?.insetWidth).toBe(16);
  });

  it("answers null until the terminal has a cell size", () => {
    expect(readFitMetrics(source({ dimensions: undefined }))).toBeNull();
  });
});
