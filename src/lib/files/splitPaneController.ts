export type SplitAxis = "horizontal" | "vertical";

export const SPLIT_RATIO_MIN = 25;
export const SPLIT_RATIO_MAX = 75;
export const SPLIT_RATIO_STEP = 5;

export interface SplitPaneRect {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

export interface SplitDragWindowTarget {
  addEventListener(type: string, listener: EventListenerOrEventListenerObject): void;
  removeEventListener(type: string, listener: EventListenerOrEventListenerObject): void;
}

export interface StartSplitPaneDragOptions {
  readonly event: Pick<PointerEvent, "button" | "preventDefault">;
  readonly host: { getBoundingClientRect(): SplitPaneRect } | null;
  readonly axis: SplitAxis;
  readonly onRatio: (ratio: number) => void;
  readonly onDragStateChange?: (dragging: boolean) => void;
  readonly onEnd?: (cleanup: () => void) => void;
  readonly targetWindow?: SplitDragWindowTarget | null;
}

/**
 * Computes the clamped split ratio (25%..75%, rounded to 0.1%) for a pointer
 * position inside a split-pane host rectangle, or `null` if the measured axis
 * size is non-positive.
 */
export function computeSplitDragRatio(
  axis: SplitAxis,
  rect: SplitPaneRect,
  clientX: number,
  clientY: number,
): number | null {
  if (axis === "horizontal") {
    if (rect.width <= 0) return null;
    const pct = ((clientX - rect.left) / rect.width) * 100;
    return Math.max(SPLIT_RATIO_MIN, Math.min(SPLIT_RATIO_MAX, Math.round(pct * 10) / 10));
  }
  if (rect.height <= 0) return null;
  const pct = ((clientY - rect.top) / rect.height) * 100;
  return Math.max(SPLIT_RATIO_MIN, Math.min(SPLIT_RATIO_MAX, Math.round(pct * 10) / 10));
}

/**
 * Starts a pointer drag session for resizing a split-pane sash and returns an
 * idempotent cleanup callback, or `null` if the pointer event should be ignored.
 */
export function startSplitPaneDrag(options: StartSplitPaneDragOptions): (() => void) | null {
  const { event, host, axis, onRatio, onDragStateChange, onEnd } = options;
  if (event.button !== 0 || !host) return null;

  const win =
    options.targetWindow !== undefined
      ? options.targetWindow
      : typeof window !== "undefined"
        ? window
        : null;
  if (!win) return null;

  event.preventDefault();
  onDragStateChange?.(true);

  const onMove = (moveEvent: Event) => {
    const pointer = moveEvent as PointerEvent;
    const ratio = computeSplitDragRatio(
      axis,
      host.getBoundingClientRect(),
      pointer.clientX,
      pointer.clientY,
    );
    if (ratio !== null) {
      onRatio(ratio);
    }
  };

  let active = true;
  const cleanup = () => {
    if (!active) return;
    active = false;
    onDragStateChange?.(false);
    win.removeEventListener("pointermove", onMove);
    win.removeEventListener("pointerup", cleanup);
    win.removeEventListener("pointercancel", cleanup);
    onEnd?.(cleanup);
  };

  win.addEventListener("pointermove", onMove);
  win.addEventListener("pointerup", cleanup);
  win.addEventListener("pointercancel", cleanup);

  return cleanup;
}

/**
 * Computes the next split ratio for a keyboard sash event, or `null` if the key
 * does not control the sash along `axis`.
 */
export function computeSplitSashKeyRatio(
  axis: SplitAxis,
  key: string,
  currentRatio: number,
): number | null {
  if (axis === "horizontal") {
    if (key === "ArrowLeft") return Math.max(SPLIT_RATIO_MIN, currentRatio - SPLIT_RATIO_STEP);
    if (key === "ArrowRight") return Math.min(SPLIT_RATIO_MAX, currentRatio + SPLIT_RATIO_STEP);
    if (key === "Home") return SPLIT_RATIO_MIN;
    if (key === "End") return SPLIT_RATIO_MAX;
    return null;
  }
  if (key === "ArrowUp") return Math.max(SPLIT_RATIO_MIN, currentRatio - SPLIT_RATIO_STEP);
  if (key === "ArrowDown") return Math.min(SPLIT_RATIO_MAX, currentRatio + SPLIT_RATIO_STEP);
  if (key === "Home") return SPLIT_RATIO_MIN;
  if (key === "End") return SPLIT_RATIO_MAX;
  return null;
}
