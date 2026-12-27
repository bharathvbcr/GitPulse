// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildRangeSnippet,
  computeLineRange,
  formatLineRange,
  isCompatibleDiffSide,
  lineNumberForSide,
} from "./lineSelection";
import { splitUnifiedPatch } from "./unifiedPatch";
import { mapReviewCommentsToGitHub } from "../github/prActions";

const PATCH = [
  "diff --git a/src/calc.ts b/src/calc.ts",
  "--- a/src/calc.ts",
  "+++ b/src/calc.ts",
  "@@ -10,3 +10,5 @@ export function calc(x: number) {",
  "   const base = 1;",
  "-  return x + base;",
  "+  const clamped = Math.max(0, x);",
  "+  const doubled = clamped * 2;",
  "+  return doubled + base;",
  " }",
].join("\n");

describe("lineSelection", () => {
  it("computes ordered multi-line ranges for downward and upward selection", () => {
    expect(computeLineRange(11, 13)).toEqual({ startLine: 11, endLine: 13 });
    expect(computeLineRange(13, 11)).toEqual({ startLine: 11, endLine: 13 });
    expect(computeLineRange(11, 11)).toEqual({ startLine: 11, endLine: 11 });
  });

  it("enforces same diff side compatibility (RIGHT pairs new+ctx, LEFT is old only)", () => {
    expect(isCompatibleDiffSide("new", "ctx")).toBe(true);
    expect(isCompatibleDiffSide("ctx", "new")).toBe(true);
    expect(isCompatibleDiffSide("old", "old")).toBe(true);
    expect(isCompatibleDiffSide("old", "new")).toBe(false);
    expect(isCompatibleDiffSide("old", "ctx")).toBe(false);
  });

  it("extracts multi-line snippets on one diff side and maps to GitHub start_line/start_side", () => {
    const file = splitUnifiedPatch(PATCH)[0];
    const lines = file.hunks.flatMap((h) => h.lines);

    expect(lineNumberForSide(lines[1], "old")).toBe(11);
    expect(lineNumberForSide(lines[1], "new")).toBe(0);
    expect(lineNumberForSide(lines[2], "new")).toBe(11);

    const snippet = buildRangeSnippet(lines, "new", 10, 13);
    expect(snippet).toBe(
      [
        "    const base = 1;",
        "+   const clamped = Math.max(0, x);",
        "+   const doubled = clamped * 2;",
        "+   return doubled + base;",
      ].join("\n"),
    );

    expect(formatLineRange("src/calc.ts", 10, 13)).toBe("src/calc.ts:10-13");
    expect(formatLineRange("src/calc.ts", 11, 11)).toBe("src/calc.ts:11");

    const mapped = mapReviewCommentsToGitHub([
      {
        id: "c1",
        scopeKey: "pr:/repo#1",
        filePath: "src/calc.ts",
        startLine: 10,
        endLine: 13,
        side: "new",
        snippet,
        note: "Extract helper",
        createdAt: 1,
      },
    ]);
    expect(mapped).toEqual([
      {
        path: "src/calc.ts",
        start_line: 10,
        start_side: "right",
        line: 13,
        side: "right",
        body: "Extract helper",
      },
    ]);
  });
});
