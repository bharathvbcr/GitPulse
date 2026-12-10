import { describe, expect, it, vi } from "vitest";
import {
  clampGridCell,
  focusGridCell,
  gridCellProps,
  gridColumnHeaderProps,
  gridProps,
  gridRowHeaderProps,
  gridRowProps,
  isDataGridKey,
  nextGridCell,
} from "./dataGrid";

describe("isDataGridKey", () => {
  it("recognizes 2D grid navigation keys and declines unrelated keys", () => {
    for (const key of ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"]) {
      expect(isDataGridKey(key), key).toBe(true);
    }
    for (const key of ["Enter", " ", "Tab", "Escape", "PageUp", "a"]) {
      expect(isDataGridKey(key), key).toBe(false);
    }
  });
});

describe("clampGridCell", () => {
  it("returns null for empty or non-integer grid dimensions", () => {
    expect(clampGridCell({ row: 0, col: 0 }, 0, 5)).toBeNull();
    expect(clampGridCell({ row: 0, col: 0 }, 5, 0)).toBeNull();
    expect(clampGridCell({ row: 0, col: 0 }, -1, 5)).toBeNull();
    expect(clampGridCell({ row: 0, col: 0 }, 2.5, 5)).toBeNull();
  });

  it("clamps out-of-range and non-finite coordinates into valid bounds", () => {
    expect(clampGridCell({ row: -3, col: 99 }, 7, 24)).toEqual({ row: 0, col: 23 });
    expect(clampGridCell({ row: 99, col: -1 }, 7, 24)).toEqual({ row: 6, col: 0 });
    expect(clampGridCell({ row: Number.NaN, col: Number.POSITIVE_INFINITY }, 7, 24)).toEqual({
      row: 0,
      col: 0,
    });
  });

  it("falls back to the nearest available cell on the same row, then the grid", () => {
    // Only (1, 1) and (1, 4) are available on row 1.
    const sameRowRight = (r: number, c: number) => r === 1 && (c === 1 || c === 4);
    expect(clampGridCell({ row: 1, col: 3 }, 3, 5, sameRowRight)).toEqual({ row: 1, col: 4 });

    // Only (1, 1) is available on row 1.
    const sameRowLeft = (r: number, c: number) => r === 1 && c === 1;
    expect(clampGridCell({ row: 1, col: 3 }, 3, 5, sameRowLeft)).toEqual({ row: 1, col: 1 });

    // Row 0 is completely empty; only (2, 3) is available.
    const otherRow = (r: number, c: number) => r === 2 && c === 3;
    expect(clampGridCell({ row: 0, col: 0 }, 3, 5, otherRow)).toEqual({ row: 2, col: 3 });

    // No cell available anywhere.
    expect(clampGridCell({ row: 0, col: 0 }, 3, 5, () => false)).toBeNull();
  });
});

