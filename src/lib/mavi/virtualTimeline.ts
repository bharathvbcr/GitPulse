// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Variable-height virtual windowing index for `MaviTimeline.svelte`.
 *
 * Tracks measured row heights keyed by stable `row.key`, falls back to
 * kind-specific height estimates for unmeasured rows, and maintains prefix
 * sums so scroll windowing (`slice`) and row offset lookups (`offsetOf`,
 * `scrollOffsetForRowKey`) stay O(log N) even at `MAX_ITEMS = 4,000`.
 *
 * Height changes (such as asynchronous `MarkdownBody.svelte` `cmd_markdown_render`
 * settling) report exact `delta` and `offsetBefore` so the timeline can adjust
 * `scrollTop` only when a row above the viewport anchor resizes while unpinned.
 */

import type { Row } from "./rows";

export const DEFAULT_VIEWPORT_HEIGHT_PX = 800;
export const DEFAULT_OVERSCAN_PX = 480;
export const MIN_ROW_HEIGHT_PX = 20;

export interface VirtualSlice {
  /** Inclusive index of the first row to mount. */
  readonly start: number;
  /** Exclusive index one past the last row to mount. */
  readonly end: number;
  /** Pixel height of unmounted rows before `start`. */
  readonly topSpacerPx: number;
  /** Pixel height of mounted rows in `[start, end)`. */
  readonly renderedHeightPx: number;
  /** Pixel height of unmounted rows from `end` to `totalRows`. */
  readonly bottomSpacerPx: number;
  /** Total estimated + measured height of all rows. */
  readonly totalHeightPx: number;
}

export interface MeasureResult {
  readonly key: string;
  readonly rowIndex: number;
  readonly previousHeight: number;
  readonly nextHeight: number;
  readonly delta: number;
  /** Offset of the row's top edge before this measurement was applied. */
  readonly offsetBefore: number;
}

/** Conservative initial height estimate per row kind before DOM measurement. */
export function estimateRowHeight(row: Row): number {
  if (row.kind === "tools") return 44;
  if (row.kind === "approval" || row.kind === "question") return 148;
  switch (row.item.kind) {
    case "user": {
      const lines = Math.min(8, Math.max(1, Math.ceil(row.item.text.length / 72)));
      return 48 + lines * 22;
    }
    case "assistant": {
      const lines = Math.min(12, Math.max(1, Math.ceil(row.item.text.length / 80)));
      return 32 + lines * 22;
    }
    case "thinking":
      return 34;
    case "turn_end":
      return 38;
    case "notice":
      return 48;
    case "delegation_results":
      return 96;
  }
}

export class VirtualTimelineIndex {
  #keys: string[] = [];
  #keyToIndex = new Map<string, number>();
  #measured = new Map<string, number>();
  #heights: number[] = [];
  /** Prefix sums: `#offsets[i]` is total height of rows `0..i`; length is `N + 1`. */
  #offsets: number[] = [0];
  #offsetsDirtyFrom = 0;

  get length(): number {
    return this.#keys.length;
  }

