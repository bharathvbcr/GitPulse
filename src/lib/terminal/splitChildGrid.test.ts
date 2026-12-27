// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  createCellSizeWatch,
  nextSplitChildGrid,
  nextSplitChildGrids,
  ownGrid,
  readFitMetrics,
  SPLIT_PANE_HEADER_PX,
  type FitMetrics,
  type Grid,
  type SplitSeqSeen,
  noteSplitSeq,
  splitSeqReport,
  pruneSplitSeq,
  SplitSeqBook,
  MAX_SPLIT_SEQ_ABOVE,
  MAX_SPLIT_SEQ_PARENTS,
} from "./splitChildGrid";
import {
  computeSplitLayout,
  leafPaneIds,
  MAX_SPLIT_PANES,
  minimumSplitHeight,
  planChildSplit,
  splitPane,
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
  const box = computeSplitLayout(tree, id, null, shown.areaHeight).panes[id]!;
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

describe("nextSplitChildGrids", () => {
  const shown: Shown = { canvas: { width: 1403, height: 0 }, areaHeight: 300, scrollbar: 15 };
  const input = (tree: SplitNode | null) => ({
    parentTree: tree,
    parentPaneId: "p",
    canvas: canvasOf(tree, shown),
    areaHeight: shown.areaHeight,
    scrollbarWidth: shown.scrollbar ?? 0,
    metrics: terminalIn(tree, "p", shown),
  });

  // Consistency with the model the tests above use, not an oracle: the harness's `runAdopt`
  // measures the real panes' fitted grids against the same prediction.
  it("predicts each of the next children as the one after the one before it is laid out", () => {
    const grids = nextSplitChildGrids(input(null), 3);
    expect(grids).toHaveLength(3);
    let tree: SplitNode | null = null;
    grids.forEach((grid, i) => {
      const { actual, next } = hintAndActual(tree, "p", `c${i}`, shown);
      expect(grid, `child ${i}`).toEqual(actual);
      tree = next;
    });
    // Back-to-back children are not all given the first one's grid: that is the defect a single hint had.
    expect(new Set(grids.map((g) => `${g.rows}x${g.cols}`)).size).toBeGreaterThan(1);
  });

  it("starts with the grid nextSplitChildGrid answers", () => {
    expect(nextSplitChildGrids(input(null), 3)[0]).toEqual(nextSplitChildGrid(input(null)));
  });

  it("stops at the first child that will not be split beside its parent", () => {
    const narrow = { canvas: { width: 1920, height: 1000 }, areaHeight: 1000 };
    let tree: SplitNode | null = null;
    for (let i = 1; i < MAX_SPLIT_PANES - 1; i++) tree = planChildSplit(tree, "p", `c${i}`, 1920, 1000);
    const grids = nextSplitChildGrids({
      parentTree: tree,
      parentPaneId: "p",
      canvas: narrow.canvas,
      areaHeight: narrow.areaHeight,
      metrics: terminalIn(tree, "p", { ...narrow, canvas: { width: 1920, height: 0 } }),
    }, 3);
    expect(grids).toHaveLength(1);
  });

  it("predicts the held heights of an uneven split down in a short dock", () => {
    const uneven = splitPane(null, "p", "other", "col", "after", 0.25)!;
    const { hint, actual } = hintAndActual(uneven, "p", "c1", { canvas: { width: 1200, height: 0 }, areaHeight: 280 });
    expect(actual).not.toBeNull();
    expect(hint).toEqual(actual);
  });

  it("answers none while the parent is zoomed: the zoomed box is not the pane box the prediction starts from", () => {
    // A zoomed pane's terminal fills the whole area, so its measured box is wider than any pane of the split.
    const tree = planChildSplit(null, "p", "c1", 1403, 600)!;
    const full = { ...terminalIn(null, "p", { canvas: { width: 1403, height: 0 }, areaHeight: 600 }) };
    const zoomedInput = { parentTree: tree, parentPaneId: "p", canvas: { width: 1403, height: 600 }, areaHeight: 600, metrics: full };
    expect(nextSplitChildGrid({ ...zoomedInput, zoomed: true })).toBeNull();
    expect(nextSplitChildGrids({ ...zoomedInput, zoomed: true })).toEqual([]);
    // The same input unzoomed predicts a grid, and it is the wrong one: the box it was taken from was not the pane's.
    const wrong = nextSplitChildGrid(zoomedInput);
    const right = nextSplitChildGrid({ ...zoomedInput, metrics: terminalIn(tree, "p", { canvas: { width: 1403, height: 0 }, areaHeight: 600 }) });
    expect(wrong).not.toEqual(right);
  });
});

describe("createCellSizeWatch", () => {
  it("reports a changed cell size under an unchanged grid, once", () => {
    let cell: { width: number; height: number } | null = { width: 8, height: 16 };
    const seen: string[] = [];
    const check = createCellSizeWatch(() => cell, () => seen.push("changed"));
    check();
    expect(seen).toHaveLength(1); // the first measurement is news
    check();
    check();
    expect(seen).toHaveLength(1);
    cell = { width: 9, height: 16 }; // e.g. a renderer swap: the grid may be unchanged, the cell is not
    check();
    expect(seen).toHaveLength(2);
    check();
    expect(seen).toHaveLength(2);
  });

  it("does not report a terminal that has no measurement", () => {
    let cell: { width: number; height: number } | null = null;
    const seen: string[] = [];
    const check = createCellSizeWatch(() => cell, () => seen.push("changed"));
    check();
    cell = { width: 0, height: 0 };
    check();
    expect(seen).toEqual([]);
    cell = { width: 8, height: 16 };
    check();
    expect(seen).toHaveLength(1);
  });
});

describe("readFitMetrics", () => {
  /** Plain objects standing in for the DOM: the reads are `getComputedStyle` on the host and the terminal element. */
  const source = (overrides: Record<string, unknown> = {}, ratio?: number) => {
    const hostStyle = { width: "600.5px", height: "300px" };
    const elementStyle = { paddingLeft: "3px", paddingRight: "3px", paddingTop: "2px", paddingBottom: "2px" };
    const element: { parentElement?: unknown } = {};
    const host = {
      ownerDocument: { defaultView: { devicePixelRatio: ratio, getComputedStyle: (el: unknown) => (el === element ? elementStyle : hostStyle) } },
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

  /** The dimensions xterm's two renderers hold for one pinned 19 x 33 device-pixel cell at pixel ratio 2 and 61 x 13 cells. */
  const renderedAt2 = (renderer: "webgl" | "dom") => {
    const [cols, rows] = [61, 13];
    const deviceWidth = renderer === "dom" ? 19.001 : 19;
    const cssWidth = renderer === "dom" ? Math.round((deviceWidth * cols) / 2) / cols : 19 / 2;
    const cssHeight = renderer === "dom" ? Math.round((33 * rows) / 2) / rows : 33 / 2;
    return {
      device: { cell: { width: deviceWidth, height: 33 }, canvas: { width: deviceWidth * cols, height: 33 * rows } },
      css: { cell: { width: cssWidth, height: cssHeight }, canvas: { width: cssWidth * cols, height: cssHeight * rows } },
    };
  };

  it("cuts the box by the device cell, so both renderers read the same cell at an odd device width", () => {
    const gl = readFitMetrics(source({ dimensions: renderedAt2("webgl") }, 2));
    const dom = readFitMetrics(source({ dimensions: renderedAt2("dom") }, 2));
    expect(gl?.cellWidth).toBe(9.5);
    expect(dom?.cellWidth).toBe(9.5);
    expect(dom?.cellHeight).toBe(gl?.cellHeight);
  });

  it("answers null while the dimensions are from another pixel ratio than the window's", () => {
    expect(readFitMetrics(source({ dimensions: renderedAt2("webgl") }, 1))).toBeNull();
    expect(readFitMetrics(source({ dimensions: renderedAt2("webgl") }, 2))).not.toBeNull();
  });

  it("answers null until the terminal has a cell size", () => {
    expect(readFitMetrics(source({ dimensions: undefined }))).toBeNull();
  });
});

describe("split seq tracking", () => {
  it("keeps a gap open instead of reporting a high-water mark past it", () => {
    const seen = new Map<string, SplitSeqSeen>();
    noteSplitSeq(seen, "p", 2);
    expect(splitSeqReport(seen.get("p"))).toEqual({ seenSeq: 0, seenSeqs: [2] });
    noteSplitSeq(seen, "p", 1);
    expect(splitSeqReport(seen.get("p"))).toEqual({ seenSeq: 2, seenSeqs: [] });
    noteSplitSeq(seen, "p", 1);
    expect(splitSeqReport(seen.get("p"))).toEqual({ seenSeq: 2, seenSeqs: [] });
  });

  it("is bounded when a gap never fills", () => {
    const seen = new Map<string, SplitSeqSeen>();
    for (let seq = 2; seq < 200; seq += 1) noteSplitSeq(seen, "p", seq);
    const report = splitSeqReport(seen.get("p"));
    expect(report.seenSeqs.length).toBeLessThanOrEqual(MAX_SPLIT_SEQ_ABOVE);
    expect(report.seenSeq + report.seenSeqs.length).toBe(199);
  });

  it("an unknown parent reports nothing seen", () => {
    expect(splitSeqReport(undefined)).toEqual({ seenSeq: 0, seenSeqs: [] });
  });

  it("overflow keeps the seqs it retains apart from the gaps between them", () => {
    const seen = new Map<string, SplitSeqSeen>();
    for (let seq = 2; seq <= 200; seq += 2) noteSplitSeq(seen, "p", seq);
    const { seenSeq, seenSeqs } = splitSeqReport(seen.get("p"));
    const covers = (seq: number) => seq <= seenSeq || seenSeqs.includes(seq);
    expect(seenSeqs.length).toBeLessThanOrEqual(MAX_SPLIT_SEQ_ABOVE);
    expect(covers(200)).toBe(true);
    // An odd seq above the floor is a spawn that was never announced: it must stay uncovered.
    expect(covers(seenSeqs[0] - 1)).toBe(false);
    expect(covers(199)).toBe(false);
  });

  it("keeps a parent that has not been live, and prunes it once it has been and left", () => {
    const seen = new Map<string, SplitSeqSeen>();
    const everLive = new Set<string>();
    noteSplitSeq(seen, "not-yet-known", 1);
    noteSplitSeq(seen, "gone", 1);
    pruneSplitSeq(seen, new Set(["gone"]), everLive);
    expect([...seen.keys()].sort()).toEqual(["gone", "not-yet-known"]);
    pruneSplitSeq(seen, new Set(["not-yet-known"]), everLive);
    expect([...seen.keys()]).toEqual(["not-yet-known"]);
    pruneSplitSeq(seen, new Set(), everLive);
    expect([...seen.keys()]).toEqual([]);
  });

  it("is not held open by tabs that never start, and bounds parents that never appear", () => {
    const seen = new Map<string, SplitSeqSeen>();
    const everLive = new Set<string>();
    noteSplitSeq(seen, "closed", 1);
    pruneSplitSeq(seen, new Set(["closed"]), everLive);
    noteSplitSeq(seen, "never-a-tab", 1);
    pruneSplitSeq(seen, new Set(), everLive);
    expect([...seen.keys()]).toEqual(["never-a-tab"]);
    for (let n = 0; n < MAX_SPLIT_SEQ_PARENTS + 20; n += 1) noteSplitSeq(seen, `ghost-${n}`, 1);
    pruneSplitSeq(seen, new Set(), everLive);
    expect(seen.size).toBeLessThanOrEqual(MAX_SPLIT_SEQ_PARENTS);
  });

  it("keeps the record of started parents to the parents still live, however many come and go", () => {
    const seen = new Map<string, SplitSeqSeen>();
    const everLive = new Set<string>();
    for (let n = 0; n < 200; n += 1) {
      noteSplitSeq(seen, `p-${n}`, 1);
      pruneSplitSeq(seen, new Set([`p-${n}`]), everLive);
    }
    pruneSplitSeq(seen, new Set(), everLive);
    expect(everLive.size).toBe(0);
    expect(seen.size).toBe(0);
  });

  it("treats a parent that left and is announced for again as not started, so its entry waits for the next start", () => {
    const seen = new Map<string, SplitSeqSeen>();
    const everLive = new Set<string>();
    noteSplitSeq(seen, "p", 1);
    pruneSplitSeq(seen, new Set(["p"]), everLive);
    pruneSplitSeq(seen, new Set(), everLive);
    noteSplitSeq(seen, "p", 2);
    pruneSplitSeq(seen, new Set(), everLive);
    expect(seen.has("p")).toBe(true);
    pruneSplitSeq(seen, new Set(["p"]), everLive);
    pruneSplitSeq(seen, new Set(), everLive);
    expect(seen.has("p")).toBe(false);
  });
});

describe("SplitSeqBook, the panel's one owner of the seen seqs", () => {
  it("carries the seqs a mount drained into the first report of a parent that starts after the drain", () => {
    const book = new SplitSeqBook();
    // The mount drains two children of "p" and a first report runs before p's attach reaches started: p is not live yet.
    book.note("p", 1);
    book.note("p", 3);
    book.prune(new Set(["other"]));
    book.prune(new Set(["other"]));
    // p starts: its first report names what the drain told the view.
    expect(book.report("p")).toEqual({ seenSeq: 1, seenSeqs: [3] });
    book.prune(new Set(["p", "other"]));
    expect(book.report("p")).toEqual({ seenSeq: 1, seenSeqs: [3] });
  });

  it("forgets a parent once it has been live and left", () => {
    const book = new SplitSeqBook();
    book.note("p", 1);
    book.prune(new Set(["p"]));
    book.prune(new Set());
    expect(book.has("p")).toBe(false);
    expect(book.report("p")).toEqual({ seenSeq: 0, seenSeqs: [] });
  });
});
