/**
 * Pure windowing math for fixed-row-height virtual lists.
 *
 * `start` is the first row to render and `end` one past the last, clamped to
 * `[0, totalRows]`. The band is
 * `[max(0, firstVisible - overscan), min(totalRows, lastVisibleExclusive + overscan)]`
 * so scrolling never exposes an unpainted edge; it is computed from the
 * unclamped first-visible row so a top-clamped start cannot add the top
 * overscan twice. A non-finite scrollTop fails closed and paints nothing.
 */
export interface VirtualWindow {
  start: number;
  end: number;
}

/**
 * Clamps a scroll position to the largest offset that still shows content:
 * `min(scrollTop, max(0, total * rowHeight - viewportHeight))`.
 *
 * VirtualList derives its window from this instead of the raw bindable, so a
 * list that shrinks under a deep anchor (whitespace collapse, file switch)
 * paints its tail on the very first frame instead of the empty
 * `{total, total}` window `computeWindow` returns for offsets past the end.
 * The browser's own asynchronous clamp then converges the bindable back via
 * the scroll event. Every degenerate input fails closed to 0 — a non-finite
 * anchor has no position worth preserving, and unmeasurable geometry has no
 * scrollable content — rather than leaking NaN out of `Math.min`.
 */
export function clampScrollTop(
  scrollTop: number,
  total: number,
  rowHeight: number,
  viewportHeight: number
): number {
  if (!Number.isFinite(scrollTop)) return 0;
  const safeScrollTop = Math.max(0, scrollTop);
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(rowHeight) || rowHeight <= 0) {
    return 0;
  }
  // A non-finite or negative viewport cannot bound scrolling either. Zero is
  // a legitimate pre-measurement state and just caps at the spacer height.
  if (!Number.isFinite(viewportHeight) || viewportHeight < 0) return 0;
  const maxScroll = Math.max(0, total * rowHeight - viewportHeight);
  return Math.min(safeScrollTop, maxScroll);
}

export function computeWindow(
  scrollTop: number,
  viewportHeight: number,
  totalRows: number,
  rowHeight: number,
  overscan: number
): VirtualWindow {
  if (!Number.isFinite(totalRows) || totalRows <= 0 || !Number.isFinite(rowHeight) || rowHeight <= 0) {
    return { start: 0, end: 0 };
  }
  if (!Number.isFinite(scrollTop)) {
    // An unknown scroll anchor paints nothing instead of guessing the top.
    return { start: 0, end: 0 };
  }
  const safeScrollTop = Math.max(0, scrollTop);
  // A non-finite overscan must clamp to 0 like every other degenerate input:
  // Math.max(0, Math.floor(NaN)) is NaN and would poison start/end below.
  // Positive infinity overscan renders the whole list.
  const scan =
    overscan === Number.POSITIVE_INFINITY
      ? totalRows
      : Number.isFinite(overscan)
        ? Math.max(0, Math.floor(overscan))
        : 0;
  const firstVisible = Math.floor(safeScrollTop / rowHeight);
  // A scroll position past the final row (elastic overscroll, stale spacer
  // height) must not produce a start beyond the list.
  const start = Math.max(0, Math.min(firstVisible - scan, totalRows));
  const visibleCount =
    Number.isFinite(viewportHeight) && viewportHeight > 0 ? Math.ceil(viewportHeight / rowHeight) : 0;
  // Covers [firstVisible - scan, firstVisible + visible + scan): one overscan
  // band on each side of what is actually on screen.
  const end = Math.max(start, Math.min(totalRows, firstVisible + visibleCount + scan));
  return { start, end };
}

/**
 * Last-line guarantee over a computed window: if renderable content exists
 * (finite positive total, row height and viewport) but the band collapsed to
 * empty, paint one real row instead of a blank pane.
 *
 * `computeWindow` deliberately returns `{totalRows, totalRows}` for anchors
 * past the content, and even a clamped anchor can land there through pure
 * float round-trip: at the cap, `fl(fl(total * rowHeight) - viewportHeight)`
 * divided back by `rowHeight` can overshoot the last row by more than the
 * overscan (one ulp of a 1e300-row product dwarfs any sane overscan). The
 * component runs this after `computeWindow` so the tail frame always shows
 * the final row; anything already non-empty — or degenerate geometry, or
 * totals beyond array scale where "row N" has no identity — passes through
 * untouched.
 */
export function ensureNonEmptyWindow(
  win: VirtualWindow,
  totalRows: number,
  rowHeight: number,
  viewportHeight: number
): VirtualWindow {
  if (
    win.end > win.start ||
    !Number.isFinite(totalRows) ||
    totalRows <= 0 ||
    totalRows > Number.MAX_SAFE_INTEGER ||
    !Number.isFinite(rowHeight) ||
    rowHeight <= 0 ||
    !Number.isFinite(viewportHeight) ||
    viewportHeight <= 0
  ) {
    return win;
  }
  const start = Math.max(0, Math.min(win.start, totalRows - 1));
  const end = Math.min(totalRows, start + 1);
  // Beyond-safe-integer arithmetic can leave start+1 unrepresentable; then
  // no band is expressible and the input window is returned as-is.
  return end > start ? { start, end } : win;
}

