import { describe, expect, it } from "vitest";
import { buildRevertHunkPatch, maviHunkToDiffLines } from "./reviewModel";
import type { MaviHunk } from "./types";

describe("mavi reviewModel", () => {
  const hunk: MaviHunk = {
    oldStart: 10,
    oldLines: 3,
    newStart: 10,
    newLines: 4,
    lines: [" ctx1", "-oldLine", "+newLine1", "+newLine2", " ctx2"],
  };

  it("converts numbered MaviHunks to AnnotatedDiffLine entries", () => {
    const lines = maviHunkToDiffLines(hunk, true);
    expect(lines).toEqual([
      { type: "ctx", content: "ctx1", oldNo: 10, newNo: 10 },
      { type: "del", content: "oldLine", oldNo: 11, newNo: undefined },
      { type: "add", content: "newLine1", oldNo: undefined, newNo: 11 },
      { type: "add", content: "newLine2", oldNo: undefined, newNo: 12 },
      { type: "ctx", content: "ctx2", oldNo: 12, newNo: 13 },
    ]);
  });

  it("omits line numbers for proposed unnumbered hunks", () => {
    const lines = maviHunkToDiffLines(hunk, false);
    expect(lines.every((l) => l.oldNo === undefined && l.newNo === undefined)).toBe(true);
  });

  it("builds a FilePatch with all additions and deletions selected for hunk revert", () => {
    const patch = buildRevertHunkPatch("src/app.ts", hunk);
    expect(patch).not.toBeNull();
    expect(patch!.old_path).toBe("src/app.ts");
    expect(patch!.new_path).toBe("src/app.ts");
    expect(patch!.hunks).toHaveLength(1);
    expect(patch!.hunks[0]!.lines.map((l) => [l.line_type, l.is_selected, l.content])).toEqual([
      ["Context", false, "ctx1"],
      ["Deletion", true, "oldLine"],
      ["Addition", true, "newLine1"],
      ["Addition", true, "newLine2"],
      ["Context", false, "ctx2"],
    ]);
  });

  it("swaps old and new hunk coordinates so reverse patch targets current worktree lines", () => {
    const shiftedHunk: MaviHunk = {
      oldStart: 10,
      oldLines: 3,
      newStart: 25,
      newLines: 4,
      lines: [" ctx1", "-oldLine", "+newLine1", "+newLine2", " ctx2"],
    };
    const patch = buildRevertHunkPatch("src/app.ts", shiftedHunk);
    expect(patch).not.toBeNull();
    expect(patch!.hunks[0]!.old_start).toBe(25);
    expect(patch!.hunks[0]!.old_lines).toBe(4);
    expect(patch!.hunks[0]!.new_start).toBe(10);
    expect(patch!.hunks[0]!.new_lines).toBe(3);
    expect(patch!.hunks[0]!.header).toBe("@@ -25,4 +10,3 @@");
  });

  it("returns null when a hunk has no additions or deletions", () => {
    const contextOnly: MaviHunk = {
      oldStart: 1,
      oldLines: 1,
      newStart: 1,
      newLines: 1,
      lines: [" unchanged"],
    };
    expect(buildRevertHunkPatch("src/app.ts", contextOnly)).toBeNull();
  });
});
