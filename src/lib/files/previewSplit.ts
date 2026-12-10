/**
 * Shared split-pane geometry, keyboard resizing, byte formatting, and
 * live-update toggle helpers for side-by-side / stacked preview viewers
 * (`HtmlPreviewViewer` and `SvgPreviewViewer`).
 */

export type PreviewSplitAxis = "horizontal" | "vertical";

export interface PreviewSplitRect {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

export interface LiveUpdateToggleResult {
  readonly liveAutoUpdate: boolean;
  readonly previewedContent: string;
}

/** Minimum allowed code-pane percentage when dragging or stepping a split sash. */
export const PREVIEW_SPLIT_MIN_RATIO = 25;
/** Maximum allowed code-pane percentage when dragging or stepping a split sash. */
export const PREVIEW_SPLIT_MAX_RATIO = 75;
/** Default split ratio restored on double-click. */
export const PREVIEW_SPLIT_DEFAULT_RATIO = 50;
/** Percentage increment applied per arrow-key step on a split sash. */
export const PREVIEW_SPLIT_KEY_STEP = 5;

/** Formats a byte count for preview inspector chips and size-limit notices. */
export function formatPreviewBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

/**
 * Computes the next split ratio (clamped to `[25, 75]` and rounded to 0.1%)
 * from a pointer position within the split host rectangle. Returns `null` when
 * the relevant host dimension is zero or negative so callers skip updates.
 */
export function computeSplitRatioFromPointer(
  axis: PreviewSplitAxis,
  clientX: number,
  clientY: number,
  rect: PreviewSplitRect,
): number | null {
  if (axis === "horizontal") {
    if (rect.width <= 0) return null;
    const pct = ((clientX - rect.left) / rect.width) * 100;
    return Math.max(
      PREVIEW_SPLIT_MIN_RATIO,
      Math.min(PREVIEW_SPLIT_MAX_RATIO, Math.round(pct * 10) / 10),
    );
  }

  if (rect.height <= 0) return null;
  const pct = ((clientY - rect.top) / rect.height) * 100;
  return Math.max(
    PREVIEW_SPLIT_MIN_RATIO,
    Math.min(PREVIEW_SPLIT_MAX_RATIO, Math.round(pct * 10) / 10),
  );
}

/**
 * Computes the next split ratio for WAI-ARIA Window Splitter keyboard commands.
 * Returns `null` for unrecognized keys so callers only call `preventDefault()`
 * when the key actually resizes the split.
 */
export function computeSplitRatioFromKey(
  axis: PreviewSplitAxis,
  key: string,
  currentRatio: number,
): number | null {
  if (axis === "horizontal") {
    if (key === "ArrowLeft") {
      return Math.max(PREVIEW_SPLIT_MIN_RATIO, currentRatio - PREVIEW_SPLIT_KEY_STEP);
    }
    if (key === "ArrowRight") {
      return Math.min(PREVIEW_SPLIT_MAX_RATIO, currentRatio + PREVIEW_SPLIT_KEY_STEP);
    }
    if (key === "Home") {
      return PREVIEW_SPLIT_MIN_RATIO;
    }
    if (key === "End") {
      return PREVIEW_SPLIT_MAX_RATIO;
    }
    return null;
  }

  if (key === "ArrowUp") {
    return Math.max(PREVIEW_SPLIT_MIN_RATIO, currentRatio - PREVIEW_SPLIT_KEY_STEP);
  }
  if (key === "ArrowDown") {
    return Math.min(PREVIEW_SPLIT_MAX_RATIO, currentRatio + PREVIEW_SPLIT_KEY_STEP);
  }
  if (key === "Home") {
    return PREVIEW_SPLIT_MIN_RATIO;
  }
  if (key === "End") {
    return PREVIEW_SPLIT_MAX_RATIO;
  }
  return null;
}

/**
 * Toggles live auto-update mode and immediately flushes any paused draft into
 * `previewedContent` when resuming live updates.
 */
export function resolveLiveUpdateToggle(
  liveAutoUpdate: boolean,
  previewedContent: string,
  rawContent: string,
): LiveUpdateToggleResult {
  const nextLiveAutoUpdate = !liveAutoUpdate;
  const nextPreviewedContent =
    nextLiveAutoUpdate && previewedContent !== rawContent ? rawContent : previewedContent;
  return {
    liveAutoUpdate: nextLiveAutoUpdate,
    previewedContent: nextPreviewedContent,
  };
}
