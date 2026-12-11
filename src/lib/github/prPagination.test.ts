import { describe, expect, it } from "vitest";
import {
  formatPrHeaderCount,
  formatRateBudgetLabel,
  formatResetCountdown,
  formatShowAllLabel,
  mergePullRequestPage,
} from "./prPagination";
import type { GitHubContext, PullRequestInfo } from "./types";

function makePr(number: number): PullRequestInfo {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    head_ref: `feat/pr-${number}`,
    base_ref: "main",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    ci_status: "success",
    created_at: "2026-12-10T00:00:00Z",
    updated_at: "2026-12-11T00:00:00Z",
    review_decision: "",
    first_review_at: "",
    is_cross_repository: false,
    head_owner: "alice",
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
    prs_total_count: 533,
    prs_next_cursor: "cursor-page-2",
    prs_error: null,
    rate_budget: {
      limit: 5000,
      remaining: 4820,
      reset_epoch_secs: 1_797_010_000,
      low_budget: false,
    },
    issues: [],
    issues_truncated: false,
    issues_error: null,
    workflow_runs: [],
    runs_truncated: false,
    runs_error: null,
    releases: [],
    releases_truncated: false,
    releases_error: null,
    warnings: [],
    error: null,
    ...overrides,
  };
}

describe("prPagination", () => {
  it("appends pages without duplicating PR numbers and clears truncation on the final page", () => {
    const initial = makeCtx();
    const { next: afterPage2, added: added2 } = mergePullRequestPage(initial, {
      items: [makePr(2), makePr(3), makePr(4)],
      total_count: 533,
      next_cursor: "cursor-page-3",
      truncated: true,
      rate_budget: { limit: 5000, remaining: 4819, low_budget: false },
    });
    expect(added2).toBe(2);
    expect(afterPage2.pull_requests.map((p) => p.number)).toEqual([1, 2, 3, 4]);
    expect(afterPage2.prs_truncated).toBe(true);
    expect(afterPage2.prs_next_cursor).toBe("cursor-page-3");
    expect(afterPage2.rate_budget?.remaining).toBe(4819);

    const { next: afterFinal, added: addedFinal } = mergePullRequestPage(afterPage2, {
      items: [makePr(5)],
      total_count: 5,
      next_cursor: null,
      truncated: false,
      rate_budget: { limit: 5000, remaining: 4818, low_budget: false },
    });
    expect(addedFinal).toBe(1);
    expect(afterFinal.pull_requests.map((p) => p.number)).toEqual([1, 2, 3, 4, 5]);
    expect(afterFinal.prs_truncated).toBe(false);
    expect(afterFinal.prs_next_cursor).toBeUndefined();
  });

  it("formats header counts for unfiltered and filtered views", () => {
    expect(formatPrHeaderCount(50, 50, 533, false)).toBe("50 of 533");
    expect(formatPrHeaderCount(50, 12, 533, true)).toBe("12 of 50 loaded (533 total)");
    expect(formatPrHeaderCount(50, 12, null, true)).toBe("12 of 50");
    expect(formatPrHeaderCount(10, 10, null, false)).toBeNull();
  });

  it("formats API budget telemetry and reset countdowns", () => {
    expect(
      formatRateBudgetLabel({ limit: 5000, remaining: 4820, low_budget: false }),
    ).toBe("API budget: 4,820 / 5,000 remaining");
    expect(formatRateBudgetLabel(null)).toBeNull();

    const nowMs = 1_797_000_000_000;
    expect(
      formatResetCountdown(
        { limit: 5000, remaining: 100, reset_epoch_secs: 1_797_000_045, low_budget: true },
        nowMs,
      ),
    ).toBe("resets in 45s");
    expect(
      formatResetCountdown(
        { limit: 5000, remaining: 100, reset_epoch_secs: 1_797_000_840, low_budget: true },
        nowMs,
      ),
    ).toBe("resets in 14m");
    expect(formatShowAllLabel(533)).toBe("Show all 533");
    expect(formatShowAllLabel(null)).toBe("Show all remaining");
  });
});
