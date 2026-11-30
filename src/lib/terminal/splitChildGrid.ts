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

/** The grid a terminal's own box holds. It must equal `m.rows` x `m.cols`: the formula's check against reality. */
export function ownGrid(m: FitMetrics): Grid {
  return cells(m.hostWidth, m.hostHeight, m);
}

/**
 * The grid of the pane the next split child of `parentPaneId` will be shown in,
 * or `null` when it will not be split beside it (cramped, full) or cannot be
 * known (the parent is not laid out, or its terminal has not been measured).
 *
 * `canvas` is the pane area as laid out now and `areaHeight` the height the
 * dock gives it: the canvas grows past that to give a split's panes their
 * minimum height, and an area that then scrolls loses `scrollbarWidth` of
 * width to a classic scrollbar (0 for an overlay one). `parentTree` is the
 * split tree the parent is in, `null` when it is alone.
 */
export function nextSplitChildGrid(input: {
  parentTree: SplitNode | null;
  parentPaneId: string;
  canvas: { width: number; height: number };
  areaHeight: number;
  scrollbarWidth?: number;
  metrics: FitMetrics | null;
}): Grid | null {
  const { parentTree, parentPaneId, canvas, areaHeight, metrics, scrollbarWidth = 0 } = input;
  if (!metrics || !(canvas.width > 0) || !(canvas.height > 0)) return null;
  const placeholder = "\u0000split-child";
  const next = planChildSplit(parentTree, parentPaneId, placeholder, canvas.width, canvas.height);
  if (!next || !leafPaneIds(next).includes(placeholder)) return null;
  const childBox = computeSplitLayout(next, parentPaneId, null).panes[placeholder];
  const parentBox = computeSplitLayout(parentTree, parentPaneId, null).panes[parentPaneId];
  if (!childBox || !parentBox) return null;
  // The canvas the child is laid out on is the one after the split: never shorter than its panes need.
  const nextHeight = Math.max(areaHeight, minimumSplitHeight(next, parentPaneId, null));
  const nextWidth =
    canvas.width + (canvas.height > areaHeight ? scrollbarWidth : 0) - (nextHeight > areaHeight ? scrollbarWidth : 0);
  const parentHasHeader = parentTree !== null && leafPaneIds(parentTree).length > 1;
  const frameWidth = parentBox.width * canvas.width - metrics.hostWidth;
  const frameHeight =
    parentBox.height * canvas.height - metrics.hostHeight + (parentHasHeader ? 0 : SPLIT_PANE_HEADER_PX);
  return cells(
    childBox.width * nextWidth - frameWidth,
    childBox.height * nextHeight - frameHeight,
    metrics,
  );
}

/** The scrollbar width xterm's viewport uses when the options name none (`ViewportConstants.DEFAULT_SCROLL_BAR_WIDTH`). */
const DEFAULT_SCROLLBAR_WIDTH = 14;

/** The parts of an xterm `Terminal` a fit reads. */
export interface FitSource {
  element?: HTMLElement | null;
  options: { scrollback?: number; scrollbar?: { showScrollbar?: boolean; width?: number } };
  dimensions?: { css: { cell: { width: number; height: number } } };
  rows: number;
  cols: number;
}

/**
 * Reads the box and the cell size `FitAddon.proposeDimensions` computes the
 * terminal's grid from, with the same reads, so `ownGrid` of the answer is the
 * grid the fit produced. `null` while the terminal has no cell size or box.
 */
export function readFitMetrics(term: FitSource): FitMetrics | null {
  const element = term.element;
  const host = element?.parentElement;
  const cell = term.dimensions?.css.cell;
  if (!element || !host || !cell || !(cell.width > 0) || !(cell.height > 0)) return null;
  const view = host.ownerDocument.defaultView ?? window;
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
