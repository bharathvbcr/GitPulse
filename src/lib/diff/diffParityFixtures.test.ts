// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pins the diff engine's answers in a corpus the native port also runs
 * (`crates/waylode-gpui-views/tests/diff_parity.rs`). CI runs only this half,
 * so after an intended change here, rewrite the corpus and run the other:
 *
 *   UPDATE_DIFF_PARITY=1 bunx vitest run src/lib/diff/diffParityFixtures.test.ts
 *   cargo test --manifest-path crates/waylode-gpui-views/Cargo.toml --test diff_parity
 */

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { buildTicks, MAX_TICKS } from "./minimap";
import { buildOutline, churnSummary, outlineTitle, sectionAt, sectionStatus } from "./outline";
import { buildSplitRows, lineForSplitRow, lineTones, nextChangeRow, splitTones } from "./rowModel";
import { annotateUnifiedDiff, emptyDiffCopy, type AnnotatedDiffLine } from "./wordDiff";

const CORPUS = fileURLToPath(
  new URL("../../../crates/waylode-gpui-views/fixtures/diff-parity-fixtures.json", import.meta.url),
);
/** Few enough to merge tones, and the shipped count, which reaches the minimum height. */
const TICKS = [7, MAX_TICKS];
const FALLBACK = "fallback title";

const file = (path: string, body: string, extra = ""): string =>
  `diff --git a/${path} b/${path}\n${extra}--- a/${path}\n+++ b/${path}\n${body}`;

