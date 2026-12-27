// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Folding by indentation, for the read view. */

export interface FoldRange {
  /** Zero-based line that stays, with the lines after it hidden through `end`. */
  start: number;
  end: number;
}

function indentWidth(line: string, tabSize: number): number {
  let width = 0;
  for (const char of line) {
    if (char === " ") width += 1;
    else if (char === "\t") width += tabSize - (width % tabSize);
    else return width;
  }
  // Blank: it belongs to whatever is around it.
  return -1;
}

/**
 * Every line whose following lines sit deeper, with the last of them. Blank
 * lines after the block stay out of it, and so does the closing bracket, which
 * is back at the opener's depth.
 */
export function foldRanges(lines: readonly string[], tabSize = 4): Map<number, FoldRange> {
  const ranges = new Map<number, FoldRange>();
  const open: { line: number; width: number }[] = [];
  let lastWritten = -1;
  const closeTo = (width: number) => {
    while (open.length > 0 && open[open.length - 1].width >= width) {
      const { line } = open.pop()!;
      if (lastWritten > line) ranges.set(line, { start: line, end: lastWritten });
    }
  };
  for (let i = 0; i < lines.length; i += 1) {
    const width = indentWidth(lines[i], tabSize);
    if (width === -1 || lines[i].trim() === "") continue;
    closeTo(width);
    open.push({ line: i, width });
    lastWritten = i;
  }
  closeTo(0);
  return ranges;
}

/** The lines still shown, or null when nothing is folded and a row is its line. */
export function visibleLines(
  total: number,
  ranges: ReadonlyMap<number, FoldRange>,
  folded: ReadonlySet<number>,
): number[] | null {
  let hidden = false;
  const visible: number[] = [];
  for (let line = 0; line < total; line += 1) {
    visible.push(line);
    const range = folded.has(line) ? ranges.get(line) : undefined;
    if (range && range.end > line) {
      line = Math.min(range.end, total - 1);
      hidden = true;
    }
  }
  return hidden ? visible : null;
}

/** The row `line` is on; for a hidden line, the row of the fold it is in. */
export function rowOfLine(visible: readonly number[] | null, line: number): number {
  if (!visible) return line;
  let low = 0;
  let high = visible.length - 1;
  while (low < high) {
    const mid = (low + high + 1) >>> 1;
    if (visible[mid] <= line) low = mid;
    else high = mid - 1;
  }
  return low;
}

/** The folds hiding `line`, which a find hit or a reveal must open first. */
export function foldsHiding(
  line: number,
  ranges: ReadonlyMap<number, FoldRange>,
  folded: ReadonlySet<number>,
): number[] {
  return [...folded].filter((start) => {
    const range = ranges.get(start);
    return range !== undefined && line > start && line <= range.end;
  });
}
