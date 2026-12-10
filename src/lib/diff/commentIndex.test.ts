import { describe, expect, it } from "vitest";
import {
  buildCommentIndex,
  EMPTY_COMMENT_INDEX,
  lookupFileCommentCount,
  lookupLineComments,
} from "./commentIndex";
import type { ReviewComment } from "./reviewComments";

function makeComment(overrides: Partial<ReviewComment> & { id: string }): ReviewComment {
  return {
    scopeKey: "pr:/repo:1:abc",
    filePath: "src/app.ts",
    startLine: 10,
    endLine: 10,
    side: "new",
    snippet: "+ const x = 1;",
    note: "Check this",
    createdAt: 1,
    ...overrides,
  };
}

describe("commentIndex", () => {
  it("returns empty index and zero counts for no comments", () => {
    const idx = buildCommentIndex([]);
    expect(idx).toBe(EMPTY_COMMENT_INDEX);
    expect(lookupFileCommentCount(idx, "src/app.ts")).toBe(0);
    expect(lookupLineComments(idx, "src/app.ts", 10, "new")).toHaveLength(0);
  });

  it("indexes single-line and multi-line range comments by file, side, and line in O(1)", () => {
    const comments: ReviewComment[] = [
      makeComment({ id: "c1", filePath: "src/a.ts", startLine: 5, endLine: 7, side: "new" }),
      makeComment({ id: "c2", filePath: "src/a.ts", startLine: 6, endLine: 6, side: "new" }),
      makeComment({ id: "c3", filePath: "src/a.ts", startLine: 6, endLine: 6, side: "old" }),
      makeComment({ id: "c4", filePath: "src/b.ts", startLine: 1, endLine: 1, side: "ctx" }),
    ];

    const idx = buildCommentIndex(comments);
    expect(idx.total).toBe(4);
    expect(lookupFileCommentCount(idx, "src/a.ts")).toBe(3);
    expect(lookupFileCommentCount(idx, "src/b.ts")).toBe(1);
    expect(lookupFileCommentCount(idx, "src/missing.ts")).toBe(0);

    expect(lookupLineComments(idx, "src/a.ts", 5, "new").map((c) => c.id)).toEqual(["c1"]);
    expect(lookupLineComments(idx, "src/a.ts", 6, "new").map((c) => c.id)).toEqual(["c1", "c2"]);
    expect(lookupLineComments(idx, "src/a.ts", 6, "old").map((c) => c.id)).toEqual(["c3"]);
    expect(lookupLineComments(idx, "src/a.ts", 8, "new")).toEqual([]);
    expect(lookupLineComments(idx, "src/b.ts", 1, "ctx").map((c) => c.id)).toEqual(["c4"]);
  });

  it("scales independently of total comment count during line lookups", () => {
    const comments: ReviewComment[] = Array.from({ length: 5_000 }, (_, i) =>
      makeComment({
        id: `c-${i}`,
        filePath: `src/file_${i % 100}.ts`,
        startLine: (i % 500) + 1,
        endLine: (i % 500) + 1,
        side: i % 2 === 0 ? "new" : "old",
      }),
    );

    const idx = buildCommentIndex(comments);
    expect(lookupFileCommentCount(idx, "src/file_42.ts")).toBe(50);

    const started = performance.now();
    let hits = 0;
    for (let line = 1; line <= 20_000; line += 1) {
      hits += lookupLineComments(idx, "src/file_42.ts", (line % 500) + 1, "new").length;
    }
    expect(hits).toBeGreaterThan(0);
    expect(performance.now() - started).toBeLessThan(200);
  });
});
