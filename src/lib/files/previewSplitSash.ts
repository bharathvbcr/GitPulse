import type { PreviewSplitDirection } from "./previewLayout";

export const SPLIT_RATIO_MIN = 25;
export const SPLIT_RATIO_MAX = 75;
export const SPLIT_RATIO_KEY_STEP = 5;

export interface StartSplitSashDragOptions {
  readonly event: PointerEvent;
  readonly host: HTMLElement | null | undefined;
  readonly axis: PreviewSplitDirection;
  readonly onRatioChange: (ratio: number) => void;
  readonly onDragChange: (dragging: boolean) => void;
  readonly onEnd?: () => void;
}

/**
 * Begins a pointer drag on a preview split sash, clamping the resulting ratio
 * between 25% and 75% (rounded to 0.1%). Returns an idempotent cleanup function
 * when a primary-button drag starts, or `null` if ignored.
 */
export function startSplitSashDrag(options: StartSplitSashDragOptions): (() => void) | null {
  const { event, host, axis, onRatioChange, onDragChange, onEnd } = options;
  if (event.button !== 0 || !host) return null;
  event.preventDefault();
  onDragChange(true);

  const onMove = (moveEvent: PointerEvent) => {
    const rect = host.getBoundingClientRect();
    if (axis === "horizontal") {
      if (rect.width <= 0) return;
      const pct = ((moveEvent.clientX - rect.left) / rect.width) * 100;
      onRatioChange(
        Math.max(SPLIT_RATIO_MIN, Math.min(SPLIT_RATIO_MAX, Math.round(pct * 10) / 10)),
      );
    } else {
      if (rect.height <= 0) return;
      const pct = ((moveEvent.clientY - rect.top) / rect.height) * 100;
      onRatioChange(
        Math.max(SPLIT_RATIO_MIN, Math.min(SPLIT_RATIO_MAX, Math.round(pct * 10) / 10)),
      );
    }
  };

  let cleanedUp = false;
  const cleanup = () => {
    if (cleanedUp) return;
    cleanedUp = true;
    onDragChange(false);
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", cleanup);
    window.removeEventListener("pointercancel", cleanup);
    onEnd?.();
  };

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", cleanup);
  window.addEventListener("pointercancel", cleanup);
  return cleanup;
}

/**
 * Handles Arrow, Home, and End keyboard adjustments on a preview split sash,
 * clamping ratios between 25% and 75% in 5% steps.
 */
export function handleSplitSashKeydown(
  event: KeyboardEvent,
  axis: PreviewSplitDirection,
  currentRatio: number,
  onRatioChange: (nextRatio: number) => void,
): boolean {
  const decreaseKey = axis === "horizontal" ? "ArrowLeft" : "ArrowUp";
  const increaseKey = axis === "horizontal" ? "ArrowRight" : "ArrowDown";

  if (event.key === decreaseKey) {
    event.preventDefault();
    onRatioChange(Math.max(SPLIT_RATIO_MIN, currentRatio - SPLIT_RATIO_KEY_STEP));
    return true;
  }
  if (event.key === increaseKey) {
    event.preventDefault();
    onRatioChange(Math.min(SPLIT_RATIO_MAX, currentRatio + SPLIT_RATIO_KEY_STEP));
    return true;
  }
  if (event.key === "Home") {
    event.preventDefault();
    onRatioChange(SPLIT_RATIO_MIN);
    return true;
  }
  if (event.key === "End") {
    event.preventDefault();
    onRatioChange(SPLIT_RATIO_MAX);
    return true;
  }
  return false;
}
