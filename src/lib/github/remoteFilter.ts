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

/** Text a pull request query is matched against: number, title, refs, author, labels, reviewers, assignees. */
export function prSearchText(pr: PullRequestInfo): string {
  const parts = [
    `#${pr.number}`,
    pr.title,
    pr.head_ref,
    pr.base_ref,
    pr.author ?? "",
    ...(pr.labels ?? []),
    ...(pr.review_requests ?? []),
    ...(pr.assignees ?? []),
  ];
  return parts.join(" ").toLowerCase();
}

export type PrSearchState = "open" | "closed" | "merged" | "all";

export interface PrQueryPreset {
  readonly id: string;
  readonly label: string;
  readonly query: string;
  /** True when the preset requires a remote `gh pr list --search` call. */
  readonly remote: boolean;
}

export const PR_QUERY_PRESETS: readonly PrQueryPreset[] = [
  { id: "review-requested", label: "Review requested", query: "review-requested:@me", remote: true },
  { id: "my-prs", label: "My PRs", query: "author:@me", remote: true },
  { id: "approved", label: "Approved", query: "review:approved", remote: false },
  { id: "changes-requested", label: "Changes requested", query: "review:changes_requested", remote: false },
  { id: "merged", label: "Merged", query: "is:merged", remote: true },
  { id: "closed", label: "Closed", query: "is:closed", remote: true },
] as const;

export interface ParsedPrQuery {
  readonly raw: string;
  readonly terms: readonly string[];
  readonly authors: readonly string[];
  readonly reviewers: readonly string[];
  readonly labels: readonly string[];
  readonly reviews: readonly string[];
  readonly isDraft: boolean | null;
  readonly state: PrSearchState;
  /** True when the query contains qualifiers that cannot be evaluated purely on the loaded open PRs. */
  readonly requiresRemote: boolean;
  /** `--state` argument for `gh pr list`. */
  readonly remoteState: PrSearchState;
  /** `--search` argument for `gh pr list`, with state-only `is:open|closed|merged` qualifiers stripped. */
  readonly remoteSearch: string;
}

/** Tokenize a GitHub search query, preserving quoted strings (e.g. `label:"good first issue"`). */
function tokenizePrQuery(query: string): string[] {
  const tokens: string[] = [];
  let current = "";
  let inQuotes = false;
  for (let i = 0; i < query.length; i++) {
    const ch = query[i];
    if (ch === '"') {
      inQuotes = !inQuotes;
      current += ch;
    } else if (!inQuotes && /\s/.test(ch)) {
      if (current.length > 0) {
        tokens.push(current);
        current = "";
      }
    } else {
      current += ch;
    }
  }
  if (current.length > 0) tokens.push(current);
  return tokens;
}

function unquote(value: string): string {
  const trimmed = value.trim();
  if (trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')) {
    return trimmed.slice(1, -1);
  }
  return trimmed;
}

function stripLeadingAt(value: string): string {
  return value.startsWith("@") ? value.slice(1) : value;
}

/**
 * Pure parser for GitHub-style PR search queries.
 *
 * Evaluates local qualifiers (`author:`, `reviewer:`, `review-requested:`,
 * `label:`, `review:`, `is:draft`, `-is:draft`) against loaded open PRs, and
 * flags remote execution when `@me`, `is:closed`, or `is:merged` is present.
 */
