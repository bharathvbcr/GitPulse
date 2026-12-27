// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The grid the next split child of a session will be shown at.
 *
 * An orchestrated child is spawned by the backend, which cannot lay out a
 * pane. A child started at any size but the one it is adopted at is resized by
 * its adoption, which sends it `SIGWINCH` and has a full-screen program repaint
 * over a screen the replay already drew. So the view works out the grid of the
 * pane `handleChildSpawned` will give the child, from the same split decision
 * (`planChildSplit`) and layout (`computeSplitLayout`), and tells the backend
 * before the child exists.
 *
 * The pane's grid is derived from the parent's own measured fit: the chrome
 * around a pane is the parent's pane box less the box its terminal fits, so the
 * child's grid needs no copy of the panel's padding or scrollbar rules.
 */
import {
  computeSplitLayout,
  leafPaneIds,
  minimumSplitHeight,
  planChildSplit,
  type SplitNode,
} from "./splitTree";
import { dimensionsAreCurrent, fitCell, type CellDims } from "./cellAdvance";

/** Height of the header a pane has only inside a split (the template's `h-7`). */
export const SPLIT_PANE_HEADER_PX = 28;

/** The most rows or columns a grid is told (`spawnGridSize`). */
const MAX_CELLS = 1000;

/** What a terminal's fit measured, in CSS pixels, as `FitAddon.proposeDimensions` reads it. */
export interface FitMetrics {
  rows: number;
  cols: number;
  cellWidth: number;
  cellHeight: number;
  /** The box the terminal is fitted into (its parent element). */
  hostWidth: number;
  hostHeight: number;
  /** What the fit takes off that box: the terminal's padding, and the scrollbar across. */
  insetWidth: number;
  insetHeight: number;
}

export interface Grid {
  rows: number;
  cols: number;
}

/** The cells a fit area holds, with the floors and cap of `FitAddon` and `spawnGridSize`. */
function cells(hostWidth: number, hostHeight: number, m: FitMetrics): Grid {
  // `FitAddon` reads the box through `parseInt`, which floors it.
  const width = Math.floor(hostWidth) - m.insetWidth;
  const height = Math.floor(hostHeight) - m.insetHeight;
  return {
    cols: Math.min(MAX_CELLS, Math.max(2, Math.floor(width / m.cellWidth))),
    rows: Math.min(MAX_CELLS, Math.max(1, Math.floor(height / m.cellHeight))),
  };
}

/** The grid `term`'s box holds under the cell `fitCell` names; `undefined` while it has no cell size or box. */
export function proposeGrid(term: FitSource): Grid | undefined {
  const metrics = readFitMetrics(term);
  return metrics ? ownGrid(metrics) : undefined;
}

/** The grid a terminal's own box holds. It must equal `m.rows` x `m.cols`: the formula's check against reality. */
export function ownGrid(m: FitMetrics): Grid {
  return cells(m.hostWidth, m.hostHeight, m);
}

/** How many split children ahead the view predicts: an agent spawns a few back to back (`child_spawn_grid` keeps as many). */
export const SPLIT_CHILDREN_AHEAD = 3;

export interface SplitChildGridInput {
  parentTree: SplitNode | null;
  parentPaneId: string;
  canvas: { width: number; height: number };
  areaHeight: number;
  scrollbarWidth?: number;
  metrics: FitMetrics | null;
  /** The parent is zoomed: it fills the pane area and its child is hidden behind it, so no pane is laid out beside it. */
  zoomed?: boolean;
}

/**
 * The grids of the panes the next split children of `parentPaneId` will be
 * shown in, in spawn order: what each child is adopted at, assuming each
 * lands in the layout the one before it made. The list stops at the first
 * child that will not be split beside its parent (cramped, full) and is empty
 * when none will, or none can be known (the parent is not laid out, its
 * terminal has not been measured, or it is zoomed).
 *
 * `canvas` is the pane area as laid out now and `areaHeight` the height the
 * dock gives it: the canvas grows past that to give a split's panes their
 * minimum height, and an area that then scrolls loses `scrollbarWidth` of
 * width to a classic scrollbar (0 for an overlay one). `parentTree` is the
 * split tree the parent is in, `null` when it is alone.
 */
