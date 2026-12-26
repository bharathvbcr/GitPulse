// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  clampColumnWidth,
  columnLabel,
  columnOffsets,
  columnWindow,
  delimitedRow,
  initialColumnWidths,
  MAX_COLUMN_WIDTH,
  MIN_COLUMN_WIDTH,
  nextSort,
  numericCell,
  tableColumnCount,
  tableRecords,
  tableView,
} from "./tableModel";
import type { TablePreview } from "./types";

const table = (header: string[], rows: string[][]): TablePreview => ({
  delimiter: ",",
  header,
  rows,
  total_rows: rows.length,
  truncated: false,
  ragged_rows: 0,
});

describe("records and columns", () => {
  const data = table(["name", ""], [["a", "1"], ["b", "2", "extra"]]);
  it("treats the first record as data when the header row is off", () => {
    expect(tableRecords(data, true)).toHaveLength(2);
    expect(tableRecords(data, false)[0]).toEqual(["name", ""]);
    expect(tableRecords(table([], []), false)).toEqual([]);
  });
  it("gives a ragged row's extra field a column", () => {
    expect(tableColumnCount(data)).toBe(3);
    expect(columnLabel(data, 0, true)).toBe("name");
    expect(columnLabel(data, 1, true)).toBe("Column 2");
    expect(columnLabel(data, 2, true)).toBe("Column 3");
    expect(columnLabel(data, 0, false)).toBe("Column 1");
  });
});

describe("tableView", () => {
  const rows = [["10"], ["9"], [""], ["apple"], ["-1.5"], ["Banana"], ["9"]];
  it("sorts numbers by value, before text, keeping ties in file order", () => {
    expect(tableView(rows, "", { column: 0, direction: "asc" })).toEqual([4, 1, 6, 0, 3, 5, 2]);
  });
  it("keeps empty cells last when descending", () => {
    expect(tableView(rows, "", { column: 0, direction: "desc" })).toEqual([5, 3, 0, 1, 6, 4, 2]);
  });
  it("filters on any cell, ignoring case, and sorts what is left", () => {
    const people = [["Zoe", "Paris"], ["Al", "paris"], ["Bo", "Rome"]];
    expect(tableView(people, " PARIS ", null)).toEqual([0, 1]);
    expect(tableView(people, "paris", { column: 0, direction: "asc" })).toEqual([1, 0]);
    expect(tableView(people, "x", null)).toEqual([]);
  });
  it("reads only plain decimals as numbers", () => {
    expect(numericCell(" 1e3 ")).toBe(1000);
    for (const cell of ["", "0x1f", "1,000", "1a", undefined, "Infinity"]) expect(numericCell(cell), String(cell)).toBeNull();
  });
  it("reads plain decimals, and a long digit run that is not one is text", () => {
    for (const cell of ["1.", "1.5", ".5", "-12.0e-3", "+7"]) expect(numericCell(cell), cell).toBe(Number(cell));
    for (const cell of [".", "1..2", "e3", "1.e", "5.5.5"]) expect(numericCell(cell), cell).toBeNull();
    // The reader's own limits: the pattern this replaced took seconds over a column of these.
    const cell = `${"1".repeat(2_000)}x`;
    for (let row = 0; row < 5_000; row += 1) expect(numericCell(cell)).toBeNull();
  });
  it("cycles ascending, descending, file order", () => {
    const asc = nextSort(null, 1);
    const desc = nextSort(asc, 1);
    expect([asc?.direction, desc?.direction, nextSort(desc, 1)]).toEqual(["asc", "desc", null]);
    expect(nextSort(desc, 2)).toEqual({ column: 2, direction: "asc" });
  });
});

describe("column geometry", () => {
  it("bounds widths", () => {
    expect(clampColumnWidth(1)).toBe(MIN_COLUMN_WIDTH);
    expect(clampColumnWidth(1e9)).toBe(MAX_COLUMN_WIDTH);
    expect(clampColumnWidth(NaN)).toBe(MIN_COLUMN_WIDTH);
    const [narrow, wide] = initialColumnWidths(table(["a", "b"], [["1", "x".repeat(5000)]]), 2);
    expect(narrow).toBeLessThan(wide);
    expect(wide).toBeLessThanOrEqual(360);
  });
  it("draws the columns on screen, not all of them", () => {
    const offsets = columnOffsets(Array(5000).fill(100));
    const { start, end } = columnWindow(offsets, 100_050, 500);
    expect(start).toBeLessThanOrEqual(1000);
    expect(end).toBeGreaterThanOrEqual(1006);
    expect(end - start).toBeLessThan(12);
    expect(columnWindow(columnOffsets([]), 0, 500)).toEqual({ start: 0, end: 0 });
  });
});

describe("delimitedRow", () => {
  it("quotes only what would break the row", () => {
    expect(delimitedRow(["a", "b c", "1"])).toBe("a\tb c\t1");
    expect(delimitedRow(['say "hi"', "two\nlines", "a\tb"])).toBe('"say ""hi"""\t"two\nlines"\t"a\tb"');
  });
});
