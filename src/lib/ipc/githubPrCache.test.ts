import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PullRequestDetail, PullRequestDiff } from "../github/types";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("./invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  PR_DETAIL_TTL_MS,
  createGitHubPrCache,
  diffPayloadBytes,
  invalidatePrCache,
  peekPullRequestDetail,
  peekPullRequestDiff,
  readPullRequestDetail,
  readPullRequestDiff,
} from "./githubPrCache";

function makeDetail(number: number, headOid = "a".repeat(40)): PullRequestDetail {
  return {
    number,
    title: `PR #${number}`,
    state: "OPEN",
    url: `https://github.com/o/r/pull/${number}`,
    is_draft: false,
    author: "alice",
    head_ref: `feat-${number}`,
    base_ref: "main",
    head_oid: headOid,
    body: "Body",
    body_truncated: false,
    additions: 10,
    deletions: 2,
    changed_files: 1,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "APPROVED",
    ci_status: "success",
  };
}

function makeDiff(number: number, patch: string): PullRequestDiff {
  return {
    number,
    patch,
    truncated: false,
    total_bytes: patch.length,
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invalidatePrCache();
});

describe("githubPrCache detail caching", () => {
  it("serves fresh cached detail across unmounts and re-fetches after TTL", async () => {
    let clock = 10_000;
    let reads = 0;
    const cache = createGitHubPrCache({ detailTtlMs: PR_DETAIL_TTL_MS });
    const read = async () => {
      reads += 1;
      return makeDetail(42, `head-${reads}`);
    };

    const first = await cache.readDetail("/repo", 42, { now: () => clock, read });
    expect(reads).toBe(1);
    expect(cache.peekDetail("/repo", 42, { now: () => clock })).toEqual({
      detail: first,
      fresh: true,
    });

    clock += PR_DETAIL_TTL_MS - 1;
    const second = await cache.readDetail("/repo", 42, { now: () => clock, read });
    expect(second).toBe(first);
    expect(reads).toBe(1);

    clock += 2;
    expect(cache.peekDetail("/repo", 42, { now: () => clock })).toEqual({
      detail: first,
      fresh: false,
    });
    const third = await cache.readDetail("/repo", 42, { now: () => clock, read });
    expect(third.head_oid).toBe("head-2");
    expect(reads).toBe(2);
  });

  it("deduplicates concurrent in-flight detail reads", async () => {
    let resolveRead!: (value: PullRequestDetail) => void;
    let reads = 0;
    const cache = createGitHubPrCache();
    const read = () => {
      reads += 1;
      return new Promise<PullRequestDetail>((resolve) => {
        resolveRead = resolve;
      });
    };

    const p1 = cache.readDetail("/repo", 7, { read });
    const p2 = cache.readDetail("/repo", 7, { read });
    expect(reads).toBe(1);
    expect(cache.stats().detailInflight).toBe(1);

    const payload = makeDetail(7);
    resolveRead(payload);
    const [a, b] = await Promise.all([p1, p2]);
    expect(a).toBe(payload);
    expect(b).toBe(payload);
    expect(cache.stats().detailInflight).toBe(0);
  });

  it("never caches rejected detail reads", async () => {
    let reads = 0;
    const cache = createGitHubPrCache();
    const read = async () => {
      reads += 1;
      throw new Error("gh rate limited");
    };

    const results = await Promise.allSettled([
      cache.readDetail("/repo", 9, { read }),
      cache.readDetail("/repo", 9, { read }),
    ]);
    expect(results.map((r) => r.status)).toEqual(["rejected", "rejected"]);
    expect(reads).toBe(1);
    expect(cache.peekDetail("/repo", 9)).toBeNull();

    await expect(cache.readDetail("/repo", 9, { read })).rejects.toThrow("gh rate limited");
    expect(reads).toBe(2);
  });

  it("invokes cmd_github_pr_view once through the default singleton until invalidated", async () => {
    invokeMock.mockResolvedValue(makeDetail(12));
    await readPullRequestDetail("/repo", 12);
    await readPullRequestDetail("/repo", 12);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_github_pr_view", { repoPath: "/repo", number: 12 });
    expect(peekPullRequestDetail("/repo", 12)?.fresh).toBe(true);

    invalidatePrCache("/repo", 12);
    expect(peekPullRequestDetail("/repo", 12)).toBeNull();
    await readPullRequestDetail("/repo", 12);
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });
});

