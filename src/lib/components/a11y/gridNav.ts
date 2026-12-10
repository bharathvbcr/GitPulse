/**
 * Pure 2D grid roving-focus navigation math for `AccessibleDataGrid`.
 *
 * Implements WAI-ARIA Authoring Practices Grid keyboard interactions:
 * ArrowUp/ArrowDown/ArrowLeft/ArrowRight move one cell along the axis while
 * skipping disabled/empty slots, Home/End jump to row edges, and
 * Ctrl+Home/Ctrl+End jump to the first/last enabled cell in the grid.
 */

export interface GridCoord {
  row: number;
  col: number;
}

export type GridDisabledPredicate = (row: number, col: number) => boolean;

/**
 * Find the first enabled cell in reading order (top-left to bottom-right).
 * Falls back to `{ row: 0, col: 0 }` when the grid is empty or all cells are disabled.
 */
export function findFirstEnabledCell(
  rowCount: number,
  colCount: number,
  isDisabled?: GridDisabledPredicate,
): GridCoord {
  for (let r = 0; r < rowCount; r += 1) {
    for (let c = 0; c < colCount; c += 1) {
      if (!isDisabled?.(r, c)) return { row: r, col: c };
    }
  }
  return { row: 0, col: 0 };
}

/**
 * Find the last enabled cell in reverse reading order (bottom-right to top-left).
 */
export function findLastEnabledCell(
  rowCount: number,
  colCount: number,
  isDisabled?: GridDisabledPredicate,
): GridCoord | null {
  for (let r = rowCount - 1; r >= 0; r -= 1) {
    for (let c = colCount - 1; c >= 0; c -= 1) {
      if (!isDisabled?.(r, c)) return { row: r, col: c };
    }
  }
  return null;
}

/**
 * Compute the next focusable grid coordinate for a keyboard event.
 * Returns `null` when the key is not a grid navigation key or no enabled cell
 * exists in the requested direction.
 */
export function nextGridCell(
  current: GridCoord,
  rowCount: number,
  colCount: number,
  key: string,
  ctrlKey = false,
  isDisabled?: GridDisabledPredicate,
): GridCoord | null {
  if (rowCount <= 0 || colCount <= 0) return null;

  const row = Math.max(0, Math.min(rowCount - 1, current.row));
  const col = Math.max(0, Math.min(colCount - 1, current.col));

  if (key === "ArrowRight") {
    for (let c = col + 1; c < colCount; c += 1) {
      if (!isDisabled?.(row, c)) return { row, col: c };
    }
    return null;
  }

  if (key === "ArrowLeft") {
    for (let c = col - 1; c >= 0; c -= 1) {
      if (!isDisabled?.(row, c)) return { row, col: c };
    }
    return null;
  }

  if (key === "ArrowDown") {
    for (let r = row + 1; r < rowCount; r += 1) {
      if (!isDisabled?.(r, col)) return { row: r, col };
    }
    return null;
  }

  if (key === "ArrowUp") {
    for (let r = row - 1; r >= 0; r -= 1) {
      if (!isDisabled?.(r, col)) return { row: r, col };
    }
    return null;
  }

  if (key === "Home") {
    if (ctrlKey) {
      const first = findFirstEnabledCell(rowCount, colCount, isDisabled);
      return !isDisabled?.(first.row, first.col) ? first : null;
    }
    for (let c = 0; c < colCount; c += 1) {
      if (!isDisabled?.(row, c)) return { row, col: c };
    }
    return null;
  }

  if (key === "End") {
    if (ctrlKey) {
      return findLastEnabledCell(rowCount, colCount, isDisabled);
    }
    for (let c = colCount - 1; c >= 0; c -= 1) {
      if (!isDisabled?.(row, c)) return { row, col: c };
    }
    return null;
  }

  return null;
}
