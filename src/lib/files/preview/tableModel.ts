// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { TablePreview } from "./types";

export interface TableSort {
  column: number;
  direction: "asc" | "desc";
}

export const MIN_COLUMN_WIDTH = 48;
export const MAX_COLUMN_WIDTH = 1200;
const MAX_INITIAL_WIDTH = 360;
const SAMPLE_ROWS = 200;
/** Characters of one cell drawn in the grid; the cell strip shows the rest. */
export const MAX_CELL_CHARS = 300;

/** The records shown as rows: with the header row off, the first record is data. */
export function tableRecords(table: TablePreview, headerRow: boolean): readonly string[][] {
  return headerRow || table.header.length === 0 ? table.rows : [table.header, ...table.rows];
}

/** The widest record, so a ragged row's extra fields still have a column. */
export function tableColumnCount(table: TablePreview): number {
  let count = table.header.length;
  for (const row of table.rows) if (row.length > count) count = row.length;
  return count;
}

export function columnLabel(table: TablePreview, column: number, headerRow: boolean): string {
  const name = headerRow ? table.header[column]?.trim() : "";
  return name || `Column ${column + 1}`;
}

/** A plain decimal number, or null. `Number("")` is 0 and `Number("0x1f")` is 31; neither is one here. */
export function numericCell(cell: string | undefined): number | null {
  const text = cell?.trim() ?? "";
  if (!/^[+-]?(\d+(\.\d*)?|\.\d+)(e[+-]?\d+)?$/i.test(text)) return null;
  const value = Number(text);
  return Number.isFinite(value) ? value : null;
}

/**
 * Record indexes in display order. The filter is a case-insensitive substring
 * of any cell. Numbers sort by value and before text, empty cells sort last in
 * either direction, and equal cells keep file order.
 */
export function tableView(records: readonly string[][], filter: string, sort: TableSort | null): number[] {
  const needle = filter.trim().toLowerCase();
  const view: number[] = [];
  for (let i = 0; i < records.length; i += 1) {
    if (!needle || records[i].some((cell) => cell.toLowerCase().includes(needle))) view.push(i);
  }
  if (!sort) return view;
  const { column } = sort;
  const sign = sort.direction === "asc" ? 1 : -1;
  const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
  const numbers = new Map<number, number | null>();
  for (const i of view) numbers.set(i, numericCell(records[i][column]));
  return view.sort((a, b) => {
    const left = records[a][column]?.trim() ?? "";
    const right = records[b][column]?.trim() ?? "";
    if (!left || !right) return left ? -1 : right ? 1 : a - b;
    const x = numbers.get(a) ?? null;
    const y = numbers.get(b) ?? null;
    let order: number;
    if (x !== null && y !== null) order = x - y;
    else if (x !== null) order = -1;
    else if (y !== null) order = 1;
    else order = collator.compare(left, right);
    return order === 0 ? a - b : order * sign;
  });
}

/** Ascending, descending, then file order. */
export function nextSort(current: TableSort | null, column: number): TableSort | null {
  if (current?.column !== column) return { column, direction: "asc" };
  return current.direction === "asc" ? { column, direction: "desc" } : null;
}

export function clampColumnWidth(width: number): number {
  if (!Number.isFinite(width)) return MIN_COLUMN_WIDTH;
  return Math.round(Math.max(MIN_COLUMN_WIDTH, Math.min(MAX_COLUMN_WIDTH, width)));
}

/** Starting widths from the header and the first rows. */
export function initialColumnWidths(table: TablePreview, columns: number): number[] {
  return Array.from({ length: columns }, (_, column) => {
    let chars = (table.header[column] ?? "").length + 3;
    for (let row = 0; row < Math.min(SAMPLE_ROWS, table.rows.length); row += 1) {
      chars = Math.max(chars, (table.rows[row][column] ?? "").length);
    }
    return Math.min(MAX_INITIAL_WIDTH, clampColumnWidth(chars * 7.5 + 20));
  });
}

/** Left edge of every column, plus the total width at the end. */
export function columnOffsets(widths: readonly number[]): number[] {
  const offsets = [0];
  for (const width of widths) offsets.push(offsets[offsets.length - 1] + width);
  return offsets;
}

/** Columns `[start, end)` touching the viewport: a file can have thousands. */
export function columnWindow(
  offsets: readonly number[],
  scrollLeft: number,
  viewportWidth: number,
): { start: number; end: number } {
  const columns = offsets.length - 1;
  let low = 0;
  let high = columns;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (offsets[mid + 1] <= scrollLeft) low = mid + 1;
    else high = mid;
  }
  const start = Math.max(0, low - 1);
  let end = low;
  while (end < columns && offsets[end] < scrollLeft + viewportWidth) end += 1;
  return { start, end: Math.min(columns, end + 1) };
}

/** One record as delimited text a spreadsheet pastes back into cells. */
export function delimitedRow(cells: readonly string[], delimiter = "\t"): string {
  return cells
    .map((cell) =>
      cell.includes(delimiter) || /["\r\n]/.test(cell) ? `"${cell.replaceAll('"', '""')}"` : cell,
    )
    .join(delimiter);
}
