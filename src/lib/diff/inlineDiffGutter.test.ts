import { describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "./wordDiff";
import { buildFilePatchFromLines } from "./patchBuilder";
import { buildInlineDiffModel, findAdjacentHunk } from "./inlineDiffGutter";

describe("buildInlineDiffModel", () => {
  it("classifies added, modified, and pure-deleted gutter markers accurately", () => {
    const raw = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,4 +1,5 @@",
      " const a = 1;",
      "+const added = 2;",
      " const b = 3;",
      "-const oldVal = 4;",
      "+const newVal = 40;",
      " const c = 5;",
      "@@ -10,4 +11,2 @@",
      " const keep = 10;",
      "-const gone1 = 11;",
      "-const gone2 = 12;",
      " const after = 13;",
    ].join("\n");

    const parsed = parseUnifiedDiff(raw);
    const model = buildInlineDiffModel(parsed, []);

    expect(model.hunks).toHaveLength(2);
    expect(model.totalAdded).toBe(2);
    expect(model.totalDeleted).toBe(3);

    // Pure addition at line 2
    expect(model.markersByLine.get(2)).toMatchObject({
      kind: "add",
      source: "unstaged",
      hasUnstaged: true,
      hasStaged: false,
    });
    // Context line 3 has no marker
    expect(model.markersByLine.get(3)).toBeUndefined();
    // Modified line 4 (del + add block)
    expect(model.markersByLine.get(4)).toMatchObject({
      kind: "modify",
      source: "unstaged",
      deletedCount: 1,
    });
    // Pure deletion anchored at line 12 (the line right after keep=10 at line 11)
    expect(model.markersByLine.get(12)).toMatchObject({
      kind: "delete",
      source: "unstaged",
      deletedCount: 2,
    });

    // Can build a valid selective patch from hunk changeIndices
    const patch = buildFilePatchFromLines(parsed, "src/app.ts", new Set(model.hunks[0].changeIndices));
    expect(patch).not.toBeNull();
    expect(patch?.new_path).toBe("src/app.ts");
  });

  it("distinguishes staged vs unstaged hunks and tracks overlapping lines", () => {
    const stagedRaw = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -1,2 +1,3 @@",
      " line1",
      "+stagedLine",
      " line2",
    ].join("\n");

    const unstagedRaw = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -1,3 +1,3 @@",
      " line1",
      "-stagedLine",
      "+stagedLineEdited",
      " line2",
      "@@ -8,2 +8,3 @@",
      " tail1",
      "+unstagedOnly",
      " tail2",
    ].join("\n");

    const model = buildInlineDiffModel(parseUnifiedDiff(unstagedRaw), parseUnifiedDiff(stagedRaw));

    expect(model.hunks.map((h) => `${h.source}@${h.anchorLine}`)).toEqual([
      "unstaged@2",
      "staged@2",
      "unstaged@9",
    ]);

    // Overlapping line 2 keeps unstaged primary while remembering staged hunk
    expect(model.markersByLine.get(2)).toMatchObject({
      kind: "modify",
      source: "unstaged",
      hasUnstaged: true,
      hasStaged: true,
      unstagedHunkId: "unstaged:0",
      stagedHunkId: "staged:0",
    });

    // Unstaged-only line 9
    expect(model.markersByLine.get(9)).toMatchObject({
      kind: "add",
      source: "unstaged",
      hasUnstaged: true,
      hasStaged: false,
    });
  });

  it("navigates to next and previous hunks with wrap-around", () => {
    const raw = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -2,1 +2,2 @@",
      " a",
      "+b",
      "@@ -20,1 +21,2 @@",
      " c",
      "+d",
    ].join("\n");

    const model = buildInlineDiffModel(parseUnifiedDiff(raw), []);
    const first = model.hunks[0];
    const second = model.hunks[1];

    expect(findAdjacentHunk(model.hunks, null, 1, 1)?.id).toBe(first.id);
    expect(findAdjacentHunk(model.hunks, first.id, first.anchorLine, 1)?.id).toBe(second.id);
    expect(findAdjacentHunk(model.hunks, second.id, second.anchorLine, 1)?.id).toBe(first.id);
    expect(findAdjacentHunk(model.hunks, first.id, first.anchorLine, -1)?.id).toBe(second.id);
  });
});