describe("nextGridCell", () => {
  it("moves in all four directions and stops at grid boundaries", () => {
    expect(nextGridCell({ row: 1, col: 2 }, 7, 24, "ArrowUp")).toEqual({ row: 0, col: 2 });
    expect(nextGridCell({ row: 0, col: 2 }, 7, 24, "ArrowUp")).toEqual({ row: 0, col: 2 });

    expect(nextGridCell({ row: 5, col: 2 }, 7, 24, "ArrowDown")).toEqual({ row: 6, col: 2 });
    expect(nextGridCell({ row: 6, col: 2 }, 7, 24, "ArrowDown")).toEqual({ row: 6, col: 2 });

    expect(nextGridCell({ row: 1, col: 1 }, 7, 24, "ArrowLeft")).toEqual({ row: 1, col: 0 });
    expect(nextGridCell({ row: 1, col: 0 }, 7, 24, "ArrowLeft")).toEqual({ row: 1, col: 0 });

    expect(nextGridCell({ row: 1, col: 22 }, 7, 24, "ArrowRight")).toEqual({ row: 1, col: 23 });
    expect(nextGridCell({ row: 1, col: 23 }, 7, 24, "ArrowRight")).toEqual({ row: 1, col: 23 });
  });

  it("handles Home, End, Control+Home, and Control+End", () => {
    expect(nextGridCell({ row: 3, col: 10 }, 7, 24, "Home")).toEqual({ row: 3, col: 0 });
    expect(nextGridCell({ row: 3, col: 10 }, 7, 24, "End")).toEqual({ row: 3, col: 23 });
    expect(nextGridCell({ row: 3, col: 10 }, 7, 24, "Home", { ctrlKey: true })).toEqual({
      row: 0,
      col: 0,
    });
    expect(nextGridCell({ row: 3, col: 10 }, 7, 24, "End", { ctrlKey: true })).toEqual({
      row: 6,
      col: 23,
    });
  });

  it("skips null placeholder cells across arrows, Home/End, and Ctrl+Home/Ctrl+End", () => {
    // 3x4 grid where (0,0), (1,1), (1,2), and (2,3) are null placeholders.
    const holes = new Set(["0:0", "1:1", "1:2", "2:3"]);
    const isAvailable = (r: number, c: number) => !holes.has(`${r}:${c}`);

    expect(nextGridCell({ row: 1, col: 0 }, 3, 4, "ArrowRight", { isAvailable })).toEqual({
      row: 1,
      col: 3,
    });
    expect(nextGridCell({ row: 1, col: 3 }, 3, 4, "ArrowLeft", { isAvailable })).toEqual({
      row: 1,
      col: 0,
    });
    expect(nextGridCell({ row: 0, col: 1 }, 3, 4, "ArrowDown", { isAvailable })).toEqual({
      row: 2,
      col: 1,
    });
    expect(nextGridCell({ row: 2, col: 2 }, 3, 4, "ArrowUp", { isAvailable })).toEqual({
      row: 0,
      col: 2,
    });
    expect(nextGridCell({ row: 0, col: 3 }, 3, 4, "Home", { isAvailable })).toEqual({
      row: 0,
      col: 1,
    });
    expect(nextGridCell({ row: 2, col: 0 }, 3, 4, "End", { isAvailable })).toEqual({
      row: 2,
      col: 2,
    });
    expect(
      nextGridCell({ row: 2, col: 2 }, 3, 4, "Home", { ctrlKey: true, isAvailable }),
    ).toEqual({ row: 0, col: 1 });
    expect(
      nextGridCell({ row: 0, col: 1 }, 3, 4, "End", { ctrlKey: true, isAvailable }),
    ).toEqual({ row: 2, col: 2 });
  });

  it("declines non-grid keys, Alt/Meta shortcuts, Ctrl+Arrow, and empty grids", () => {
    expect(nextGridCell({ row: 0, col: 0 }, 7, 24, "Enter")).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 7, 24, "ArrowRight", { altKey: true })).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 7, 24, "ArrowRight", { metaKey: true })).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 7, 24, "ArrowRight", { ctrlKey: true })).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 0, 24, "ArrowRight")).toBeNull();
    expect(
      nextGridCell({ row: 0, col: 0 }, 3, 3, "ArrowRight", { isAvailable: () => false }),
    ).toBeNull();
  });
});

describe("ARIA attribute builders", () => {
  it("builds grid, row, columnheader, rowheader, and gridcell attributes", () => {
    expect(gridProps("Contribution calendar", 8, 54)).toEqual({
      role: "grid",
      "aria-label": "Contribution calendar",
      "aria-rowcount": 8,
      "aria-colcount": 54,
    });

    expect(gridRowProps(2)).toEqual({
      role: "row",
      "aria-rowindex": 2,
    });

    expect(gridColumnHeaderProps(1, "Day")).toEqual({
      role: "columnheader",
      "aria-colindex": 1,
      "aria-label": "Day",
    });
    expect(gridColumnHeaderProps(3)).toEqual({
      role: "columnheader",
      "aria-colindex": 3,
    });

    expect(gridRowHeaderProps()).toEqual({
      role: "rowheader",
      "aria-colindex": 1,
    });
    expect(gridRowHeaderProps(2)).toEqual({
      role: "rowheader",
      "aria-colindex": 2,
    });

    expect(gridCellProps(2, 5, true, "Tue at 5am: 3 commits")).toEqual({
      role: "gridcell",
      tabindex: 0,
      "aria-label": "Tue at 5am: 3 commits",
      "aria-colindex": 7,
      "data-grid-row": 2,
      "data-grid-col": 5,
    });

    expect(gridCellProps(2, 5, false, "Tue at 5am: 0 commits", 6)).toEqual({
      role: "gridcell",
      tabindex: -1,
      "aria-label": "Tue at 5am: 0 commits",
      "aria-colindex": 6,
      "data-grid-row": 2,
      "data-grid-col": 5,
    });
  });
});

describe("focusGridCell", () => {
  it("queries the cell by coordinates and moves DOM focus", () => {
    const focus = vi.fn();
    const querySelector = vi.fn().mockReturnValue({ focus });
    const container = { querySelector } as unknown as HTMLElement;

    focusGridCell(container, 4, 12);
    expect(querySelector).toHaveBeenCalledWith(
      '[role="gridcell"][data-grid-row="4"][data-grid-col="12"]',
    );
    expect(focus).toHaveBeenCalledTimes(1);
  });

  it("is a no-op when container or target cell is missing", () => {
    expect(() => focusGridCell(null, 0, 0)).not.toThrow();
    expect(() => focusGridCell(undefined, 0, 0)).not.toThrow();
    const container = { querySelector: vi.fn().mockReturnValue(null) } as unknown as HTMLElement;
    expect(() => focusGridCell(container, 0, 0)).not.toThrow();
  });
});
