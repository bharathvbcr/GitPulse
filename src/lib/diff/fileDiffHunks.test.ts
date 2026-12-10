import { describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "./wordDiff";
import { buildFilePatchForHunk } from "./patchBuilder";
import { extractDiffDrawerHunks } from "./fileDiffHunks";

const SAMPLE_DIFF = [
  "diff --git a/src/app.ts b/src/app.ts",
  "index 1111111..2222222 100644",
  "--- a/src/app.ts",
  "+++ b/src/app.ts",
  "@@ -10,4 +10,5 @@ function greet()",
  " const a = 1;",
  "-const b = 2;",
  "+const b = 20;",
  "+const c = 30;",
  " return a + b;",
  "@@ -42,3 +43,2 @@ function cleanup()",
  " doWork();",
  "-oldCleanup();",
  " done();",
].join("\n");

describe("extractDiffDrawerHunks", () => {
  it("groups unified diff lines into hunk cards with reveal targets and counts", () => {
    const parsed = parseUnifiedDiff(SAMPLE_DIFF);
    const hunks = extractDiffDrawerHunks(parsed);

    expect(hunks).toHaveLength(2);

    expect(hunks[0]).toMatchObject({
      contextHeading: "function greet()",
      oldStart: 10,
      newStart: 10,
      revealLine: 11, // first added line in the new file
      additions: 2,
      deletions: 1,
    });
    expect(hunks[0].lines).toHaveLength(5);

    expect(hunks[1]).toMatchObject({
      contextHeading: "function cleanup()",
      oldStart: 42,
      newStart: 43,
      revealLine: 43, // pure deletion falls back to newStart
      additions: 0,
      deletions: 1,
    });
    expect(hunks[1].lines).toHaveLength(3);
  });

  it("preserves headerIndex compatible with buildFilePatchForHunk", () => {
    const parsed = parseUnifiedDiff(SAMPLE_DIFF);
    const hunks = extractDiffDrawerHunks(parsed);

    const firstPatch = buildFilePatchForHunk(parsed, "src/app.ts", hunks[0].headerIndex);
    expect(firstPatch).not.toBeNull();
    expect(firstPatch?.old_path).toBe("src/app.ts");
    expect(firstPatch?.new_path).toBe("src/app.ts");
    expect(
      firstPatch?.hunks[0].lines.filter((l) => l.is_selected).map((l) => l.content),
    ).toEqual(["const b = 2;", "const b = 20;", "const c = 30;"]);
    expect(firstPatch?.hunks[1].lines.every((l) => !l.is_selected)).toBe(true);

    const secondPatch = buildFilePatchForHunk(parsed, "src/app.ts", hunks[1].headerIndex);
    expect(secondPatch).not.toBeNull();
    expect(secondPatch?.hunks[0].lines.every((l) => !l.is_selected)).toBe(true);
    expect(
      secondPatch?.hunks[1].lines.filter((l) => l.is_selected).map((l) => l.content),
    ).toEqual(["oldCleanup();"]);
  });

  it("returns an empty array for empty or header-only diffs", () => {
    expect(extractDiffDrawerHunks(parseUnifiedDiff(""))).toEqual([]);
    expect(
      extractDiffDrawerHunks(
        parseUnifiedDiff("diff --git a/bin.png b/bin.png\nBinary files a/bin.png and b/bin.png differ\n"),
      ),
    ).toEqual([]);
  });
});
