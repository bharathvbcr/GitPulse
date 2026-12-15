import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  clearPrDetailCache,
  isHoverPrefetchRateLimited,
  resetHoverPrefetchRateLimit,
} from "./prDetailCache";
import { HOVER_DWELL_MS, createPrHoverPrefetcher } from "./prHoverPrefetch";
import type { PullRequestDetail } from "./types";

function makeDetail(number: number): PullRequestDetail {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    url: `https://github.com/acme/repo/pull/${number}`,
    is_draft: false,
    author: "ada",
    head_ref: `feat/${number}`,
    base_ref: "main",
    head_oid: "b".repeat(40),
    body: `Description for #${number}`,
    body_truncated: false,
    additions: 24,
    deletions: 6,
    changed_files: 4,
    mergeable: "CONFLICTING",
    merge_state: "DIRTY",
    review_decision: "REVIEW_REQUIRED",
    ci_status: "failure",
    checks: [],
  };
}

describe("prHoverPrefetch", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    clearPrDetailCache();
    resetHoverPrefetchRateLimit();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("issues zero IPC calls when scanning quickly across 12 open PR rows", async () => {
    const fetchDetail = vi.fn(async (_repo: string, num: number) => makeDetail(num));
    const prefetcher = createPrHoverPrefetcher(fetchDetail);

    for (let i = 1; i <= 12; i += 1) {
      prefetcher.schedule(
        { repoPath: "/repo/a", number: i, updatedAt: "2026-01-01T00:00:00Z" },
        { onResolved: vi.fn() },
      );
      await vi.advanceTimersByTimeAsync(100);
      prefetcher.cancel();
    }

    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchDetail).toHaveBeenCalledTimes(0);
  });

  it("fetches once after 350ms dwell and serves subsequent hovers from cache with zero IPC calls", async () => {
    const fetchDetail = vi.fn(async (_repo: string, num: number) => makeDetail(num));
    const prefetcher = createPrHoverPrefetcher(fetchDetail);
    const onResolved = vi.fn();

    prefetcher.schedule(
      { repoPath: "/repo/a", number: 1884, updatedAt: "2026-01-01T00:00:00Z" },
      { onResolved },
    );
    await vi.advanceTimersByTimeAsync(HOVER_DWELL_MS - 1);
    expect(fetchDetail).toHaveBeenCalledTimes(0);

    await vi.advanceTimersByTimeAsync(1);
    expect(fetchDetail).toHaveBeenCalledTimes(1);
    expect(onResolved).toHaveBeenCalledTimes(1);
    expect(onResolved.mock.calls[0]?.[0].merge_state).toBe("DIRTY");

    // Hovering the same row again hits cache synchronously with zero IPC calls.
    const onResolvedAgain = vi.fn();
    const hit = prefetcher.schedule(
      { repoPath: "/repo/a", number: 1884, updatedAt: "2026-01-01T00:00:00Z" },
      { onResolved: onResolvedAgain },
    );
    expect(hit?.number).toBe(1884);
    expect(onResolvedAgain).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchDetail).toHaveBeenCalledTimes(1);
  });

  it("enforces at most one in-flight hover prefetch at a time and discards cancelled responses", async () => {
    const resolvers: Array<(detail: PullRequestDetail) => void> = [];
    const fetchDetail = vi.fn(
      (_repo: string, _num: number) =>
        new Promise<PullRequestDetail>((resolve) => {
          resolvers.push(resolve);
        }),
    );
    const prefetcher = createPrHoverPrefetcher(fetchDetail);

    const onFirst = vi.fn();
    prefetcher.schedule(
      { repoPath: "/repo/a", number: 1, updatedAt: "t1" },
      { onResolved: onFirst },
    );
    await vi.advanceTimersByTimeAsync(HOVER_DWELL_MS);
    expect(fetchDetail).toHaveBeenCalledTimes(1);

    // Move to PR #2 while #1 is still in flight: must NOT start a concurrent call.
    const onSecond = vi.fn();
    prefetcher.schedule(
      { repoPath: "/repo/a", number: 2, updatedAt: "t1" },
      { onResolved: onSecond },
    );
    await vi.advanceTimersByTimeAsync(HOVER_DWELL_MS);
    expect(fetchDetail).toHaveBeenCalledTimes(1);

    // Resolving #1 must not notify cancelled onFirst, and now kicks off #2.
    resolvers[0]?.(makeDetail(1));
    await vi.advanceTimersByTimeAsync(0);
    expect(onFirst).toHaveBeenCalledTimes(0);
    expect(fetchDetail).toHaveBeenCalledTimes(2);

    resolvers[1]?.(makeDetail(2));
    await vi.advanceTimersByTimeAsync(0);
    expect(onSecond).toHaveBeenCalledTimes(1);
    expect(onSecond.mock.calls[0]?.[0].number).toBe(2);
  });

  it("stops hover prefetching for the session on rate-limit errors without throwing", async () => {
    const fetchDetail = vi.fn(async () => {
      throw new Error("gh: API rate limit exceeded");
    });
    const prefetcher = createPrHoverPrefetcher(fetchDetail);
    const onLoadingChange = vi.fn();

    prefetcher.schedule(
      { repoPath: "/repo/a", number: 10, updatedAt: "t1" },
      { onResolved: vi.fn(), onLoadingChange },
    );
    await vi.advanceTimersByTimeAsync(HOVER_DWELL_MS);
    expect(fetchDetail).toHaveBeenCalledTimes(1);
    expect(isHoverPrefetchRateLimited()).toBe(true);
    expect(onLoadingChange).toHaveBeenLastCalledWith(false);

    // Subsequent hovers issue zero IPC calls for the rest of the session.
    prefetcher.schedule(
      { repoPath: "/repo/a", number: 11, updatedAt: "t1" },
      { onResolved: vi.fn() },
    );
    await vi.advanceTimersByTimeAsync(HOVER_DWELL_MS * 2);
    expect(fetchDetail).toHaveBeenCalledTimes(1);
  });
});
