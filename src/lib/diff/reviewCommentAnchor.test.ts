import { describe, expect, it } from "vitest";
import {
  commentsForAnchoredLine,
  composerTargetFromLine,
  composerTargetFromSelection,
  countReviewCommentsByFile,
  formatAnchorRange,
  maviReviewScopeKey,
} from "./reviewCommentAnchor";
import type { ReviewComment } from "./reviewComments";

const sampleComments: ReviewComment[] = [
  {
    id: "c1",
    scopeKey: "mavi:t1",
    filePath: "src/a.ts",
    startLine: 10,
    endLine: 12,
    side: "new",
    snippet: "+ const a = 1;",
    note: "Rename variable.",
    createdAt: 1,
  },
  {
    id: "c2",
    scopeKey: "mavi:t1",
    filePath: "src/a.ts",
    startLine: 20,
    endLine: 20,
    side: "old",
    snippet: "- oldCall();",
    note: "Keep legacy path.",
    createdAt: 2,
  },
  {
    id: "c3",
    scopeKey: "mavi:t1",
    filePath: "src/b.ts",
    startLine: 5,
    endLine: 5,
    side: "new",
    snippet: "+ return null;",
    note: "Avoid null return.",
    createdAt: 3,
  },
];

describe("reviewCommentAnchor helpers", () => {
  it("builds stable Mavi scope keys and counts comments by file", () => {
    expect(maviReviewScopeKey("thread-123")).toBe("mavi:thread-123");
    const counts = countReviewCommentsByFile(sampleComments);
    expect(counts.get("src/a.ts")).toBe(2);
    expect(counts.get("src/b.ts")).toBe(1);
    expect(counts.get("src/c.ts")).toBeUndefined();
  });

  it("matches comments covering an anchored file, line, and side", () => {
    expect(commentsForAnchoredLine(sampleComments, "src/a.ts", 11, "new")).toHaveLength(1);
    expect(commentsForAnchoredLine(sampleComments, "src/a.ts", 11, "old")).toHaveLength(0);
    expect(commentsForAnchoredLine(sampleComments, "src/a.ts", 20, "old")).toHaveLength(1);
    expect(commentsForAnchoredLine(sampleComments, "src/a.ts", 0, "new")).toHaveLength(0);
  });

  it("builds single-line and multi-line selection composer targets", () => {
    const single = composerTargetFromLine({
      filePath: "src/a.ts",
      lineNumber: 7,
      side: "new",
      snippet: "+ x",
    });
    expect(single).toEqual({
      filePath: "src/a.ts",
      startLine: 7,
      endLine: 7,
      side: "new",
      snippet: "+ x",
    });
    expect(formatAnchorRange(single)).toBe("src/a.ts:7");

    const multi = composerTargetFromSelection([
      { filePath: "src/a.ts", lineNumber: 10, side: "new", snippet: "+ a" },
      { filePath: "src/a.ts", lineNumber: 12, side: "new", snippet: "+ b" },
      { filePath: "src/b.ts", lineNumber: 1, side: "new", snippet: "+ ignored" },
    ]);
    expect(multi).toEqual({
      filePath: "src/a.ts",
      startLine: 10,
      endLine: 12,
      side: "new",
      snippet: "+ a\n+ b",
    });
    expect(formatAnchorRange(multi!)).toBe("src/a.ts:10-12");
    expect(composerTargetFromSelection([])).toBeNull();
  });
});
