import { describe, expect, it, vi } from "vitest";
import { PrDiffLruCache, type PrDiffCacheKey } from "./prDiffCache";
import type { PullRequestFileDiff } from "./types";

function makeDiff(path: string, patchSize = 64): PullRequestFileDiff {
  return {
    number: 42,
    path,
    previous_path: null,
    status: "modified",
    additions: 2,
    deletions: 1,
    changes: 3,
    patch: "x".repeat(patchSize),
    binary: false,
    patch_unavailable: false,
    truncated: false,
    total_bytes: patchSize,
    page: 1,
  };
}

function key(filePath: string, number = 42): PrDiffCacheKey {
  return { repoPath: "/repo", number, headOid: "a".repeat(40), filePath };
}

describe("PrDiffLruCache", () => {
  it("loads once, serves subsequent reads from cache, and deduplicates in-flight loads", async () => {
    const loader = vi.fn(async (_repo: string, _num: number, path: string) => makeDiff(path));
    const cache = new PrDiffLruCache({ maxEntries: 5, loader });

    const [first, second] = await Promise.all([
      cache.load(key("src/a.ts"), 1),
      cache.load(key("src/a.ts"), 1),
    ]);
    expect(loader).toHaveBeenCalledTimes(1);
    expect(first.path).toBe("src/a.ts");
    expect(second.path).toBe("src/a.ts");

    const third = await cache.load(key("src/a.ts"), 1);
    expect(loader).toHaveBeenCalledTimes(1);
    expect(third.path).toBe("src/a.ts");
  });

  it("evicts the least-recently-used entry when maxEntries is exceeded", () => {
    const cache = new PrDiffLruCache({ maxEntries: 2 });
    cache.set(key("a.ts"), makeDiff("a.ts"));
    cache.set(key("b.ts"), makeDiff("b.ts"));
    // Touch a.ts so b.ts becomes the LRU entry.
    expect(cache.get(key("a.ts"))?.path).toBe("a.ts");
    cache.set(key("c.ts"), makeDiff("c.ts"));

    expect(cache.has(key("a.ts"))).toBe(true);
    expect(cache.has(key("b.ts"))).toBe(false);
    expect(cache.has(key("c.ts"))).toBe(true);
  });

  it("evicts older entries when total byte budget is exceeded", () => {
    const cache = new PrDiffLruCache({ maxEntries: 10, maxBytes: 2500 });
    cache.set(key("a.ts"), makeDiff("a.ts", 600));
    cache.set(key("b.ts"), makeDiff("b.ts", 600));
    expect(cache.size).toBe(1);
    expect(cache.has(key("a.ts"))).toBe(false);
    expect(cache.has(key("b.ts"))).toBe(true);
  });

  it("invalidates only the specified pull request", () => {
    const cache = new PrDiffLruCache({ maxEntries: 10 });
    cache.set(key("a.ts", 42), makeDiff("a.ts"));
    cache.set(key("b.ts", 99), makeDiff("b.ts"));
    cache.invalidatePr("/repo", 42);
    expect(cache.has(key("a.ts", 42))).toBe(false);
    expect(cache.has(key("b.ts", 99))).toBe(true);
  });
});
