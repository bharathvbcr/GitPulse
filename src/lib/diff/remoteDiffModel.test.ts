// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  annotatedLineNumber,
  annotatedRangeSnippet,
  buildRemoteFileDiffModel,
  buildRemoteFileRail,
  LruCache,
  splitRemoteFileLines,
} from "./remoteDiffModel";
import { splitUnifiedPatch, type UnifiedPatchFile } from "./unifiedPatch";
import { stepUnviewedFile } from "./viewedFiles";

describe("LruCache", () => {
  it("evicts the least-recently-used entry when over capacity", () => {
    const cache = new LruCache<string, number>(2);
    cache.set("a", 1);
    cache.set("b", 2);
    // Touch "a" so "b" becomes least recently used.
    expect(cache.get("a")).toBe(1);
    cache.set("c", 3);
    expect(cache.size).toBe(2);
    expect(cache.has("b")).toBe(false);
    expect(cache.get("a")).toBe(1);
    expect(cache.get("c")).toBe(3);

    cache.set("a", 10);
    expect(cache.get("a")).toBe(10);
    cache.delete("a");
    expect(cache.has("a")).toBe(false);
    cache.clear();
    expect(cache.size).toBe(0);
  });
});

describe("splitRemoteFileLines", () => {
  it("splits LF/CRLF text and strips a single trailing empty line", () => {
    expect(splitRemoteFileLines("")).toEqual([]);
    expect(splitRemoteFileLines("a\nb\n")).toEqual(["a", "b"]);
    expect(splitRemoteFileLines("a\r\nb\r\n")).toEqual(["a", "b"]);
    expect(splitRemoteFileLines("single")).toEqual(["single"]);
  });
});

describe("buildRemoteFileDiffModel", () => {
  it("builds unified and split models past 2,500 lines without truncation", () => {
    const added = Array.from({ length: 2500 }, (_, i) => `+export const line_${i + 1} = ${i + 1};`);
    const patch = [
      "diff --git a/src/huge.ts b/src/huge.ts",
      "index 0000000..abcdef1 100644",
      "--- /dev/null",
      "+++ b/src/huge.ts",
      "@@ -0,0 +1,2500 @@",
      ...added,
    ].join("\n");

    const [file] = splitUnifiedPatch(patch);
    expect(file.sha).toBe("abcdef1");
    const model = buildRemoteFileDiffModel(file);
    // 1 hunk header + 2500 added lines + 1 trailing expand row
    expect(model.lines.length).toBeGreaterThanOrEqual(2501);
    const line2400 = model.lines.find((line) => line.newNo === 2400);
    expect(line2400?.content).toBe("+export const line_2400 = 2400;");
    expect(model.split.rows.length).toBeGreaterThanOrEqual(2501);
  });

  it("expands context lines above and below a hunk using remote file content", () => {
    const patch = [
      "diff --git a/src/demo.ts b/src/demo.ts",
      "--- a/src/demo.ts",
      "+++ b/src/demo.ts",
      "@@ -5,3 +5,3 @@",
      " line 5",
      "-old 6",
      "+new 6",
      " line 7",
    ].join("\n");
    const [file] = splitUnifiedPatch(patch);
    const fullFile = Array.from({ length: 12 }, (_, i) => `line ${i + 1}`);
    fullFile[5] = "new 6";

    const key = "src/demo.ts:0";
    const expanded = buildRemoteFileDiffModel(file, {
      remoteFileLines: fullFile,
      expandedAbove: new Map([[key, 2]]),
      expandedBelow: new Map([[key, 3]]),
    });

    const ctxNumbers = expanded.lines
      .filter((line) => line.type === "ctx")
      .map((line) => line.newNo);
    // Above: 3, 4; inside hunk: 5, 7; below: 8, 9, 10
    expect(ctxNumbers).toEqual([3, 4, 5, 7, 8, 9, 10]);
    expect(expanded.hunks[0].canExpandAbove).toBe(true); // lines 1..2 remain
    expect(expanded.hunks[0].canExpandBelow).toBe(true); // lines 11..12 remain
  });

  it("handles meta lines and multiple hunks with accurate boundaries", () => {
    const patch = [
      "diff --git a/src/multi.ts b/src/multi.ts",
      "--- a/src/multi.ts",
      "+++ b/src/multi.ts",
      "@@ -1,2 +1,2 @@",
      "-a",
      "+b",
      " c",
      "@@ -10,2 +10,2 @@",
      " d",
      "-e",
      "+f",
      "\\ No newline at end of file",
    ].join("\n");
    const [file] = splitUnifiedPatch(patch);
    const model = buildRemoteFileDiffModel(file);
    expect(model.hunks).toHaveLength(2);
    expect(model.hunks[0].canExpandAbove).toBe(false);
    expect(model.hunks[0].canExpandBelow).toBe(true);
    expect(model.hunks[1].canExpandAbove).toBe(true);
    expect(model.lines.some((line) => line.type === "meta")).toBe(true);
  });
});

describe("buildRemoteFileRail", () => {
  it("adapts remote files for stepUnviewedFile navigation", () => {
    const files: UnifiedPatchFile[] = [
      { path: "a.ts", oldPath: null, status: "added", additions: 1, deletions: 0, binary: false, hunks: [] },
      { path: "b.ts", oldPath: null, status: "deleted", additions: 0, deletions: 2, binary: false, hunks: [] },
      { path: "c.ts", oldPath: "old.ts", status: "renamed", additions: 1, deletions: 1, binary: false, hunks: [] },
      { path: "d.ts", oldPath: null, status: "modified", additions: 3, deletions: 1, binary: false, hunks: [] },
    ];
    const rail = buildRemoteFileRail(files);
    expect(rail.entries.map((e) => e.statusCode)).toEqual(["A", "D", "R", "M"]);

    const viewed = new Set(["a.ts", "c.ts"]);
    expect(stepUnviewedFile(rail, "a.ts", false, viewed, 1)?.path).toBe("b.ts");
    expect(stepUnviewedFile(rail, "b.ts", false, viewed, 1)?.path).toBe("d.ts");
    expect(stepUnviewedFile(rail, "d.ts", false, viewed, -1)?.path).toBe("b.ts");
  });
});

describe("the lines a review comment names", () => {
  // Two lines are added above the context, so its old and new numbers differ.
  const [file] = splitUnifiedPatch(
    ["diff --git a/x.ts b/x.ts", "--- a/x.ts", "+++ b/x.ts", "@@ -1,3 +1,4 @@", "+one", "+two", " keep", "-gone", " last"].join("\n"),
  );
  const { lines } = buildRemoteFileDiffModel(file);
  const row = (content: string) => lines.find((line) => line.content === content)!;

  it("knows a context line by its number in the new file, and by the old one only on the old side", () => {
    expect(annotatedLineNumber(row(" keep"), "ctx")).toBe(3);
    expect(annotatedLineNumber(row(" keep"), "old")).toBe(1);
  });

  it("gives no number to a row that is not on the side", () => {
    expect(annotatedLineNumber(row("+one"), "old")).toBe(0);
    expect(annotatedLineNumber(row("-gone"), "new")).toBe(0);
  });

  it("quotes only the rows of the chosen side", () => {
    expect(annotatedRangeSnippet(lines, "new", 2, 4)).toBe("+two\n keep\n last");
    expect(annotatedRangeSnippet(lines, "old", 1, 2)).toBe(" keep\n-gone");
  });
});
