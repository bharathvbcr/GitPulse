import { describe, expect, it } from "vitest";
import {
  charRangeLength,
  copyModeSelectionRange,
  enterCopyModeState,
  stepCopyMode,
} from "./copyMode";

function makeState(overrides: Partial<Parameters<typeof enterCopyModeState>[0]> = {}) {
  return enterCopyModeState({
    row: 45,
    col: 10,
    cols: 80,
    totalLines: 50,
    viewportRows: 20,
    viewportY: 30,
    ...overrides,
  });
}

describe("copyMode state machine", () => {
  it("navigates scrollback above viewport with vi and arrow keys without leaking to PTY", () => {
    let state = makeState({ row: 30, col: 5, viewportY: 30 });

    // Move up above the current viewport with k and ArrowUp
    let step = stepCopyMode(state, { key: "k" });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(29);
    expect(step.state.viewportY).toBe(29);
    expect(step.effect).toEqual({ kind: "update", scrollToLine: 29, range: null });

    step = stepCopyMode(step.state, { key: "ArrowUp" });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(28);
    expect(step.state.viewportY).toBe(28);

    // Jump to top with gg and bottom with G
    step = stepCopyMode(step.state, { key: "g" });
    expect(step.consumed).toBe(true);
    expect(step.state.pendingG).toBe(true);
    expect(step.effect).toEqual({ kind: "noop" });

    step = stepCopyMode(step.state, { key: "g" });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(0);
    expect(step.state.viewportY).toBe(0);

    step = stepCopyMode(step.state, { key: "G" });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(49);
    expect(step.state.viewportY).toBe(30);

    // Half-page up / down with Ctrl+u / Ctrl+d
    step = stepCopyMode(step.state, { key: "u", ctrlKey: true });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(39);

    step = stepCopyMode(step.state, { key: "d", ctrlKey: true });
    expect(step.consumed).toBe(true);
    expect(step.state.row).toBe(49);
  });

  it("supports line selection (V) across multiple lines and yanks with y", () => {
    let state = makeState({ row: 25, col: 4, viewportY: 20 });

    let step = stepCopyMode(state, { key: "V" });
    expect(step.consumed).toBe(true);
    expect(step.state.selectionKind).toBe("line");
    expect(copyModeSelectionRange(step.state)).toEqual({
      kind: "line",
      startRow: 25,
      startCol: 0,
      endRow: 25,
      endCol: 79,
    });

    step = stepCopyMode(step.state, { key: "k" });
    step = stepCopyMode(step.state, { key: "k" });
    expect(copyModeSelectionRange(step.state)).toEqual({
      kind: "line",
      startRow: 23,
      startCol: 0,
      endRow: 25,
      endCol: 79,
    });

    step = stepCopyMode(step.state, { key: "y" });
    expect(step.consumed).toBe(true);
    expect(step.state.active).toBe(false);
    expect(step.effect).toEqual({
      kind: "yank",
      range: {
        kind: "line",
        startRow: 23,
        startCol: 0,
        endRow: 25,
        endCol: 79,
      },
    });
  });

  it("supports character selection (v) with word motion and computes xterm char length", () => {
    const line = "error: cannot find module foo/bar";
    let state = makeState({ row: 12, col: 0, cols: 80, viewportY: 10 });

    let step = stepCopyMode(state, { key: "v" });
    expect(step.state.selectionKind).toBe("char");

    step = stepCopyMode(step.state, { key: "w" }, () => line);
    expect(step.state.col).toBe(7);

    step = stepCopyMode(step.state, { key: "e" }, () => line);
    expect(step.state.col).toBe(12);

    const range = copyModeSelectionRange(step.state)!;
    expect(range).toEqual({
      kind: "char",
      startRow: 12,
      startCol: 0,
      endRow: 12,
      endCol: 12,
    });
    expect(charRangeLength(range, 80)).toBe(13);
  });

  it("exits cleanly on Esc or q and blocks arbitrary keystrokes from leaking to PTY", () => {
    const active = makeState();

    // Unbound keys must still be consumed so zero bytes leak to PTY
    for (const key of ["x", "a", "p", "Backspace", "Tab", "c"]) {
      const step = stepCopyMode(active, { key });
      expect(step.consumed).toBe(true);
      expect(step.state.active).toBe(true);
      expect(step.effect).toEqual({ kind: "noop" });
    }

    const esc = stepCopyMode(active, { key: "Escape" });
    expect(esc.consumed).toBe(true);
    expect(esc.state.active).toBe(false);
    expect(esc.effect).toEqual({ kind: "exit" });

    const quit = stepCopyMode(active, { key: "q" });
    expect(quit.consumed).toBe(true);
    expect(quit.state.active).toBe(false);
    expect(quit.effect).toEqual({ kind: "exit" });

    // Once exited, keys are no longer consumed
    const after = stepCopyMode(quit.state, { key: "a" });
    expect(after.consumed).toBe(false);
  });
});
