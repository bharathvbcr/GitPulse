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
/** Keyboard resize step for the dock separator (ArrowUp/ArrowDown). */
export const TERMINAL_DOCK_RESIZE_STEP = 24;

export const TERMINAL_DOCK_BOUNDS: PaneBounds = {
  min: TERMINAL_DOCK_MIN_HEIGHT,
  max: TERMINAL_DOCK_MAX_HEIGHT,
  fallback: TERMINAL_DOCK_DEFAULT_HEIGHT,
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

export const TERMINAL_DOCK_MIN_WIDTH = 300;
export const TERMINAL_DOCK_MAX_WIDTH = 2400;
export const TERMINAL_DOCK_DEFAULT_WIDTH = 480;
/** Minimum usable width kept for the workspace view beside a right-docked terminal. */
export const TERMINAL_DOCK_MIN_VIEW_WIDTH = 320;

export const TERMINAL_DOCK_WIDTH_BOUNDS: PaneBounds = {
  min: TERMINAL_DOCK_MIN_WIDTH,
  max: TERMINAL_DOCK_MAX_WIDTH,
  fallback: TERMINAL_DOCK_DEFAULT_WIDTH,
};

/**
 * Clamp a requested right-dock width to the supported range. A non-finite
 * value falls back to the default; the rest is `clampPaneHeight`.
 */
export function clampTerminalDockWidth(px: number): number {
  return clampPaneHeight(px, TERMINAL_DOCK_WIDTH_BOUNDS);
}

/**
 * The widest right-docked terminal that still leaves the workspace view beside
 * it usable (`minViewWidth`), while never shrinking below `TERMINAL_DOCK_MIN_WIDTH`.
 */
export function fitTerminalDockWidth(
  requested: number,
  containerWidth: number,
  minViewWidth = TERMINAL_DOCK_MIN_VIEW_WIDTH,
): number {
  return fitPaneHeight(requested, containerWidth, minViewWidth, TERMINAL_DOCK_WIDTH_BOUNDS);
}

/**
 * `fitTerminalDockWidth` as a CSS length for the right-docked host's `width`,
 * resolved against the workspace flex row in the same layout pass as height.
 */
export function terminalDockCssWidth(
  requested: number,
  minViewWidth = TERMINAL_DOCK_MIN_VIEW_WIDTH,
): string {
  const wanted = clampTerminalDockWidth(requested);
  return `max(${TERMINAL_DOCK_MIN_WIDTH}px, min(${wanted}px, calc(100% - ${minViewWidth}px)))`;
}

/**
 * The CSS width the right-docked host is given: expanded fills the row (`100%`),
 * otherwise an in-flight drag wins over the stored preference.
 */
export function renderedTerminalDockCssWidth(
  expanded: boolean,
  dragWidth: number | null,
  storedWidth: number,
): string {
  if (expanded) return "100%";
  return terminalDockCssWidth(dragWidth !== null ? dragWidth : storedWidth);
}
