// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Keyboard copy mode: a cursor and selection moved over the terminal's own buffer.
 *
 * Pure: nothing here reads a terminal or writes to its program. The session
 * draws the marks and supplies the rows, so both terminal engines share it.
 */
import type { LinkBufferRow } from "./links";

export type CopyModeSelectionKind = "none" | "char" | "line";

export interface CopyModePos {
  readonly row: number;
  readonly col: number;
}

export interface CopyModeState {
  readonly active: boolean;
  readonly cursor: CopyModePos;
  readonly anchor: CopyModePos | null;
  readonly selectionKind: CopyModeSelectionKind;
}

export interface CopyModeViewport {
  readonly totalRows: number;
  readonly cols: number;
  readonly visibleRows: number;
}

export interface CopyModeRange {
  readonly startRow: number;
  readonly startCol: number;
  readonly endRow: number;
  readonly endCol: number;
  readonly lineWise: boolean;
}

/** One highlighted run of cells; `row` counts from the top of what is shown. */
export interface CopyModeMark {
  readonly row: number;
  readonly col: number;
  readonly cols: number;
  readonly cursor: boolean;
}

export type CopyModeAction =
  | { readonly type: "noop" }
  | { readonly type: "update"; readonly state: CopyModeState }
  | { readonly type: "yank"; readonly state: CopyModeState; readonly range: CopyModeRange }
  | { readonly type: "exit"; readonly state: CopyModeState };

export const INACTIVE_COPY_MODE: CopyModeState = {
  active: false,
  cursor: { row: 0, col: 0 },
  anchor: null,
  selectionKind: "none",
};

function clamp(value: number, max: number): number {
  return Math.max(0, Math.min(Math.max(0, max), value));
}

function clampPos(pos: CopyModePos, viewport: CopyModeViewport): CopyModePos {
  return { row: clamp(pos.row, viewport.totalRows - 1), col: clamp(pos.col, viewport.cols - 1) };
}

export function enterCopyMode(cursor: CopyModePos, viewport: CopyModeViewport): CopyModeState {
  return { active: true, cursor: clampPos(cursor, viewport), anchor: null, selectionKind: "none" };
}

/**
 * The state after a full scrollback dropped its oldest `rows`: every row number
 * moves up with its text. Inactive when the cursor's or the anchor's row is gone.
 */
export function dropCopyModeRows(state: CopyModeState, rows: number): CopyModeState {
  if (!state.active || rows === 0) return state;
  const { cursor, anchor } = state;
  if (rows < 0 || cursor.row < rows || (anchor !== null && anchor.row < rows)) return INACTIVE_COPY_MODE;
  return {
    ...state,
    cursor: { ...cursor, row: cursor.row - rows },
    anchor: anchor && { ...anchor, row: anchor.row - rows },
  };
}

export function computeCopyModeRange(state: CopyModeState, cols: number): CopyModeRange | null {
  if (!state.active || state.selectionKind === "none" || !state.anchor) return null;
  const a = state.anchor;
  const b = state.cursor;
  const forward = a.row < b.row || (a.row === b.row && a.col <= b.col);
  const start = forward ? a : b;
  const end = forward ? b : a;
  const lineWise = state.selectionKind === "line";
  return {
    startRow: start.row,
    startCol: lineWise ? 0 : start.col,
    endRow: end.row,
    endCol: lineWise ? Math.max(0, cols - 1) : end.col,
    lineWise,
  };
}

/** The selection and cursor as runs of cells within the rows shown from `top`. */
export function copyModeMarks(state: CopyModeState, cols: number, top: number, rows: number): CopyModeMark[] {
  if (!state.active) return [];
  const marks: CopyModeMark[] = [];
  const range = computeCopyModeRange(state, cols);
  if (range) {
    for (let row = Math.max(range.startRow, top); row <= Math.min(range.endRow, top + rows - 1); row += 1) {
      const from = row === range.startRow ? range.startCol : 0;
      const to = row === range.endRow ? range.endCol : cols - 1;
      marks.push({ row: row - top, col: from, cols: to - from + 1, cursor: false });
    }
  }
  const { row, col } = state.cursor;
  if (row >= top && row < top + rows) marks.push({ row: row - top, col, cols: 1, cursor: true });
  return marks;
}

