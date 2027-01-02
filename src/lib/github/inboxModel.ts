// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The review requests list: which rows match, and how they are grouped. */

import type { ReviewRequest } from "./types";

export interface ReviewRequestGroup {
  readonly repoSlug: string;
  readonly rows: readonly ReviewRequest[];
}

/** Rows whose repository, number, title or author holds `query`, in the order given. */
export function filterReviewRequests(rows: readonly ReviewRequest[], query: string): ReviewRequest[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") return [...rows];
  return rows.filter((row) =>
    `${row.repo_slug} #${row.number} ${row.title} @${row.author}`.toLowerCase().includes(needle),
  );
}

/** One group per repository, in the order each first appears: newest change first, as GitHub sent them. */
export function groupReviewRequests(rows: readonly ReviewRequest[]): ReviewRequestGroup[] {
  const groups = new Map<string, ReviewRequest[]>();
  for (const row of rows) {
    const group = groups.get(row.repo_slug);
    if (group) group.push(row);
    else groups.set(row.repo_slug, [row]);
  }
  return [...groups].map(([repoSlug, grouped]) => ({ repoSlug, rows: grouped }));
}

export interface ReviewRequestOpenActions {
  readonly openPullRequest: (number: number, options: { repoPath: string; url: string }) => Promise<unknown>;
  readonly openExternal: (url: string) => Promise<unknown>;
}

/**
 * Open checkout paths with the active repository first so `checkoutsByRepository`
 * prefers the current checkout when two open tabs belong to the same repository.
 */
export function openCheckoutPaths(
  currentPath: string | null,
  openTabs: readonly { readonly path: string }[],
): string[] {
  const open = openTabs.map((tab) => tab.path);
  return currentPath ? [currentPath, ...open.filter((path) => path !== currentPath)] : open;
}

/** The local checkout path for a review request's repository, matched case-insensitively. */
export function checkoutForReviewRequest(
  row: Pick<ReviewRequest, "repo_slug">,
  checkouts: ReadonlyMap<string, string>,
): string | null {
  return checkouts.get(row.repo_slug.toLowerCase()) ?? null;
}

/**
 * Opens a review request inside Waylode when a local checkout matches its
 * repository; otherwise opens its GitHub URL directly so `openPullRequest`
 * never falls back to an unrelated active checkout.
 */
export async function openReviewRequest(
  row: Pick<ReviewRequest, "number" | "repo_slug" | "url">,
  checkouts: ReadonlyMap<string, string>,
  actions: ReviewRequestOpenActions,
): Promise<void> {
  const localPath = checkoutForReviewRequest(row, checkouts);
  if (localPath) {
    await actions.openPullRequest(row.number, { repoPath: localPath, url: row.url });
    return;
  }
  await actions.openExternal(row.url);
}
