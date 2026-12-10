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
 * Dynamic variable-height row offset index backed by a Fenwick tree (BIT) over
 * measured height deltas from `defaultRowHeight`.
 *
 * Construction is O(1) work (zero-initialized typed array), height updates are
 * O(log N), offset lookups are O(log N), and `findStartIndex` / `computeWindow`
 * run in O((log N)^2), keeping wrapped diffs up to 300,000+ rows responsive
 * without rebuilding an O(N) prefix-sum array on every `ResizeObserver` tick.
 */
export class VariableHeightIndex {
  readonly count: number;
  readonly defaultRowHeight: number;
  private readonly bit: Float64Array;
  private readonly overrides = new Map<number, number>();
  private totalDelta = 0;

  constructor(count: number, defaultRowHeight: number) {
    this.count = Number.isFinite(count) && count > 0 ? Math.floor(count) : 0;
    this.defaultRowHeight =
      Number.isFinite(defaultRowHeight) && defaultRowHeight > 0 ? defaultRowHeight : 1;
    this.bit = new Float64Array(this.count + 1);
  }

  /** Returns the current height (measured override or default estimate) for row `index`. */
  heightOf(index: number): number {
    if (!Number.isInteger(index) || index < 0 || index >= this.count) {
      return this.defaultRowHeight;
    }
    return this.overrides.get(index) ?? this.defaultRowHeight;
  }

  /**
   * Records a measured height for row `index`.
   *
   * Returns the signed height delta (`newHeight - oldHeight`), or `0` when the
   * input is invalid or within the 0.5px jitter deadband.
   */
  setHeight(index: number, height: number): number {
    if (!Number.isInteger(index) || index < 0 || index >= this.count) return 0;
    if (!Number.isFinite(height) || height <= 0) return 0;
    const prev = this.overrides.get(index) ?? this.defaultRowHeight;
    const diff = height - prev;
    if (Math.abs(diff) < 0.5) return 0;

    if (Math.abs(height - this.defaultRowHeight) < 0.5) {
      this.overrides.delete(index);
    } else {
      this.overrides.set(index, height);
    }
    this.totalDelta += diff;
    for (let i = index + 1; i <= this.count; i += i & -i) {
      this.bit[i] += diff;
    }
    return diff;
  }

  /** Total scroll height across all rows. */
  totalHeight(): number {
    if (this.count <= 0) return 0;
    const total = this.count * this.defaultRowHeight + this.totalDelta;
    return Number.isFinite(total) && total > 0 ? total : 0;
  }

  /** Cumulative top pixel offset of row `index` (clamped to `[0, count]`). */
  offsetOf(index: number): number {
    if (this.count <= 0 || !Number.isFinite(index) || index <= 0) return 0;
    const clamped = Math.min(this.count, Math.floor(index));
    let delta = 0;
    for (let i = clamped; i > 0; i -= i & -i) {
      delta += this.bit[i];
    }
    const offset = clamped * this.defaultRowHeight + delta;
    return Number.isFinite(offset) && offset > 0 ? offset : 0;
  }

  /**
   * Binary search for the first row whose bottom edge is strictly greater than
   * `scrollTop` (i.e. the first row visible at `scrollTop`).
   * Returns `count` when `scrollTop >= totalHeight()`.
   */
  findStartIndex(scrollTop: number): number {
    if (this.count <= 0 || !Number.isFinite(scrollTop) || scrollTop <= 0) return 0;
    if (scrollTop >= this.totalHeight()) return this.count;
    let lo = 0;
    let hi = this.count;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.offsetOf(mid + 1) > scrollTop) {
        hi = mid;
      } else {
        lo = mid + 1;
      }
    }
    return lo;
  }

  /** Clamps `scrollTop` to `[0, max(0, totalHeight() - viewportHeight)]`. */
  clampScrollTop(scrollTop: number, viewportHeight: number): number {
    if (!Number.isFinite(scrollTop) || this.count <= 0) return 0;
    if (!Number.isFinite(viewportHeight) || viewportHeight < 0) return 0;
    const safeScrollTop = Math.max(0, scrollTop);
    const maxScroll = Math.max(0, this.totalHeight() - viewportHeight);
    return Math.min(safeScrollTop, maxScroll);
  }

  /** Computes the visible `[start, end)` row window with overscan for variable heights. */
  computeWindow(scrollTop: number, viewportHeight: number, overscan: number): VirtualWindow {
    if (this.count <= 0 || !Number.isFinite(scrollTop)) {
      return { start: 0, end: 0 };
    }
    const safeScrollTop = Math.max(0, scrollTop);
    const scan =
      overscan === Number.POSITIVE_INFINITY
        ? this.count
        : Number.isFinite(overscan)
          ? Math.max(0, Math.floor(overscan))
          : 0;

    const firstVisible = this.findStartIndex(safeScrollTop);
    const start = Math.max(0, Math.min(firstVisible - scan, this.count));

    let lastVisibleExclusive: number;
    if (Number.isFinite(viewportHeight) && viewportHeight > 0) {
      const bottomEdge = safeScrollTop + viewportHeight;
      const atBottom = this.findStartIndex(bottomEdge);
      // Include the row straddling `bottomEdge` unless `bottomEdge` lands
      // exactly on its top edge.
      lastVisibleExclusive =
        atBottom < this.count && this.offsetOf(atBottom) < bottomEdge
          ? atBottom + 1
          : atBottom;
    } else {
      lastVisibleExclusive = firstVisible;
    }

    const end = Math.max(start, Math.min(this.count, lastVisibleExclusive + scan));
    return ensureNonEmptyWindow({ start, end }, this.count, this.defaultRowHeight, viewportHeight);
  }
}
