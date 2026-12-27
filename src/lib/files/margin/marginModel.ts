// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the margin and the overview draw, worked out from a line diff and a blame answer. */

import { TONE_ADD, TONE_DEL, TONE_MOD } from "../../diff/rowModel";
import { bandOfLine, isUncommittedLine, type AgeBand } from "../../metrics/blameTimeline";
import { plural } from "../../format";
import type { BlameLine } from "../types";
import { diffLines } from "./lineDiff";

/** Lines `[start, end)`, zero-based. */
export interface LineSpan {
  start: number;
  end: number;
}

export type LineChangeKind = "added" | "modified" | "deleted";

/** For `deleted`, `start === end`: the lines were between `start - 1` and `start`. */
export interface ChangeMark extends LineSpan {
  kind: LineChangeKind;
  baseStart: number;
  baseEnd: number;
}

/** Consecutive lines last changed by one commit. */
export interface BlameRun extends LineSpan {
  /** The commit's first line here; null for lines no commit has yet. */
  line: BlameLine | null;
}

/** Lines without the empty one `split` leaves after a final line break. */
export function bodyLength(lines: readonly string[]): number {
  return lines.length > 0 && lines[lines.length - 1] === "" ? lines.length - 1 : lines.length;
}

/** The change marks and how they were found, or null when the file is over the limit. */
export function changeMarks(
  base: readonly string[],
  text: readonly string[],
): { marks: ChangeMark[]; exact: boolean } | null {
  // Nothing before is not one empty line before: every line is added, none modified.
  const diff = bodyLength(base) === 0 ? diffLines([], text.slice(0, bodyLength(text))) : diffLines(base, text);
  if (!diff) return null;
  const marks = diff.hunks.map((hunk): ChangeMark => ({
    ...hunk,
    kind: hunk.baseStart === hunk.baseEnd ? "added" : hunk.start === hunk.end ? "deleted" : "modified",
  }));
  return { marks, exact: diff.exact };
}

/**
 * Blame for the text on screen. Blame describes a committed version; a line
 * that version lacks was written since, so it belongs to no commit yet. Where
 * the two can't be lined up no claim is made, and those lines get no run.
 */
export function blameRuns(
  blame: readonly BlameLine[],
  text: readonly string[],
): { runs: BlameRun[]; exact: boolean } | null {
  const count = bodyLength(text);
  const diff = diffLines(
    blame.map((line) => line.content),
    text.slice(0, count),
  );
  if (!diff) return null;
  const runs: BlameRun[] = [];
  const add = (start: number, end: number, line: BlameLine | null) => {
    const last = runs[runs.length - 1];
    // Lines left without a claim lie between two runs, which must not close over them.
    if (last && last.end === start && last.line?.commit_id === line?.commit_id) last.end = end;
    else runs.push({ start, end, line });
  };
  let at = 0;
  let base = 0;
  for (const hunk of [...diff.hunks, { baseStart: blame.length, baseEnd: 0, start: count, end: count }]) {
    for (; at < hunk.start; at += 1, base += 1) {
      const line = blame[base];
      add(at, at + 1, line && !isUncommittedLine(line) ? line : null);
    }
    if (hunk.end > hunk.start && diff.exact) add(hunk.start, hunk.end, null);
    at = hunk.end;
    base = hunk.baseEnd;
  }
  return { runs, exact: diff.exact };
}

/** Where a span lands on the rows shown. */
export interface Placed<T> {
  item: T;
  /** Its place in the full list, whatever is on screen. */
  index: number;
  row: number;
  /** 0 marks the edge above `row`. */
  rows: number;
  /** All of it is inside folded lines, so it is shown on the line that folds them. */
  folded: boolean;
}

/** The first row showing `line` or something after it. */
function rowFrom(visible: readonly number[] | null, line: number): number {
  if (!visible) return line;
  let low = 0;
  let high = visible.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (visible[mid] < line) low = mid + 1;
    else high = mid;
  }
  return low;
}

/** The row a span is drawn on, wherever the window is. */
export function rowOfSpan(span: LineSpan, visible: readonly number[] | null): number {
  const row = rowFrom(visible, span.start);
  return visible && visible[row] !== span.start ? Math.max(0, row - 1) : row;
}

/**
 * The spans touching rows `[first, last)`, in order. `visible` is the read
 * view's folding: the lines shown, or null when each row is its line. At most
 * one folded span is kept per row, and none where a shown span already is.
 */
export function placeOnRows<T extends LineSpan>(
  items: readonly T[],
  visible: readonly number[] | null,
  first: number,
  last: number,
): Placed<T>[] {
  let low = 0;
  let high = items.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (rowFrom(visible, items[mid].end) < first) low = mid + 1;
    else high = mid;
  }
  const placed: Placed<T>[] = [];
  let taken = -1;
  for (let index = low; index < items.length; index += 1) {
    const item = items[index];
    const from = rowFrom(visible, item.start);
    const hidden =
      visible !== null &&
      (item.start === item.end
        ? from < visible.length && visible[from] !== item.start
        : rowFrom(visible, item.end) === from);
    const row = hidden ? Math.max(0, from - 1) : from;
    if (row > last) break;
    if (hidden) {
      if (row <= taken) continue;
      placed.push({ item, index, row, rows: 1, folded: true });
      taken = row;
      continue;
    }
    const rows = rowFrom(visible, item.end) - from;
    if (row + rows < first) continue;
    placed.push({ item, index, row, rows, folded: false });
    taken = Math.max(taken, row + rows - 1);
  }
  return placed;
}

