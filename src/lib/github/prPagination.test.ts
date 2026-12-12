import { describe, expect, it } from "vitest";
import {
  applyPullRequestsPage,
  formatPrTotalLabel,
  mergePullRequestItems,
} from "./prPagination";
import type { GitHubContext, PullRequestInfo } from "./types";

function makePr(number: number, title = `PR #${number}`): PullRequestInfo {
  return {
    number,
    title,
    state: "OPEN",
    head_ref: `feat/${number}`,
    base_ref: "main",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    ci_status: "success",
    created_at: "2026-03-01T00:00:00Z",
    updated_at: "2026-03-01T01:00:00Z",
    review_decision: "",
    first_review_at: "",
  };
}

function makeCtx(overrides: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true,
    cli_present: true,
    host: "github.com",
    owner: "acme",
    repo: "repo",
    html_url: "https://github.com/acme/repo",
    pull_requests: [makePr(1), makePr(2)],
    prs_truncated: true,
    prs_total_count: 4,
    prs_next_cursor: "cursor-1",
    prs_error: null,
    issues: [],
    issues_truncated: false,
    issues_error: null,
    workflow_runs: [],
    runs_error: null,
    runs_truncated: false,
    releases: [],
    releases_truncated: false,
    releases_error: null,
    warnings: [],
    error: null,
    ...overrides,
  };
}

describe("prPagination", () => {
  it("deduplicates overlapping rows by number while preserving order", () => {
    const merged = mergePullRequestItems(
      [makePr(10, "Old title"), makePr(9)],
      [makePr(10, "Updated title"), makePr(8), makePr(7)],
    );
    expect(merged.map((pr) => pr.number)).toEqual([10, 9, 8, 7]);
    expect(merged[0].title).toBe("Updated title");
  });

  it("clears prs_truncated and cursor when the last page finishes", () => {
    const ctx = makeCtx();
    const updated = applyPullRequestsPage(ctx, {
      items: [makePr(2, "PR #2 refreshed"), makePr(3), makePr(4)],
      total_count: 4,
      has_next_page: false,
    });
    expect(updated.pull_requests.map((pr) => pr.number)).toEqual([1, 2, 3, 4]);
    expect(updated.prs_truncated).toBe(false);
    expect(updated.prs_next_cursor).toBeUndefined();
    expect(updated.prs_total_count).toBe(4);
  });

  it("formats real totals, unknown truncated totals as N+, and exact loaded counts", () => {
    expect(formatPrTotalLabel(50, 142, true)).toBe("142");
    expect(formatPrTotalLabel(50, undefined, true)).toBe("50+");
    expect(formatPrTotalLabel(50, null, true)).toBe("50+");
    expect(formatPrTotalLabel(12, undefined, false)).toBe("12");
  });
});
