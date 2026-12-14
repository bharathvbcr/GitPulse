import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import {
  createPrDetailCache,
  createPrHover,
  PR_HOVER_DELAY_MS,
} from "./prDetailCache";
import type { PullRequestDetail, PullRequestInfo } from "./types";

function fakeTimers() {
  let nextId = 1;
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  return {
    scheduled,
    setTimer(fn: () => void, ms: number): number {
      const id = nextId++;
      scheduled.set(id, { fn, ms });
      return id;
    },
    clearTimer(handle: unknown): void {
      scheduled.delete(handle as number);
    },
    flushAll(): void {
      for (const [id, entry] of [...scheduled.entries()]) {
        scheduled.delete(id);
        entry.fn();
      }
    },
  };
}

function makePrInfo(number = 42): PullRequestInfo {
  return {
    number,
    title: "Add DevMap peek popovers",
    state: "OPEN",
    head_ref: "feat/peek",
    base_ref: "main",
    url: `https://github.com/org/repo/pull/${number}`,
    is_draft: false,
    ci_status: "success",
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-02T00:00:00Z",
    review_decision: "APPROVED",
    first_review_at: "2026-12-01T02:00:00Z",
  };
}

function makePrDetail(number = 42): PullRequestDetail {
  return {
    number,
    title: "Add DevMap peek popovers",
    state: "OPEN",
    url: `https://github.com/org/repo/pull/${number}`,
    is_draft: false,
    author: "octocat",
    head_ref: "feat/peek",
    base_ref: "main",
    head_oid: "deadbeef12345678",
    body: "Implements in-place symbol peeks and cached PR hover cards.",
    body_truncated: false,
    additions: 120,
    deletions: 18,
    changed_files: 6,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "APPROVED",
    ci_status: "success",
  };
}

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

describe("createPrDetailCache", () => {
  it("caches per-repository responses within TTL, deduplicates in-flight calls, and evicts on invalidateRepo", async () => {
    let clock = 10_000;
    let resolveDeferred: ((v: PullRequestDetail) => void) | null = null;
    const fetchPrDetail = vi.fn().mockImplementation(
      () =>
        new Promise<PullRequestDetail>((resolve) => {
          resolveDeferred = resolve;
        }),
    );

    const cache = createPrDetailCache({
      fetchPrDetail,
      ttlMs: 30_000,
      now: () => clock,
    });

    // Two concurrent loads (e.g. hover hydration + user clicking expand) share one IPC call.
    const p1 = cache.load("/repo", 42);
    const p2 = cache.load("/repo", 42);
    expect(fetchPrDetail).toHaveBeenCalledTimes(1);

    resolveDeferred!(makePrDetail(42));
    const [d1, d2] = await Promise.all([p1, p2]);
    expect(d1.head_oid).toBe("deadbeef12345678");
    expect(d2).toEqual(d1);

    // Subsequent load within TTL hits cache.
    clock += 10_000;
    const d3 = await cache.load("/repo", 42);
    expect(d3).toEqual(d1);
    expect(fetchPrDetail).toHaveBeenCalledTimes(1);

    // Invalidation forces next load to refetch.
    cache.invalidateRepo("/repo");
    expect(cache.getCached("/repo", 42)).toBeNull();
    fetchPrDetail.mockResolvedValueOnce(makePrDetail(42));
    await cache.load("/repo", 42);
    expect(fetchPrDetail).toHaveBeenCalledTimes(2);

    // TTL expiry also refetches.
    clock += 31_000;
    expect(cache.getCached("/repo", 42)).toBeNull();
  });

  it("never caches failed cmd_github_pr_view reads", async () => {
    const fetchPrDetail = vi
      .fn()
      .mockRejectedValueOnce(new Error("gh rate limited"))
      .mockResolvedValueOnce(makePrDetail(7));

    const cache = createPrDetailCache({ fetchPrDetail });
    await expect(cache.load("/repo", 7)).rejects.toThrow("gh rate limited");
    expect(cache.getCached("/repo", 7)).toBeNull();

    const ok = await cache.load("/repo", 7);
    expect(ok.number).toBe(7);
    expect(fetchPrDetail).toHaveBeenCalledTimes(2);
  });
});

describe("createPrHover", () => {
  it("shows immediate PullRequestInfo, hydrates after >= 350 ms, and reuses cache on expand", async () => {
    const timers = fakeTimers();
    const fetchPrDetail = vi.fn().mockResolvedValue(makePrDetail(42));
    const cache = createPrDetailCache({ fetchPrDetail });
    const hover = createPrHover({
      cache,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    const pr = makePrInfo(42);
    hover.show("/repo", pr, { x: 20, y: 40, width: 300, height: 44 });

    // Immediate metadata is visible before the 350 ms hydration timer fires.
    expect(get(hover)?.pr.title).toBe(pr.title);
    expect(get(hover)?.detail.state).toBe("idle");
    expect(fetchPrDetail).not.toHaveBeenCalled();

    const [entry] = [...timers.scheduled.values()];
    expect(entry.ms).toBeGreaterThanOrEqual(PR_HOVER_DELAY_MS);

    // Dwell finishes -> hydrates detail into shared cache.
    timers.flushAll();
    await flushMicrotasks();

    expect(fetchPrDetail).toHaveBeenCalledTimes(1);
    expect(get(hover)?.detail.state).toBe("ready");

    // Expanding PullRequestDetail now reuses the cached response with 0 extra IPC calls.
    const expandedDetail = await cache.load("/repo", 42);
    expect(expandedDetail.author).toBe("octocat");
    expect(fetchPrDetail).toHaveBeenCalledTimes(1);
  });

  it("cancels hydration timer on pointer leave so fast pointer sweeps never call cmd_github_pr_view", async () => {
    const timers = fakeTimers();
    const fetchPrDetail = vi.fn().mockResolvedValue(makePrDetail(99));
    const cache = createPrDetailCache({ fetchPrDetail });
    const hover = createPrHover({
      cache,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    hover.show("/repo", makePrInfo(99), { x: 20, y: 40 });
    hover.cancelPending();
    hover.hide();

    timers.flushAll();
    await flushMicrotasks();
    expect(fetchPrDetail).not.toHaveBeenCalled();
    expect(get(hover)).toBeNull();
  });
});
