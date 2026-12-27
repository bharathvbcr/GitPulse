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
