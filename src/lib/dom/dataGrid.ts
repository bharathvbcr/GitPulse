// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Roving-tabindex movement for a two-dimensional `role="grid"`: the matrix
 * counterpart of `rovingFocus.ts`. One cell holds `tabindex="0"`, so stepping
 * past a chart of several hundred cells costs one Tab instead of one per cell.
 */

export interface GridCell {
  readonly row: number;
  readonly col: number;
}

type GridKeyEvent = Pick<
  KeyboardEvent,
  "key" | "ctrlKey" | "altKey" | "metaKey" | "shiftKey"
>;

/**
 * The cell a key press moves to, or null when the key is not the grid's own.
 *
 * Arrows stop at the edges: wrapping would jump a year in a calendar. At an
 * edge the current cell comes back rather than null, so the caller still
 * claims the key and the page behind the chart does not scroll.
 */
export function nextGridCell(
  current: GridCell,
  rows: number,
  cols: number,
  event: GridKeyEvent,
): GridCell | null {
  if (rows <= 0 || cols <= 0) return null;
  if (event.altKey || event.metaKey || event.shiftKey) return null;
  const { row, col } = current;
  const lastRow = rows - 1;
  const lastCol = cols - 1;
  if (event.key === "Home") return { row: event.ctrlKey ? 0 : row, col: 0 };
  if (event.key === "End") return { row: event.ctrlKey ? lastRow : row, col: lastCol };
  if (event.ctrlKey) return null;
  switch (event.key) {
    case "ArrowUp":
      return { row: Math.max(0, row - 1), col };
    case "ArrowDown":
      return { row: Math.min(lastRow, row + 1), col };
    case "ArrowLeft":
      return { row, col: Math.max(0, col - 1) };
    case "ArrowRight":
      return { row, col: Math.min(lastCol, col + 1) };
    default:
      return null;
  }
}

/** Focuses the cell carrying the matching `data-grid-row` and `data-grid-col`. */
export function focusGridCell(grid: ParentNode | null, cell: GridCell): void {
  grid
    ?.querySelector<HTMLElement>(`[data-grid-row="${cell.row}"][data-grid-col="${cell.col}"]`)
    ?.focus();
}
