// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { diffLines, MAX_DIFF_EDITS, MAX_DIFF_LINES, type LineDiff } from "./lineDiff";

/** Rebuilds the text from the base and the hunks, which is what makes a diff right. */
function replay(base: readonly string[], text: readonly string[], diff: LineDiff): string[] {
  const out: string[] = [];
  let at = 0;
  for (const hunk of diff.hunks) {
    expect(hunk.baseStart).toBeGreaterThanOrEqual(at);
    out.push(...base.slice(at, hunk.baseStart));
    expect(out).toHaveLength(hunk.start);
    out.push(...text.slice(hunk.start, hunk.end));
    at = hunk.baseEnd;
  }
  return [...out, ...base.slice(at)];
}

/** The longest common subsequence by the slow, obvious method. */
function common(a: readonly string[], b: readonly string[]): number {
  let row = new Array<number>(b.length + 1).fill(0);
  for (const line of a) {
    const next = [0];
    for (let j = 1; j <= b.length; j += 1) next[j] = line === b[j - 1] ? row[j - 1] + 1 : Math.max(row[j], next[j - 1]);
    row = next;
  }
  return row[b.length];
}

const kept = (base: readonly string[], diff: LineDiff) =>
  base.length - diff.hunks.reduce((sum, hunk) => sum + hunk.baseEnd - hunk.baseStart, 0);

describe("diffLines", () => {
  it("finds an addition, a change and a deletion", () => {
    const diff = diffLines(["a", "b", "c", "d", "e", "f"], ["a", "new", "b", "C", "d", "f"]);
    expect(diff).toEqual({
      exact: true,
      hunks: [
        { baseStart: 1, baseEnd: 1, start: 1, end: 2 },
        { baseStart: 2, baseEnd: 3, start: 3, end: 4 },
        { baseStart: 4, baseEnd: 5, start: 5, end: 5 },
      ],
    });
  });

  it("does not call a different line ending a change", () => {
    expect(diffLines(["a\r", "b\r", ""], ["a", "b", ""])?.hunks).toEqual([]);
    expect(diffLines(["a\r", "x\r", "b\r"], ["a", "y", "b"])?.hunks).toHaveLength(1);
  });

  it("is right and minimal on random edits", () => {
    let seed = 7;
    const random = (below: number) => {
      seed = (seed * 1103515245 + 12345) % 2147483648;
      return Math.floor((seed / 2147483648) * below);
    };
    for (let round = 0; round < 400; round += 1) {
      const lines = () => Array.from({ length: random(14) }, () => "abcde"[random(5)]);
      const base = lines();
      const text = lines();
      const diff = diffLines(base, text) as LineDiff;
      expect(diff.exact).toBe(true);
      expect(replay(base, text, diff)).toEqual(text);
      expect(kept(base, diff)).toBe(common(base, text));
    }
  });

  it("refuses more lines than the viewer draws", () => {
    const long = new Array<string>(MAX_DIFF_LINES + 1).fill("a");
    expect(diffLines(long, ["a"])).toBeNull();
    expect(diffLines(["a"], long)).toBeNull();
  });

  it("says when two versions can't be lined up, and still covers everything that differs", () => {
    const count = MAX_DIFF_EDITS * 2;
    const base = Array.from({ length: count }, (_, i) => `${i}`);
    const text = ["top", ...[...base].reverse(), "end"];
    const diff = diffLines(["top", ...base, "end"], text) as LineDiff;
    expect(diff.exact).toBe(false);
    expect(diff.hunks).toEqual([{ baseStart: 1, baseEnd: count + 1, start: 1, end: count + 1 }]);
  });

  it("lines up a file whose every other line was rewritten, however long", () => {
    const base = Array.from({ length: 20_000 }, (_, i) => `line ${i}`);
    const text = base.map((line, i) => (i % 2 ? `${line} edited` : line));
    const diff = diffLines(base, text) as LineDiff;
    expect(diff.exact).toBe(true);
    expect(diff.hunks).toHaveLength(10_000);
  });
});
