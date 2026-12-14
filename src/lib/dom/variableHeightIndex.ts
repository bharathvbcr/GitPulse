/**
 * O(log N) variable-height row offset index backed by a Fenwick tree
 * (Binary Indexed Tree) storing height deltas relative to `defaultHeight`.
 *
 * Unmeasured rows contribute delta = 0, so initializing a 100,000-row index
 * allocates two flat `Float64Array`s in sub-millisecond time without looping.
 * Every row height is clamped to >= 1 px, so cumulative offsets are strictly
 * monotonic and `indexAtOffset` resolves in O(log N) via binary lifting.
 */

export interface VariableVirtualWindow {
  start: number;
  end: number;
  translateY: number;
  totalHeight: number;
  firstVisible: number;
}

export interface HeightMeasurementResult {
  changed: boolean;
  /** Signed scroll-top delta to apply when a row above the viewport resized. */
  scrollDelta: number;
}

export class VariableHeightIndex {
  readonly count: number;
  readonly defaultHeight: number;
  private readonly deltas: Float64Array;
  private readonly bit: Float64Array;
  private readonly highBit: number;
  private totalDelta = 0;

  constructor(count: number, defaultHeight: number) {
    this.count = Number.isFinite(count) && count > 0 ? Math.floor(count) : 0;
    this.defaultHeight =
      Number.isFinite(defaultHeight) && defaultHeight > 0 ? defaultHeight : 20;
    this.deltas = new Float64Array(this.count);
    this.bit = new Float64Array(this.count + 1);
    let hb = 1;
    while ((hb << 1) <= this.count) {
      hb <<= 1;
    }
    this.highBit = this.count > 0 ? hb : 0;
  }

  /** Returns the current height (measured or default) for `index`. */
  getHeight(index: number): number {
    if (index < 0 || index >= this.count) return this.defaultHeight;
    return this.defaultHeight + this.deltas[index];
  }

  /**
   * Records a measured height for `index`.
   * Ignores sub-0.5px jitter to prevent ResizeObserver feedback loops.
   * Returns the signed height delta applied (0 if unchanged).
   */
  setHeight(index: number, measuredHeight: number): number {
    if (index < 0 || index >= this.count) return 0;
    if (!Number.isFinite(measuredHeight) || measuredHeight <= 0) return 0;
    const clamped = Math.max(1, measuredHeight);
    const nextDelta = clamped - this.defaultHeight;
    const diff = nextDelta - this.deltas[index];
    if (Math.abs(diff) <= 0.5) return 0;

    this.deltas[index] = nextDelta;
    this.totalDelta += diff;
    for (let i = index + 1; i <= this.count; i += i & -i) {
      this.bit[i] += diff;
    }
    return diff;
  }

  /** Total scrollable height across all rows in O(1). */
  totalHeight(): number {
    return Math.max(0, this.count * this.defaultHeight + this.totalDelta);
  }

  /** Top pixel offset of row `index` in O(log N). */
  offsetOf(index: number): number {
    if (index <= 0 || this.count === 0) return 0;
    if (index >= this.count) return this.totalHeight();
    let deltaSum = 0;
    for (let i = index; i > 0; i -= i & -i) {
      deltaSum += this.bit[i];
    }
    return Math.max(0, index * this.defaultHeight + deltaSum);
  }

  /**
   * Finds the row index containing pixel `offset` in O(log N) via Fenwick
   * binary lifting over `k * defaultHeight + prefixDelta(k)`.
   */
  indexAtOffset(offset: number): number {
    if (this.count === 0 || !Number.isFinite(offset) || offset <= 0) return 0;
    if (offset >= this.totalHeight()) return this.count - 1;

    let pos = 0;
    let accDelta = 0;
    for (let step = this.highBit; step > 0; step >>= 1) {
      const next = pos + step;
      if (next <= this.count) {
        const candidateOffset = next * this.defaultHeight + accDelta + this.bit[next];
        if (candidateOffset <= offset) {
          pos = next;
          accDelta += this.bit[next];
        }
      }
    }
    return pos >= this.count ? this.count - 1 : pos;
  }

  /**
   * Updates row height and computes the scroll-top compensation delta needed
   * to keep the viewport anchored when a row strictly above `currentScrollTop`
   * changes height.
   */
  measureRow(
    index: number,
    measuredHeight: number,
    currentScrollTop: number,
  ): HeightMeasurementResult {
    if (index < 0 || index >= this.count) {
      return { changed: false, scrollDelta: 0 };
    }
    const rowTopBefore = this.offsetOf(index);
    const diff = this.setHeight(index, measuredHeight);
    if (diff === 0) {
      return { changed: false, scrollDelta: 0 };
    }
    const safeScroll = Number.isFinite(currentScrollTop) ? Math.max(0, currentScrollTop) : 0;
    const scrollDelta = rowTopBefore < safeScroll - 0.5 ? diff : 0;
    return { changed: true, scrollDelta };
  }

