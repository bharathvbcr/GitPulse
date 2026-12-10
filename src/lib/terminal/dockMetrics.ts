/**
 * Geometry for the terminal dock.
 *
 * Kept beside `sidebar/metrics.ts` and shaped the same way: the constants and
 * the clamp have one owner, so the drag handle, the keyboard step and the
 * persisted preference cannot drift apart. The arithmetic is `ui/paneHeight`,
 * shared with the commit details pane; this file supplies the dock's bounds.
 */

import { clampPaneHeight, fitPaneHeight, type PaneBounds } from "../ui/paneHeight";

export const TERMINAL_DOCK_MIN_HEIGHT = 200;
export const TERMINAL_DOCK_MAX_HEIGHT = 2400;
export const TERMINAL_DOCK_DEFAULT_HEIGHT = 280;
/** Keyboard resize step for the dock separator (ArrowUp/ArrowDown or ArrowLeft/ArrowRight). */
export const TERMINAL_DOCK_RESIZE_STEP = 24;

export const TERMINAL_DOCK_MIN_WIDTH = 300;
export const TERMINAL_DOCK_MAX_WIDTH = 2400;
export const TERMINAL_DOCK_DEFAULT_WIDTH = 440;
export const TERMINAL_DOCK_COMPACT_WIDTH = 360;
export const TERMINAL_DOCK_SPLIT_WIDTH = 720;
export const TERMINAL_DOCK_WIDE_RATIO = 0.6;
/** Minimum workspace width kept beside a right-docked terminal. */
export const TERMINAL_DOCK_MIN_VIEW_WIDTH = 160;
/** Hide right-dock width preset buttons below this width so session tabs never clip. */
export const TERMINAL_DOCK_PRESETS_MIN_WIDTH = 380;
/** Magnetic snap radius (px) around right-dock detents during pointer drag. */
export const TERMINAL_DOCK_SNAP_THRESHOLD = 10;
export const TERMINAL_DOCK_SNAP_DETENTS = [
  TERMINAL_DOCK_DEFAULT_WIDTH,
  TERMINAL_DOCK_SPLIT_WIDTH,
] as const;
export const TERMINAL_DOCK_MIN_WIDTH_RATIO = 0.15;
export const TERMINAL_DOCK_MAX_WIDTH_RATIO = 0.85;

export type TerminalDockWidthPreset = "compact" | "split" | "wide";

export const TERMINAL_DOCK_BOUNDS: PaneBounds = {
  min: TERMINAL_DOCK_MIN_HEIGHT,
  max: TERMINAL_DOCK_MAX_HEIGHT,
  fallback: TERMINAL_DOCK_DEFAULT_HEIGHT,
};

export const TERMINAL_DOCK_WIDTH_BOUNDS: PaneBounds = {
  min: TERMINAL_DOCK_MIN_WIDTH,
  max: TERMINAL_DOCK_MAX_WIDTH,
  fallback: TERMINAL_DOCK_DEFAULT_WIDTH,
};

/**
 * Clamp a requested dock height to the supported range. A non-finite value
 * falls back to the default; the rest is `clampPaneHeight`.
 */
export function clampTerminalDockHeight(px: number): number {
  return clampPaneHeight(px, TERMINAL_DOCK_BOUNDS);
}

/**
 * The largest dock that still leaves the view above it usable.
 *
 * A dock dragged to the top of the window is a terminal that has silently
 * replaced the app; the view keeps at least `minViewHeight` so the dock can
 * never become the whole screen by accident.
 */
export function fitTerminalDockHeight(
  requested: number,
  containerHeight: number,
  minViewHeight = 160,
): number {
  return fitPaneHeight(requested, containerHeight, minViewHeight, TERMINAL_DOCK_BOUNDS);
}

