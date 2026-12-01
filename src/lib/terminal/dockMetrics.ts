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
 */
export function terminalDockCssHeight(requested: number, minViewHeight = 160): string {
  const wanted = clampTerminalDockHeight(requested);
  return `max(${TERMINAL_DOCK_MIN_HEIGHT}px, min(${wanted}px, calc(100% - ${minViewHeight}px)))`;
}
