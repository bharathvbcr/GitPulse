import { describe, expect, it } from "vitest";
import { PR_PREVIEW_ROWS, prHeaderCount, prTruncationNotice } from "./prPagination";

describe("prPagination helpers", () => {
  it("defaults the collapsed PR preview to 50 rows", () => {
    expect(PR_PREVIEW_ROWS).toBe(50);
  });

  it("formats header count for collapsed, expanded, filtered, and capped lists", () => {
    expect(prHeaderCount(0, 0, 0, 0, false)).toBeNull();
    // 300 open PRs, collapsed to 50
    expect(prHeaderCount(50, 300, 300, 300, false)).toBe("50 of 300");
    // 300 open PRs, expanded
    expect(prHeaderCount(300, 300, 300, 300, false)).toBe("300");
    // 533 open PRs, 500 loaded, collapsed to 50
    expect(prHeaderCount(50, 500, 500, 533, false)).toBe("50 of 533");
    // 533 open PRs, 500 loaded, expanded
    expect(prHeaderCount(500, 500, 500, 533, false)).toBe("500 of 533");
    // Filtered to 12 matching PRs out of 533 total
    expect(prHeaderCount(12, 12, 500, 533, true)).toBe("12 of 533");
    // Small repo with 5 PRs and no total_count
    expect(prHeaderCount(5, 5, 5, undefined, false)).toBe("5");
  });

  it("formats the partial-coverage notice with and without exact total count", () => {
    expect(prTruncationNotice(500, 533)).toBe(
      "Loaded 500 of 533 open PRs. Fetching paused at the 500-item rate guard ceiling to protect forge API quota.",
    );
    expect(prTruncationNotice(5, undefined)).toContain(
      "Showing 5 pull requests; more open PRs exist.",
    );
  });
});