export function nextSplitChildGrids(input: SplitChildGridInput, count = SPLIT_CHILDREN_AHEAD): Grid[] {
  const { parentTree, parentPaneId, areaHeight, metrics, scrollbarWidth = 0, zoomed = false } = input;
  if (zoomed || !metrics || !(input.canvas.width > 0) || !(input.canvas.height > 0)) return [];
  const parentBox = computeSplitLayout(parentTree, parentPaneId, null, areaHeight).panes[parentPaneId];
  if (!parentBox) return [];
  // What surrounds a pane's terminal does not change as panes are added: read it off the parent as laid out now.
  const parentHasHeader = parentTree !== null && leafPaneIds(parentTree).length > 1;
  const frameWidth = parentBox.width * input.canvas.width - metrics.hostWidth;
  const frameHeight =
    parentBox.height * input.canvas.height - metrics.hostHeight + (parentHasHeader ? 0 : SPLIT_PANE_HEADER_PX);
  const grids: Grid[] = [];
  let tree = parentTree;
  let canvas = input.canvas;
  for (let n = 0; n < count; n++) {
    // Each child is split in where `handleChildSpawned` puts it: by `planChildSplit`, on the canvas the one before laid out.
    const placeholder = `\u0000split-child-${n}`;
    const next = planChildSplit(tree, parentPaneId, placeholder, canvas.width, canvas.height);
    if (!next || !leafPaneIds(next).includes(placeholder)) break;
    const childBox = computeSplitLayout(next, parentPaneId, null, areaHeight).panes[placeholder];
    if (!childBox) break;
    // The canvas the child is laid out on is the one after the split: never shorter than its panes need.
    const nextHeight = Math.max(areaHeight, minimumSplitHeight(next, parentPaneId, null));
    const nextWidth =
      canvas.width + (canvas.height > areaHeight ? scrollbarWidth : 0) - (nextHeight > areaHeight ? scrollbarWidth : 0);
    grids.push(cells(childBox.width * nextWidth - frameWidth, childBox.height * nextHeight - frameHeight, metrics));
    tree = next;
    canvas = { width: nextWidth, height: nextHeight };
  }
  return grids;
}

/** The grid of the pane the very next split child of `parentPaneId` will be shown in, or `null`: see `nextSplitChildGrids`. */
export function nextSplitChildGrid(input: SplitChildGridInput): Grid | null {
  return nextSplitChildGrids(input, 1)[0] ?? null;
}

/**
 * Calls `onChange` when the cell size `read` answers is not the one it last
 * answered: a renderer swap, a display with another pixel ratio or a font that
 * keeps the grid's rows and columns still changes how many a pane beside this
 * one holds, and the grid's own resize event does not fire for it. The
 * returned function is the check; call it wherever the cell size may have moved.
 * Reading none (the terminal is not measured) is not a change to report.
 */
export function createCellSizeWatch(
  read: () => { width: number; height: number } | null,
  onChange: () => void,
): () => void {
  let last = "";
  return () => {
    const cell = read();
    const key = cell && cell.width > 0 && cell.height > 0 ? `${cell.width}x${cell.height}` : "";
    if (key === last) return;
    last = key;
    if (key) onChange();
  };
}

/** The scrollbar width xterm's viewport uses when the options name none (`ViewportConstants.DEFAULT_SCROLL_BAR_WIDTH`). */
const DEFAULT_SCROLLBAR_WIDTH = 14;

/** The parts of an xterm `Terminal` a fit reads. */
export interface FitSource {
  element?: HTMLElement | null;
  options: { scrollback?: number; scrollbar?: { showScrollbar?: boolean; width?: number } };
  dimensions?: CellDims;
  rows: number;
  cols: number;
}

/**
 * Reads the box and the cell size the fit (`proposeGrid`, FitAddon's arithmetic
 * over `fitCell`) computes the terminal's grid from, with the same reads, so
 * `ownGrid` of the answer is the grid the fit produced. `null` while the terminal has no cell size or box, or its cell size is from another pixel ratio.
 */
export function readFitMetrics(term: FitSource): FitMetrics | null {
  const element = term.element;
  const host = element?.parentElement;
  if (!element || !host || !term.dimensions) return null;
  const view = host.ownerDocument.defaultView ?? window;
  // Dimensions from before a pixel-ratio change are not a cell to cut the box by: answer nothing, and the settle fit that follows the change measures again.
  if (!dimensionsAreCurrent(term.dimensions, view.devicePixelRatio)) return null;
  const cell = fitCell(term.dimensions, view.devicePixelRatio);
  if (!(cell.width > 0) || !(cell.height > 0)) return null;
  const hostStyle = view.getComputedStyle(host);
  const style = view.getComputedStyle(element);
  const px = (value: string) => parseInt(value, 10) || 0;
  const scrollbar = term.options.scrollbar?.showScrollbar ?? true;
  const scrollbarWidth =
    term.options.scrollback === 0 || !scrollbar ? 0 : (term.options.scrollbar?.width ?? DEFAULT_SCROLLBAR_WIDTH);
  return {
    rows: term.rows,
    cols: term.cols,
    cellWidth: cell.width,
    cellHeight: cell.height,
    hostWidth: Math.max(0, parseFloat(hostStyle.width) || 0),
    hostHeight: Math.max(0, parseFloat(hostStyle.height) || 0),
    insetWidth: px(style.paddingLeft) + px(style.paddingRight) + scrollbarWidth,
    insetHeight: px(style.paddingTop) + px(style.paddingBottom),
  };
}