/**
 * `fitTerminalDockHeight` as a CSS length, for the dock's own `height`.
 *
 * The ceiling is the height of the column the dock shares with the view, so it is
 * the column's percentage, not a number a script measured and passed back in. A
 * height derived in script lands a render after the width that CSS gave the same
 * box in the same layout pass: a window that grows or shrinks reflowed the terminal
 * twice (width, then height) and the PTY heard two sizes. `max(min, min(requested,
 * 100% - minViewHeight))` is `fitPaneHeight` (it too returns the minimum when the
 * room is smaller than it, and the request when the room is unknown), so the box
 * changes once. The percentage resolves against the column, a flex container the
 * dock is a direct child of.
 *
 * The dock assumes a definite-height parent (the column is a stretched flex item of
 * `main`). Against an indefinite parent height a percentage inside `min()` makes the
 * whole `height` behave as `auto`, not as the request.
 *
 * `fitPaneHeight` rounds its ceiling (`Math.round`); this form does not. The box can
 * differ from the script value by under half a pixel on a fractional column height,
 * and that is accepted: CSS `round()` would match it, but the build targets Chrome
 * and Edge 111 (vite.config.ts `build.target`), which lack it (it landed in 125), so
 * using it would drop the whole declaration there. Layout works in fractional units
 * and snaps at paint, so the difference is not a visible or a PTY-row change.
 */
export function terminalDockCssHeight(requested: number, minViewHeight = 160): string {
  const wanted = clampTerminalDockHeight(requested);
  return `max(${TERMINAL_DOCK_MIN_HEIGHT}px, min(${wanted}px, calc(100% - ${minViewHeight}px)))`;
}

/**
 * The CSS height the dock's box is given: the one owner of which source wins.
 *
 * An expanded dock takes the whole column (reserve 0, the view above it has no
 * height). Otherwise a drag in flight renders its own value, and the stored
 * preference renders once there is none; the store is written only on release.
 */
export function renderedTerminalDockCssHeight(
  expanded: boolean,
  dragHeight: number | null,
  storedHeight: number,
): string {
  if (expanded) return terminalDockCssHeight(TERMINAL_DOCK_MAX_HEIGHT, 0);
  return terminalDockCssHeight(dragHeight !== null ? dragHeight : storedHeight);
}

/**
 * Clamp a requested right-dock width to the supported range. A non-finite value
 * falls back to the default (440px).
 */
export function clampTerminalDockWidth(px: number): number {
  return clampPaneHeight(px, TERMINAL_DOCK_WIDTH_BOUNDS);
}

/**
 * Clamp a persisted right-dock width ratio to a safe workspace proportion, or
 * return null when unset / invalid.
 */
export function clampTerminalDockWidthRatio(ratio: number | null | undefined): number | null {
  if (typeof ratio !== "number" || !Number.isFinite(ratio) || ratio <= 0) return null;
  const clamped = Math.min(TERMINAL_DOCK_MAX_WIDTH_RATIO, Math.max(TERMINAL_DOCK_MIN_WIDTH_RATIO, ratio));
  return Math.round(clamped * 10_000) / 10_000;
}

/**
 * Compute the proportional workspace ratio for a right-dock width, or null when
 * the workspace width has not been measured yet.
 */
export function terminalDockWidthRatioFor(width: number, containerWidth: number): number | null {
  if (!Number.isFinite(containerWidth) || containerWidth <= 0) return null;
  return clampTerminalDockWidthRatio(clampTerminalDockWidth(width) / containerWidth);
}

/**
 * The largest right-dock width that still leaves the workspace view beside it
 * usable (`minViewWidth`).
 */
export function fitTerminalDockWidth(
  requested: number,
  containerWidth: number,
  minViewWidth = TERMINAL_DOCK_MIN_VIEW_WIDTH,
): number {
  return fitPaneHeight(requested, containerWidth, minViewWidth, TERMINAL_DOCK_WIDTH_BOUNDS);
}

/**
 * Resolve the rendered right-dock width in pixels from the persisted pixel width
 * and optional viewport ratio. When a ratio is stored and the workspace width is
 * known, the dock scales proportionally across displays while respecting bounds.
 */
export function resolveTerminalDockWidth(
  storedWidth: number,
  storedRatio: number | null,
  containerWidth: number,
  minViewWidth = TERMINAL_DOCK_MIN_VIEW_WIDTH,
): number {
  const ratio = clampTerminalDockWidthRatio(storedRatio);
  if (ratio !== null && Number.isFinite(containerWidth) && containerWidth > 0) {
    return fitTerminalDockWidth(Math.round(containerWidth * ratio), containerWidth, minViewWidth);
  }
  return fitTerminalDockWidth(storedWidth, containerWidth, minViewWidth);
}

