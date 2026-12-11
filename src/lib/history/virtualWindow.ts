export interface VirtualWindowInput {
  totalCount: number;
  itemHeight: number;
  viewportHeight: number;
  scrollTop: number;
  overscan?: number;
}

export interface VirtualWindow {
  startIndex: number;
  endIndex: number;
  topSpacerHeight: number;
  bottomSpacerHeight: number;
  totalHeight: number;
}

const FALLBACK_VIEWPORT_HEIGHT = 480;
const DEFAULT_OVERSCAN = 6;

/**
 * Computes the visible slice `[startIndex, endIndex)` and top/bottom spacer
 * heights for a fixed-row-height virtualized scroll viewport.
 */
export function computeVirtualWindow(input: VirtualWindowInput): VirtualWindow {
  const totalCount = Math.max(0, Math.floor(input.totalCount));
  const itemHeight = input.itemHeight;
  if (totalCount === 0 || !Number.isFinite(itemHeight) || itemHeight <= 0) {
    return {
      startIndex: 0,
      endIndex: 0,
      topSpacerHeight: 0,
      bottomSpacerHeight: 0,
      totalHeight: 0,
    };
  }

  const overscan = Math.max(0, Math.floor(input.overscan ?? DEFAULT_OVERSCAN));
  const effectiveViewport =
    Number.isFinite(input.viewportHeight) && input.viewportHeight > 0
      ? input.viewportHeight
      : FALLBACK_VIEWPORT_HEIGHT;
  const clampedScrollTop = Math.max(0, Number.isFinite(input.scrollTop) ? input.scrollTop : 0);

  const firstVisible = Math.floor(clampedScrollTop / itemHeight);
  const visibleCount = Math.max(1, Math.ceil(effectiveViewport / itemHeight));

  const startIndex = Math.max(0, Math.min(totalCount, firstVisible - overscan));
  const endIndex = Math.min(totalCount, Math.max(startIndex, firstVisible + visibleCount + overscan));

  return {
    startIndex,
    endIndex,
    topSpacerHeight: startIndex * itemHeight,
    bottomSpacerHeight: Math.max(0, (totalCount - endIndex) * itemHeight),
    totalHeight: totalCount * itemHeight,
  };
}

/**
 * True when a scroll container has scrolled within `thresholdPx` of its bottom edge.
 */
export function isNearBottom(
  scrollTop: number,
  clientHeight: number,
  scrollHeight: number,
  thresholdPx = 120,
): boolean {
  if (scrollHeight <= 0 || clientHeight <= 0) return false;
  return scrollTop + clientHeight >= scrollHeight - Math.max(0, thresholdPx);
}
