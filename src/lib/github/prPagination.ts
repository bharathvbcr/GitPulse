import type { GitHubContext, PullRequestInfo, PullRequestsPage } from "./types";

/**
 * Upper bound on sequential pages fetched by "Show all" in one click,
 * preventing unbounded loops on repositories with thousands of open PRs.
 */
export const MAX_SHOW_ALL_PAGES = 20;

/**
 * Merges a newly fetched page of pull requests into an existing list,
 * deduplicating by PR `number` so concurrent updates shifting rows across
 * page boundaries never create duplicate rows.
 */
export function mergePullRequestItems(
  existing: readonly PullRequestInfo[],
  incoming: readonly PullRequestInfo[],
): PullRequestInfo[] {
  if (incoming.length === 0) return [...existing];
  const merged = [...existing];
  const indexByNumber = new Map<number, number>();
  for (let i = 0; i < merged.length; i += 1) {
    indexByNumber.set(merged[i].number, i);
  }
  for (const pr of incoming) {
    const existingIndex = indexByNumber.get(pr.number);
    if (existingIndex === undefined) {
      indexByNumber.set(pr.number, merged.length);
      merged.push(pr);
    } else {
      merged[existingIndex] = pr;
    }
  }
  return merged;
}

/**
 * Applies a fetched `PullRequestsPage` onto an existing `GitHubContext`.
 */
export function applyPullRequestsPage(
  ctx: GitHubContext,
  page: PullRequestsPage,
): GitHubContext {
  const pull_requests = mergePullRequestItems(ctx.pull_requests, page.items);
  const prs_total_count = page.total_count ?? ctx.prs_total_count;
  const prs_truncated = page.has_next_page;
  const prs_next_cursor = page.has_next_page ? page.next_cursor : undefined;
  return {
    ...ctx,
    pull_requests,
    prs_truncated,
    prs_total_count,
    prs_next_cursor,
  };
}

/**
 * Human-readable total label for open pull requests.
 *
 * When a forge omits the total count on a paginated list (for example GitLab
 * on projects with more than 10,000 merge requests), renders `${loaded}+`.
 */
export function formatPrTotalLabel(
  loadedCount: number,
  totalCount: number | null | undefined,
  truncated: boolean | undefined,
): string {
  if (typeof totalCount === "number" && Number.isFinite(totalCount) && totalCount >= 0) {
    return String(totalCount);
  }
  if (truncated) {
    return `${loadedCount}+`;
  }
  return String(loadedCount);
}
