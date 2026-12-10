import { describe, expect, it } from "vitest";
import {
  applyPatchToUnifiedFile,
  expandUnifiedPatchFile,
  splitUnifiedPatch,
  unifiedPatchFileFromPrEntry,
  UNIFIED_CONTEXT_EXPAND_STEP,
} from "./unifiedPatch";

describe("splitUnifiedPatch", () => {
  it("returns empty array for blank patches", () => {
    expect(splitUnifiedPatch("")).toEqual([]);
  });

  it("parses modified, added, deleted, renamed, and binary files with line numbers", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "index 1111111..2222222 100644",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -10,3 +10,4 @@ export function run() {",
      "   const a = 1;",
      "-  return a;",
      "+  const b = 2;",
      "+  return a + b;",
      " }",
      "diff --git a/docs/old.md b/docs/new.md",
      "similarity index 100%",
      "rename from docs/old.md",
      "rename to docs/new.md",
      "diff --git a/added.txt b/added.txt",
      "new file mode 100644",
      "--- /dev/null",
      "+++ b/added.txt",
      "@@ -0,0 +1,2 @@",
      "+hello",
      "+world",
      "\\ No newline at end of file",
      "diff --git a/removed.txt b/removed.txt",
      "deleted file mode 100644",
      "--- a/removed.txt",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-gone",
      "diff --git a/logo.png b/logo.png",
      "Binary files a/logo.png and b/logo.png differ",
      "",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(5);

    expect(parsed[0]).toMatchObject({
      path: "src/app.ts",
      status: "modified",
      additions: 2,
      deletions: 1,
      binary: false,
    });
    expect(parsed[0].hunks[0].lines).toEqual([
      { kind: "ctx", oldLine: 10, newLine: 10, text: "  const a = 1;" },
      { kind: "del", oldLine: 11, newLine: null, text: "  return a;" },
      { kind: "add", oldLine: null, newLine: 11, text: "  const b = 2;" },
      { kind: "add", oldLine: null, newLine: 12, text: "  return a + b;" },
      { kind: "ctx", oldLine: 12, newLine: 13, text: "}" },
    ]);

    expect(parsed[1]).toMatchObject({
      path: "docs/new.md",
      oldPath: "docs/old.md",
      status: "renamed",
      additions: 0,
      deletions: 0,
    });

    expect(parsed[2]).toMatchObject({
      path: "added.txt",
      status: "added",
      additions: 2,
      deletions: 0,
    });
    expect(parsed[2].hunks[0].lines[2]).toEqual({
      kind: "meta",
      oldLine: null,
      newLine: null,
      text: "\\ No newline at end of file",
    });

    expect(parsed[3]).toMatchObject({
      path: "removed.txt",
      status: "deleted",
      additions: 0,
      deletions: 1,
    });

    expect(parsed[4]).toMatchObject({
      path: "logo.png",
      status: "binary",
      binary: true,
    });
  });

  it("handles filenames containing spaces and b/ substrings", () => {
    const patch = [
      'diff --git "a/dir with b/file.ts" "b/dir with b/file.ts"',
      "--- \"a/dir with b/file.ts\"",
      "+++ \"b/dir with b/file.ts\"",
      "@@ -1 +1 @@",
      "-a",
      "+b",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(1);
    expect(parsed[0].path).toBe("dir with b/file.ts");
    expect(parsed[0].additions).toBe(1);
    expect(parsed[0].deletions).toBe(1);
  });

  it("preserves stripped blank context lines, bare multi-file headers, zero-count hunks, and octal UTF-8 filenames", () => {
    const patch = [
      'diff --git "a/caf\\303\\251.ts" "b/caf\\303\\251.ts"',
      '--- "a/caf\\303\\251.ts"',
      '+++ "b/caf\\303\\251.ts"',
      "@@ -1,3 +1,3 @@",
      " a",
      "",
      "-b",
      "+c",
      "--- a/plain-one.txt",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-old",
      "--- /dev/null",
      "+++ b/plain-two.txt",
      "@@ -0,0 +1,2 @@",
      "+first",
      "+second",
      "",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(3);
    expect(parsed[0].path).toBe("café.ts");
    expect(parsed[0].hunks[0].lines).toEqual([
      { kind: "ctx", oldLine: 1, newLine: 1, text: "a" },
      { kind: "ctx", oldLine: 2, newLine: 2, text: "" },
      { kind: "del", oldLine: 3, newLine: null, text: "b" },
      { kind: "add", oldLine: null, newLine: 3, text: "c" },
    ]);
    expect(parsed[1]).toMatchObject({ path: "plain-one.txt", status: "deleted", deletions: 1 });
    expect(parsed[2]).toMatchObject({ path: "plain-two.txt", status: "added", additions: 2 });
  });

  it("populates startLineOffset per hunk and totalLines per file in a single pass", () => {
    const patch = [
      "diff --git a/multi.ts b/multi.ts",
      "--- a/multi.ts",
      "+++ b/multi.ts",
      "@@ -1,2 +1,3 @@",
      " a",
      "+b",
      " c",
      "@@ -20,2 +21,2 @@",
      "-old",
      "+new",
      "@@ -50,1 +51,2 @@",
      " keep",
      "+tail",
    ].join("\n");

    const [file] = splitUnifiedPatch(patch);
    expect(file.totalLines).toBe(7);
    expect(file.hunks.map((h) => h.startLineOffset)).toEqual([0, 3, 5]);
  });

  it("converts paginated GitHub PR file entries and applies on-demand patches", () => {
    const inline = unifiedPatchFileFromPrEntry({
      filename: "src/app.ts",
      previous_filename: null,
      status: "modified",
      additions: 1,
      deletions: 1,
      changes: 2,
      patch: "@@ -1,2 +1,2 @@\n-old\n+new\n ctx",
    });
    expect(inline.patchLoaded).toBe(true);
    expect(inline.totalLines).toBe(3);
    expect(inline.hunks).toHaveLength(1);
    expect(inline.hunks[0].startLineOffset).toBe(0);

    const omitted = unifiedPatchFileFromPrEntry({
      filename: "src/huge.ts",
      previous_filename: null,
      status: "modified",
      additions: 2500,
      deletions: 0,
      changes: 2500,
      patch: null,
    });
    expect(omitted.patchLoaded).toBe(false);
    expect(omitted.hunks).toHaveLength(0);

    const hydrated = applyPatchToUnifiedFile(
      omitted,
      "diff --git a/src/huge.ts b/src/huge.ts\n--- a/src/huge.ts\n+++ b/src/huge.ts\n@@ -1 +1,2 @@\n a\n+b\n",
      { truncated: true, totalBytes: 5 * 1024 * 1024 },
    );
    expect(hydrated.patchLoaded).toBe(true);
    expect(hydrated.patchTruncated).toBe(true);
    expect(hydrated.totalLines).toBe(2);
    expect(hydrated.additions).toBe(2500);
  });
});

describe("expandUnifiedPatchFile", () => {
  const samplePatch = [
    "diff --git a/a.ts b/a.ts",
    "--- a/a.ts",
    "+++ b/a.ts",
    "@@ -4,2 +4,2 @@ function demo()",
    " line4",
    "+line5",
    "@@ -9,1 +10,1 @@",
    " line9",
  ].join("\n");

  const sampleLines = [
    "line1",
    "line2",
    "line3",
    "line4",
    "line5",
    "line6",
    "line7",
    "line8",
    "line9",
    "line10",
    "line11",
  ];

  it("splices context above and below hunks, clamps adjacent gaps, and rewrites @@ headers", () => {
    expect(UNIFIED_CONTEXT_EXPAND_STEP).toBe(20);
    const [file] = splitUnifiedPatch(samplePatch);

    // Before file lines are fetched, bounds reflect exact inter-hunk gap and unknown tail.
    const initial = expandUnifiedPatchFile(file, undefined, new Map(), new Map());
    expect(initial.hunks[0]).toMatchObject({
      canExpandAbove: 3,
      canExpandBelow: true,
      canExpandBelowCount: 4,
    });
    expect(initial.hunks[1]).toMatchObject({
      canExpandAbove: 4,
      canExpandBelow: true,
      canExpandBelowCount: null,
    });

    // Expand hunk 0 above by 2 and below by 2; expand hunk 1 above by 20 (clamps to remaining 2) and below by 20 (clamps to 1).
    const expanded = expandUnifiedPatchFile(
      file,
      sampleLines,
      new Map([
        [0, 2],
        [1, UNIFIED_CONTEXT_EXPAND_STEP],
      ]),
      new Map([
        [0, 2],
        [1, UNIFIED_CONTEXT_EXPAND_STEP],
      ]),
    );

    expect(expanded.hunks[0].header).toBe("@@ -2,6 +2,6 @@ function demo()");
    expect(expanded.hunks[0].lines.map((l) => l.newLine)).toEqual([2, 3, 4, 5, 6, 7]);
    expect(expanded.hunks[0]).toMatchObject({
      canExpandAbove: 1,
      canExpandBelow: false,
      canExpandBelowCount: 0,
    });

    expect(expanded.hunks[1].header).toBe("@@ -7,4 +8,4 @@");
    expect(expanded.hunks[1].lines.map((l) => l.newLine)).toEqual([8, 9, 10, 11]);
    expect(expanded.hunks[1]).toMatchObject({
      canExpandAbove: 0,
      canExpandBelow: false,
      canExpandBelowCount: 0,
    });
  });

  it("disables expansion for deleted and binary files", () => {
    const patch = [
      "diff --git a/removed.txt b/removed.txt",
      "deleted file mode 100644",
      "--- a/removed.txt",
      "+++ /dev/null",
      "@@ -5,1 +0,0 @@",
      "-gone",
      "diff --git a/logo.png b/logo.png",
      "Binary files a/logo.png and b/logo.png differ",
    ].join("\n");
    const [deletedFile, binaryFile] = splitUnifiedPatch(patch);
    const expandedDeleted = expandUnifiedPatchFile(deletedFile, sampleLines, new Map([[0, 20]]), new Map([[0, 20]]));
    expect(expandedDeleted.hunks[0]).toMatchObject({
      canExpandAbove: 0,
      canExpandBelow: false,
      canExpandBelowCount: 0,
    });
    expect(expandedDeleted.hunks[0].lines).toHaveLength(1);

    const expandedBinary = expandUnifiedPatchFile(binaryFile, sampleLines, new Map(), new Map());
    expect(expandedBinary.hunks).toEqual([]);
  });
});
