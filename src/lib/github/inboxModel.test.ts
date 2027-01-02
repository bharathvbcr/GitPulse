// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  checkoutForReviewRequest,
  filterReviewRequests,
  groupReviewRequests,
  openCheckoutPaths,
  openReviewRequest,
} from "./inboxModel";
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

  it("orders open checkout paths with currentPath first and without duplicates", () => {
    expect(openCheckoutPaths("/code/b", [{ path: "/code/a" }, { path: "/code/b" }, { path: "/code/c" }])).toEqual([
      "/code/b",
      "/code/a",
      "/code/c",
    ]);
    expect(openCheckoutPaths(null, [{ path: "/code/a" }, { path: "/code/b" }])).toEqual(["/code/a", "/code/b"]);
    expect(openCheckoutPaths("/code/a", [])).toEqual(["/code/a"]);
  });

  it("resolves local checkouts case-insensitively by repository slug", () => {
    const checkouts = new Map<string, string>([["acme/app", "/code/app"]]);
    expect(checkoutForReviewRequest(row("Acme/App", 7), checkouts)).toBe("/code/app");
    expect(checkoutForReviewRequest(row("acme/site", 7), checkouts)).toBeNull();
  });

  it("routes matched checkouts through openPullRequest with repoPath and url", async () => {
    const checkouts = new Map<string, string>([["acme/app", "/code/app"]]);
    const openPullRequest = vi.fn().mockResolvedValue(true);
    const openExternal = vi.fn().mockResolvedValue(undefined);
    const matched = row("Acme/App", 42, { url: "https://github.com/Acme/App/pull/42" });

    await openReviewRequest(matched, checkouts, { openPullRequest, openExternal });

    expect(openPullRequest).toHaveBeenCalledTimes(1);
    expect(openPullRequest).toHaveBeenCalledWith(42, {
      repoPath: "/code/app",
      url: "https://github.com/Acme/App/pull/42",
    });
    expect(openExternal).not.toHaveBeenCalled();
  });

  it("falls back directly to openExternal when no local checkout matches", async () => {
    const checkouts = new Map<string, string>([["acme/app", "/code/app"]]);
    const openPullRequest = vi.fn().mockResolvedValue(true);
    const openExternal = vi.fn().mockResolvedValue(undefined);
    const unmatched = row("acme/site", 7, { url: "https://github.com/acme/site/pull/7" });

    await openReviewRequest(unmatched, checkouts, { openPullRequest, openExternal });

    expect(openExternal).toHaveBeenCalledTimes(1);
    expect(openExternal).toHaveBeenCalledWith("https://github.com/acme/site/pull/7");
    expect(openPullRequest).not.toHaveBeenCalled();
  });
});
