import { describe, expect, it } from "vitest";
import {
  computeCopyModeRange,
  enterCopyMode,
  extractCopyModeText,
  handleCopyModeKey,
  type CopyModeViewport,
} from "./copyMode";

describe("copyMode", () => {
  const viewport: CopyModeViewport = { totalRows: 50, cols: 80, visibleRows: 20 };

  it("navigates with vim and arrow keys without exceeding buffer bounds", () => {
    let state = enterCopyMode({ row: 10, col: 5 }, viewport);
    expect(state.active).toBe(true);

    const up = handleCopyModeKey(state, { key: "k" }, viewport);
    expect(up.type).toBe("update");
    if (up.type === "update") state = up.state;
    expect(state.cursor).toEqual({ row: 9, col: 5 });

    const left = handleCopyModeKey(state, { key: "h" }, viewport);
    if (left.type === "update") state = left.state;
    expect(state.cursor).toEqual({ row: 9, col: 4 });

    const top = handleCopyModeKey(state, { key: "g" }, viewport);
    if (top.type === "update") state = top.state;
    expect(state.cursor).toEqual({ row: 0, col: 0 });

    const clampedUp = handleCopyModeKey(state, { key: "ArrowUp" }, viewport);
    if (clampedUp.type === "update") state = clampedUp.state;
    expect(state.cursor).toEqual({ row: 0, col: 0 });

    const bottom = handleCopyModeKey(state, { key: "G" }, viewport);
    if (bottom.type === "update") state = bottom.state;
    expect(state.cursor).toEqual({ row: 49, col: 0 });

    const halfUp = handleCopyModeKey(state, { key: "u", ctrlKey: true }, viewport);
    if (halfUp.type === "update") state = halfUp.state;
    expect(state.cursor).toEqual({ row: 39, col: 0 });
  });

  it("selects character and line ranges and yanks text locally", () => {
    const lines = [
      "alpha beta gamma",
      "delta epsilon zeta",
      "eta theta iota",
    ];
    let state = enterCopyMode({ row: 0, col: 6 }, viewport);

    // Start char selection at col 6 ("beta")
    let res = handleCopyModeKey(state, { key: "v" }, viewport);
    if (res.type === "update") state = res.state;
    for (let i = 0; i < 3; i += 1) {
      res = handleCopyModeKey(state, { key: "l" }, viewport);
      if (res.type === "update") state = res.state;
    }
    const charRange = computeCopyModeRange(state, viewport.cols);
    expect(charRange).toEqual({
      startRow: 0,
      startCol: 6,
      endRow: 0,
      endCol: 9,
      lineWise: false,
    });
    expect(extractCopyModeText(charRange!, (r) => lines[r] ?? "")).toBe("beta");

    // Switch to line selection and move down one line, then yank
    res = handleCopyModeKey(state, { key: "V" }, viewport);
    if (res.type === "update") state = res.state;
    res = handleCopyModeKey(state, { key: "j" }, viewport);
    if (res.type === "update") state = res.state;
    const yank = handleCopyModeKey(state, { key: "y" }, viewport);
    expect(yank.type).toBe("yank");
    if (yank.type === "yank") {
      expect(yank.state.active).toBe(false);
      expect(extractCopyModeText(yank.range, (r) => lines[r] ?? "")).toBe(
        "alpha beta gamma\ndelta epsilon zeta",
      );
    }
  });

  it("clears selection on first Escape and exits on second Escape or q", () => {
    let state = enterCopyMode({ row: 2, col: 2 }, viewport);
    let res = handleCopyModeKey(state, { key: "v" }, viewport);
    if (res.type === "update") state = res.state;
    expect(state.selectionKind).toBe("char");

    res = handleCopyModeKey(state, { key: "Escape" }, viewport);
    expect(res.type).toBe("update");
    if (res.type === "update") state = res.state;
    expect(state.active).toBe(true);
    expect(state.selectionKind).toBe("none");

    res = handleCopyModeKey(state, { key: "Escape" }, viewport);
    expect(res.type).toBe("exit");
    if (res.type === "exit") expect(res.state.active).toBe(false);
  });
});
