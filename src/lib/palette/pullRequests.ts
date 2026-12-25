// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pull requests in the command palette, from the last read: nothing here asks
 * GitHub. `#` stays the commits prefix; a number typed after it lists the pull
 * requests that number could be, and the branches mode finds them by title.
 */

import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
import { ciFact } from "../github/prPresentation";
import type { PullRequestRead } from "../github/pullRequestReads";
import type { PullRequestInfo } from "../github/types";
import type { PaletteItem } from "./model";

export function isPullRequestNumberQuery(text: string): boolean {
  return /^[1-9]\d{0,8}$/.test(text);
}

export function pullRequestItems(
  read: PullRequestRead | null,
  repoPath: string | null,
  open: (pr: PullRequestInfo) => unknown,
): PaletteItem[] {
  if (!read || !repoPath) return [];
  return read.prs.map((pr) => ({
    id: `pull-request:${repoPath}:${pr.number}`,
    label: `#${pr.number} ${pr.title}`,
    description: [
      `${pr.head_ref} → ${pr.base_ref}`,
      ...(pr.is_draft ? ["Draft"] : []),
      ciFact(pr.ci_status).label,
    ].join(" · "),
    keywords: pr.author ?? "",
    category: "Pull requests",
    icon: GitPullRequest,
    action: () => open(pr),
  }));
}

/** The items whose number starts with the digits typed, the exact one first. */
export function pullRequestsNumbered(items: readonly PaletteItem[], digits: string): PaletteItem[] {
  if (!isPullRequestNumberQuery(digits)) return [];
  const numberOf = (item: PaletteItem) => item.label.slice(1, item.label.indexOf(" "));
  return items
    .filter((item) => numberOf(item).startsWith(digits))
    .sort((a, b) => Number(numberOf(a)) - Number(numberOf(b)));
}

/**
 * The number itself, when the read does not list it: merged and closed pull
 * requests open too, and only GitHub can say which this is.
 */
export function unlistedPullRequestItem(
  read: PullRequestRead | null,
  repoPath: string | null,
  digits: string,
  open: (number: number, url: string) => unknown,
): PaletteItem[] {
  if (!read || !repoPath || !isPullRequestNumberQuery(digits)) return [];
  const number = Number(digits);
  if (read.prs.some((pr) => pr.number === number)) return [];
  return [{
    id: `pull-request:${repoPath}:${number}`,
    label: `#${number} Open this pull request`,
    description: "Not in the last list of open ones: it may be merged, closed or an issue",
    category: "Pull requests",
    icon: GitPullRequest,
    action: () => open(number, `https://${read.host}/${read.owner}/${read.repo}/pull/${number}`),
  }];
}

/**
 * Pull requests go under the branches whose names match, and above the loose
 * matches: typing a branch's name and pressing Enter still checks it out,
 * while a title is not buried under every branch that holds its letters.
 */
export function withPullRequests(
  branches: readonly PaletteItem[],
  pullRequests: readonly PaletteItem[],
  query: string,
): PaletteItem[] {
  const tokens = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return [...branches, ...pullRequests];
  const named = (item: PaletteItem) => tokens.every((token) => item.label.toLowerCase().includes(token));
  return [...branches.filter(named), ...pullRequests, ...branches.filter((item) => !named(item))];
}

/** What a number search over the last read cannot see, or null when it saw everything open. */
export function pullRequestNumberNote(read: PullRequestRead | null): string | null {
  if (!read) return "No pull request list has been read for this repository. Work reads it, and says why when it can't.";
  if (read.truncated) return `Only ${read.prs.length} of the open pull requests are listed here.`;
  return null;
}