/** The characters of a row drawn in cells `from..to` (from 0, both included). */
function cellText(row: LinkBufferRow, from: number, to: number): string {
  let text = "";
  for (let i = 0; i < row.text.length; i += 1) {
    // `columns` counts from 1; a wide character takes the cell after it too.
    const first = row.columns[i] - 1;
    const last = first + (row.widths?.[i] ?? 1) - 1;
    if (last >= from && first <= to) text += row.text[i];
  }
  return text;
}

/**
 * The text in `range`. A row that only continues the one above it is joined to it
 * without a newline. Null when any row can no longer be read, so that part of a
 * selection is never passed off as all of it.
 */
export function extractCopyModeText(
  range: CopyModeRange,
  getRow: (row: number) => LinkBufferRow | null,
): string | null {
  let text = "";
  for (let row = range.startRow; row <= range.endRow; row += 1) {
    const line = getRow(row);
    if (!line) return null;
    const from = row === range.startRow ? range.startCol : 0;
    const to = row === range.endRow ? range.endCol : Number.MAX_SAFE_INTEGER;
    if (row > range.startRow && !line.isWrapped) text = `${text.trimEnd()}\n`;
    text += cellText(line, from, to);
  }
  return range.lineWise || range.startRow !== range.endRow ? text.trimEnd() : text;
}

export interface CopyModeKeyInput {
  readonly key: string;
  readonly ctrlKey?: boolean;
  readonly metaKey?: boolean;
  readonly altKey?: boolean;
  readonly shiftKey?: boolean;
}

/** What one key does in copy mode. `noop` means the key is not copy mode's. */
export function handleCopyModeKey(
  state: CopyModeState,
  event: CopyModeKeyInput,
  viewport: CopyModeViewport,
): CopyModeAction {
  // Command, Option and Ctrl+Shift chords belong to the app.
  if (!state.active || event.metaKey || event.altKey || (event.ctrlKey && event.shiftKey)) {
    return { type: "noop" };
  }

  const { key } = event;
  const halfPage = Math.max(1, Math.floor(viewport.visibleRows / 2));
  const fullPage = Math.max(1, viewport.visibleRows - 1);
  const move = (row: number, col: number): CopyModeAction => ({
    type: "update",
    state: { ...state, cursor: clampPos({ row, col }, viewport) },
  });
  const { row, col } = state.cursor;

  if (key === "Escape" && state.selectionKind !== "none") {
    return { type: "update", state: { ...state, anchor: null, selectionKind: "none" } };
  }
  if (key === "Escape" || key === "q" || (event.ctrlKey && key.toLowerCase() === "c")) {
    return { type: "exit", state: INACTIVE_COPY_MODE };
  }

  if (event.ctrlKey) {
    switch (key.toLowerCase()) {
      case "u": return move(row - halfPage, col);
      case "d": return move(row + halfPage, col);
      case "b": return move(row - fullPage, col);
      case "f": return move(row + fullPage, col);
      default: return { type: "noop" };
    }
  }

  const select = (kind: "char" | "line"): CopyModeAction => ({
    type: "update",
    state: state.selectionKind === kind
      ? { ...state, anchor: null, selectionKind: "none" }
      : { ...state, anchor: state.anchor ?? state.cursor, selectionKind: kind },
  });

  switch (key) {
    case "h":
    case "ArrowLeft":
      return move(row, col - 1);
    case "l":
    case "ArrowRight":
      return move(row, col + 1);
    case "k":
    case "ArrowUp":
      return move(row - 1, col);
    case "j":
    case "ArrowDown":
      return move(row + 1, col);
    case "PageUp":
      return move(row - fullPage, col);
    case "PageDown":
      return move(row + fullPage, col);
    case "0":
    case "Home":
      return move(row, 0);
    case "$":
    case "End":
      return move(row, viewport.cols - 1);
    case "g":
      return move(0, 0);
    case "G":
      return move(viewport.totalRows - 1, 0);
    case "v":
      return select("char");
    case "V":
      return select("line");
    case "y":
    case "Enter":
      return {
        type: "yank",
        state: INACTIVE_COPY_MODE,
        // With nothing selected, the cursor's line.
        range: computeCopyModeRange(state, viewport.cols)
          ?? { startRow: row, startCol: 0, endRow: row, endCol: Math.max(0, viewport.cols - 1), lineWise: true },
      };
    default:
      return { type: "noop" };
  }
}
