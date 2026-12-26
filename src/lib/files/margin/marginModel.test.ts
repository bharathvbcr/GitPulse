// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { TONE_ADD, TONE_DEL, TONE_MOD } from "../../diff/rowModel";
import type { BlameLine } from "../types";
import {
  ageStrip,
  blameRuns,
  changeMarks,
  changeTones,
  describeChange,
  describeRun,
  MAX_PREVIOUS_LINES,
  placeOnRows,
  previousLines,
  problemTicks,
  rowOfSpan,
  shortAge,
  stepChange,
  type ChangeMark,
} from "./marginModel";

const marksOf = (base: string, text: string) => changeMarks(base.split("\n"), text.split("\n"))!.marks;
const blameLine = (commit: string, content: string, timestamp = 1): BlameLine => ({
  line_no: 0, commit_id: commit, author_name: commit.toUpperCase(), author_email: "", timestamp, content,
});

describe("change marks", () => {
  it("names each kind", () => {
    expect(marksOf("a\nb\nc\nd\n", "a\nnew\nb\nC\n").map((m) => [m.kind, m.start, m.end])).toEqual([
      ["added", 1, 2],
      ["modified", 3, 4],
    ]);
    expect(marksOf("a\nb\nc\n", "a\nc\n")).toEqual([{ kind: "deleted", start: 1, end: 1, baseStart: 1, baseEnd: 2 }]);
  });

  it("marks every line of a new file as added, and not the empty end after its last break", () => {
    expect(marksOf("", "a\nb\n")).toEqual([{ kind: "added", start: 0, end: 2, baseStart: 0, baseEnd: 0 }]);
    expect(changeMarks([], ["a"])!.marks).toMatchObject([{ kind: "added", start: 0, end: 1 }]);
    expect(changeMarks([], [""])!.marks).toEqual([]);
  });

  it("says in words what a mark is", () => {
    const mark = (part: Partial<ChangeMark>): ChangeMark => ({ kind: "added", start: 0, end: 1, baseStart: 0, baseEnd: 0, ...part });
    expect(describeChange(mark({}))).toBe("Added line 1");
    expect(describeChange(mark({ kind: "modified", start: 2, end: 5 }))).toBe("Changed lines 3 to 5");
    expect(describeChange(mark({ kind: "deleted", start: 4, end: 4, baseEnd: 2 }))).toBe("2 lines deleted after line 4");
    expect(describeChange(mark({ kind: "deleted", start: 0, end: 0, baseEnd: 1 }))).toBe("1 line deleted at the start");
  });

  it("shows a bounded piece of what was there and counts the rest", () => {
    const base = Array.from({ length: 40 }, (_, i) => `${i}\r`);
    const shown = previousLines(base, { kind: "modified", start: 0, end: 1, baseStart: 2, baseEnd: 40 });
    expect(shown.lines).toHaveLength(MAX_PREVIOUS_LINES);
    expect(shown.lines[0]).toBe("2");
    expect(shown.omitted).toBe(38 - MAX_PREVIOUS_LINES);
  });

  it("steps through the changes and wraps, a deletion at the end included", () => {
    const marks = marksOf("a\nb\nc\nd\ne", "A\nb\nc\nd");
    expect(marks.map((m) => m.kind)).toEqual(["modified", "deleted"]);
    expect(stepChange(marks, 0, 1, 4)).toBe(1);
    expect(stepChange(marks, 3, 1, 4)).toBe(0);
    expect(stepChange(marks, 3, -1, 4)).toBe(0);
    expect(stepChange(marks, 0, -1, 4)).toBe(1);
    expect(stepChange([], 0, 1, 4)).toBe(-1);
  });
});