const TONES: Record<LineChangeKind, number> = { added: TONE_ADD, modified: TONE_MOD, deleted: TONE_DEL };

/** One tone per row for `buildTicks` in diff/minimap. */
export function changeTones(marks: readonly ChangeMark[], visible: readonly number[] | null, rowCount: number): Uint8Array {
  const tones = new Uint8Array(rowCount);
  if (rowCount === 0) return tones;
  for (const { item, row, rows } of placeOnRows(marks, visible, 0, rowCount)) {
    const from = Math.min(row, rowCount - 1);
    tones.fill(TONES[item.kind], from, Math.max(from + 1, row + rows));
  }
  return tones;
}

/** The next or previous mark from a zero-based line, wrapping. -1 with no marks. */
export function stepChange(marks: readonly ChangeMark[], line: number, delta: 1 | -1, lineCount: number): number {
  if (marks.length === 0) return -1;
  const at = (mark: ChangeMark) => Math.min(mark.start, Math.max(0, lineCount - 1));
  if (delta === 1) {
    const next = marks.findIndex((mark) => at(mark) > line);
    return next === -1 ? 0 : next;
  }
  for (let i = marks.length - 1; i >= 0; i -= 1) if (at(marks[i]) < line) return i;
  return marks.length - 1;
}

const lineRange = (start: number, end: number) => (end - start === 1 ? `line ${start + 1}` : `lines ${start + 1} to ${end}`);

/** "Changed lines 3 to 5", which is also the mark's name for a screen reader. */
export function describeChange(mark: ChangeMark): string {
  if (mark.kind === "deleted") {
    const count = plural(mark.baseEnd - mark.baseStart, "line");
    return mark.start === 0 ? `${count} deleted at the start` : `${count} deleted after line ${mark.start}`;
  }
  return `${mark.kind === "added" ? "Added" : "Changed"} ${lineRange(mark.start, mark.end)}`;
}

/** Previous lines shown on a card before the rest are only counted. */
export const MAX_PREVIOUS_LINES = 12;

export function previousLines(base: readonly string[], mark: ChangeMark): { lines: string[]; omitted: number } {
  const end = Math.min(mark.baseEnd, mark.baseStart + MAX_PREVIOUS_LINES);
  return { lines: base.slice(mark.baseStart, end).map((line) => line.replace(/\r$/, "")), omitted: mark.baseEnd - end };
}

/** "3 d", "5 mo", "2 y": short enough to stand beside a line. */
export function shortAge(timestampSec: number, nowMs: number): string {
  if (!Number.isFinite(timestampSec) || timestampSec <= 0) return "no date";
  const minutes = Math.floor((nowMs / 1000 - timestampSec) / 60);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days} d`;
  if (days < 365) return `${Math.floor(days / 30)} mo`;
  return `${Math.floor(days / 365)} y`;
}

export function describeRun(run: BlameRun, nowMs: number): string {
  const where = lineRange(run.start, run.end);
  return run.line
    ? `${run.line.author_name}, ${shortAge(run.line.timestamp, nowMs)}, ${where}`
    : `Not committed yet, ${where}`;
}

const STRIP_WIDTHS: Record<AgeBand["id"], number> = { fresh: 6, recent: 5, settled: 4, old: 3 };

/** The age strip's look: newer is wider, so the age does not rest on colour alone. */
export function ageStrip(run: BlameRun, nowMs: number): { band: AgeBand | null; width: number } {
  const band = run.line ? bandOfLine(run.line, nowMs) : null;
  return { band, width: band ? STRIP_WIDTHS[band.id] : 6 };
}

export interface ProblemTick {
  topPct: number;
  severity: string;
}

const RANK: Record<string, number> = { style: 1, warning: 2, error: 3 };

/** Language findings down the overview, the worst one winning where they share a place. */
export function problemTicks(problems: ReadonlyMap<number, string>, lineCount: number, buckets = 160): ProblemTick[] {
  if (lineCount <= 0) return [];
  const worst = new Map<number, string>();
  for (const [line, severity] of problems) {
    const bucket = Math.floor((Math.min(line, lineCount) - 1) / Math.max(1, lineCount / buckets));
    if ((RANK[severity] ?? 0) > (RANK[worst.get(bucket) ?? ""] ?? 0)) worst.set(bucket, severity);
  }
  const step = Math.max(1, lineCount / buckets);
  return [...worst].map(([bucket, severity]) => ({ topPct: ((bucket * step) / lineCount) * 100, severity }));
}
