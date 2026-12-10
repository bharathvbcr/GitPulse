/**
 * 2D roving-tabindex focus math and ARIA attribute builders for `role="grid"`.
 *
 * Extends the 1D pattern in `rovingFocus.ts` and `tablist.ts` to matrix
 * visualizations (contribution heatmap, commit punch card). Keeping both the
 * structural roles (`grid`, `row`, `columnheader`, `rowheader`, `gridcell`) and
 * the 2D keyboard movement in one module prevents Pulse charts from drifting
 * into orphaned `gridcell` divs or leaking hundreds of sequential Tab stops.
 */

export type DataGridKey =
  | "ArrowUp"
  | "ArrowDown"
  | "ArrowLeft"
  | "ArrowRight"
  | "Home"
  | "End";

export interface GridCoord {
  readonly row: number;
  readonly col: number;
}

/** Predicate returning false for empty/null placeholder slots that cannot receive focus. */
export type GridCellAvailable = (row: number, col: number) => boolean;

export interface NextGridCellOptions {
  readonly ctrlKey?: boolean;
  readonly altKey?: boolean;
  readonly metaKey?: boolean;
  readonly isAvailable?: GridCellAvailable;
}

export interface GridAttributes {
  readonly role: "grid";
  readonly "aria-label": string;
  readonly "aria-rowcount": number;
  readonly "aria-colcount": number;
}

export interface GridRowAttributes {
  readonly role: "row";
  readonly "aria-rowindex": number;
}

export interface GridColumnHeaderAttributes {
  readonly role: "columnheader";
  readonly "aria-colindex": number;
  readonly "aria-label"?: string;
}

export interface GridRowHeaderAttributes {
  readonly role: "rowheader";
  readonly "aria-colindex": number;
}

export interface GridCellAttributes {
  readonly role: "gridcell";
  /**
   * Only the active cell stays in the Tab order; every other cell is reachable
   * via arrow/Home/End keys so stepping past a 53x7 or 7x24 grid costs one Tab.
   */
  readonly tabindex: 0 | -1;
  readonly "aria-label": string;
  readonly "aria-colindex": number;
  readonly "data-grid-row": number;
  readonly "data-grid-col": number;
}

const HANDLED_KEYS: readonly string[] = [
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "Home",
  "End",
];

const ALWAYS_AVAILABLE: GridCellAvailable = () => true;

export function isDataGridKey(key: string): key is DataGridKey {
  return HANDLED_KEYS.includes(key);
}

function isValidGridSize(rows: number, cols: number): boolean {
  return Number.isInteger(rows) && Number.isInteger(cols) && rows > 0 && cols > 0;
}

function findFirstAvailableInRow(
  row: number,
  cols: number,
  isAvailable: GridCellAvailable,
): GridCoord | null {
  for (let c = 0; c < cols; c++) {
    if (isAvailable(row, c)) return { row, col: c };
  }
  return null;
}

function findLastAvailableInRow(
  row: number,
  cols: number,
  isAvailable: GridCellAvailable,
): GridCoord | null {
  for (let c = cols - 1; c >= 0; c--) {
    if (isAvailable(row, c)) return { row, col: c };
  }
  return null;
}

function findFirstAvailable(
  rows: number,
  cols: number,
  isAvailable: GridCellAvailable,
): GridCoord | null {
  for (let r = 0; r < rows; r++) {
    const found = findFirstAvailableInRow(r, cols, isAvailable);
    if (found) return found;
  }
  return null;
}

function findLastAvailable(
  rows: number,
  cols: number,
  isAvailable: GridCellAvailable,
): GridCoord | null {
  for (let r = rows - 1; r >= 0; r--) {
    const found = findLastAvailableInRow(r, cols, isAvailable);
    if (found) return found;
  }
  return null;
}

/**
 * Clamps a cell coordinate into `[0..rows-1] x [0..cols-1]` and guarantees the
 * returned cell satisfies `isAvailable`.
 *
 * Used when reactive data changes (such as switching heatmap mode or author
 * filters) so the roving `tabindex="0"` never lands on an out-of-bounds or
 * null placeholder cell.
 */
export function clampGridCell(
  coord: GridCoord,
  rows: number,
  cols: number,
  isAvailable: GridCellAvailable = ALWAYS_AVAILABLE,
): GridCoord | null {
  if (!isValidGridSize(rows, cols)) return null;

  const row = Number.isFinite(coord.row)
    ? Math.min(rows - 1, Math.max(0, Math.trunc(coord.row)))
    : 0;
  const col = Number.isFinite(coord.col)
    ? Math.min(cols - 1, Math.max(0, Math.trunc(coord.col)))
    : 0;

  if (isAvailable(row, col)) return { row, col };

  // Prefer the nearest available cell on the same row before scanning the grid.
  for (let offset = 1; offset < cols; offset++) {
    if (col + offset < cols && isAvailable(row, col + offset)) {
      return { row, col: col + offset };
    }
    if (col - offset >= 0 && isAvailable(row, col - offset)) {
      return { row, col: col - offset };
    }
  }

  return findFirstAvailable(rows, cols, isAvailable);
}