/**
 * Soft magnetic snap to right-dock detents (default 440px and split threshold
 * 720px). Holding Alt bypasses snapping so the user can land on any pixel.
 */
export function snapTerminalDockWidth(
  px: number,
  options?: {
    bypass?: boolean;
    detents?: readonly number[];
    threshold?: number;
  },
): { width: number; snappedTo: number | null } {
  const clamped = clampTerminalDockWidth(px);
  if (options?.bypass) return { width: clamped, snappedTo: null };
  const detents = options?.detents ?? TERMINAL_DOCK_SNAP_DETENTS;
  const threshold = options?.threshold ?? TERMINAL_DOCK_SNAP_THRESHOLD;
  let closest: number | null = null;
  let bestDist = Number.POSITIVE_INFINITY;
  for (const detent of detents) {
    const dist = Math.abs(clamped - detent);
    if (dist <= threshold && dist < bestDist) {
      bestDist = dist;
      closest = detent;
    }
  }
  if (closest !== null) return { width: closest, snappedTo: closest };
  return { width: clamped, snappedTo: null };
}

/**
 * The width an ArrowLeft / ArrowRight asks for on a right-docked separator, or
 * null for any other key. ArrowLeft pulls the left edge outward (grows);
 * ArrowRight pushes it inward (shrinks).
 */
export function nudgedTerminalDockWidth(
  key: string,
  current: number,
  step = TERMINAL_DOCK_RESIZE_STEP,
): number | null {
  if (key === "ArrowLeft") return clampTerminalDockWidth(current + step);
  if (key === "ArrowRight") return clampTerminalDockWidth(current - step);
  return null;
}

/** Target pixel width for a right-dock width preset (`Compact`, `Split`, `Wide`). */
export function terminalDockPresetWidth(
  preset: TerminalDockWidthPreset,
  containerWidth: number,
): number {
  if (preset === "compact") return TERMINAL_DOCK_COMPACT_WIDTH;
  if (preset === "split") return TERMINAL_DOCK_SPLIT_WIDTH;
  if (Number.isFinite(containerWidth) && containerWidth > 0) {
    return fitTerminalDockWidth(Math.round(containerWidth * TERMINAL_DOCK_WIDE_RATIO), containerWidth);
  }
  return clampTerminalDockWidth(Math.round(1280 * TERMINAL_DOCK_WIDE_RATIO));
}

/** Which preset matches the current right-dock width (within 4px), or null. */
export function activeTerminalDockPreset(
  width: number,
  containerWidth: number,
  tolerance = 4,
): TerminalDockWidthPreset | null {
  const presets: readonly TerminalDockWidthPreset[] = ["compact", "split", "wide"];
  for (const preset of presets) {
    const target = fitTerminalDockWidth(terminalDockPresetWidth(preset, containerWidth), containerWidth);
    if (Math.abs(width - target) <= tolerance) return preset;
  }
  return null;
}

/** `fitTerminalDockWidth` as a CSS length, for the right-dock's own `width`. */
export function terminalDockCssWidth(
  requested: number,
  minViewWidth = TERMINAL_DOCK_MIN_VIEW_WIDTH,
): string {
  const wanted = clampTerminalDockWidth(requested);
  return `max(${TERMINAL_DOCK_MIN_WIDTH}px, min(${wanted}px, calc(100% - ${minViewWidth}px)))`;
}

/**
 * The CSS width the right-dock's box is given: the one owner of which source wins.
 *
 * Expanded fills the workspace (reserve 0). Otherwise a drag in flight renders
 * its own value, and once released the stored proportion (or pixel width when
 * unmeasured / unset) renders.
 */
export function renderedTerminalDockCssWidth(
  expanded: boolean,
  dragWidth: number | null,
  storedWidth: number,
  storedRatio: number | null = null,
  containerWidth = 0,
): string {
  if (expanded) return terminalDockCssWidth(TERMINAL_DOCK_MAX_WIDTH, 0);
  if (dragWidth !== null) return terminalDockCssWidth(dragWidth);
  const ratio = clampTerminalDockWidthRatio(storedRatio);
  if (ratio !== null && Number.isFinite(containerWidth) && containerWidth > 0) {
    return terminalDockCssWidth(Math.round(containerWidth * ratio));
  }
  return terminalDockCssWidth(storedWidth);
}
