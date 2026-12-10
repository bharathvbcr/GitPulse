import { describe, expect, it } from "vitest";
import {
  applyRevertHunkToText,
  buildGitDiffModel,
  buildPatchForGitDiffHunk,
  computeLiveDraftHunks,
  extractGitDiffHunks,
} from "./gitDiffGutter";

const SAMPLE_UNSTAGED_DIFF = `diff --git a/src/app.ts b/src/app.ts
index 1111111..2222222 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,4 +1,5 @@
 const a = 1;
-const b = 2;
+const b = 20;
+const c = 3;
 const d = 4;
@@ -10,3 +11,2 @@
 function keep() {}
-function removed() {}
 function tail() {}
`;

const SAMPLE_STAGED_DIFF = `diff --git a/src/app.ts b/src/app.ts
index 0000000..1111111 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,2 +1,3 @@
 const a = 1;
+const stagedLine = true;
 const b = 2;
`;

describe("gitDiffGutter", () => {
  it("extracts added, modified, and deleted lines from unified diff hunks", () => {
    const { hunks } = extractGitDiffHunks(SAMPLE_UNSTAGED_DIFF, "unstaged");
    expect(hunks).toHaveLength(2);

    // First hunk: line 2 modified (del + add), line 3 added
    expect(hunks[0].kind).toBe("modified");
    expect(hunks[0].anchorLine).toBe(2);
    expect(hunks[0].affectedLines).toEqual([
      { line: 2, kind: "modified" },
      { line: 3, kind: "added" },
    ]);

    // Second hunk: pure deletion attaches to the following new-side line (12)
    expect(hunks[1].kind).toBe("deleted");
    expect(hunks[1].anchorLine).toBe(12);
    expect(hunks[1].affectedLines).toEqual([{ line: 12, kind: "deleted" }]);
  });

  it("merges staged and unstaged diffs and flags lines modified on both sides", () => {
    const model = buildGitDiffModel(SAMPLE_UNSTAGED_DIFF, SAMPLE_STAGED_DIFF);
    expect(model.hunks).toHaveLength(3);

    // Line 2 is staged (+const stagedLine) AND unstaged (modified)
    const line2 = model.lineMarkers.get(2);
    expect(line2).toBeDefined();
    expect(line2?.source).toBe("unstaged");
    expect(line2?.bothSides).toBe(true);
    expect(line2?.kind).toBe("modified");

    // Line 3 is unstaged added only
    expect(model.lineMarkers.get(3)?.source).toBe("unstaged");
    expect(model.lineMarkers.get(3)?.bothSides).toBe(false);
    expect(model.lineMarkers.get(3)?.kind).toBe("added");

    // Line 12 is unstaged deletion
    expect(model.lineMarkers.get(12)?.kind).toBe("deleted");
  });

  it("builds valid FilePatch payloads for selective hunk staging and unstaging", () => {
    const model = buildGitDiffModel(SAMPLE_UNSTAGED_DIFF, SAMPLE_STAGED_DIFF);
    const unstagedHunk = model.hunks.find((h) => h.source === "unstaged")!;
    const stagedHunk = model.hunks.find((h) => h.source === "staged")!;

    const stagePatch = buildPatchForGitDiffHunk(model, "src/app.ts", unstagedHunk);
    expect(stagePatch).not.toBeNull();
    expect(stagePatch?.new_path).toBe("src/app.ts");
    expect(stagePatch?.hunks.some((h) => h.lines.some((l) => l.is_selected))).toBe(true);

    const unstagePatch = buildPatchForGitDiffHunk(model, "src/app.ts", stagedHunk);
    expect(unstagePatch).not.toBeNull();
    expect(unstagePatch?.new_path).toBe("src/app.ts");
  });

  it("computes live draft hunks in real time when editing unsaved content", () => {
    const baseline = "line 1\nline 2\nline 3\n";
    const edited = "line 1\nline 2 edited\nline 2.5\nline 3\n";
    const live = computeLiveDraftHunks(baseline, edited);
    expect(live).toHaveLength(1);
    expect(live[0].live).toBe(true);
    expect(live[0].affectedLines).toEqual([
      { line: 2, kind: "modified" },
      { line: 3, kind: "added" },
    ]);
  });

  it("reverts a hunk cleanly in document text", () => {
    const current = "const a = 1;\nconst b = 20;\nconst c = 3;\nconst d = 4;";
    const { hunks } = extractGitDiffHunks(SAMPLE_UNSTAGED_DIFF, "unstaged");
    const reverted = applyRevertHunkToText(current, hunks[0]);
    expect(reverted).toBe("const a = 1;\nconst b = 2;\nconst d = 4;");
  });
});