describe("githubPrCache diff LRU and byte budget", () => {
  it("keys diffs by repoPath, number, and head_oid and deduplicates in-flight reads", async () => {
    let reads = 0;
    const cache = createGitHubPrCache();
    const read = async (patch: string) => {
      reads += 1;
      return makeDiff(5, patch);
    };

    const [a, b] = await Promise.all([
      cache.readDiff("/repo", 5, "sha-1", { read: () => read("diff-v1") }),
      cache.readDiff("/repo", 5, "sha-1", { read: () => read("diff-v1") }),
    ]);
    expect(reads).toBe(1);
    expect(a).toBe(b);
    expect(cache.peekDiff("/repo", 5, "sha-1")?.patch).toBe("diff-v1");

    // Different head_oid fetches fresh diff
    const next = await cache.readDiff("/repo", 5, "sha-2", { read: () => read("diff-v2") });
    expect(reads).toBe(2);
    expect(next.patch).toBe("diff-v2");
  });

  it("evicts least-recently-used diffs when maxDiffEntries is exceeded", async () => {
    const cache = createGitHubPrCache({ maxDiffEntries: 2, maxDiffBytes: 1024 });
    await cache.readDiff("/repo", 1, "sha-1", { read: async () => makeDiff(1, "p1") });
    await cache.readDiff("/repo", 2, "sha-2", { read: async () => makeDiff(2, "p2") });
    // Touch PR #1 so PR #2 becomes least recently used
    expect(cache.peekDiff("/repo", 1, "sha-1")?.patch).toBe("p1");

    await cache.readDiff("/repo", 3, "sha-3", { read: async () => makeDiff(3, "p3") });
    expect(cache.peekDiff("/repo", 1, "sha-1")?.patch).toBe("p1");
    expect(cache.peekDiff("/repo", 2, "sha-2")).toBeNull();
    expect(cache.peekDiff("/repo", 3, "sha-3")?.patch).toBe("p3");
    expect(cache.stats().diffEntries).toBe(2);
  });

  it("evicts least-recently-used diffs to stay within maxDiffBytes and never retains oversized diffs", async () => {
    const cache = createGitHubPrCache({ maxDiffEntries: 10, maxDiffBytes: 100 });
    const d1 = makeDiff(1, "a".repeat(60));
    const d2 = makeDiff(2, "b".repeat(60));
    const huge = makeDiff(3, "c".repeat(120));

    await cache.readDiff("/repo", 1, "s1", { read: async () => d1 });
    expect(cache.stats().diffBytes).toBe(diffPayloadBytes(d1));

    // Storing d2 (60B) would exceed 100B budget, so d1 is evicted
    await cache.readDiff("/repo", 2, "s2", { read: async () => d2 });
    expect(cache.peekDiff("/repo", 1, "s1")).toBeNull();
    expect(cache.peekDiff("/repo", 2, "s2")).toBe(d2);
    expect(cache.stats().diffBytes).toBe(60);

    // Oversized diff is returned to caller without exceeding budget or evicting valid entries
    const gotHuge = await cache.readDiff("/repo", 3, "s3", { read: async () => huge });
    expect(gotHuge).toBe(huge);
    expect(cache.peekDiff("/repo", 3, "s3")).toBeNull();
    expect(cache.stats().diffBytes).toBe(60);
  });

  it("never caches rejected diff reads and ignores stale completions after invalidation", async () => {
    const cache = createGitHubPrCache();
    await expect(
      cache.readDiff("/repo", 1, "s1", {
        read: async () => {
          throw new Error("diff failed");
        },
      }),
    ).rejects.toThrow("diff failed");
    expect(cache.peekDiff("/repo", 1, "s1")).toBeNull();

    // Mid-flight invalidation prevents stale completion from populating cache
    let resolveDiff!: (value: PullRequestDiff) => void;
    const inflight = cache.readDiff("/repo", 2, "s2", {
      read: () =>
        new Promise<PullRequestDiff>((resolve) => {
          resolveDiff = resolve;
        }),
    });
    cache.invalidate("/repo");
    resolveDiff(makeDiff(2, "stale"));
    await inflight;
    expect(cache.peekDiff("/repo", 2, "s2")).toBeNull();
  });

  it("scopes invalidation to the target repository only", async () => {
    invokeMock.mockImplementation(async (cmd: string, args: { number: number }) => {
      if (cmd === "cmd_github_pr_view") return makeDetail(args.number);
      if (cmd === "cmd_github_pr_diff") return makeDiff(args.number, "patch");
      throw new Error(`unexpected ${cmd}`);
    });
    await readPullRequestDetail("/repo-a", 1);
    await readPullRequestDiff("/repo-a", 1, "sha-a");
    await readPullRequestDetail("/repo-b", 1);
    await readPullRequestDiff("/repo-b", 1, "sha-b");

    invalidatePrCache("/repo-a");
    expect(peekPullRequestDetail("/repo-a", 1)).toBeNull();
    expect(peekPullRequestDiff("/repo-a", 1, "sha-a")).toBeNull();
    expect(peekPullRequestDetail("/repo-b", 1)).not.toBeNull();
    expect(peekPullRequestDiff("/repo-b", 1, "sha-b")).not.toBeNull();
  });
});
