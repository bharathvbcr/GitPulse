// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { filterReviewRequests, groupReviewRequests } from "./inboxModel";
import type { ReviewRequest } from "./types";

const row = (repo_slug: string, number: number, extra: Partial<ReviewRequest> = {}): ReviewRequest => ({
  repo_slug, number, title: `PR ${number}`, url: `https://example.invalid/${number}`, author: "ada",
  is_draft: false, ci_status: "none", created_at: "", updated_at: "", ...extra,
});

describe("review request rows", () => {
  const rows = [row("acme/app", 7), row("acme/site", 7, { title: "Fix Login", author: "grace" }), row("acme/app", 12)];

  it("groups by repository without reordering, so two repositories' #7 stay apart", () => {
    expect(groupReviewRequests(rows).map((group) => [group.repoSlug, group.rows.map((r) => r.number)])).toEqual([
      ["acme/app", [7, 12]],
      ["acme/site", [7]],
    ]);
    expect(groupReviewRequests([])).toEqual([]);
  });

  it("matches repository, number, title and author, whatever the case", () => {
    expect(filterReviewRequests(rows, " ")).toHaveLength(3);
    expect(filterReviewRequests(rows, "ACME/SITE")).toHaveLength(1);
    expect(filterReviewRequests(rows, "#12").map((r) => r.number)).toEqual([12]);
    expect(filterReviewRequests(rows, "login")).toHaveLength(1);
    expect(filterReviewRequests(rows, "@grace")).toHaveLength(1);
    expect(filterReviewRequests(rows, "nothing")).toEqual([]);
  });
});