/**
 * The `split_grid_seq`s a view has laid out for one parent: every seq up to
 * `floor`, plus the ones in `above`. Two spawns from one parent can be
 * announced out of order, so a single high-water mark cannot describe the
 * gap; the backend counts as not laid out whatever this does not hold.
 */
export interface SplitSeqSeen {
  floor: number;
  above: Set<number>;
}

/** How many seqs above a gap are kept; the backend forgets unseen children past the same bound. */
export const MAX_SPLIT_SEQ_ABOVE = 64;

/** Records that the view laid out the child that took `seq` for `parent`. */
export function noteSplitSeq(seen: Map<string, SplitSeqSeen>, parent: string, seq: number): void {
  let entry = seen.get(parent);
  if (!entry) {
    entry = { floor: 0, above: new Set() };
    seen.set(parent, entry);
  }
  if (seq <= entry.floor) return;
  entry.above.add(seq);
  // A gap that never fills (a spawn that failed before it was announced) must not hold the set open for good.
  if (entry.above.size > MAX_SPLIT_SEQ_ABOVE) {
    const lowest = Math.min(...entry.above);
    entry.above.delete(lowest);
    entry.floor = lowest;
  }
  while (entry.above.delete(entry.floor + 1)) entry.floor += 1;
}

/** The two fields a report carries: the contiguous floor and the seqs laid out above it. */
export function splitSeqReport(seen: SplitSeqSeen | undefined): { seenSeq: number; seenSeqs: number[] } {
  if (!seen) return { seenSeq: 0, seenSeqs: [] };
  return { seenSeq: seen.floor, seenSeqs: [...seen.above].sort((a, b) => a - b) };
}

/** How many parents' seqs are kept: parents that never start (a tab that never appears) are dropped oldest first. */
export const MAX_SPLIT_SEQ_PARENTS = 64;

/**
 * Forgets the parents that are gone. A parent is gone once it has been `live`
 * (named by a report) and no longer is: its tab closed or exited. A parent
 * that has not been live yet, whether its attach has not reached `started`
 * or its tab is not restored at all, keeps its seqs, which the first report
 * after its start still needs. `everLive` is the caller's record of the ids a
 * previous call saw live; it is updated here. Parents that never become live
 * are bounded by `MAX_SPLIT_SEQ_PARENTS`, oldest first.
 */
export function pruneSplitSeq(seen: Map<string, SplitSeqSeen>, live: ReadonlySet<string>, everLive: Set<string>): void {
  for (const id of live) everLive.add(id);
  for (const id of [...seen.keys()]) {
    if (!live.has(id) && everLive.has(id)) seen.delete(id);
  }
  for (const id of [...everLive]) if (!live.has(id)) everLive.delete(id);
  for (const id of seen.keys()) {
    if (seen.size <= MAX_SPLIT_SEQ_PARENTS) break;
    if (!live.has(id)) seen.delete(id);
  }
}

/**
 * What a panel keeps of the split children it has been told about: the seqs
 * per parent and the parents a report has named. The panel owns one and goes
 * through it, so the prune rule (a parent not yet started keeps what a mount
 * drained for it; one that has left loses it) has a single owner.
 */
export class SplitSeqBook {
  private readonly seen = new Map<string, SplitSeqSeen>();
  private readonly started = new Set<string>();

  /** Records that the view laid out the child that took `seq` for `parent`. */
  note(parent: string, seq: number): void {
    noteSplitSeq(this.seen, parent, seq);
  }

  /** The `seenSeq` and `seenSeqs` a report for `parent` carries. */
  report(parent: string): { seenSeq: number; seenSeqs: number[] } {
    return splitSeqReport(this.seen.get(parent));
  }

  /** Forgets the parents that have been live and no longer are; `live` is every parent the latest report named. */
  prune(live: ReadonlySet<string>): void {
    pruneSplitSeq(this.seen, live, this.started);
  }

  has(parent: string): boolean {
    return this.seen.has(parent);
  }
}