const HAND_WRITTEN: Record<string, string> = {
  empty: "",
  "only a newline": "\n",
  "one replacement": file("src/a.ts", "@@ -1,3 +1,3 @@ fn main()\n a\n-let x = foo(1);\n+let x = bar(1, 2);\n b\n"),
  "no newline at end of input": "@@ -1 +1 @@\n-a\n+b",
  "uneven blocks": "@@ -1,4 +1,2 @@\n-a b\n-c d\n-e f\n+a B\n ctx\n+only\n-x\n+y\n",
  "adds before dels": "@@ -1,2 +1,2 @@\n+new a\n+new b\n-old a\n-old b\n",
  "no-newline markers": "@@ -1,2 +1,2 @@\n x\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n",
  "no-newline on context": "@@ -1,2 +1,1 @@\n-gone\n last\n\\ No newline at end of file\n",
  "marker outside a hunk": "\\ No newline at end of file\n",
  "dashes and pluses in a hunk": "@@ -1,2 +1,2 @@\n--- not a header\n+++ not a header\n",
  "blank line in a hunk": "@@ -1,3 +1,3 @@\n a\n\n-b\n+c\n",
  "padded hunk header": "@@  -5 +7 @@\n-a\n+b\n",
  "unreadable hunk header": "@@ -1 +1 @@\n a\n@@ nonsense @@\n-a\n+b\n",
  "combined diff header": "@@@ -1,2 -1,2 +1,3 @@@\n  a\n++b\n",
  "zero start": "@@ -0,0 +1,2 @@\n+a\n+b\n",
  "commit prose": `commit abc\nAuthor: A\n\n    Subject\n\n${file("a", "@@ -1 +1 @@\n-1\n+2\n")}`,
  created: "diff --git a/n b/n\nnew file mode 100644\nindex 0..1\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n",
  deleted: "diff --git a/n b/n\ndeleted file mode 100644\n--- a/n\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
  "renamed only": "diff --git a/old name.txt b/new name.txt\nsimilarity index 100%\nrename from old name.txt\nrename to new name.txt\n",
  "path holding b/": "diff --git a/x b/y b/x b/y\nold mode 100644\nnew mode 100755\n",
  "ambiguous rename": "diff --git a/x b/y b/z\nsimilarity index 100%\n",
  "header without sides": "diff --git nothing\n@@ -1 +1 @@\n-a\n+b\n",
  "both sides quoted": 'diff --git "a/\\303\\251 \\"q\\".ts" "b/\\303\\251 \\"q\\".ts"\n--- "a/\\303\\251 \\"q\\".ts"\n+++ "b/\\303\\251 \\"q\\".ts"\n@@ -1 +1 @@\n-a\n+b\n',
  "only new side quoted": 'diff --git a/plain b/x "b/t\\tab"\nsimilarity index 90%\n',
  "only old side quoted": 'diff --git "a/n\\nl" b/plain\nsimilarity index 90%\n',
  "quoted bytes that are not utf-8": 'diff --git "a/\\377x" "b/\\377x"\nold mode 100644\n',
  "unterminated quote": 'diff --git "a/x b/x\nold mode 100644\n',
  "timestamp and crlf in headers": "--- a/x.c\t2026-01-01\r\n+++ b/x.c\t2026-01-02\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n",
  "crlf heading": "@@ -1 +1 @@ fn main()\r\n-a\r\n+b\r\n",
  "crlf in headers without a timestamp": "--- a/x.c\r\n+++ b/x.c\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n",
  "odd whitespace in a hunk header": "@@\t-5\u00a0+7\ufeff@@ \ufefffn x() \ufeff \n-a\n+b\n",
  "whitespace only rust knows": "@@\u0085-5 +7 @@\n-a\n+b\n",
  "line separator in a heading": "@@ -1 +1 @@ a\u2028b\n-a\n+b\n",
  "a real top-level b directory": file("b/z", "@@ -1 +1 @@\n-a\n+b\n"),
  headerless: "@@ -1 +1 @@\n-a\n+b\n",
  "binary notice": "diff --git a/i.png b/i.png\nindex 1..2\nBinary files a/i.png and b/i.png differ\n",
  "binary payload": `diff --git a/i b/i\nGIT binary patch\nliteral 3\n+abc\n-def\n\n${file("t", "@@ -1 +1 @@\n-a\n+b\n")}`,
  "crlf after the payload marker": "diff --git a/i b/i\nGIT binary patch\r\n@@ -1 +1 @@\n-a\n+b\n",
  "unicode words": "@@ -1,2 +1,2 @@\n-let naïve = \"日本語 🎉 one\";\n-tab\there\n+let naïve = \"日本 🎉 two\";\n+tab  here\n",
  "identical pair": "@@ -1 +1 @@\n-same line\n+same line\n",
  "empty bodies": "@@ -1,2 +1,2 @@\n-\n-a\n+\n+\n",
  "past the token cap": `@@ -1 +1 @@\n-${"a ".repeat(300)}end\n+${"a ".repeat(260)}b ${"a ".repeat(39)}fin\n`,
  "thousands of additions": `@@ -0,0 +1,1234 @@\n${"+x\n".repeat(1234)}`,
};