/**
 * Maximum physical CSS height for the virtual scroll spacer element.
 *
 * Browsers silently clamp CSS element heights (Chromium/WebKit/Gecko cap
 * between ~8M and ~33M px, and sub-pixel precision degrades well before that).
 * Keeping the DOM spacer at or below 1,000,000 px guarantees smooth scrolling
 * past 80,000–250,000+ rows while external callers keep using logical pixel
 * coordinates (`rowIndex * rowHeight`).
 */
export const MAX_VIRTUAL_SPACER_HEIGHT = 1_000_000;

export interface VirtualScrollMetrics {
  /** Unscaled content height (`totalRows * rowHeight`). */
  logicalHeight: number;
  /** Physical CSS spacer height (`<= maxSpacerHeight` when scaled). */
  spacerHeight: number;
  /** Maximum logical scroll offset (`max(0, logicalHeight - viewportHeight)`). */
  logicalMaxScroll: number;
  /** Maximum physical DOM scroll offset (`max(0, spacerHeight - viewportHeight)`). */
  domMaxScroll: number;
  /** True when `logicalHeight > maxSpacerHeight` and scroll coordinates are scaled. */
  scaled: boolean;
}

/**
 * Computes physical vs logical scroll geometry for a virtual list.
 * Degenerate inputs fail closed to zero height and unscaled metrics.
 */
export function computeScrollMetrics(
  totalRows: number,
  rowHeight: number,
  viewportHeight: number,
  maxSpacerHeight: number = MAX_VIRTUAL_SPACER_HEIGHT
): VirtualScrollMetrics {
  if (!Number.isFinite(totalRows) || totalRows <= 0 || !Number.isFinite(rowHeight) || rowHeight <= 0) {
    return {
      logicalHeight: 0,
      spacerHeight: 0,
      logicalMaxScroll: 0,
      domMaxScroll: 0,
      scaled: false,
    };
  }
  const safeViewport = Number.isFinite(viewportHeight) && viewportHeight > 0 ? viewportHeight : 0;
  const safeCap =
    Number.isFinite(maxSpacerHeight) && maxSpacerHeight > 0
      ? maxSpacerHeight
      : MAX_VIRTUAL_SPACER_HEIGHT;
  const logicalHeight = totalRows * rowHeight;
  const scaled = logicalHeight > safeCap && safeCap > safeViewport;
  const spacerHeight = scaled ? safeCap : logicalHeight;
  const logicalMaxScroll = Math.max(0, logicalHeight - safeViewport);
  const domMaxScroll = Math.max(0, spacerHeight - safeViewport);
  return { logicalHeight, spacerHeight, logicalMaxScroll, domMaxScroll, scaled };
}

/** Converts a physical DOM `scrollTop` into logical scroll pixels. */
export function domScrollTopToLogical(
  domScrollTop: number,
  totalRows: number,
  rowHeight: number,
  viewportHeight: number,
  maxSpacerHeight: number = MAX_VIRTUAL_SPACER_HEIGHT
): number {
  if (!Number.isFinite(domScrollTop) || domScrollTop <= 0) return 0;
  const metrics = computeScrollMetrics(totalRows, rowHeight, viewportHeight, maxSpacerHeight);
  if (!metrics.scaled) return domScrollTop;
  if (metrics.domMaxScroll <= 0) return 0;
  const ratio = Math.min(1, domScrollTop / metrics.domMaxScroll);
  return ratio * metrics.logicalMaxScroll;
}

/** Converts a logical scroll offset into the corresponding physical DOM `scrollTop`. */
export function logicalScrollTopToDom(
  logicalScrollTop: number,
  totalRows: number,
  rowHeight: number,
  viewportHeight: number,
  maxSpacerHeight: number = MAX_VIRTUAL_SPACER_HEIGHT
): number {
  if (!Number.isFinite(logicalScrollTop) || logicalScrollTop <= 0) return 0;
  const metrics = computeScrollMetrics(totalRows, rowHeight, viewportHeight, maxSpacerHeight);
  if (!metrics.scaled) return Math.min(logicalScrollTop, metrics.domMaxScroll);
  if (metrics.logicalMaxScroll <= 0) return 0;
  const ratio = Math.min(1, logicalScrollTop / metrics.logicalMaxScroll);
  return ratio * metrics.domMaxScroll;
}

/**
 * Computes the CSS `translate3d(0, y, 0)` offset for the rendered row band.
 *
 * When unscaled, this is simply `winStart * rowHeight`. When scaled, the row
 * band is anchored relative to the physical DOM `domScrollTop` so row
 * `winStart` appears at the exact sub-row pixel offset dictated by
 * `logicalScrollTop` inside the capped spacer.
 */
export function rowTranslateY(
  winStart: number,
  logicalScrollTop: number,
  domScrollTop: number,
  rowHeight: number,
  scaled: boolean
): number {
  if (!Number.isFinite(winStart) || !Number.isFinite(rowHeight) || rowHeight <= 0) return 0;
  if (!scaled) return winStart * rowHeight;
  if (!Number.isFinite(logicalScrollTop) || !Number.isFinite(domScrollTop)) return 0;
  return Math.max(0, domScrollTop + (winStart * rowHeight - logicalScrollTop));
}
