import { describe, expect, it } from "vitest";
import {
  buildReviewCommentIndex,
  commentLineKey,
  MAX_INDEXED_COMMENT_RANGE,
} from "./commentIndex";
import type { ReviewComment } from "./reviewComments";

function makeComment(overrides: Partial<ReviewComment> & { id: string }): ReviewComment {
  return {
    scopeKey: "pr:/repo:1880:abc",
    filePath: "src/app.ts",
    startLine: 10,
    endLine: 10,
    side: "new",
    snippet: "+const x = 1;",
    note: "Check null handling",
    createdAt: 1,
    ...overrides,
  };
}

describe("buildReviewCommentIndex", () => {
  it("provides O(1) lookups by file, side, and line number including ranges", () => {
    const c1 = makeComment({ id: "c1", filePath: "src/a.ts", startLine: 10, endLine: 12, side: "new" });
    const c2 = makeComment({ id: "c2", filePath: "src/a.ts", startLine: 11, endLine: 11, side: "new" });
    const c3 = makeComment({ id: "c3", filePath: "src/a.ts", startLine: 11, endLine: 11, side: "old" });
    const c4 = makeComment({ id: "c4", filePath: "src/b.ts", startLine: 5, endLine: 5, side: "ctx" });

    const index = buildReviewCommentIndex([c1, c2, c3, c4]);
    expect(index.total).toBe(4);
    expect(index.countForFile("src/a.ts")).toBe(3);
    expect(index.countForFile("src/b.ts")).toBe(1);
    expect(index.countForFile("src/missing.ts")).toBe(0);

    expect(index.forLine("src/a.ts", "new", 10)).toEqual([c1]);
    expect(index.forLine("src/a.ts", "new", 11)).toEqual([c1, c2]);
    expect(index.countForLine("src/a.ts", "new", 11)).toBe(2);
    expect(index.forLine("src/a.ts", "old", 11)).toEqual([c3]);
    expect(index.forLine("src/a.ts", "new", 12)).toEqual([c1]);
    expect(index.forLine("src/a.ts", "new", 13)).toEqual([]);
    expect(index.forLine("src/b.ts", "ctx", 5)).toEqual([c4]);
    expect(index.byLine.has(commentLineKey("src/a.ts", "new", 11))).toBe(true);
  });

  it("caps pathological multi-line ranges to MAX_INDEXED_COMMENT_RANGE", () => {
    const huge = makeComment({ id: "huge", startLine: 1, endLine: 1_000_000, side: "new" });
    const index = buildReviewCommentIndex([huge]);
    expect(index.byLine.size).toBe(MAX_INDEXED_COMMENT_RANGE);
    expect(index.countForLine("src/app.ts", "new", MAX_INDEXED_COMMENT_RANGE)).toBe(1);
    expect(index.countForLine("src/app.ts", "new", MAX_INDEXED_COMMENT_RANGE + 1)).toBe(0);
  });
});
