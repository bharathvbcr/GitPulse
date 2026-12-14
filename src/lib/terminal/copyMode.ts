/**
 * Modal keyboard copy-mode state machine for xterm scrollback navigation,
 * character/line range selection, and clipboard yanking.
 *
 * While active, copy-mode consumes EVERY keystroke so zero bytes reach the
 * underlying PTY. Exiting via `Esc` or `q` (or after yanking with `y`/`Enter`)
 * restores normal terminal input cleanly.
 */

export type CopyModeSelectionKind = "none" | "char" | "line";

export interface CopyModeState {
  readonly active: boolean;
  /** 0-indexed absolute buffer row (0 = oldest scrollback line). */
  readonly row: number;
  /** 0-indexed column within the current row. */
  readonly col: number;
  readonly selectionKind: CopyModeSelectionKind;
  readonly anchorRow: number;
  readonly anchorCol: number;
  /** True after pressing `g` once while waiting for a second `g` (`gg` = top). */
  readonly pendingG: boolean;
  readonly cols: number;
  readonly totalLines: number;
  readonly viewportRows: number;
  /** Current top buffer line visible in the viewport. */
  readonly viewportY: number;
}

export interface CopyModeRange {
  readonly kind: CopyModeSelectionKind;
  readonly startRow: number;
  readonly startCol: number;
  readonly endRow: number;
  readonly endCol: number;
}

export type CopyModeEffect =
  | { readonly kind: "noop" }
  | { readonly kind: "update"; readonly scrollToLine: number; readonly range: CopyModeRange | null }
  | { readonly kind: "yank"; readonly range: CopyModeRange }
  | { readonly kind: "exit" };

export interface CopyModeStep {
  readonly state: CopyModeState;
  readonly effect: CopyModeEffect;
  /** Always true while copy-mode was active so the PTY receives zero bytes. */
  readonly consumed: boolean;
}

export interface CopyModeKeyInput {
  readonly key: string;
  readonly ctrlKey?: boolean;
  readonly metaKey?: boolean;
  readonly altKey?: boolean;
  readonly shiftKey?: boolean;
  readonly isComposing?: boolean;
}

export interface CopyModeInit {
  readonly row: number;
  readonly col: number;
  readonly cols: number;
  readonly totalLines: number;
  readonly viewportRows: number;
  readonly viewportY: number;
}

function clamp(value: number, min: number, max: number): number {
  if (max < min) return min;
  return Math.max(min, Math.min(max, value));
}

function clampViewportY(row: number, viewportY: number, viewportRows: number, totalLines: number): number {
  const maxTop = Math.max(0, totalLines - Math.max(1, viewportRows));
  const currentTop = clamp(viewportY, 0, maxTop);
  if (row < currentTop) return clamp(row, 0, maxTop);
  const bottom = currentTop + Math.max(1, viewportRows) - 1;
  if (row > bottom) return clamp(row - Math.max(1, viewportRows) + 1, 0, maxTop);
  return currentTop;
}

/** Creates an active copy-mode state positioned at the terminal's current cursor. */
export function enterCopyModeState(init: CopyModeInit): CopyModeState {
  const totalLines = Math.max(1, init.totalLines);
  const cols = Math.max(1, init.cols);
  const viewportRows = Math.max(1, init.viewportRows);
  const row = clamp(init.row, 0, totalLines - 1);
  const col = clamp(init.col, 0, cols - 1);
  const viewportY = clampViewportY(row, init.viewportY, viewportRows, totalLines);
  return {
    active: true,
    row,
    col,
    selectionKind: "none",
    anchorRow: row,
    anchorCol: col,
    pendingG: false,
    cols,
    totalLines,
    viewportRows,
    viewportY,
  };
}

