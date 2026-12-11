/**
 * Pure presentation helpers for the bounded multi-page pull-request preview
 * in `GitHubPanel.svelte`.
 */

/** Number of pull-request rows rendered by default before expanding. */
export const PR_PREVIEW_ROWS = 50;

/**
 * Formats the header count beside "Open pull requests".
 *
 * Shows `shown of total` when collapsed or partially loaded (e.g. `50 of 533`,
 * `50 of 300`, `500 of 533`), `visible of total` when narrowed by a filter, or
 * the true total count when every open PR is on screen.
 */
export function prHeaderCount(
  shown: number,
  visible: number,
  loaded: number,
  totalCount: number | null | undefined,
  filterOn: boolean,
): string | null {
  if (loaded <= 0) return null;
  const trueTotal =
    typeof totalCount === "number" && Number.isFinite(totalCount) && totalCount >= loaded
      ? Math.trunc(totalCount)
      : loaded;
  if (filterOn) {
    return `${visible.toLocaleString()} of ${trueTotal.toLocaleString()}`;
  }
  if (shown < trueTotal) {
    return `${shown.toLocaleString()} of ${trueTotal.toLocaleString()}`;
  }
  return trueTotal.toLocaleString();
}

/**
 * Formats the partial-coverage notice shown below the pull-request list when
 * backend pagination stopped at the page ceiling or rate-budget guard.
 */
export function prTruncationNotice(
  loaded: number,
  totalCount: number | null | undefined,
): string {
  if (typeof totalCount === "number" && Number.isFinite(totalCount) && totalCount > loaded) {
    return `Loaded ${loaded.toLocaleString()} of ${Math.trunc(totalCount).toLocaleString()} open PRs. Fetching paused at the ${loaded.toLocaleString()}-item rate guard ceiling to protect forge API quota.`;
  }
  return `Showing ${loaded} pull requests; more open PRs exist. Fetching paused at the rate guard ceiling to protect forge API quota.`;
}
