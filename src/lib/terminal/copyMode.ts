/**
 * Pure local modal copy-mode state machine for xterm scrollback navigation.
 *
 * Copy-mode runs 100% in the frontend against xterm's local buffer without
 * sending any keystrokes over the PTY or SSH transport, giving zero round-trip
 * latency even on high-latency remote runners.
 */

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

export type CopyModeAction =
  | { readonly type: "noop" }
  | { readonly type: "update"; readonly state: CopyModeState; readonly scrollToRow?: number }
  | { readonly type: "yank"; readonly state: CopyModeState; readonly range: CopyModeRange }
  | { readonly type: "exit"; readonly state: CopyModeState };

export const INACTIVE_COPY_MODE: CopyModeState = {
  active: false,
  cursor: { row: 0, col: 0 },
  anchor: null,
  selectionKind: "none",
};

function clamp(value: number, min: number, max: number): number {
  if (max < min) return min;
  return Math.max(min, Math.min(max, value));
}

function clampPos(pos: CopyModePos, viewport: CopyModeViewport): CopyModePos {
  return {
    row: clamp(pos.row, 0, Math.max(0, viewport.totalRows - 1)),
    col: clamp(pos.col, 0, Math.max(0, viewport.cols - 1)),
  };
}

export function enterCopyMode(cursor: CopyModePos, viewport: CopyModeViewport): CopyModeState {
  return {
    active: true,
    cursor: clampPos(cursor, viewport),
    anchor: null,
    selectionKind: "none",
  };
}

export function exitCopyMode(): CopyModeState {
  return INACTIVE_COPY_MODE;
}

export function computeCopyModeRange(
  state: CopyModeState,
  cols: number,
): CopyModeRange | null {
  if (!state.active || state.selectionKind === "none" || !state.anchor) {
    return null;
  }
  const a = state.anchor;
  const b = state.cursor;
  const forward = a.row < b.row || (a.row === b.row && a.col <= b.col);
  const start = forward ? a : b;
  const end = forward ? b : a;
  if (state.selectionKind === "line") {
    return {
      startRow: start.row,
      startCol: 0,
      endRow: end.row,
      endCol: Math.max(0, cols - 1),
      lineWise: true,
    };
  }
  return {
    startRow: start.row,
    startCol: start.col,
    endRow: end.row,
    endCol: end.col,
    lineWise: false,
  };
}

/**
 * Extracts selected text from a buffer line provider for `range`.
 */
export function extractCopyModeText(
  range: CopyModeRange,
  getLine: (row: number) => string,
): string {
  const lines: string[] = [];
  for (let row = range.startRow; row <= range.endRow; row += 1) {
    const raw = getLine(row);
    if (range.lineWise) {
      lines.push(raw.trimEnd());
    } else if (range.startRow === range.endRow) {
      lines.push(raw.slice(range.startCol, range.endCol + 1));
    } else if (row === range.startRow) {
      lines.push(raw.slice(range.startCol).trimEnd());
    } else if (row === range.endRow) {
      lines.push(raw.slice(0, range.endCol + 1));
    } else {
      lines.push(raw.trimEnd());
    }
  }
  return lines.join("\n");
}

export interface CopyModeKeyInput {
  readonly key: string;
  readonly ctrlKey?: boolean;
  readonly metaKey?: boolean;
  readonly altKey?: boolean;
  readonly shiftKey?: boolean;
}

/**
 * Pure key reducer for copy-mode. Every handled key is consumed locally and
 * never forwarded to the PTY.
 */
export function handleCopyModeKey(
  state: CopyModeState,
  event: CopyModeKeyInput,
  viewport: CopyModeViewport,
): CopyModeAction {
  if (!state.active) return { type: "noop" };

  // Let meta/alt chords pass through to the host window (e.g. pane chords).
  if (event.metaKey || event.altKey) {
    return { type: "noop" };
  }

  const key = event.key;
  const halfPage = Math.max(1, Math.floor(viewport.visibleRows / 2));
  const fullPage = Math.max(1, viewport.visibleRows - 1);

  if (key === "Escape" || key === "q" || (event.ctrlKey && key.toLowerCase() === "c")) {
    if (key === "Escape" && state.selectionKind !== "none") {
      return {
        type: "update",
        state: { ...state, anchor: null, selectionKind: "none" },
      };
    }
    return { type: "exit", state: exitCopyMode() };
  }

  if (event.ctrlKey) {
    const lower = key.toLowerCase();
    if (lower === "u") {
      const next = clampPos({ row: state.cursor.row - halfPage, col: state.cursor.col }, viewport);
      return { type: "update", state: { ...state, cursor: next }, scrollToRow: next.row };
    }
    if (lower === "d") {
      const next = clampPos({ row: state.cursor.row + halfPage, col: state.cursor.col }, viewport);
      return { type: "update", state: { ...state, cursor: next }, scrollToRow: next.row };
    }
    if (lower === "b") {
      const next = clampPos({ row: state.cursor.row - fullPage, col: state.cursor.col }, viewport);
      return { type: "update", state: { ...state, cursor: next }, scrollToRow: next.row };
    }
    if (lower === "f") {
      const next = clampPos({ row: state.cursor.row + fullPage, col: state.cursor.col }, viewport);
      return { type: "update", state: { ...state, cursor: next }, scrollToRow: next.row };
    }
    return { type: "noop" };
  }

  const move = (row: number, col: number): CopyModeAction => {
    const next = clampPos({ row, col }, viewport);
    return { type: "update", state: { ...state, cursor: next }, scrollToRow: next.row };
  };

  switch (key) {
    case "h":
    case "ArrowLeft":
      return move(state.cursor.row, state.cursor.col - 1);
    case "l":
    case "ArrowRight":
      return move(state.cursor.row, state.cursor.col + 1);
    case "k":
    case "ArrowUp":
      return move(state.cursor.row - 1, state.cursor.col);
    case "j":
    case "ArrowDown":
      return move(state.cursor.row + 1, state.cursor.col);
    case "PageUp":
      return move(state.cursor.row - fullPage, state.cursor.col);
    case "PageDown":
      return move(state.cursor.row + fullPage, state.cursor.col);
    case "0":
    case "Home":
      return move(state.cursor.row, 0);
    case "$":
    case "End":
      return move(state.cursor.row, Math.max(0, viewport.cols - 1));
    case "g":
      return move(0, 0);
    case "G":
      return move(Math.max(0, viewport.totalRows - 1), 0);
    case "v": {
      if (state.selectionKind === "char") {
        return { type: "update", state: { ...state, anchor: null, selectionKind: "none" } };
      }
      return {
        type: "update",
        state: {
          ...state,
          anchor: state.anchor ?? state.cursor,
          selectionKind: "char",
        },
      };
    }
    case "V": {
      if (state.selectionKind === "line") {
        return { type: "update", state: { ...state, anchor: null, selectionKind: "none" } };
      }
      return {
        type: "update",
        state: {
          ...state,
          anchor: state.anchor ?? state.cursor,
          selectionKind: "line",
        },
      };
    }
    case "y":
    case "Enter": {
      const range =
        computeCopyModeRange(state, viewport.cols) ?? {
          startRow: state.cursor.row,
          startCol: 0,
          endRow: state.cursor.row,
          endCol: Math.max(0, viewport.cols - 1),
          lineWise: true,
        };
      return {
        type: "yank",
        state: exitCopyMode(),
        range,
      };
    }
    default:
      return { type: "noop" };
  }
}