/** Returns the normalized selection range (start <= end) or null when not selecting. */
export function copyModeSelectionRange(state: CopyModeState): CopyModeRange | null {
  if (!state.active || state.selectionKind === "none") return null;
  if (state.selectionKind === "line") {
    const startRow = Math.min(state.anchorRow, state.row);
    const endRow = Math.max(state.anchorRow, state.row);
    return {
      kind: "line",
      startRow,
      startCol: 0,
      endRow,
      endCol: Math.max(0, state.cols - 1),
    };
  }
  const forward =
    state.anchorRow < state.row ||
    (state.anchorRow === state.row && state.anchorCol <= state.col);
  return forward
    ? {
        kind: "char",
        startRow: state.anchorRow,
        startCol: state.anchorCol,
        endRow: state.row,
        endCol: state.col,
      }
    : {
        kind: "char",
        startRow: state.row,
        startCol: state.col,
        endRow: state.anchorRow,
        endCol: state.anchorCol,
      };
}

/** Computes the xterm `term.select(col, row, length)` length for a char range. */
export function charRangeLength(range: CopyModeRange, cols: number): number {
  const safeCols = Math.max(1, cols);
  if (range.startRow === range.endRow) {
    return Math.max(1, range.endCol - range.startCol + 1);
  }
  const firstRowChars = Math.max(1, safeCols - range.startCol);
  const middleRows = Math.max(0, range.endRow - range.startRow - 1) * safeCols;
  const lastRowChars = range.endCol + 1;
  return firstRowChars + middleRows + lastRowChars;
}

function nextWordCol(line: string, col: number, maxCol: number): number {
  const text = line.slice(0, maxCol + 1);
  let i = clamp(col, 0, maxCol);
  const isWord = (ch: string) => /\S/.test(ch);
  while (i < text.length && isWord(text[i])) i += 1;
  while (i < text.length && !isWord(text[i])) i += 1;
  return clamp(i, 0, maxCol);
}

function prevWordCol(line: string, col: number, maxCol: number): number {
  const text = line.slice(0, maxCol + 1);
  let i = clamp(col, 0, maxCol);
  const isWord = (ch: string) => /\S/.test(ch);
  if (i > 0) i -= 1;
  while (i > 0 && !isWord(text[i])) i -= 1;
  while (i > 0 && isWord(text[i - 1])) i -= 1;
  return clamp(i, 0, maxCol);
}

function endWordCol(line: string, col: number, maxCol: number): number {
  const text = line.slice(0, maxCol + 1);
  let i = clamp(col, 0, maxCol);
  const isWord = (ch: string) => /\S/.test(ch);
  if (i < text.length - 1) i += 1;
  while (i < text.length && !isWord(text[i])) i += 1;
  while (i + 1 < text.length && isWord(text[i + 1])) i += 1;
  return clamp(i, 0, maxCol);
}

/**
 * Advances the copy-mode state machine for a single keydown event.
 *
 * When `state.active` is false, returns `{ state, effect: { kind: "noop" }, consumed: false }`.
 * When `state.active` is true, `consumed` is ALWAYS true so no keystroke can leak to the PTY.
 */
