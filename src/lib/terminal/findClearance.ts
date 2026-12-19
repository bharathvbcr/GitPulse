// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The find bar floats over the top of the grid, so a match the search scrolls
 * to row 0 or 1 would sit under the bar that is reporting it.
 *
 * `linesToClearOverlay` is how many lines to scroll back (a positive count) so
 * a match at `matchViewportRow` (0 = top visible row) lands below the
 * `overlayRows` the bar covers. It never asks for more than the scrollback has
 * (`viewportY` lines above the viewport), so a match at the very top of the
 * buffer is the one case the bar can still cover.
 */
export function linesToClearOverlay(matchViewportRow: number, overlayRows: number, viewportY: number): number {
  if (!Number.isFinite(matchViewportRow) || !Number.isFinite(overlayRows) || !Number.isFinite(viewportY)) return 0;
  if (matchViewportRow < 0 || matchViewportRow >= overlayRows) return 0;
  return Math.max(0, Math.min(Math.ceil(overlayRows - matchViewportRow), Math.floor(viewportY)));
}

/** Rows a bar of `overlayPx` covers at `cellHeightPx` per row (at least one). */
export function overlayRowsFor(overlayPx: number, cellHeightPx: number): number {
  if (!(cellHeightPx > 0) || !(overlayPx > 0)) return 0;
  return Math.max(1, Math.ceil(overlayPx / cellHeightPx));
}
