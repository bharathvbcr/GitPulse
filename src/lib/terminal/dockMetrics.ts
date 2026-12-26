// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
/** Keyboard resize step for the dock separator. */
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

/** A dock at the right of the view: its width, and what the view keeps beside it. */
export const TERMINAL_DOCK_MIN_WIDTH = 300;
export const TERMINAL_DOCK_MAX_WIDTH = 2400;
export const TERMINAL_DOCK_MIN_VIEW_WIDTH = 240;

/** The right dock's width until the reader chooses one: a share of the window. */
export const TERMINAL_DOCK_AUTO_CSS_WIDTH = "clamp(300px, 38vw, 720px)";

export const TERMINAL_DOCK_WIDTH_BOUNDS: PaneBounds = {
  min: TERMINAL_DOCK_MIN_WIDTH,
  max: TERMINAL_DOCK_MAX_WIDTH,
  fallback: TERMINAL_DOCK_MIN_WIDTH,
};

/** A chosen dock width in range; anything but a finite number is "not chosen". */
export function terminalDockWidthPref(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return clampPaneHeight(value, TERMINAL_DOCK_WIDTH_BOUNDS);
}

/** The widest right dock that still leaves the view beside it usable. */
export function terminalDockWidthCeiling(containerWidth: number, expanded: boolean): number {
  return fitPaneHeight(
    TERMINAL_DOCK_MAX_WIDTH,
    containerWidth,
    expanded ? 0 : TERMINAL_DOCK_MIN_VIEW_WIDTH,
    TERMINAL_DOCK_WIDTH_BOUNDS,
  );
}

/**
 * The CSS width a right dock's box is given, chosen as the height is: expanded,
 * then a drag in flight, then the stored width, then the automatic one. The
 * ceiling is a percentage of the row for the reason `terminalDockCssHeight` gives.
 */
export function renderedTerminalDockCssWidth(
  expanded: boolean,
  dragWidth: number | null,
  storedWidth: number | null,
): string {
  if (expanded) return "100%";
  const wanted = dragWidth ?? storedWidth;
  if (wanted === null) return TERMINAL_DOCK_AUTO_CSS_WIDTH;
  const width = clampPaneHeight(wanted, TERMINAL_DOCK_WIDTH_BOUNDS);
  return `max(${TERMINAL_DOCK_MIN_WIDTH}px, min(${width}px, calc(100% - ${TERMINAL_DOCK_MIN_VIEW_WIDTH}px)))`;
}
