import { beforeEach, describe, expect, it } from "vitest";
import {
  MAX_CACHED_PR_DETAILS,
  PR_DETAIL_TTL_MS,
  clearPrDetailCache,
  getCachedPrDetail,
  invalidatePrDetail,
  isHoverPrefetchRateLimited,
  isRateLimitError,
  noteHoverPrefetchRateLimit,
  prDetailCacheSize,
  resetHoverPrefetchRateLimit,
  setCachedPrDetail,
} from "./prDetailCache";
import type { PullRequestDetail } from "./types";

function makeDetail(number: number, body = "PR body"): PullRequestDetail {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    author: "ada",
    head_ref: `feat/${number}`,
    base_ref: "main",
    head_oid: "a".repeat(40),
    body,
    body_truncated: false,
    additions: 10,
    deletions: 2,
    changed_files: 3,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "",
    ci_status: "success",
    checks: [],
  };
}

describe("prDetailCache", () => {
  beforeEach(() => {
    clearPrDetailCache();
    resetHoverPrefetchRateLimit();
  });

  it("caches by repoPath, number, and updated_at, and misses when updated_at advances", () => {
    const d1 = makeDetail(1884, "v1");
    setCachedPrDetail("/repo/a", 1884, "2026-01-01T00:00:00Z", d1, 1000);
    expect(getCachedPrDetail("/repo/a", 1884, "2026-01-01T00:00:00Z", 1500)).toEqual(d1);
    expect(getCachedPrDetail("/repo/a", 1884, "2026-01-01T00:05:00Z", 1500)).toBeNull();
    expect(getCachedPrDetail("/repo/b", 1884, "2026-01-01T00:00:00Z", 1500)).toBeNull();
  });

  it("expires entries past the 5-minute TTL", () => {
    const d1 = makeDetail(42);
    setCachedPrDetail("/repo/a", 42, "2026-01-01T00:00:00Z", d1, 10_000);
    expect(getCachedPrDetail("/repo/a", 42, "2026-01-01T00:00:00Z", 10_000 + PR_DETAIL_TTL_MS)).toEqual(d1);
    expect(getCachedPrDetail("/repo/a", 42, "2026-01-01T00:00:00Z", 10_000 + PR_DETAIL_TTL_MS + 1)).toBeNull();
    expect(prDetailCacheSize()).toBe(0);
  });

  it("evicts the least recently used entry past MAX_CACHED_PR_DETAILS", () => {
    for (let i = 1; i <= MAX_CACHED_PR_DETAILS; i += 1) {
      setCachedPrDetail("/repo/a", i, "t1", makeDetail(i), i);
    }
    // Touch #1 so #2 becomes least recently used.
    expect(getCachedPrDetail("/repo/a", 1, "t1", 100)).not.toBeNull();
    setCachedPrDetail("/repo/a", MAX_CACHED_PR_DETAILS + 1, "t1", makeDetail(MAX_CACHED_PR_DETAILS + 1), 101);
    expect(prDetailCacheSize()).toBe(MAX_CACHED_PR_DETAILS);
    expect(getCachedPrDetail("/repo/a", 1, "t1", 102)).not.toBeNull();
    expect(getCachedPrDetail("/repo/a", 2, "t1", 102)).toBeNull();
  });

  it("invalidates all cached versions for a given repoPath and PR number", () => {
    setCachedPrDetail("/repo/a", 7, "t1", makeDetail(7, "v1"), 1000);
    setCachedPrDetail("/repo/a", 7, "t2", makeDetail(7, "v2"), 2000);
    setCachedPrDetail("/repo/a", 8, "t1", makeDetail(8, "keep"), 2000);
    invalidatePrDetail("/repo/a", 7);
    expect(getCachedPrDetail("/repo/a", 7, "t1", 2500)).toBeNull();
    expect(getCachedPrDetail("/repo/a", 7, "t2", 2500)).toBeNull();
    expect(getCachedPrDetail("/repo/a", 8, "t1", 2500)?.body).toBe("keep");
  });

  it("detects rate-limit errors and latches the session breaker", () => {
    expect(isRateLimitError(new Error("gh: API rate limit exceeded"))).toBe(true);
    expect(isRateLimitError("HTTP 429 Too Many Requests")).toBe(true);
    expect(isRateLimitError("You have exceeded a secondary rate limit")).toBe(true);
    expect(isRateLimitError(new Error("gh: HTTP 502 Bad Gateway"))).toBe(false);
    expect(isHoverPrefetchRateLimited()).toBe(false);
    noteHoverPrefetchRateLimit();
    expect(isHoverPrefetchRateLimited()).toBe(true);
  });
});
