import type { ForgeRateBudget, GitHubContext, PullRequestInfo, PullRequestsPage } from "./types";

export const DEFAULT_PR_PAGE_SIZE = 50;

/**
 * Merges a newly fetched page of open pull requests into the current `GitHubContext`,
 * deduplicating by `pr.number` while preserving order and updating pagination/budget fields.
 */
export function mergePullRequestPage(
  ctx: GitHubContext,
  page: PullRequestsPage,
): { next: GitHubContext; added: number } {
  const seen = new Set(ctx.pull_requests.map((pr) => pr.number));
  const appended: PullRequestInfo[] = [];
  for (const pr of page.items) {
    if (!seen.has(pr.number)) {
      seen.add(pr.number);
      appended.push(pr);
    }
  }
  const mergedPrs = appended.length > 0 ? [...ctx.pull_requests, ...appended] : ctx.pull_requests;
  const totalCount =
    page.total_count != null
      ? Math.max(page.total_count, mergedPrs.length)
      : ctx.prs_total_count;

  const nextCursor = page.next_cursor ?? undefined;
  const truncated = Boolean(page.truncated && nextCursor);

  return {
    added: appended.length,
    next: {
      ...ctx,
      pull_requests: mergedPrs,
      prs_truncated: truncated,
      prs_total_count: totalCount,
      prs_next_cursor: nextCursor,
      rate_budget: page.rate_budget ?? ctx.rate_budget,
    },
  };
}

/**
 * Formats the Open pull requests header count.
 * - Unfiltered with known total: `50 of 533`
 * - Filtered with known total: `12 of 50 loaded (533 total)`
 * - Filtered without total: `12 of 50`
 * - Unfiltered without total: `null` (omit redundant count)
 */
export function formatPrHeaderCount(
  loadedCount: number,
  visibleCount: number,
  totalCount: number | null | undefined,
  filterOn: boolean,
): string | null {
  if (filterOn) {
    if (totalCount != null && totalCount > loadedCount) {
      return `${visibleCount} of ${loadedCount} loaded (${totalCount} total)`;
    }
    return `${visibleCount} of ${loadedCount}`;
  }
  if (totalCount != null && totalCount > 0) {
    return `${loadedCount} of ${totalCount}`;
  }
  return null;
}

/**
 * Formats remaining API quota as `API budget: 4,820 / 5,000 remaining`.
 */
export function formatRateBudgetLabel(budget: ForgeRateBudget | null | undefined): string | null {
  if (!budget || budget.limit <= 0) return null;
  const remaining = budget.remaining.toLocaleString("en-US");
  const limit = budget.limit.toLocaleString("en-US");
  return `API budget: ${remaining} / ${limit} remaining`;
}

/**
 * Formats a calm reset countdown string from a `ForgeRateBudget` (e.g. `resets in 14m`).
 */
export function formatResetCountdown(
  budget: ForgeRateBudget | null | undefined,
  nowMs = Date.now(),
): string | null {
  if (!budget) return null;
  let resetMs: number | null = null;
  if (budget.reset_epoch_secs != null && budget.reset_epoch_secs > 0) {
    resetMs = budget.reset_epoch_secs * 1000;
  } else if (budget.reset_at) {
    const parsed = Date.parse(budget.reset_at);
    if (Number.isFinite(parsed)) resetMs = parsed;
  }
  if (resetMs === null) return null;
  const diffSecs = Math.max(0, Math.ceil((resetMs - nowMs) / 1000));
  if (diffSecs <= 0) return "resets momentarily";
  if (diffSecs < 60) return `resets in ${diffSecs}s`;
  const mins = Math.ceil(diffSecs / 60);
  if (mins < 60) return `resets in ${mins}m`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins > 0 ? `resets in ${hours}h ${remMins}m` : `resets in ${hours}h`;
}

/**
 * Label for the `Show all N` action button.
 */
export function formatShowAllLabel(totalCount: number | null | undefined): string {
  if (totalCount != null && totalCount > 0) {
    return `Show all ${totalCount}`;
  }
  return "Show all remaining";
}
