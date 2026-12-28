// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  annotatedLineNumber,
  annotatedRangeSnippet,
  buildRemoteFileDiffModel,
  buildRemoteFileRail,
  contextLinesOf,
  moveDraftNote,
  settledDraftNote,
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
    // 1 hunk header + 2500 added lines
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

  it("offers no expansion on a file whose hunk already shows all of it", () => {
    const build = (head: string[], hunk: string[], lines: string[]) => {
      const [file] = splitUnifiedPatch(["diff --git a/x.ts b/x.ts", ...head, ...hunk].join("\n"));
      const asked = new Map([["x.ts:0", 20]]);
      return [
        buildRemoteFileDiffModel(file),
        buildRemoteFileDiffModel(file, { remoteFileLines: lines, expandedAbove: asked, expandedBelow: asked }),
      ];
    };
    const deleted = ["deleted file mode 100644", "--- a/x.ts", "+++ /dev/null"];
    const added = ["new file mode 100644", "--- /dev/null", "+++ b/x.ts"];
    const whole = [
      // GitHub names a deleted file's old content, which must not come back as unchanged lines.
      ...build(deleted, ["@@ -1,2 +0,0 @@", "-one", "-two"], ["one", "two"]),
      // Emptied, not deleted.
      ...build(["--- a/x.ts", "+++ b/x.ts"], ["@@ -1,2 +0,0 @@", "-one", "-two"], []),
      ...build(added, ["@@ -0,0 +1,2 @@", "+one", "+two"], ["one", "two"]),
      ...build(added, ["@@ -0,0 +1 @@", "+one"], ["one"]),
    ];
    for (const model of whole) {
      expect(model.hunks[0]).toMatchObject({ canExpandAbove: false, canExpandBelow: false });
      expect(model.trailingExpandByRowIndex.size).toBe(0);
      expect(model.lines.filter((line) => line.type === "ctx")).toEqual([]);
    }
    // A diff that was cut still has lines to show.
    const [cut] = build(added, ["@@ -0,0 +1,3 @@", "+one"], []);
    expect(cut.hunks[0].canExpandBelow).toBe(true);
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

  it("gives no number to a revealed row, and says which hunk each row is in", () => {
    const [two] = splitUnifiedPatch(
      ["diff --git a/x.ts b/x.ts", "--- a/x.ts", "+++ b/x.ts", "@@ -3 +3 @@", "-3", "+three", "@@ -8 +8 @@", "-8", "+eight"].join("\n"),
    );
    const model = buildRemoteFileDiffModel(two, {
      remoteFileLines: ["1", "2", "three", "4", "5", "6", "7", "eight", "9"],
      expandedAbove: new Map([["x.ts:0", 1]]),
      expandedBelow: new Map([["x.ts:0", 1], ["x.ts:1", 1]]),
    });
    const code = model.lines.filter((line) => line.type !== "hdr");
    expect(code.map((line) => [line.content, line.hunk, line.expanded ?? false])).toEqual([
      [" 2", 0, true], ["-3", 0, false], ["+three", 0, false], [" 4", 0, true],
      ["-8", 1, false], ["+eight", 1, false], [" 9", 1, true],
    ]);
    const revealed = code.filter((line) => line.expanded);
    expect(revealed.map((line) => annotatedLineNumber(line, "ctx"))).toEqual([0, 0, 0]);
    expect(revealed.map((line) => annotatedLineNumber(line, "old"))).toEqual([0, 0, 0]);
    expect(annotatedRangeSnippet(model.lines, "new", 1, 9)).toBe("+three\n+eight");
    // The split rows are the same objects, so both layouts follow the same rule.
    expect(model.split.rows.filter((row) => row.kind === "code" && row.right === revealed[0])).toHaveLength(1);
  });
});

describe("context from a fetched file", () => {
  const file = { content: "one\ntwo\n", is_binary: false, truncated: false };

  it("is taken only from a whole text file", () => {
    expect(contextLinesOf("a.txt", file)).toEqual({ lines: ["one", "two"] });
    expect(contextLinesOf("a.txt", { ...file, truncated: true })).toEqual({
      error: "a.txt is too large to show more of its lines.",
    });
    expect(contextLinesOf("a.png", { ...file, is_binary: true })).toEqual({
      error: "a.png is binary and cannot expand text context.",
    });
  });

  it("is what the viewer uses for both ways in, and a cut preview says so", () => {
    const viewer = readFileSync(new URL("../components/github/PullRequestDiffViewer.svelte", import.meta.url), "utf8");
    expect(viewer).not.toContain("splitRemoteFileLines(");
    expect(viewer.match(/contextLinesOf\(/g)).toHaveLength(2);
    expect(viewer).toContain("{#if activeBlobPreview.truncated}");
  });
});

describe("a review note while its lines are dragged", () => {
  it("leaves a note stored for other lines where it is, on the way over them and back", () => {
    const notes = new Map([["5", "typed"], ["5-7", "kept"]]);
    let loaded = moveDraftNote(notes, "5", "5-7", "5");
    expect([...notes]).toEqual([["5-7", "kept"]]);
    expect(loaded).toBeNull();
    loaded = moveDraftNote(notes, "5-7", "5-9", loaded);
    expect(notes.get("5-7")).toBe("kept");
    expect(loaded).toBe("5-9");
    expect(moveDraftNote(notes, "5-9", "5-9", loaded)).toBe("5-9");
  });

  it("shows the stored note where the selection rests, keeping what was typed", () => {
    expect(settledDraftNote("", "kept")).toBe("kept");
    expect(settledDraftNote("typed", "kept")).toBe("typed\n\nkept");
    expect(settledDraftNote("kept", "kept")).toBe("kept");
    expect(settledDraftNote("typed", "")).toBe("typed");
  });

  it("is read at the end of a drag and after a shift-click", () => {
    const viewer = readFileSync(new URL("../components/github/PullRequestDiffViewer.svelte", import.meta.url), "utf8");
    expect(viewer.match(/settleDraftRange\(\);/g)).toHaveLength(2);
  });
});
