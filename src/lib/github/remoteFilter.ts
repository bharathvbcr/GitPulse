/**
 * Narrowing the Remote page's lists.
 *
 * The page shows five listings at once and offered no way to reach into any of
 * them: a repository with thirty open pull requests rendered thirty cards and
 * the reader scrolled. The counts that mattered — how many are waiting on a
 * review, how many are red — were computed for the velocity strip and then
 * not connected to anything.
 *
 * Pure functions over the payload, so the facets and the counts beside them
 * can never disagree: both call the same predicate.
 */

import type { IssueInfo, ReleaseInfo } from "../ops/model";
import type { PullRequestInfo, WorkflowRunInfo } from "./types";
import { isAwaitingFirstReview } from "./prVelocity";

/** Which subset of the open pull requests is on screen. */
export type PrFacet = "all" | "awaitingReview" | "failing" | "drafts";

export const PR_FACETS: readonly PrFacet[] = [
  "all",
  "awaitingReview",
  "failing",
  "drafts",
] as const;

export const PR_FACET_LABELS: Readonly<Record<PrFacet, string>> = {
  all: "All",
  awaitingReview: "Awaiting review",
  failing: "Failing",
  drafts: "Drafts",
};

/**
 * True when a pull request's checks came back red.
 *
 * `ci_status` also carries the in-flight and the never-ran states, and neither
 * is a failure: colouring "pending" as failing would send a reader to fix a
 * pipeline that has not finished, and folding an empty status into "passing"
 * would hide a repository whose checks never start.
 */
export function prIsFailing(pr: Pick<PullRequestInfo, "ci_status">): boolean {
  const status = pr.ci_status.trim().toLowerCase();
  return status === "failure" || status === "failing" || status === "error" || status === "timed_out";
}

/** True when `pr` belongs to `facet`. */
export function prInFacet(pr: PullRequestInfo, facet: PrFacet): boolean {
  switch (facet) {
    case "all":
      return true;
    case "awaitingReview":
      return isAwaitingFirstReview(pr);
    case "failing":
      return prIsFailing(pr);
    case "drafts":
      return pr.is_draft;
  }
}

/** How many open pull requests each facet would show. */
export function prFacetCounts(
  pullRequests: readonly PullRequestInfo[],
): Record<PrFacet, number> {
  const counts = { all: 0, awaitingReview: 0, failing: 0, drafts: 0 } as Record<PrFacet, number>;
  for (const facet of PR_FACETS) {
    counts[facet] = pullRequests.filter((pr) => prInFacet(pr, facet)).length;
  }
  return counts;
}

/** Text a pull request query is matched against: number, title and both refs. */
export function prSearchText(pr: PullRequestInfo): string {
  return `#${pr.number} ${pr.title} ${pr.head_ref} ${pr.base_ref}`.toLowerCase();
}

/** Open pull requests narrowed by facet and query, in payload order. */
export function filterPullRequests(
  pullRequests: readonly PullRequestInfo[],
  facet: PrFacet,
  query: string,
): PullRequestInfo[] {
  const needle = query.trim().toLowerCase();
  return pullRequests.filter(
    (pr) => prInFacet(pr, facet) && (needle === "" || prSearchText(pr).includes(needle)),
  );
}

/** Text an issue query is matched against: number, title, author and labels. */
export function issueSearchText(issue: IssueInfo): string {
  return `#${issue.number} ${issue.title} ${issue.author} ${issue.labels.join(" ")}`.toLowerCase();
}

/** Open issues narrowed by query, in payload order. */
export function filterIssues(issues: readonly IssueInfo[], query: string): IssueInfo[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") return [...issues];
  return issues.filter((issue) => issueSearchText(issue).includes(needle));
}

export function filterReleases(releases: readonly ReleaseInfo[], latestOnly: boolean): ReleaseInfo[] {
  return releases.filter((release) => !latestOnly || release.is_latest);
}

/**
 * Workflow runs for one branch.
 *
 * An empty `branch` means no narrowing at all, not "runs with no branch": a
 * repository whose runs all carry a head branch would otherwise go blank the
 * moment HEAD is detached.
 */
export function runsOnBranch(
  runs: readonly WorkflowRunInfo[],
  branch: string,
): WorkflowRunInfo[] {
  if (branch.trim() === "") return [...runs];
  return runs.filter((run) => run.head_branch === branch);
}

/**
 * "3m ago" for an RFC 3339 timestamp, or an empty string when there is none.
 *
 * Empty rather than "unknown time" so a caller renders nothing at all: a run
 * whose timestamp gh did not supply must not grow a label claiming it is from
 * the epoch.
 */