export function stepCopyMode(
  state: CopyModeState,
  event: CopyModeKeyInput,
  getLineText?: (row: number) => string,
): CopyModeStep {
  if (!state.active) {
    return { state, effect: { kind: "noop" }, consumed: false };
  }
  if (event.isComposing) {
    return { state, effect: { kind: "noop" }, consumed: true };
  }

  const maxRow = Math.max(0, state.totalLines - 1);
  const maxCol = Math.max(0, state.cols - 1);
  const halfPage = Math.max(1, Math.floor(state.viewportRows / 2));
  const fullPage = Math.max(1, state.viewportRows - 1);
  const key = event.key;
  const ctrl = Boolean(event.ctrlKey);
  const meta = Boolean(event.metaKey);
  const alt = Boolean(event.altKey);

  const exitState: CopyModeState = {
    ...state,
    active: false,
    selectionKind: "none",
    pendingG: false,
  };

  if (key === "Escape" || (!ctrl && !meta && !alt && key === "q")) {
    return { state: exitState, effect: { kind: "exit" }, consumed: true };
  }

  if (!ctrl && !meta && !alt && (key === "y" || key === "Enter")) {
    const range: CopyModeRange = copyModeSelectionRange(state) ?? {
      kind: "line",
      startRow: state.row,
      startCol: 0,
      endRow: state.row,
      endCol: maxCol,
    };
    return {
      state: exitState,
      effect: { kind: "yank", range },
      consumed: true,
    };
  }

  if (!ctrl && !meta && !alt && (key === "v" || key === " ")) {
    const nextKind: CopyModeSelectionKind = state.selectionKind === "char" ? "none" : "char";
    const next: CopyModeState = {
      ...state,
      selectionKind: nextKind,
      anchorRow: state.row,
      anchorCol: state.col,
      pendingG: false,
    };
    return {
      state: next,
      effect: {
        kind: "update",
        scrollToLine: next.viewportY,
        range: copyModeSelectionRange(next),
      },
      consumed: true,
    };
  }

  if (!ctrl && !meta && !alt && key === "V") {
    const nextKind: CopyModeSelectionKind = state.selectionKind === "line" ? "none" : "line";
    const next: CopyModeState = {
      ...state,
      selectionKind: nextKind,
      anchorRow: state.row,
      anchorCol: 0,
      pendingG: false,
    };
    return {
      state: next,
      effect: {
        kind: "update",
        scrollToLine: next.viewportY,
        range: copyModeSelectionRange(next),
      },
      consumed: true,
    };
  }

  let nextRow = state.row;
  let nextCol = state.col;
  let nextPendingG = false;
  let moved = false;

  if (ctrl && !meta && !alt && key.toLowerCase() === "u") {
    nextRow = clamp(state.row - halfPage, 0, maxRow);
    moved = true;
  } else if (ctrl && !meta && !alt && key.toLowerCase() === "d") {
    nextRow = clamp(state.row + halfPage, 0, maxRow);
    moved = true;
  } else if (!ctrl && !meta && !alt) {
    switch (key) {
      case "h":
      case "ArrowLeft":
        nextCol = clamp(state.col - 1, 0, maxCol);
        moved = true;
        break;
      case "l":
      case "ArrowRight":
        nextCol = clamp(state.col + 1, 0, maxCol);
        moved = true;
        break;
      case "k":
      case "ArrowUp":
        nextRow = clamp(state.row - 1, 0, maxRow);
        moved = true;
        break;
      case "j":
      case "ArrowDown":
        nextRow = clamp(state.row + 1, 0, maxRow);
        moved = true;
        break;
      case "0":
      case "Home":
        nextCol = 0;
        moved = true;
        break;
      case "$":
      case "End":
        nextCol = maxCol;
        moved = true;
        break;
      case "PageUp":
        nextRow = clamp(state.row - fullPage, 0, maxRow);
        moved = true;
        break;
      case "PageDown":
        nextRow = clamp(state.row + fullPage, 0, maxRow);
        moved = true;
        break;
      case "G":
        nextRow = maxRow;
        moved = true;
        break;
      case "g":
        if (state.pendingG) {
          nextRow = 0;
          moved = true;
        } else {
          nextPendingG = true;
        }
        break;
      case "w": {
        const line = getLineText?.(state.row) ?? "";
        nextCol = nextWordCol(line, state.col, maxCol);
        moved = true;
        break;
      }
      case "b": {
        const line = getLineText?.(state.row) ?? "";
        nextCol = prevWordCol(line, state.col, maxCol);
        moved = true;
        break;
      }
      case "e": {
        const line = getLineText?.(state.row) ?? "";
        nextCol = endWordCol(line, state.col, maxCol);
        moved = true;
        break;
      }
      default:
        break;
    }
  }

  if (!moved) {
    const next = nextPendingG === state.pendingG ? state : { ...state, pendingG: nextPendingG };
    return { state: next, effect: { kind: "noop" }, consumed: true };
  }

  const nextViewportY = clampViewportY(nextRow, state.viewportY, state.viewportRows, state.totalLines);
  const next: CopyModeState = {
    ...state,
    row: nextRow,
    col: nextCol,
    viewportY: nextViewportY,
    pendingG: false,
  };
  return {
    state: next,
    effect: {
      kind: "update",
      scrollToLine: nextViewportY,
      range: copyModeSelectionRange(next),
    },
    consumed: true,
  };
}
