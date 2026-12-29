// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import type { PrState, PullRequestInfo, WorkflowRunInfo } from "./types";
import { prHeadLabel } from "../provenance/pullRequests";
import { isAwaitingFirstReview, parseTimestamp } from "./prVelocity";
import { triageRiskRank } from "../stores/lappiStore";

/** Remote pull request states supported by the state selector. */
export const PR_STATES: readonly PrState[] = ["open", "closed", "merged", "all"] as const;

export const PR_STATE_LABELS: Readonly<Record<PrState, string>> = {
  open: "Open",
  closed: "Closed",
  merged: "Merged",
  all: "All",
};

export const PR_STATE_HEADINGS: Readonly<Record<PrState, string>> = {
  open: "Open pull requests",
  closed: "Closed pull requests",
  merged: "Merged pull requests",
  all: "All pull requests",
};

/** Quick `@me` filter presets shown above the pull request list. */
export interface PrMePreset {
  readonly id: "authored" | "review_requested" | "involves";
  readonly label: string;
  readonly query: string;
}

export const PR_ME_PRESETS: readonly PrMePreset[] = [
  { id: "authored", label: "Authored by me", query: "author:@me" },
  { id: "review_requested", label: "Review requested", query: "review-requested:@me" },
  { id: "involves", label: "Involving me", query: "involves:@me" },
] as const;

/** Who was asked for a review, and who a thread mentions, is not in a loaded pull request. */
const GITHUB_ONLY_TOKEN = /^(?:review-requested|involves):/i;

/** Whether part of `query` can only be answered by a search on GitHub. */
export function prQueryNeedsGitHub(query: string): boolean {
  return tokenizePrQuery(query).some((token) => GITHUB_ONLY_TOKEN.test(token));
}

/** Which subset of the open pull requests is on screen. */
export type PrFacet = "all" | "awaitingReview" | "failing" | "drafts";

/** How the visible pull requests are ordered. */
export type PrSortOrder = "default" | "risk";

export const PR_SORT_ORDERS: readonly PrSortOrder[] = ["default", "risk"] as const;

export const PR_SORT_LABELS: Readonly<Record<PrSortOrder, string>> = {
  default: "Default",
  risk: "Risk",
};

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

/** Text a pull request query is matched against: number, title, refs, author, labels, and assignees. */
export function prSearchText(pr: PullRequestInfo): string {
  const parts = [`#${pr.number}`, pr.title, prHeadLabel(pr), pr.base_ref];
  if (pr.author) parts.push(pr.author, `@${pr.author}`);
  if (pr.labels?.length) parts.push(...pr.labels);
  if (pr.assignees?.length) parts.push(...pr.assignees);
  return parts.join(" ").toLowerCase();
}

/** Splits a filter query into tokens while keeping quoted phrases intact. */
function tokenizePrQuery(query: string): string[] {
  const tokens: string[] = [];
  const regex = /([a-zA-Z-]+:"[^"]*"|"[^"]*"|\S+)/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(query)) !== null) {
    tokens.push(match[1]);
  }
  return tokens;
}

function unquote(value: string): string {
  return value.length >= 2 && value.startsWith('"') && value.endsWith('"')
    ? value.slice(1, -1)
    : value;
}

function matchesPrToken(pr: PullRequestInfo, rawToken: string, viewerLogin?: string | null): boolean {
  const lower = rawToken.toLowerCase();
  const me = viewerLogin?.trim().toLowerCase() ?? "";

  if (lower.startsWith("author:")) {
    const wanted = unquote(lower.slice("author:".length)).replace(/^@/, "");
    const target = wanted === "me" ? me : wanted;
    if (!target) return false;
    return (pr.author ?? "").trim().toLowerCase() === target;
  }
  if (lower.startsWith("label:")) {
    const wanted = unquote(lower.slice("label:".length));
    if (!wanted) return true;
    return (pr.labels ?? []).some((label) => label.trim().toLowerCase() === wanted || label.trim().toLowerCase().includes(wanted));
  }
  if (lower.startsWith("assignee:")) {
    const wanted = unquote(lower.slice("assignee:".length)).replace(/^@/, "");
    const target = wanted === "me" ? me : wanted;
    if (!target) return false;
    return (pr.assignees ?? []).some((a) => a.trim().toLowerCase() === target);
  }
  if (lower === "@me") {
    if (!me) return false;
    return (
      (pr.author ?? "").trim().toLowerCase() === me ||
      (pr.assignees ?? []).some((a) => a.trim().toLowerCase() === me)
    );
  }
  // Matching nothing sends the reader to the search; a guess would list
  // pull requests nobody asked them to review.
  if (GITHUB_ONLY_TOKEN.test(rawToken)) return false;
  return prSearchText(pr).includes(unquote(lower));
}