/** Small deterministic generator, so the corpus is the same on every run. */
function mulberry32(seed: number): () => number {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Repetitive words make many equally long alignments, which tests ties. */
const WORDS = ["a", "b", "ab", " ", "  ", "(", ")", "a_1", "é", "🎉", ",", "\t"];
const LINE_STARTS = [
  "+", "+", "+", "-", "-", "-", " ", " ", "", "\\", "@@ -3,2 +4 @@ h", "@@ -1", "@@",
  "diff --git a/p b/q", "diff --git a/p b/p", "--- a/p", "+++ b/p", "--- /dev/null", "+++ /dev/null",
  "index 1", "Binary files ", "GIT binary patch", "prose",
];

function randomDiff(seed: number): string {
  const random = mulberry32(seed);
  const pick = <T>(from: readonly T[]): T => from[Math.floor(random() * from.length)];
  const words = (): string => Array.from({ length: Math.floor(random() * 9) }, () => pick(WORDS)).join("");
  // Half the cases are mostly changed lines; the rest are any line at all.
  const starts = seed % 2 === 0 ? LINE_STARTS.slice(0, 8) : LINE_STARTS;
  const lines = Array.from({ length: 4 + Math.floor(random() * 26) }, () => {
    const start = pick(starts);
    return start === "GIT binary patch" ? start : start + (start.length > 1 ? "" : words());
  });
  return `@@ -1,9 +1,9 @@\n${lines.join("\n")}${random() < 0.5 ? "\n" : ""}`;
}

/** Everything the native engine must reproduce for one input. */
function answersFor(input: string) {
  const lines = annotateUnifiedDiff(input);
  const split = buildSplitRows(lines);
  const outline = buildOutline(lines);
  const tones = lineTones(lines);
  const splitToneList = splitTones(split);
  const walk = (delta: 1 | -1): number[] => {
    const stops: number[] = [];
    let at: number | null = delta > 0 ? -1 : tones.length;
    while ((at = nextChangeRow(tones, at, delta)) !== null) stops.push(at);
    return stops;
  };
  return {
    lines: lines.map((line: AnnotatedDiffLine) => [
      line.type,
      line.content,
      line.oldNo ?? null,
      line.newNo ?? null,
      line.noNewline ?? false,
      line.segments?.map((s) => [s.kind === "Equal", s.text]) ?? null,
    ]),
    split: split.rows.map((row) => (row.kind === "span" ? [row.index] : [row.leftIndex, row.rightIndex])),
    lineToRow: [...split.lineToRow],
    rowToLine: split.rows.map((_, i) => lineForSplitRow(split, i)),
    tones: [...tones],
    splitTones: [...splitToneList],
    ticks: TICKS.map((max) => buildTicks(splitToneList, max).map((t) => [t.topPct, t.heightPct, t.tone])),
    changesForward: walk(1),
    changesBack: walk(-1),
    outline: {
      files: outline.files.map((f) => ({ ...f, oldPath: f.oldPath ?? null })),
      additions: outline.additions,
      deletions: outline.deletions,
      headerless: outline.headerless,
    },
    sectionOfLine: lines.map((_, i) => {
      const section = sectionAt(outline, i);
      return section ? outline.files.indexOf(section) : null;
    }),
    statuses: outline.files.map(sectionStatus),
    title: outlineTitle(outline, FALLBACK),
    churn: churnSummary(outline.additions, outline.deletions),
  };
}

function buildCorpus() {
  const inputs: [string, string][] = Object.entries(HAND_WRITTEN);
  for (let seed = 0; seed < 80; seed += 1) inputs.push([`random ${seed}`, randomDiff(seed)]);
  return {
    ticks: TICKS,
    fallback: FALLBACK,
    emptyCopy: { commit: emptyDiffCopy(false), merge: emptyDiffCopy(true) },
    cases: inputs.map(([name, input]) => ({ name, input, expected: answersFor(input) })),
  };
}

/** One case a line, so a change to one case is a one-line diff. */
function serialize(corpus: ReturnType<typeof buildCorpus>): string {
  const { cases, ...rest } = corpus;
  const head = JSON.stringify(rest).slice(0, -1);
  return `${head},"cases":[\n${cases.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`;
}

describe("diff parity corpus", () => {
  const corpus = buildCorpus();
  if (process.env.UPDATE_DIFF_PARITY) writeFileSync(CORPUS, serialize(corpus));
  const stored = JSON.parse(readFileSync(CORPUS, "utf8")) as ReturnType<typeof buildCorpus>;

  it("covers the same inputs", () => {
    expect(stored.cases.map((c) => [c.name, c.input])).toEqual(corpus.cases.map((c) => [c.name, c.input]));
    expect({ ...stored, cases: [] }).toEqual({ ...corpus, cases: [] });
  });

  it.each(corpus.cases.map((c, i) => [c.name, i] as const))("answers the same: %s", (_, i) => {
    expect(corpus.cases[i].expected).toEqual(stored.cases[i].expected);
  });
});