  /** Synchronizes the index with the latest logical `rows` array, preserving measured heights by `row.key`. */
  syncRows(rows: readonly Row[]): void {
    const n = rows.length;
    const nextKeys = new Array<string>(n);
    const nextHeights = new Array<number>(n);
    const nextKeyToIndex = new Map<string, number>();

    let firstDiff = n;
    const minLen = Math.min(n, this.#keys.length);
    for (let i = 0; i < n; i++) {
      const row = rows[i]!;
      const key = row.key;
      nextKeys[i] = key;
      nextKeyToIndex.set(key, i);
      const h = this.#measured.get(key) ?? estimateRowHeight(row);
      nextHeights[i] = h;
      if (firstDiff === n && (i >= minLen || this.#keys[i] !== key || this.#heights[i] !== h)) {
        firstDiff = i;
      }
    }

    // Prune measured heights for keys no longer present (e.g. after TRIM_CHUNK splice).
    if (this.#measured.size > n + 256) {
      for (const key of this.#measured.keys()) {
        if (!nextKeyToIndex.has(key)) this.#measured.delete(key);
      }
    }

    if (firstDiff === n && n === this.#keys.length) {
      return;
    }

    this.#keys = nextKeys;
    this.#keyToIndex = nextKeyToIndex;
    this.#heights = nextHeights;
    this.#offsets.length = n + 1;
    this.#offsetsDirtyFrom = Math.min(this.#offsetsDirtyFrom, firstDiff);
  }

  #ensureOffsets(): void {
    const n = this.#heights.length;
    if (this.#offsetsDirtyFrom > n) return;
    if (this.#offsets.length !== n + 1) {
      this.#offsets.length = n + 1;
      this.#offsetsDirtyFrom = 0;
    }
    if (this.#offsetsDirtyFrom === 0) {
      this.#offsets[0] = 0;
    }
    for (let i = this.#offsetsDirtyFrom; i < n; i++) {
      this.#offsets[i + 1] = this.#offsets[i]! + this.#heights[i]!;
    }
    this.#offsetsDirtyFrom = n + 1;
  }

  totalHeight(): number {
    this.#ensureOffsets();
    return this.#offsets[this.#heights.length] ?? 0;
  }

  indexOfKey(key: string): number {
    return this.#keyToIndex.get(key) ?? -1;
  }

  heightOf(index: number): number {
    if (index < 0 || index >= this.#heights.length) return 0;
    return this.#heights[index]!;
  }

  offsetOf(index: number): number {
    this.#ensureOffsets();
    if (index <= 0) return 0;
    if (index >= this.#heights.length) return this.totalHeight();
    return this.#offsets[index]!;
  }

  /** Binary-searches the row index containing vertical pixel offset `y`. */
  indexAtOffset(y: number): number {
    const n = this.#heights.length;
    if (n === 0 || !Number.isFinite(y) || y <= 0) return 0;
    this.#ensureOffsets();
    const total = this.#offsets[n]!;
    if (y >= total) return n - 1;
    let lo = 0;
    let hi = n - 1;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.#offsets[mid + 1]! <= y) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    return lo;
  }

  /**
   * Computes the visible + overscan slice for `(scrollTop, viewportHeight)`.
   * Caps overscan cleanly so mounted row count stays bounded (< 80 rows).
   */
  slice(
    scrollTop: number,
    viewportHeight: number,
    overscanPx = DEFAULT_OVERSCAN_PX,
  ): VirtualSlice {
    const n = this.#heights.length;
    if (n === 0) {
      return {
        start: 0,
        end: 0,
        topSpacerPx: 0,
        renderedHeightPx: 0,
        bottomSpacerPx: 0,
        totalHeightPx: 0,
      };
    }

    this.#ensureOffsets();
    const totalHeightPx = this.#offsets[n]!;
    const safeViewport =
      Number.isFinite(viewportHeight) && viewportHeight > 0
        ? viewportHeight
        : DEFAULT_VIEWPORT_HEIGHT_PX;
    const safeOverscan = Number.isFinite(overscanPx) && overscanPx >= 0 ? overscanPx : DEFAULT_OVERSCAN_PX;
    const maxScroll = Math.max(0, totalHeightPx - safeViewport);
    const clampedScrollTop = Number.isFinite(scrollTop)
      ? Math.min(maxScroll, Math.max(0, scrollTop))
      : maxScroll;

    const bandTop = Math.max(0, clampedScrollTop - safeOverscan);
    const bandBottom = Math.min(totalHeightPx, clampedScrollTop + safeViewport + safeOverscan);

    const start = this.indexAtOffset(bandTop);
    const lastIdx = this.indexAtOffset(Math.max(0, bandBottom - 0.5));
    const end = Math.min(n, Math.max(start + 1, lastIdx + 1));

    const topSpacerPx = this.#offsets[start]!;
    const endOffsetPx = this.#offsets[end]!;
    const renderedHeightPx = endOffsetPx - topSpacerPx;
    const bottomSpacerPx = Math.max(0, totalHeightPx - endOffsetPx);

    return {
      start,
      end,
      topSpacerPx,
      renderedHeightPx,
      bottomSpacerPx,
      totalHeightPx,
    };
  }

  /**
   * Records a measured DOM height for `key` and returns the height delta and
   * pre-update top offset so callers can keep scroll position anchored.
   */
  measure(key: string, rawHeight: number): MeasureResult {
    const rowIndex = this.#keyToIndex.get(key) ?? -1;
    if (rowIndex === -1 || !Number.isFinite(rawHeight) || rawHeight <= 0) {
      return { key, rowIndex, previousHeight: 0, nextHeight: 0, delta: 0, offsetBefore: 0 };
    }
    const nextHeight = Math.max(MIN_ROW_HEIGHT_PX, Math.round(rawHeight));
    const previousHeight = this.#heights[rowIndex]!;
    const offsetBefore = this.offsetOf(rowIndex);
    const delta = nextHeight - previousHeight;

    this.#measured.set(key, nextHeight);
    if (delta !== 0) {
      this.#heights[rowIndex] = nextHeight;
      this.#offsetsDirtyFrom = Math.min(this.#offsetsDirtyFrom, rowIndex);
    }
    return { key, rowIndex, previousHeight, nextHeight, delta, offsetBefore };
  }

  /**
   * Returns the `scrollTop` delta to apply when a row's measured height changes:
   * - `0` when pinned to bottom (auto-scroll handles keeping the tail aligned);
   * - `result.delta` when unpinned and the resized row sits strictly above the
   *   current viewport top (`offsetBefore < currentScrollTop`);
   * - `0` otherwise so rows below or inside the viewport don't yank the reader.
   */
  scrollAdjustmentForMeasure(
    result: MeasureResult,
    currentScrollTop: number,
    pinned: boolean,
  ): number {
    if (pinned || result.delta === 0 || result.rowIndex === -1) return 0;
    if (result.offsetBefore < currentScrollTop) {
      return result.delta;
    }
    return 0;
  }

  /** Computes the centered `scrollTop` target for `rowKey`, even if currently unmounted. */
  scrollOffsetForRowKey(key: string, viewportHeight: number): number | null {
    const idx = this.#keyToIndex.get(key);
    if (idx === undefined) return null;
    const safeViewport =
      Number.isFinite(viewportHeight) && viewportHeight > 0
        ? viewportHeight
        : DEFAULT_VIEWPORT_HEIGHT_PX;
    const top = this.offsetOf(idx);
    const height = this.heightOf(idx);
    const maxScroll = Math.max(0, this.totalHeight() - safeViewport);
    const centered = top - (safeViewport - height) / 2;
    return Math.min(maxScroll, Math.max(0, centered));
  }
}
