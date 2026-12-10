/** Container width threshold for side-by-side vs stacked Split mode. */
export const PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH = 620;
/** Container width threshold for inline vs stacked toolbar switcher. */
export const PREVIEW_TOOLBAR_INLINE_MIN_WIDTH = 560;

export type PreviewViewMode = "preview" | "split" | "code";
export type PreviewSplitDirection = "horizontal" | "vertical";
export type PreviewToolbarLayout = "inline" | "stacked";
export type PreviewLayoutMode = "unmeasured" | "wide" | "compact";

export interface PreviewLayout {
  readonly mode: PreviewLayoutMode;
  readonly splitDirection: PreviewSplitDirection;
  readonly toolbar: PreviewToolbarLayout;
}

/** Resolves toolbar placement and split orientation from measured viewer width. */
export function resolvePreviewLayout(width: number): PreviewLayout {
  if (!Number.isFinite(width) || width <= 0) {
    return {
      mode: "unmeasured",
      splitDirection: "horizontal",
      toolbar: "inline",
    };
  }
  const splitDirection: PreviewSplitDirection =
    width >= PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH ? "horizontal" : "vertical";
  const toolbar: PreviewToolbarLayout =
    width >= PREVIEW_TOOLBAR_INLINE_MIN_WIDTH ? "inline" : "stacked";
  return {
    mode: splitDirection === "horizontal" && toolbar === "inline" ? "wide" : "compact",
    splitDirection,
    toolbar,
  };
}

export interface PreviewSplitLayoutChoice {
  readonly direction: PreviewSplitDirection;
  readonly canToggle: boolean;
}

/**
 * Resolves the effective Split mode orientation from the measured viewer width
 * and the user's preferred direction. Narrow panes always stack vertically;
 * wide panes allow toggling between side-by-side (`horizontal`) and stacked
 * (`vertical`).
 */
export function resolvePreviewSplitDirection(
  width: number,
  preferred: PreviewSplitDirection = "horizontal",
): PreviewSplitLayoutChoice {
  const canToggle = resolvePreviewLayout(width).splitDirection === "horizontal";
  return {
    direction: canToggle ? preferred : "vertical",
    canToggle,
  };
}
