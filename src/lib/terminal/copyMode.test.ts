import { describe, expect, it } from "vitest";
import {
  computeCopyModeRange,
  copyModeMarks,
  enterCopyMode,
  extractCopyModeText,
  handleCopyModeKey,
  type CopyModeKeyInput,
  type CopyModeState,
  type CopyModeViewport,
} from "./copyMode";
import type { LinkBufferRow } from "./links";

const viewport: CopyModeViewport = { totalRows: 50, cols: 80, visibleRows: 20 };

function press(state: CopyModeState, ...keys: (string | CopyModeKeyInput)[]): CopyModeState {
  return keys.reduce<CopyModeState>((current, key) => {
    const action = handleCopyModeKey(current, typeof key === "string" ? { key } : key, viewport);
    return action.type === "noop" ? current : action.state;
  }, state);
}

/** A row whose characters are one cell each, except those listed as wide. */
function row(text: string, wide: string[] = [], isWrapped = false): LinkBufferRow {
  const columns: number[] = [];
  const widths: number[] = [];
  let column = 1;
  for (const char of text) {
    const width = wide.includes(char) ? 2 : 1;
    for (let i = 0; i < char.length; i += 1) {
      columns.push(column);
      widths.push(width);
    }
    column += width;
  }
  return { text, columns, widths, isWrapped };
}

describe("copy mode", () => {
  it("moves with vim and arrow keys and stays inside the buffer", () => {
    let state = enterCopyMode({ row: 10, col: 5 }, viewport);
    expect(press(state, "k").cursor).toEqual({ row: 9, col: 5 });
    expect(press(state, "k", "h").cursor).toEqual({ row: 9, col: 4 });
    state = press(state, "g");
    expect(state.cursor).toEqual({ row: 0, col: 0 });
    expect(press(state, "ArrowUp", "ArrowLeft").cursor).toEqual({ row: 0, col: 0 });
    state = press(state, "G");
    expect(state.cursor).toEqual({ row: 49, col: 0 });
    expect(press(state, "j").cursor).toEqual({ row: 49, col: 0 });
    expect(press(state, { key: "u", ctrlKey: true }).cursor).toEqual({ row: 39, col: 0 });
    expect(press(state, "$").cursor).toEqual({ row: 49, col: 79 });
  });

  it("leaves Command, Option and Ctrl+Shift chords to the app", () => {
    const state = enterCopyMode({ row: 10, col: 5 }, viewport);
    for (const chord of [
      { key: "d", metaKey: true },
      { key: "v", altKey: true },
      { key: "D", ctrlKey: true, shiftKey: true },
    ]) {
      expect(handleCopyModeKey(state, chord, viewport).type).toBe("noop");
    }
  });

  it("selects characters, then whole lines, and yanks", () => {
    const lines = [row("alpha beta gamma"), row("delta epsilon"), row("eta")];
    let state = press(enterCopyMode({ row: 0, col: 6 }, viewport), "v", "l", "l", "l");
    const chars = computeCopyModeRange(state, viewport.cols)!;
    expect(chars).toEqual({ startRow: 0, startCol: 6, endRow: 0, endCol: 9, lineWise: false });
    expect(extractCopyModeText(chars, (r) => lines[r] ?? null)).toBe("beta");

    state = press(state, "V", "j");
    const yank = handleCopyModeKey(state, { key: "y" }, viewport);
    expect(yank.type).toBe("yank");
    if (yank.type !== "yank") return;
    expect(yank.state.active).toBe(false);
    expect(extractCopyModeText(yank.range, (r) => lines[r] ?? null)).toBe("alpha beta gamma\ndelta epsilon");
  });

  it("yanks the cursor's line when nothing is selected", () => {
    const yank = handleCopyModeKey(enterCopyMode({ row: 1, col: 3 }, viewport), { key: "Enter" }, viewport);
    expect(yank.type).toBe("yank");
    if (yank.type !== "yank") return;
    expect(extractCopyModeText(yank.range, (r) => [row("one"), row("two   ")][r] ?? null)).toBe("two");
  });

  it("cuts by screen cell, so wide characters do not shift the selection", () => {
    // Cells: 界 at 0-1, 面 at 2-3, then "abc" at 4-6.
    const line = row("界面abc", ["界", "面"]);
    const pick = (startCol: number, endCol: number) =>
      extractCopyModeText({ startRow: 0, startCol, endRow: 0, endCol, lineWise: false }, () => line);
    expect(pick(4, 6)).toBe("abc");
    expect(pick(1, 2)).toBe("界面");
    const emoji = row("🚀 go", ["🚀"]);
    expect(extractCopyModeText({ startRow: 0, startCol: 3, endRow: 0, endCol: 4, lineWise: false }, () => emoji)).toBe("go");
  });

  it("joins a wrapped row to the one above it", () => {
    const lines = [row("hello "), row("world", [], true), row("next")];
    const range = { startRow: 0, startCol: 0, endRow: 2, endCol: 79, lineWise: true };
    expect(extractCopyModeText(range, (r) => lines[r] ?? null)).toBe("hello world\nnext");
  });

  it("copies nothing rather than part of a selection when a row cannot be read", () => {
    const range = { startRow: 0, startCol: 0, endRow: 1, endCol: 79, lineWise: true };
    expect(extractCopyModeText(range, (r) => (r === 0 ? row("kept") : null))).toBeNull();
  });

  it("marks only the selected cells that are on screen", () => {
    const state = press(enterCopyMode({ row: 9, col: 2 }, viewport), "v", "j", "j");
    expect(copyModeMarks(state, 80, 10, 20)).toEqual([
      { row: 0, col: 0, cols: 80, cursor: false },
      { row: 1, col: 0, cols: 3, cursor: false },
      { row: 1, col: 2, cols: 1, cursor: true },
    ]);
    expect(copyModeMarks(state, 80, 30, 20)).toEqual([]);
  });

  it("drops the selection on the first Escape and leaves on the second, on q or on Ctrl+C", () => {
    const selecting = press(enterCopyMode({ row: 2, col: 2 }, viewport), "v");
    const cleared = press(selecting, "Escape");
    expect(cleared).toMatchObject({ active: true, selectionKind: "none" });
    for (const key of [{ key: "Escape" }, { key: "q" }, { key: "c", ctrlKey: true }]) {
      expect(handleCopyModeKey(cleared, key, viewport).type).toBe("exit");
    }
  });
});
