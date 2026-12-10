import { describe, expect, it } from "vitest";
import {
  detectSourceLanguage,
  extractChangedNewLines,
  gitStatusBadge,
  lineSetToBlocks,
  mergeCoverageWithGitStatus,
  missedChangedBlocks,
  summarizeDiffLineCoverage,
} from "./gitDiffCoverage";
import type { AnnotatedDiffLine } from "../diff/wordDiff";
import type { FileStatus } from "../repos/storeTypes";
import type { FileCoverageSummary } from "./types";

const status = (path: string, status_code: string, is_staged = false): FileStatus => ({
  path,
  status_code,
  is_staged,
  is_conflicted: false,
  additions: 1,
  deletions: 0,
});

const summary = (path: string, hit: number, found: number, language = "TypeScript"): FileCoverageSummary => ({
  path,
  language,
  color_hex: "#3178c6",
  lines_hit: hit,
  lines_found: found,
  percentage: found > 0 ? (hit / found) * 100 : 0,
});

describe("gitStatusBadge", () => {
  it("normalizes modified, added, untracked, and ignores pure deletions", () => {
    expect(gitStatusBadge({ status_code: "M" })).toBe("M");
    expect(gitStatusBadge({ status_code: " M" })).toBe("M");
    expect(gitStatusBadge({ status_code: "MM" })).toBe("M");
    expect(gitStatusBadge({ status_code: "R " })).toBe("M");
    expect(gitStatusBadge({ status_code: "A" })).toBe("A");
    expect(gitStatusBadge({ status_code: "A " })).toBe("A");
    expect(gitStatusBadge({ status_code: "AM" })).toBe("A");
    expect(gitStatusBadge({ status_code: "??" })).toBe("?");
    expect(gitStatusBadge({ status_code: "?" })).toBe("?");
    expect(gitStatusBadge({ status_code: "D" })).toBeNull();
    expect(gitStatusBadge({ status_code: " D" })).toBeNull();
    expect(gitStatusBadge({ status_code: "" })).toBeNull();
  });
});

describe("detectSourceLanguage", () => {
  it("identifies coverage-eligible source files and rejects non-source assets", () => {
    expect(detectSourceLanguage("src/app.ts")?.language).toBe("TypeScript");
    expect(detectSourceLanguage("src/View.svelte")?.language).toBe("Svelte");
    expect(detectSourceLanguage("crates/core/src/lib.rs")?.language).toBe("Rust");
    expect(detectSourceLanguage("pkg/server.go")?.language).toBe("Go");
    expect(detectSourceLanguage("scripts/run.py")?.language).toBe("Python");
    expect(detectSourceLanguage("README.md")).toBeNull();
    expect(detectSourceLanguage("package.json")).toBeNull();
    expect(detectSourceLanguage("assets/logo.png")).toBeNull();
    expect(detectSourceLanguage("Makefile")).toBeNull();
  });
});

describe("mergeCoverageWithGitStatus", () => {
  it("joins Git status badges onto measured files and synthesizes unmeasured source rows without mutating input", () => {
    const measured = [summary("src/Existing.ts", 8, 10), summary("src/Untouched.ts", 5, 5)];
    const statuses = [
      status("src/existing.ts", "M"),
      status("src/newFeature.ts", "??"),
      status("src/added.rs", "A ", true),
      status("src/deleted.ts", "D"),
      status("README.md", "M"),
    ];

    const merged = mergeCoverageWithGitStatus(measured, statuses);

    expect(measured).toHaveLength(2);
    expect(merged).toHaveLength(4);
    expect(merged[0]).toMatchObject({ path: "src/Existing.ts", gitStatus: "M", lines_found: 10 });
    expect(merged[0].unmeasured).toBeUndefined();
    expect(merged[1]).toMatchObject({ path: "src/Untouched.ts", lines_found: 5 });
    expect(merged[1].gitStatus).toBeUndefined();

    const synthesized = merged.slice(2);
    expect(synthesized).toEqual([
      {
        path: "src/newFeature.ts",
        language: "TypeScript",
        color_hex: "#3178c6",
        lines_found: 0,
        lines_hit: 0,
        percentage: 0,
        gitStatus: "?",
        unmeasured: true,
      },
      {
        path: "src/added.rs",
        language: "Rust",
        color_hex: "#dea584",
        lines_found: 0,
        lines_hit: 0,
        percentage: 0,
        gitStatus: "A",
        unmeasured: true,
      },
    ]);
  });

  it("deduplicates staged and unstaged status entries for the same path", () => {
    const merged = mergeCoverageWithGitStatus(
      [],
      [status("src/both.ts", "M", false), status("src/both.ts", "A ", true)],
    );
    expect(merged).toHaveLength(1);
    expect(merged[0].gitStatus).toBe("A");
  });
});

describe("extractChangedNewLines and missedChangedBlocks", () => {
  it("extracts added/edited new-file line numbers from unified diff hunks", () => {
    const diff = [
      "diff --git a/src/a.ts b/src/a.ts",
      "--- a/src/a.ts",
      "+++ b/src/a.ts",
      "@@ -1,4 +1,5 @@",
      " line 1",
      "-old line 2",
      "+new line 2",
      "+new line 3",
      " line 4",
      "@@ -20,2 +21,3 @@",
      " line 21",
      "+new line 22",
      "\\ No newline at end of file",
    ].join("\n");

    const changed = extractChangedNewLines(diff);
    expect([...changed]).toEqual([2, 3, 22]);
    expect(lineSetToBlocks(changed)).toEqual([
      { start: 2, end: 3 },
      { start: 22, end: 22 },
    ]);

    const hits = new Map<number, number>([
      [2, 1],
      [3, 0],
      [10, 0],
      [22, 0],
    ]);
    expect(missedChangedBlocks(hits, changed, 30)).toEqual([
      { start: 3, end: 3 },
      { start: 22, end: 22 },
    ]);
  });
});

describe("summarizeDiffLineCoverage", () => {
  const diffLines: AnnotatedDiffLine[] = [
    { type: "ctx", content: " const a = 1;", oldNo: 1, newNo: 1 },
    { type: "del", content: "-const b = 2;", oldNo: 2 },
    { type: "add", content: "+const b = 3;", newNo: 2 },
    { type: "add", content: "+const c = 4;", newNo: 3 },
    { type: "add", content: "+// comment", newNo: 4 },
  ];

  it("reports unmeasured when no coverage records exist", () => {
    expect(summarizeDiffLineCoverage(diffLines, new Map(), false)).toEqual({ kind: "unmeasured" });
  });

  it("computes changed-line coverage percentage from added lines with hit records", () => {
    const hits = new Map<number, number>([
      [1, 5],
      [2, 3],
      [3, 0],
    ]);
    expect(summarizeDiffLineCoverage(diffLines, hits, true)).toEqual({
      kind: "measured",
      covered: 1,
      measured: 2,
      percentage: 50,
    });
  });

  it("distinguishes files with coverage records whose added lines are non-executable", () => {
    const hits = new Map<number, number>([[1, 5]]);
    expect(summarizeDiffLineCoverage(diffLines, hits, true)).toEqual({
      kind: "no_executable_changes",
      totalAdded: 3,
    });
  });
});
