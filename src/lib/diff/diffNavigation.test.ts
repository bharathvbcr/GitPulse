import { describe, expect, it } from "vitest";
import { buildOutline } from "./outline";
import { findDiffLineIndex } from "./diffNavigation";
import type { AnnotatedDiffLine } from "./wordDiff";

const SAMPLE_LINES: AnnotatedDiffLine[] = [
  { type: "meta", content: "diff --git a/src/auth.rs b/src/auth.rs" },
  { type: "meta", content: "--- a/src/auth.rs" },
  { type: "meta", content: "+++ b/src/auth.rs" },
  { type: "hdr", content: "@@ -40,3 +40,4 @@ fn verify()" },
  { type: "ctx", content: " let now = clock();", oldNo: 40, newNo: 40 },
  { type: "del", content: "-return true;", oldNo: 41 },
  { type: "add", content: "+if token.expired(now) { return false; }", newNo: 41 },
  { type: "add", content: "+return true;", newNo: 42 },
  { type: "meta", content: "diff --git a/src/main.rs b/src/main.rs" },
  { type: "hdr", content: "@@ -86,2 +86,2 @@ fn main()" },
  { type: "ctx", content: " run();", oldNo: 86, newNo: 86 },
  { type: "add", content: "+finish();", newNo: 87 },
];

describe("findDiffLineIndex", () => {
  const outline = buildOutline(SAMPLE_LINES);

  it("matches exact newNo inside the target file section", () => {
    expect(findDiffLineIndex(SAMPLE_LINES, outline, { filePath: "src/auth.rs", line: 42 })).toBe(7);
    expect(findDiffLineIndex(SAMPLE_LINES, outline, { filePath: "b/src/main.rs", line: 87 })).toBe(11);
  });

  it("falls back to nearest line when exact line is outside hunk", () => {
    expect(findDiffLineIndex(SAMPLE_LINES, outline, { filePath: "src/auth.rs", line: 44 })).toBe(7);
  });

  it("returns null when the file is not present in the diff", () => {
    expect(findDiffLineIndex(SAMPLE_LINES, outline, { filePath: "src/missing.rs", line: 10 })).toBeNull();
  });
});