/** Pull requests narrowed by facet and query (supporting `author:`, `label:`, `@me`), in payload order. */
export function filterPullRequests(
  pullRequests: readonly PullRequestInfo[],
  facet: PrFacet,
  query: string,
  viewerLogin?: string | null,
): PullRequestInfo[] {
  const trimmed = query.trim();
  const tokens = trimmed === "" ? [] : tokenizePrQuery(trimmed);
  return pullRequests.filter(
    (pr) =>
      prInFacet(pr, facet) &&
      (tokens.length === 0 || tokens.every((token) => matchesPrToken(pr, token, viewerLogin))),
  );
}

/**
 * Stable sort of pull requests by local deterministic triage risk
 * (`high`, `medium`, `low`, `unknown`), preserving payload order on ties.
 */
export function sortPullRequestsByRisk(
  pullRequests: readonly PullRequestInfo[],
  getRisk: (pr: PullRequestInfo) => string | null | undefined,
): PullRequestInfo[] {
  return pullRequests
    .map((pr, index) => ({ pr, index, rank: triageRiskRank(getRisk(pr)) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((entry) => entry.pr);
}

/**
 * Parses a direct PR number lookup (`74` or `#74`) from the filter input.
 * Returns null for non-numeric text, zero, negative numbers, or unsafe integers.
 */
export function parseDirectPrNumber(query: string): number | null {
  const match = /^#?(\d+)$/.exec(query.trim());
  if (!match) return null;
  const parsed = Number(match[1]);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) return null;
  return parsed;
}

/**
 * What a query asks GitHub: which state to look in, and the search itself.
 *
 * GitHub reads the qualifiers (`author:`, `label:`, `review-requested:@me`, ...).
 * Only `is:open`, `is:closed`, `is:merged` and their `state:` spelling are taken
 * out, because the state picker owns that choice and two answers would find
 * nothing. The last one written wins; quoted text is left alone.
 */
export function prSearchRequest(query: string, picked: PrState): { state: PrState; search: string } {
  let state = picked;
  const search = query
    .split('"')
    .map((part, index) =>
      index % 2 === 1
        ? part
        : part.replace(/(^|\s)(?:is|state):(open|closed|merged|all)(?=\s|$)/gi, (_match, before: string, named: string) => {
            state = named.toLowerCase() as PrState;
            return before;
          }),
    )
    .join('"')
    .trim();
  return { state, search };
}

/**
 * Appends a newly fetched page of pull requests onto the already-loaded slice,
 * deduplicating by `pr.number` while preserving order.
 */
export function mergePullRequestPages(
  existing: readonly PullRequestInfo[],
  incoming: readonly PullRequestInfo[],
): PullRequestInfo[] {
  const seen = new Set<number>();
  const merged: PullRequestInfo[] = [];
  for (const pr of existing) {
    if (seen.has(pr.number)) continue;
    seen.add(pr.number);
    merged.push(pr);
  }
  for (const pr of incoming) {
    if (seen.has(pr.number)) continue;
    seen.add(pr.number);
    merged.push(pr);
  }
  return merged;
}

/**
 * Puts a newer read of the first page over a slice that spans several pages.
 *
 * Listings are newest first, so whatever was opened after the last row of the
 * fresh page belongs on that page: a loaded row that is not there has been
 * merged or closed, and goes. Older rows are past the page, so the fresh read
 * says nothing about them and they stay. A row with no readable creation time
 * cannot be placed, and stays too.
 */
export function refreshFirstPage(
  loaded: readonly PullRequestInfo[],
  firstPage: readonly PullRequestInfo[],
): PullRequestInfo[] {
  const last = firstPage[firstPage.length - 1];
  const edge = last ? parseTimestamp(last.created_at) : null;
  const older = loaded.filter((pr) => {
    const created = parseTimestamp(pr.created_at);
    return edge === null || created === null || created <= edge;
  });
  return mergePullRequestPages(firstPage, older);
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