describe("blame for the text on screen", () => {
  const blame = [blameLine("a", "one"), blameLine("a", "two"), blameLine("b", "three"), blameLine("a", "four")];
  const shape = (text: string) => blameRuns(blame, text.split("\n"))!.runs.map((r) => [r.start, r.end, r.line?.commit_id ?? null]);

  it("groups neighbouring lines of one commit", () => {
    expect(shape("one\ntwo\nthree\nfour\n")).toEqual([[0, 2, "a"], [2, 3, "b"], [3, 4, "a"]]);
  });

  it("leaves lines it can't line up without blame, even between two of one commit", () => {
    const middle = Array.from({ length: 3000 }, (_, i) => `l${i}`);
    const lines = ["top", ...middle, "bottom"].map((content) => blameLine("a", content));
    const found = blameRuns(lines, ["top", ...middle.toReversed(), "written since", "bottom"])!;
    expect(found.exact).toBe(false);
    const claimed = found.runs.map((run) => [run.start, run.end]);
    expect(claimed[0][0]).toBe(0);
    expect(claimed.at(-1)).toEqual([3002, 3003]);
    expect(found.runs.some((run) => run.start <= 3001 && run.end > 3001)).toBe(false);
  });

  it("moves with the lines, and gives written lines no author", () => {
    expect(shape("new\none\ntwo\nTHREE\nfour\n")).toEqual([[0, 1, null], [1, 3, "a"], [3, 4, null], [4, 5, "a"]]);
    expect(shape("one\nfour")).toEqual([[0, 2, "a"]]);
  });

  it("counts Git's own uncommitted lines as not committed", () => {
    const runs = blameRuns([blameLine("0".repeat(40), "one"), blameLine("a", "two")], ["one", "two"])!.runs;
    expect(runs.map((r) => r.line?.commit_id)).toEqual([undefined, "a"]);
    expect(describeRun(runs[0], 0)).toBe("Not committed yet, line 1");
  });

  it("claims nothing for lines it can't line up", () => {
    const many = Array.from({ length: 3000 }, (_, i) => blameLine("a", `${i}`));
    const result = blameRuns([blameLine("b", "top"), ...many], ["top", ...many.map((l) => l.content).reverse()])!;
    expect(result.exact).toBe(false);
    expect(result.runs).toMatchObject([{ start: 0, end: 1 }]);
  });

  it("shows age as a width too, and none for a line without a known date", () => {
    const now = 400 * 86_400_000;
    const at = (days: number) => ageStrip({ start: 0, end: 1, line: blameLine("a", "", (now / 1000) - days * 86_400) }, now);
    expect([1, 20, 60, 300].map((days) => at(days).width)).toEqual([6, 5, 4, 3]);
    expect(at(-1).band).toBeNull();
    expect(["now", "5 min", "3 h", "2 d", "2 mo", "1 y"]).toEqual(
      [10, 300, 10_800, 180_000, 5_400_000, 34_000_000].map((ago) => shortAge(1e9 - ago, 1e12)),
    );
    expect(shortAge(0, 1e12)).toBe("no date");
  });
});

describe("placing marks on rows", () => {
  const span = (start: number, end: number) => ({ start, end });
  const rows = (items: { start: number; end: number }[], visible: number[] | null, first = 0, last = 100) =>
    placeOnRows(items, visible, first, last).map((p) => [p.index, p.row, p.rows, p.folded]);

  it("is the line itself when nothing is folded, and only near the window", () => {
    const items = Array.from({ length: 1000 }, (_, i) => span(i * 10, i * 10 + 2));
    expect(rows(items, null, 500, 520)).toEqual([[50, 500, 2, false], [51, 510, 2, false], [52, 520, 2, false]]);
    expect(rows([span(0, 9000)], null, 500, 520)).toEqual([[0, 0, 9000, false]]);
  });

  it("follows folding, and keeps one mark on the line that folds changes away", () => {
    // Lines 3 to 6 are folded under line 2.
    const visible = [0, 1, 2, 7, 8, 9];
    expect(rows([span(1, 2), span(4, 5), span(6, 6), span(7, 9)], visible)).toEqual([
      [0, 1, 1, false],
      [1, 2, 1, true],
      [3, 3, 2, false],
    ]);
    // Partly hidden: the shown part keeps its own mark.
    expect(rows([span(2, 5), span(5, 6)], visible)).toEqual([[0, 2, 1, false]]);
    expect(rowOfSpan(span(4, 5), visible)).toBe(2);
    expect(rowOfSpan(span(7, 9), visible)).toBe(3);
  });

  it("draws a deletion after the last line at the end of the rows", () => {
    expect(rows([span(4, 4)], null, 0, 4)).toEqual([[0, 4, 0, false]]);
  });

  it("gives the overview a tone per row", () => {
    const tones = changeTones(marksOf("a\nb\nc\nd\ne", "a\nnew\nB\nc\nd").concat([]), null, 5);
    expect([...tones]).toEqual([0, TONE_MOD, TONE_MOD, 0, TONE_DEL]);
    expect([...changeTones(marksOf("a", "a\nb"), null, 2)]).toEqual([0, TONE_ADD]);
    expect(changeTones([], null, 0)).toHaveLength(0);
  });

  it("keeps the worst finding where several share a place", () => {
    const ticks = problemTicks(new Map([[1, "style"], [2, "error"], [1000, "warning"]]), 1000, 100);
    expect(ticks).toEqual([{ topPct: 0, severity: "error" }, { topPct: 99, severity: "warning" }]);
  });
});
