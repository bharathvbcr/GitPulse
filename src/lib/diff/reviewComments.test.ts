import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  REVIEW_COMMENTS_STORAGE_KEY,
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  partitionReviewCommentsForAgent,
  reviewCommentsStore,
  utf8ByteLength,
  type ReviewComment,
} from "./reviewComments";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

function createMemoryStorage(options: { throwOnSet?: boolean } = {}) {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (options.throwOnSet) {
        throw new Error("QuotaExceededError");
      }
      map.set(key, value);
    },
    removeItem: (key: string) => {
      map.delete(key);
    },
    clear: () => {
      map.clear();
    },
    key: (i: number) => [...map.keys()][i] ?? null,
    get length() {
      return map.size;
    },
    rawMap: map,
  };
}

describe("reviewCommentsStore and agent dispatch", () => {
  beforeEach(() => {
    Object.defineProperty(globalThis, "localStorage", {
      value: createMemoryStorage(),
      configurable: true,
    });
    reviewCommentsStore.reloadForTest();
  });

  it("adds, updates, removes, and formats anchored multi-file review comments", () => {
    const scope = "repo:/tmp/r:work";
    reviewCommentsStore.clearScope(scope);

    const c1 = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/a.ts",
      startLine: 12,
      endLine: 14,
      side: "new",
      snippet: "+ const x = foo();",
      note: "Handle null case here.",
    });
    const c2 = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/b.ts",
      startLine: 40,
      side: "new",
      snippet: "- oldCall();",
      note: "Keep backwards compat.",
    });

    expect(c1).not.toBeNull();
    expect(c2).not.toBeNull();
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(2);

    const formatted = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope), {
      label: "worktree diff",
    });
    expect(formatted).toContain("Please address these 2 review comments (worktree diff):");
    expect(formatted).toContain("1. src/a.ts:12-14");
    expect(formatted).toContain("+ const x = foo();");
    expect(formatted).toContain("Note: Handle null case here.");
    expect(formatted).toContain("2. src/b.ts:40");
    expect(formatted).toContain("Note: Keep backwards compat.");

    reviewCommentsStore.update(scope, c1!.id, "Updated note.");
    expect(reviewCommentsStore.forScope(scope)[0].note).toBe("Updated note.");

    reviewCommentsStore.remove(scope, c1!.id);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(1);
    reviewCommentsStore.clearScope(scope);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(0);
  });

  it("dispatches formatted comments to terminal or Mavi bridge", async () => {
    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();
    const comments = [
      {
        id: "1",
        scopeKey: "pr:42",
        filePath: "src/app.ts",
        startLine: 7,
        endLine: 7,
        side: "new" as const,
        snippet: "+ return null;",
        note: "Should throw instead.",
        createdAt: 1,
      },
    ];

    const resTerm = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resTerm.sent).toBe(true);
    expect(resTerm.includedCount).toBe(1);
    expect(resTerm.omittedCount).toBe(0);
    expect(resTerm.batchIndex).toBe(0);
    expect(resTerm.batchCount).toBe(1);
    expect(sendToTerminal).toHaveBeenCalledWith(expect.stringContaining("PR #42"), "/repo");

    const resMavi = await dispatchReviewCommentsToAgent(
      comments,
      { target: "mavi", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resMavi.sent).toBe(true);
    expect(resMavi.includedCount).toBe(1);
    expect(resMavi.omittedCount).toBe(0);
    expect(sendToMavi).toHaveBeenCalledWith(expect.stringContaining("src/app.ts:7"));
  });

  it("persists review comments to localStorage and hydrates cleanly across reloads", () => {
    const storage = createMemoryStorage();
    Object.defineProperty(globalThis, "localStorage", {
      value: storage,
      configurable: true,
    });
    reviewCommentsStore.reloadForTest();

    const scope = "diff:/repo/a\u0000\u0000";
    const added = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/lib/diff/reviewComments.ts",
      startLine: 46,
      endLine: 52,
      side: "new",
      snippet: "+ persist to localStorage",
      note: "Keep 64-scope LRU cap.",
    });
    expect(added).not.toBeNull();
    expect(storage.getItem(REVIEW_COMMENTS_STORAGE_KEY)).toContain("Keep 64-scope LRU cap.");

    // Simulate reload and verify hydration
    reviewCommentsStore.reloadForTest();
    const restored = reviewCommentsStore.forScope(scope);
    expect(restored).toHaveLength(1);
    expect(restored[0].filePath).toBe("src/lib/diff/reviewComments.ts");
    expect(restored[0].startLine).toBe(46);
    expect(restored[0].endLine).toBe(52);
    expect(restored[0].note).toBe("Keep 64-scope LRU cap.");

    // Updating persists across reloads too
    reviewCommentsStore.update(scope, restored[0].id, "Updated persisted note.");
    reviewCommentsStore.reloadForTest();
    expect(reviewCommentsStore.forScope(scope)[0].note).toBe("Updated persisted note.");
  });

  it("handles corrupt localStorage JSON and storage quota errors without throwing", () => {
    const corruptStorage = createMemoryStorage();
    corruptStorage.setItem(REVIEW_COMMENTS_STORAGE_KEY, "{not-valid-json");
    Object.defineProperty(globalThis, "localStorage", {
      value: corruptStorage,
      configurable: true,
    });
    reviewCommentsStore.reloadForTest();
    expect(reviewCommentsStore.forScope("any")).toEqual([]);

    // Quota error falls back cleanly to in-memory state
    const failingStorage = createMemoryStorage({ throwOnSet: true });
    Object.defineProperty(globalThis, "localStorage", {
      value: failingStorage,
      configurable: true,
    });
    reviewCommentsStore.reloadForTest();

    const added = reviewCommentsStore.add({
      scopeKey: "scope:quota",
      filePath: "src/a.ts",
      startLine: 5,
      note: "In-memory fallback works.",
    });
    expect(added).not.toBeNull();
    expect(reviewCommentsStore.forScope("scope:quota")).toHaveLength(1);
  });

  it("enforces the 64-scope LRU cap on localStorage persistence", () => {
    const storage = createMemoryStorage();
    Object.defineProperty(globalThis, "localStorage", {
      value: storage,
      configurable: true,
    });
    reviewCommentsStore.reloadForTest();

    for (let i = 0; i < 64; i += 1) {
      reviewCommentsStore.add({
        scopeKey: `scope:${i}`,
        filePath: `src/file-${i}.ts`,
        startLine: i + 1,
        note: `Comment ${i}`,
      });
    }

    // Touch scope:0 so it becomes most recently used; scope:1 should be evicted next.
    const scope0First = reviewCommentsStore.forScope("scope:0")[0];
    reviewCommentsStore.update("scope:0", scope0First.id, "Refreshed scope 0");

    reviewCommentsStore.add({
      scopeKey: "scope:64",
      filePath: "src/file-64.ts",
      startLine: 65,
      note: "Comment 64",
    });

    reviewCommentsStore.reloadForTest();
    expect(reviewCommentsStore.forScope("scope:0")).toHaveLength(1);
    expect(reviewCommentsStore.forScope("scope:0")[0].note).toBe("Refreshed scope 0");
    expect(reviewCommentsStore.forScope("scope:1")).toHaveLength(0);
    expect(reviewCommentsStore.forScope("scope:64")).toHaveLength(1);

    const parsed = JSON.parse(storage.getItem(REVIEW_COMMENTS_STORAGE_KEY) ?? "{}");
    expect(Object.keys(parsed)).toHaveLength(64);
  });

  it("truncates a single oversized comment cleanly so payload never exceeds AGENT_MESSAGE_MAX_BYTES", () => {
    const hugeNote = `${"🚀".repeat(500)} ${"x".repeat(12_000)}`;
    const hugeComment: ReviewComment = {
      id: "oversize-1",
      scopeKey: "scope:huge",
      filePath: "src/huge.ts",
      startLine: 10,
      endLine: 25,
      side: "new",
      snippet: `+ ${"code(); ".repeat(600)}`,
      note: hugeNote,
      createdAt: 1,
    };

    const batches = partitionReviewCommentsForAgent([hugeComment], { label: "worktree diff" });
    expect(batches).toHaveLength(1);
    expect(batches[0].includedCount).toBe(1);
    expect(batches[0].omittedCount).toBe(0);
    expect(batches[0].truncated).toBe(true);
    expect(batches[0].bytes).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(utf8ByteLength(batches[0].text)).toBe(batches[0].bytes);
    expect(batches[0].text).toContain("src/huge.ts:10-25");
  });

  it("partitions large queues into deterministic 8,192-byte batches with zero silent drops", async () => {
    const comments: ReviewComment[] = Array.from({ length: 12 }, (_, idx) => ({
      id: `c-${idx + 1}`,
      scopeKey: "scope:batch",
      filePath: `src/module-${idx + 1}.ts`,
      startLine: 10 + idx,
      endLine: 14 + idx,
      side: "new",
      snippet: `+ const item${idx + 1} = "${"a".repeat(250)}";`,
      note: `Detailed review note #${idx + 1}: ${"explain edge case ".repeat(45)}`,
      createdAt: idx + 1,
    }));

    const batches = partitionReviewCommentsForAgent(comments, { label: "worktree diff" });
    expect(batches.length).toBeGreaterThan(1);

    let totalIncluded = 0;
    const seenIds = new Set<string>();
    for (let i = 0; i < batches.length; i += 1) {
      const batch = batches[i];
      expect(batch.batchIndex).toBe(i);
      expect(batch.batchCount).toBe(batches.length);
      expect(batch.bytes).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
      expect(utf8ByteLength(batch.text)).toBe(batch.bytes);
      expect(batch.includedCount + batch.omittedCount).toBe(comments.length);
      expect(batch.text).toContain(`batch ${i + 1} of ${batches.length}`);
      totalIncluded += batch.includedCount;
      for (const c of batch.comments) seenIds.add(c.id);
    }

    expect(totalIncluded).toBe(comments.length);
    expect(seenIds.size).toBe(comments.length);

    // Dispatching batch 0 and batch 1 reports exact sent and remaining counts.
    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();

    const res0 = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", label: "worktree diff", batchIndex: 0 },
      { sendToTerminal, sendToMavi },
    );
    expect(res0.sent).toBe(true);
    expect(res0.batchIndex).toBe(0);
    expect(res0.batchCount).toBe(batches.length);
    expect(res0.includedCount).toBe(batches[0].includedCount);
    expect(res0.omittedCount).toBe(comments.length - batches[0].includedCount);
    expect(utf8ByteLength(res0.text)).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);

    const res1 = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", label: "worktree diff", batchIndex: 1 },
      { sendToTerminal, sendToMavi },
    );
    expect(res1.sent).toBe(true);
    expect(res1.batchIndex).toBe(1);
    expect(res1.includedCount).toBe(batches[1].includedCount);
    expect(res1.omittedCount).toBe(comments.length - batches[1].includedCount);
  });
});
