import { describe, expect, it } from "vitest";
import {
  annotateMaviHunkLines,
  buildFilePatchFromMaviHunk,
  buildSplitRows,
  canMutateFileChange,
  extractHunkCopyText,
} from "./hunkPatch";
import type { MaviHunk } from "./types";

describe("canMutateFileChange", () => {
  it("disables mutations for SSH threads (root === null)", () => {
    const res = canMutateFileChange({ latestState: "applied" }, null);
    expect(res.allowed).toBe(false);
    expect(res.reason).toContain("SSH");
  });

  it.each(["proposed", "denied", "failed", "not_applied"] as const)(
    "disables mutations when latestState is %s",
    (latestState) => {
      const res = canMutateFileChange({ latestState }, "/repo");
      expect(res.allowed).toBe(false);
      expect(res.reason).toBeTruthy();
    },
  );

  it.each(["applied", "moved"] as const)(
    "allows mutations for local threads when latestState is %s",
    (latestState) => {
      const res = canMutateFileChange({ latestState }, "/repo");
      expect(res.allowed).toBe(true);
      expect(res.reason).toBeNull();
    },
  );
});

describe("buildFilePatchFromMaviHunk", () => {
  it("builds a FilePatch selecting additions and deletions in a numbered hunk", () => {
    const hunk: MaviHunk = {
      oldStart: 10,
      oldLines: 3,
      newStart: 10,
      newLines: 4,
      lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", "+const c = 4;", " return a + b;"],
    };
    const patch = buildFilePatchFromMaviHunk("src/math.ts", hunk);
    expect(patch).not.toBeNull();
    expect(patch!.old_path).toBe("src/math.ts");
    expect(patch!.new_path).toBe("src/math.ts");
    expect(patch!.hunks).toHaveLength(1);
    expect(patch!.hunks[0]!.header).toBe("@@ -10,3 +10,4 @@");
    expect(patch!.hunks[0]!.lines).toEqual([
      { line_type: "Context", old_line_no: 10, new_line_no: 10, content: "const a = 1;", is_selected: false },
      { line_type: "Deletion", old_line_no: 11, content: "const b = 2;", is_selected: true },
      { line_type: "Addition", new_line_no: 11, content: "const b = 3;", is_selected: true },
      { line_type: "Addition", new_line_no: 12, content: "const c = 4;", is_selected: true },
      { line_type: "Context", old_line_no: 12, new_line_no: 13, content: "return a + b;", is_selected: false },
    ]);
  });

  it("uses /dev/null for file creation hunks", () => {
    const hunk: MaviHunk = {
      oldStart: 0,
      oldLines: 0,
      newStart: 1,
      newLines: 1,
      lines: ["+export const x = 1;"],
    };
    const patch = buildFilePatchFromMaviHunk("src/new.ts", hunk);
    expect(patch?.old_path).toBe("/dev/null");
    expect(patch?.new_path).toBe("src/new.ts");
  });

  it("returns null for unnumbered proposed hunks or context-only hunks", () => {
    expect(
      buildFilePatchFromMaviHunk("src/a.ts", {
        oldStart: 0,
        oldLines: 1,
        newStart: 0,
        newLines: 1,
        lines: ["-old", "+new"],
      }),
    ).toBeNull();
    expect(
      buildFilePatchFromMaviHunk("src/a.ts", {
        oldStart: 1,
        oldLines: 1,
        newStart: 1,
        newLines: 1,
        lines: [" same"],
      }),
    ).toBeNull();
  });
});

describe("annotateMaviHunkLines & buildSplitRows", () => {
  it("computes intra-line word diffs for paired deletion/addition lines and builds split rows", () => {
    const hunk: MaviHunk = {
      oldStart: 18,
      oldLines: 3,
      newStart: 18,
      newLines: 4,
      lines: [
        " export function foo() {",
        "-  const x = oldCall();",
        "+  const x = newCall();",
        "+  return x;",
        " }",
      ],
    };
    const lines = annotateMaviHunkLines(hunk, true);
    expect(lines).toHaveLength(5);
    expect(lines[1]!.old).toBe(19);
    expect(lines[1]!.new).toBeNull();
    expect(lines[1]!.segments?.some((s) => s.kind === "Removed" && s.text.includes("oldCall"))).toBe(true);
    expect(lines[2]!.new).toBe(19);
    expect(lines[2]!.segments?.some((s) => s.kind === "Added" && s.text.includes("newCall"))).toBe(true);
    expect(lines[3]!.segments).toBeUndefined();

    const split = buildSplitRows(lines);
    expect(split).toHaveLength(4);
    expect(split[0]!.left?.sign).toBe(" ");
    expect(split[0]!.right?.sign).toBe(" ");
    expect(split[1]!.left?.sign).toBe("-");
    expect(split[1]!.right?.sign).toBe("+");
    expect(split[2]!.left).toBeNull();
    expect(split[2]!.right?.sign).toBe("+");
    expect(split[3]!.left?.sign).toBe(" ");
  });
});

describe("extractHunkCopyText", () => {
  it("extracts new-side code without diff markers and falls back to deletions for pure deletes", () => {
    expect(
      extractHunkCopyText({
        oldStart: 1,
        oldLines: 2,
        newStart: 1,
        newLines: 2,
        lines: [" header", "-old", "+new"],
      }),
    ).toBe("header\nnew");

    expect(
      extractHunkCopyText({
        oldStart: 1,
        oldLines: 2,
        newStart: 0,
        newLines: 0,
        lines: ["-gone1", "-gone2"],
      }),
    ).toBe("gone1\ngone2");
  });
});