export function relativeAge(iso: string | null | undefined, nowMs: number): string {
  if (typeof iso !== "string" || iso.trim() === "") return "";
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return "";
  const seconds = Math.max(0, (nowMs - at) / 1000);
  if (seconds < 60) return "just now";
  const minutes = seconds / 60;
  if (minutes < 60) return `${Math.floor(minutes)}m ago`;
  const hours = minutes / 60;
  if (hours < 24) return `${Math.floor(hours)}h ago`;
  const days = hours / 24;
  if (days < 30) return `${Math.floor(days)}d ago`;
  const months = days / 30;
  if (months < 12) return `${Math.floor(months)}mo ago`;
  return `${Math.floor(days / 365)}y ago`;
}

/**
 * Formats a section's loaded item count honestly:
 * - Exact total when untruncated (`85`)
 * - `loaded of total` when truncated and an exact upstream total is known (`100 of 240`)
 * - `loaded+` when truncated and no exact upstream total is available (`100+`)
 */
export function formatSectionCount(
  loaded: number,
  truncated: boolean,
  total?: number | null,
): string {
  const validTotal =
    typeof total === "number" && Number.isFinite(total) && total >= loaded ? total : null;
  if (truncated || (validTotal !== null && validTotal > loaded)) {
    return validTotal !== null && validTotal > loaded ? `${loaded} of ${validTotal}` : `${loaded}+`;
  }
  return `${validTotal ?? loaded}`;
}

/**
 * Formats a PR facet tab count honestly when the underlying open-PR list may be
 * capped at the single-page limit.
 *
 * The `all` tab reports `loaded of total` or `loaded+`; narrower facets append `+`
 * when truncated and non-zero because matching PRs may also exist beyond the cap.
 */
export function formatPrFacetCount(
  facet: PrFacet,
  loadedFacetCount: number,
  totalLoaded: number,
  truncated: boolean,
  total?: number | null,
): string {
  if (facet === "all") {
    return formatSectionCount(totalLoaded, truncated, total);
  }
  const isTruncated =
    truncated || (typeof total === "number" && Number.isFinite(total) && total > totalLoaded);
  if (isTruncated && loadedFacetCount > 0) {
    return `${loadedFacetCount}+`;
  }
  return `${loadedFacetCount}`;
}

/**
 * Human-readable truncation banner copy for a capped list.
 */
export function formatTruncationMessage(
  noun: string,
  loaded: number,
  total?: number | null,
): string {
  const validTotal =
    typeof total === "number" && Number.isFinite(total) && total > loaded ? total : null;
  if (validTotal !== null) {
    return `Showing ${loaded} of ${validTotal} ${noun}.`;
  }
  return `Showing ${loaded}+ ${noun}; more exist beyond the single-page cap.`;
}

export type ForgeSection = "pulls" | "issues" | "actions" | "releases";

/**
 * Builds the direct upstream web URL to view the full list for a forge section.
 * Returns `null` when `htmlUrl` is empty.
 */
export function forgeSectionUrl(
  htmlUrl: string,
  section: ForgeSection,
  forgeKind: "git_hub" | "git_lab" | "bitbucket" = "git_hub",
): string | null {
  const base = htmlUrl.trim().replace(/\/+$/, "");
  if (!base) return null;
  if (forgeKind === "git_lab") {
    switch (section) {
      case "pulls":
        return `${base}/-/merge_requests`;
      case "issues":
        return `${base}/-/issues`;
      case "actions":
        return `${base}/-/pipelines`;
      case "releases":
        return `${base}/-/releases`;
    }
  }
  if (forgeKind === "bitbucket") {
    switch (section) {
      case "pulls":
        return `${base}/pull-requests`;
      case "issues":
        return `${base}/issues`;
      case "actions":
        return `${base}/pipelines`;
      case "releases":
        return `${base}/downloads`;
    }
  }
  switch (section) {
    case "pulls":
      return `${base}/pulls`;
    case "issues":
      return `${base}/issues`;
    case "actions":
      return `${base}/actions`;
    case "releases":
      return `${base}/releases`;
  }
}

/**
 * Builds an upstream web URL to view all matching tracker issues in Linear or Jira.
 */
export function trackerExternalUrl(
  tracker: "linear" | "jira",
  options: { teamKey?: string; jiraBaseUrl?: string; jql?: string },
): string | null {
  if (tracker === "linear") {
    const team = options.teamKey?.trim();
    return team ? `https://linear.app/team/${encodeURIComponent(team)}/active` : "https://linear.app";
  }
  const base = options.jiraBaseUrl?.trim().replace(/\/+$/, "");
  if (!base) return null;
  const jql = options.jql?.trim();
  return jql ? `${base}/issues/?jql=${encodeURIComponent(jql)}` : `${base}/issues/`;
}
