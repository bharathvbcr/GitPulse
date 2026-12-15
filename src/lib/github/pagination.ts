import type { GitHubContext, GitHubSectionPage, WorkflowsReport } from "./types";

/**
 * Formats a compact section badge (`"30/85"`, `"30+"`, or `"12"`).
 * When a true total is known and exceeds the loaded slice (or the slice is truncated),
 * surface the real total rather than an ambiguous `"30+"`.
 */
export function formatSectionBadge(
  loaded: number,
  truncated?: boolean,
  total?: number | null,
): string {
  if (typeof total === "number" && Number.isFinite(total) && total >= loaded && (truncated || total > loaded)) {
    return `${loaded}/${total}`;
  }
  if (truncated) {
    return `${loaded}+`;
  }
  return `${loaded}`;
}

/**
 * Formats a human-readable count summary for truncated lists
 * (`"Showing 30 of 85"` when total is known, `"Showing 30+"` when only truncation is known).
 */
export function formatSectionSummary(
  loaded: number,
  truncated?: boolean,
  total?: number | null,
): string | null {
  if (typeof total === "number" && Number.isFinite(total) && total >= loaded && (truncated || total > loaded)) {
    return `Showing ${loaded} of ${total}`;
  }
  if (truncated) {
    return `Showing ${loaded}+`;
  }
  return null;
}

/**
 * Appends `incoming` items onto `existing`, preserving order and skipping items
 * whose key is already present.
 */
export function mergeUniqueByKey<T>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => string | number,
): T[] {
  const seen = new Set<string | number>();
  const merged: T[] = [];
  for (const item of existing) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  for (const item of incoming) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  return merged;
}

/**
 * Applies a paginated `GitHubSectionPage` response onto an existing `GitHubContext`,
 * deduplicating appended rows and updating truncation, total count, and next cursor.
 */
export function applyGitHubSectionPage(
  ctx: GitHubContext,
  page: GitHubSectionPage,
): GitHubContext {
  switch (page.section) {
    case "pull_requests":
      return {
        ...ctx,
        pull_requests: mergeUniqueByKey(
          ctx.pull_requests,
          page.pull_requests ?? [],
          (pr) => pr.number,
        ),
        prs_truncated: page.truncated,
        prs_total: page.total_count ?? ctx.prs_total,
        prs_next_cursor: page.next_cursor,
      };
    case "issues":
      return {
        ...ctx,
        issues: mergeUniqueByKey(ctx.issues, page.issues ?? [], (issue) => issue.number),
        issues_truncated: page.truncated,
        issues_total: page.total_count ?? ctx.issues_total,
        issues_next_cursor: page.next_cursor,
      };
    case "workflow_runs":
      return {
        ...ctx,
        workflow_runs: mergeUniqueByKey(
          ctx.workflow_runs,
          page.workflow_runs ?? [],
          (run) => run.id,
        ),
        runs_truncated: page.truncated,
        runs_total: page.total_count ?? ctx.runs_total,
        runs_next_cursor: page.next_cursor,
      };
    case "releases":
      return {
        ...ctx,
        releases: mergeUniqueByKey(ctx.releases, page.releases ?? [], (rel) => rel.tag_name),
        releases_truncated: page.truncated,
        releases_total: page.total_count ?? ctx.releases_total,
        releases_next_cursor: page.next_cursor,
      };
    default:
      return ctx;
  }
}

/**
 * Applies a paginated `workflows` `GitHubSectionPage` onto an existing `WorkflowsReport`.
 */
export function applyWorkflowsPage(
  report: WorkflowsReport,
  page: GitHubSectionPage,
): WorkflowsReport {
  if (page.section !== "workflows") return report;
  return {
    ...report,
    workflows: mergeUniqueByKey(
      report.workflows,
      page.workflows ?? [],
      (wf) => wf.id || wf.path,
    ),
    truncated: page.truncated,
    total_count: page.total_count ?? report.total_count,
    next_cursor: page.next_cursor,
  };
}