/**
 * Resolves a 2D keyboard navigation press within a data grid.
 *
 * Supports ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Home, End, Control+Home,
 * and Control+End, skipping unavailable placeholder cells. Returns `null` when
 * the key is not owned by the grid (or when no focusable cell exists) so the
 * caller can leave unrelated keys and browser shortcuts untouched.
 */
export function nextGridCell(
  current: GridCoord,
  rows: number,
  cols: number,
  key: string,
  options: NextGridCellOptions = {},
): GridCoord | null {
  const { ctrlKey = false, altKey = false, metaKey = false, isAvailable = ALWAYS_AVAILABLE } =
    options;

  if (altKey || metaKey || !isDataGridKey(key)) return null;
  if (ctrlKey && key !== "Home" && key !== "End") return null;

  const base = clampGridCell(current, rows, cols, isAvailable);
  if (!base) return null;

  if (key === "Home") {
    return ctrlKey
      ? findFirstAvailable(rows, cols, isAvailable)
      : (findFirstAvailableInRow(base.row, cols, isAvailable) ?? base);
  }
  if (key === "End") {
    return ctrlKey
      ? findLastAvailable(rows, cols, isAvailable)
      : (findLastAvailableInRow(base.row, cols, isAvailable) ?? base);
  }

  const deltaRow = key === "ArrowUp" ? -1 : key === "ArrowDown" ? 1 : 0;
  const deltaCol = key === "ArrowLeft" ? -1 : key === "ArrowRight" ? 1 : 0;

  let r = base.row + deltaRow;
  let c = base.col + deltaCol;
  while (r >= 0 && r < rows && c >= 0 && c < cols) {
    if (isAvailable(r, c)) return { row: r, col: c };
    r += deltaRow;
    c += deltaCol;
  }

  // Owned navigation key at the grid edge: stay on the current cell so the
  // caller still calls `event.preventDefault()` and avoids scrolling the page.
  return base;
}

/** Attributes for the outer `role="grid"` container. */
export function gridProps(label: string, rowCount: number, colCount: number): GridAttributes {
  return {
    role: "grid",
    "aria-label": label,
    "aria-rowcount": rowCount,
    "aria-colcount": colCount,
  };
}

/** Attributes for a `role="row"` element (1-based `aria-rowindex`). */
export function gridRowProps(rowIndex: number): GridRowAttributes {
  return {
    role: "row",
    "aria-rowindex": rowIndex,
  };
}

/** Attributes for a `role="columnheader"` element (1-based `aria-colindex`). */
export function gridColumnHeaderProps(
  colIndex: number,
  label?: string,
): GridColumnHeaderAttributes {
  return label !== undefined
    ? { role: "columnheader", "aria-colindex": colIndex, "aria-label": label }
    : { role: "columnheader", "aria-colindex": colIndex };
}

/** Attributes for a `role="rowheader"` element (1-based `aria-colindex`, default 1). */
export function gridRowHeaderProps(colIndex = 1): GridRowHeaderAttributes {
  return {
    role: "rowheader",
    "aria-colindex": colIndex,
  };
}

/**
 * Attributes for one interactive `role="gridcell"` with roving tabindex.
 *
 * `ariaColIndex` defaults to `col + 2` because column 1 is occupied by the
 * row's `role="rowheader"` and ARIA indices are 1-based.
 */
export function gridCellProps(
  row: number,
  col: number,
  active: boolean,
  label: string,
  ariaColIndex = col + 2,
): GridCellAttributes {
  return {
    role: "gridcell",
    tabindex: active ? 0 : -1,
    "aria-label": label,
    "aria-colindex": ariaColIndex,
    "data-grid-row": row,
    "data-grid-col": col,
  };
}

/**
 * Moves DOM focus explicitly onto the cell at `(row, col)` within `container`.
 *
 * Roving tabindex updates which cell is tabbable without moving focus on its
 * own, so keyboard handlers must invoke this after updating active coordinates.
 */
export function focusGridCell(
  container: HTMLElement | null | undefined,
  row: number,
  col: number,
): void {
  const cell = container?.querySelector<HTMLElement>(
    `[role="gridcell"][data-grid-row="${row}"][data-grid-col="${col}"]`,
  );
  cell?.focus();
}
