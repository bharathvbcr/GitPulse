import { describe, expect, it, vi } from "vitest";
import { createPullRequestDetailCache } from "./prDetailCache";
import type { PullRequestDetail } from "./types";

function makeDetail(number: number, body = `Body for #${number}`): PullRequestDetail {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    author: "octocat",
    head_ref: `feat/${number}`,
    base_ref: "main",
    head_oid: "a".repeat(40),
    body,
    body_truncated: false,
    additions: 12,
    deletions: 4,
    changed_files: 2,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "APPROVED",
    ci_status: "success",
  };
}

describe("createPullRequestDetailCache", () => {
  it("returns cached entries for matching (repoPath, number, updatedAt) within TTL", () => {
    let clock = 1_000;
    const cache = createPullRequestDetailCache({ ttlMs: 120_000, maxEntries: 32, now: () => clock });
    const detail = makeDetail(42);

    cache.set("/repo", 42, "2026-12-01T10:00:00Z", detail);
    expect(cache.get("/repo", 42, "2026-12-01T10:00:00Z")).toEqual(detail);

    // Different updatedAt misses cleanly.
    expect(cache.get("/repo", 42, "2026-12-01T10:05:00Z")).toBeUndefined();
    // Different repo misses cleanly.
    expect(cache.get("/other", 42, "2026-12-01T10:00:00Z")).toBeUndefined();

    // Still fresh just before TTL.
    clock += 119_999;
    expect(cache.get("/repo", 42, "2026-12-01T10:00:00Z")).toEqual(detail);

    // Expired at TTL boundary.
    clock += 1;
    expect(cache.get("/repo", 42, "2026-12-01T10:00:00Z")).toBeUndefined();
    expect(cache.size).toBe(0);
  });

  it("evicts least-recently-used entries when exceeding maxEntries", () => {
    const cache = createPullRequestDetailCache({ maxEntries: 3 });

    cache.set("/repo", 1, "t1", makeDetail(1));
    cache.set("/repo", 2, "t2", makeDetail(2));
    cache.set("/repo", 3, "t3", makeDetail(3));

    // Touch #1 so #2 becomes the LRU victim.
    expect(cache.get("/repo", 1, "t1")?.number).toBe(1);

    cache.set("/repo", 4, "t4", makeDetail(4));
    expect(cache.size).toBe(3);
    expect(cache.get("/repo", 2, "t2")).toBeUndefined();
    expect(cache.get("/repo", 1, "t1")?.number).toBe(1);
    expect(cache.get("/repo", 3, "t3")?.number).toBe(3);
    expect(cache.get("/repo", 4, "t4")?.number).toBe(4);
  });

  it("deduplicates concurrent in-flight fetches and never caches failures", async () => {
    const cache = createPullRequestDetailCache();
    let resolveFirst!: (detail: PullRequestDetail) => void;
    const fetcher = vi.fn(
      () =>
        new Promise<PullRequestDetail>((resolve) => {
          resolveFirst = resolve;
        }),
    );

    const p1 = cache.getOrFetch("/repo", 7, "t1", fetcher);
    const p2 = cache.getOrFetch("/repo", 7, "t1", fetcher);
    expect(fetcher).toHaveBeenCalledTimes(1);

    const expected = makeDetail(7);
    resolveFirst(expected);
    await expect(p1).resolves.toEqual(expected);
    await expect(p2).resolves.toEqual(expected);

    // Subsequent read hits cache with zero extra calls.
    await expect(cache.getOrFetch("/repo", 7, "t1", fetcher)).resolves.toEqual(expected);
    expect(fetcher).toHaveBeenCalledTimes(1);

    // Failing fetch is never cached.
    const failing = vi.fn().mockRejectedValueOnce(new Error("rate limited"));
    await expect(cache.getOrFetch("/repo", 8, "t1", failing)).rejects.toThrow("rate limited");
    expect(cache.get("/repo", 8, "t1")).toBeUndefined();
  });

  it("invalidates by PR number or by whole repository, and drops stale in-flight writes", async () => {
    const cache = createPullRequestDetailCache();
    cache.set("/repo", 10, "t1", makeDetail(10));
    cache.set("/repo", 11, "t1", makeDetail(11));
    cache.set("/other", 10, "t1", makeDetail(10));

    // Per-PR invalidation only clears that PR in that repo.
    cache.invalidate("/repo", 10);
    expect(cache.get("/repo", 10, "t1")).toBeUndefined();
    expect(cache.get("/repo", 11, "t1")?.number).toBe(11);
    expect(cache.get("/other", 10, "t1")?.number).toBe(10);

    // Per-repo invalidation clears all PRs for that repo only.
    cache.invalidate("/repo");
    expect(cache.get("/repo", 11, "t1")).toBeUndefined();
    expect(cache.get("/other", 10, "t1")?.number).toBe(10);

    // Invalidating while a fetch is in flight prevents stale result from populating cache.
    let resolveStale!: (detail: PullRequestDetail) => void;
    const pending = cache.getOrFetch(
      "/repo",
      12,
      "t1",
      () =>
        new Promise<PullRequestDetail>((resolve) => {
          resolveStale = resolve;
        }),
    );
    cache.invalidate("/repo", 12);
    resolveStale(makeDetail(12, "stale"));
    await pending;
    expect(cache.get("/repo", 12, "t1")).toBeUndefined();
  });
});