  /** Computes the visible row window, translateY offset, and total height. */
  computeWindow(
    scrollTop: number,
    viewportHeight: number,
    overscan: number,
  ): VariableVirtualWindow {
    const total = this.totalHeight();
    if (this.count === 0 || !Number.isFinite(scrollTop)) {
      return { start: 0, end: 0, translateY: 0, totalHeight: total, firstVisible: 0 };
    }
    const safeViewport =
      Number.isFinite(viewportHeight) && viewportHeight > 0 ? viewportHeight : 0;
    const maxScroll = Math.max(0, total - safeViewport);
    const clampedScroll = Math.min(Math.max(0, scrollTop), maxScroll);

    const scan =
      overscan === Number.POSITIVE_INFINITY
        ? this.count
        : Number.isFinite(overscan)
          ? Math.max(0, Math.floor(overscan))
          : 0;

    const firstVisible = this.indexAtOffset(clampedScroll);
    const lastVisible =
      safeViewport > 0
        ? this.indexAtOffset(clampedScroll + Math.max(0, safeViewport - 1))
        : firstVisible;

    let start = Math.max(0, firstVisible - scan);
    let end = Math.min(this.count, lastVisible + 1 + scan);

    // Non-empty tail guarantee matching fixed-height ensureNonEmptyWindow.
    if (end <= start && this.count > 0 && safeViewport > 0) {
      start = Math.max(0, Math.min(start, this.count - 1));
      end = Math.min(this.count, start + 1);
    }

    return {
      start,
      end,
      translateY: this.offsetOf(start),
      totalHeight: total,
      firstVisible,
    };
  }
}

/**
 * Shared ResizeObserver controller for variable-height virtual lists.
 * Lives in this lazy-loaded module so the fixed-height entry chunk stays small.
 */
export class VariableHeightController {
  private observer: ResizeObserver | null = null;
  private readonly observed = new Map<HTMLElement, number>();

  constructor(
    private readonly getIndex: () => VariableHeightIndex | null,
    private readonly getScrollTop: () => number,
    private readonly onHeightChange: (scrollDelta: number) => void,
  ) {}

  private ensureObserver(): ResizeObserver | null {
    if (this.observer || typeof ResizeObserver === "undefined") return this.observer;
    this.observer = new ResizeObserver((entries) => {
      const idx = this.getIndex();
      if (!idx) return;
      let anyChanged = false;
      let scrollDelta = 0;
      const currentScroll = this.getScrollTop();
      for (const entry of entries) {
        const el = entry.target as HTMLElement;
        const rowIndex = this.observed.get(el);
        if (rowIndex === undefined) continue;
        const measured =
          entry.borderBoxSize && entry.borderBoxSize.length > 0
            ? entry.borderBoxSize[0].blockSize
            : entry.contentRect.height;
        const res = idx.measureRow(rowIndex, measured, currentScroll);
        if (res.changed) {
          anyChanged = true;
          scrollDelta += res.scrollDelta;
        }
      }
      if (anyChanged) this.onHeightChange(scrollDelta);
    });
    return this.observer;
  }

  private measureNow(node: HTMLElement, rowIndex: number): void {
    const idx = this.getIndex();
    if (!idx) return;
    const h = node.getBoundingClientRect().height;
    if (h <= 0) return;
    const res = idx.measureRow(rowIndex, h, this.getScrollTop());
    if (res.changed) this.onHeightChange(res.scrollDelta);
  }

  observeRow(node: HTMLElement, rowIndex: number): { update(next: number): void; destroy(): void } {
    const obs = this.ensureObserver();
    let currentIdx = rowIndex;
    this.observed.set(node, currentIdx);
    obs?.observe(node);
    this.measureNow(node, currentIdx);
    return {
      update: (nextIndex: number) => {
        if (nextIndex !== currentIdx) {
          currentIdx = nextIndex;
          this.observed.set(node, currentIdx);
          this.measureNow(node, currentIdx);
        }
      },
      destroy: () => {
        obs?.unobserve(node);
        this.observed.delete(node);
      },
    };
  }

  disconnect(): void {
    this.observer?.disconnect();
    this.observed.clear();
  }
}

export interface VariableListRuntime {
  window(
    total: number,
    rowHeight: number,
    scrollTop: number,
    viewportHeight: number,
    overscan: number,
  ): VariableWindowResult;
  observeRow(node: HTMLElement, rowIndex: number): { update(next: number): void; destroy(): void };
  disconnect(): void;
}

export function createVariableListRuntime(
  getScroller: () => HTMLDivElement | undefined,
  getScrollTop: () => number,
  setScrollTop: (next: number) => void,
  bump: () => void,
): VariableListRuntime {
  let index: VariableHeightIndex | null = null;
  let lastTotal = -1;
  let lastRowHeight = -1;
  const ctrl = new VariableHeightController(
    () => index,
    () => getScroller()?.scrollTop ?? getScrollTop(),
    (delta) => {
      const el = getScroller();
      if (Math.abs(delta) > 0.5 && el) {
        const next = Math.max(0, el.scrollTop + delta);
        el.scrollTop = next;
        setScrollTop(next);
      }
      bump();
    },
  );
  return {
    window(total, rowHeight, scrollTop, viewportHeight, overscan) {
      if (!index || total !== lastTotal || rowHeight !== lastRowHeight) {
        index = new VariableHeightIndex(total, rowHeight);
        lastTotal = total;
        lastRowHeight = rowHeight;
      }
      return index.computeWindow(scrollTop, viewportHeight, overscan);
    },
    observeRow: (node, rowIndex) => ctrl.observeRow(node, rowIndex),
    disconnect: () => ctrl.disconnect(),
  };
}