export function parsePrQuery(query: string): ParsedPrQuery {
  const raw = query.trim();
  if (raw === "") {
    return {
      raw: "",
      terms: [],
      authors: [],
      reviewers: [],
      labels: [],
      reviews: [],
      isDraft: null,
      state: "open",
      requiresRemote: false,
      remoteState: "open",
      remoteSearch: "",
    };
  }

  const tokens = tokenizePrQuery(raw);
  const terms: string[] = [];
  const authors: string[] = [];
  const reviewers: string[] = [];
  const labels: string[] = [];
  const reviews: string[] = [];
  const remoteTokens: string[] = [];
  let isDraft: boolean | null = null;
  let state: PrSearchState = "open";
  let requiresRemote = false;

  for (const token of tokens) {
    const negated = token.startsWith("-");
    const body = negated ? token.slice(1) : token;
    const colon = body.indexOf(":");
    if (colon <= 0 || colon === body.length - 1) {
      const term = unquote(token).toLowerCase();
      if (term !== "") terms.push(term);
      remoteTokens.push(token);
      continue;
    }

    const key = body.slice(0, colon).toLowerCase();
    const rawVal = body.slice(colon + 1);
    const val = unquote(rawVal);
    const lowerVal = val.toLowerCase();

    if (lowerVal === "@me") {
      requiresRemote = true;
    }

    switch (key) {
      case "author":
        if (!negated && val !== "") authors.push(stripLeadingAt(lowerVal));
        remoteTokens.push(token);
        break;
      case "reviewer":
      case "review-requested":
        if (!negated && val !== "") reviewers.push(stripLeadingAt(lowerVal));
        remoteTokens.push(token);
        break;
      case "label":
        if (!negated && val !== "") labels.push(lowerVal);
        remoteTokens.push(token);
        break;
      case "review":
        if (!negated && val !== "") reviews.push(lowerVal.replace(/-/g, "_"));
        remoteTokens.push(token);
        break;
      case "is":
        if (lowerVal === "draft") {
          isDraft = !negated;
          remoteTokens.push(token);
        } else if (!negated && lowerVal === "merged") {
          state = "merged";
          requiresRemote = true;
        } else if (!negated && lowerVal === "closed") {
          state = "closed";
          requiresRemote = true;
        } else if (!negated && lowerVal === "open") {
          state = "open";
        } else if (!negated && lowerVal === "all") {
          state = "all";
          requiresRemote = true;
        } else {
          remoteTokens.push(token);
        }
        break;
      case "state":
        if (!negated && (lowerVal === "merged" || lowerVal === "closed" || lowerVal === "all")) {
          state = lowerVal;
          requiresRemote = true;
        } else if (!negated && lowerVal === "open") {
          state = "open";
        } else {
          remoteTokens.push(token);
        }
        break;
      default: {
        // Unrecognized qualifier (e.g. `assignee:@me`, `involves:alice`, `created:>2026-01-01`)
        // is forwarded verbatim to remote search; treat as free text locally only if not `@me`.
        remoteTokens.push(token);
        if (lowerVal !== "@me") {
          const term = unquote(token).toLowerCase();
          if (term !== "") terms.push(term);
        }
        break;
      }
    }
  }

  return {
    raw,
    terms,
    authors,
    reviewers,
    labels,
    reviews,
    isDraft,
    state,
    requiresRemote,
    remoteState: state,
    remoteSearch: remoteTokens.join(" ").trim(),
  };
}

/** True when the UI should offer an explicit remote `gh pr list --search` action. */
export function shouldOfferRemoteSearch(parsed: ParsedPrQuery, prsTruncated: boolean): boolean {
  return parsed.requiresRemote || (prsTruncated && parsed.raw !== "");
}

function matchesReviewQualifier(pr: PullRequestInfo, qualifier: string): boolean {
  const decision = (pr.review_decision ?? "").trim().toUpperCase();
  switch (qualifier) {
    case "approved":
      return decision === "APPROVED";
    case "changes_requested":
      return decision === "CHANGES_REQUESTED";
    case "required":
    case "review_required":
      return decision === "REVIEW_REQUIRED";
    case "none":
      return decision === "" && (pr.first_review_at ?? "").trim() === "";
    default:
      return decision.toLowerCase() === qualifier;
  }
}

/** Evaluates a parsed query locally against one pull request. */
export function matchesPrQuery(pr: PullRequestInfo, parsed: ParsedPrQuery): boolean {
  if (parsed.raw === "") return true;

  if (parsed.isDraft !== null && pr.is_draft !== parsed.isDraft) {
    return false;
  }

  if (parsed.state !== "all") {
    const prState = (pr.state ?? "OPEN").trim().toUpperCase();
    if (parsed.state === "merged" && prState !== "MERGED") return false;
    if (parsed.state === "closed" && prState !== "CLOSED") return false;
    if (parsed.state === "open" && prState !== "OPEN") return false;
  }

  const author = (pr.author ?? "").trim().toLowerCase();
  for (const expected of parsed.authors) {
    if (expected === "me") continue;
    if (author !== expected) return false;
  }

  const prReviewers = (pr.review_requests ?? []).map((r) => r.trim().toLowerCase());
  for (const expected of parsed.reviewers) {
    if (expected === "me") continue;
    if (!prReviewers.includes(expected)) return false;
  }

  const prLabels = (pr.labels ?? []).map((l) => l.trim().toLowerCase());
  for (const expected of parsed.labels) {
    if (!prLabels.includes(expected)) return false;
  }

  for (const expected of parsed.reviews) {
    if (!matchesReviewQualifier(pr, expected)) return false;
  }

  if (parsed.terms.length > 0) {
    const haystack = prSearchText(pr);
    for (const term of parsed.terms) {
      if (!haystack.includes(term)) return false;
    }
  }

  return true;
}

/** Open pull requests narrowed by facet and query, in payload order. */
export function filterPullRequests(
  pullRequests: readonly PullRequestInfo[],
  facet: PrFacet,
  query: string,
): PullRequestInfo[] {
  const parsed = parsePrQuery(query);
  return pullRequests.filter((pr) => prInFacet(pr, facet) && matchesPrQuery(pr, parsed));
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
