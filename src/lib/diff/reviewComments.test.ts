import { describe, expect, it, vi } from "vitest";
import { flushPendingWrites } from "../async/deferredWrite";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import {
  createReviewCommentsStore,
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  MAX_REVIEW_COMMENT_SCOPES,
  MAX_STORED_REVIEW_COMMENTS,
  REVIEW_COMMENTS_STORAGE_KEY,
  reviewCommentsStore,
  type ReviewCommentStorageLike,
} from "./reviewComments";

function createMemoryStorage(): ReviewCommentStorageLike & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem(key: string) {
      return data.has(key) ? data.get(key)! : null;
    },
    setItem(key: string, value: string) {
      data.set(key, value);
    },
  };
}

describe("reviewCommentsStore and agent dispatch", () => {
  it("adds, updates, toggles resolved, removes, and formats anchored multi-file review comments", () => {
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
    expect(c1!.resolved).toBe(false);
    expect(c2!.resolved).toBe(false);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(2);

    const formatted = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope), {
      label: "worktree diff",
    });
    expect(formatted.includedCount).toBe(2);
    expect(formatted.omittedCount).toBe(0);
    expect(formatted.totalCount).toBe(2);
    expect(formatted.text).toContain("Please address these 2 review comments (worktree diff):");
    expect(formatted.text).toContain("1. src/a.ts:12-14");
    expect(formatted.text).toContain("+ const x = foo();");
    expect(formatted.text).toContain("Note: Handle null case here.");
    expect(formatted.text).toContain("2. src/b.ts:40");
    expect(formatted.text).toContain("Note: Keep backwards compat.");

    // Inline update
    reviewCommentsStore.update(scope, c1!.id, "Updated note.");
    expect(reviewCommentsStore.forScope(scope)[0].note).toBe("Updated note.");

    // Toggle resolved excludes comment from default agent prompt
    reviewCommentsStore.toggleResolved(scope, c1!.id);
    expect(reviewCommentsStore.forScope(scope)[0].resolved).toBe(true);

    const openOnly = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope));
    expect(openOnly.totalCount).toBe(1);
    expect(openOnly.includedCount).toBe(1);
    expect(openOnly.omittedCount).toBe(0);
    expect(openOnly.text).not.toContain("Updated note.");
    expect(openOnly.text).toContain("Keep backwards compat.");

    const withResolved = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope), {
      includeResolved: true,
    });
    expect(withResolved.totalCount).toBe(2);
    expect(withResolved.includedCount).toBe(2);
    expect(withResolved.text).toContain("Updated note.");

    // Reopen
    reviewCommentsStore.toggleResolved(scope, c1!.id);
    expect(reviewCommentsStore.forScope(scope)[0].resolved).toBe(false);

    // Blank update removes comment
    reviewCommentsStore.update(scope, c1!.id, "   ");
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(1);

    reviewCommentsStore.remove(scope, c2!.id);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(0);
    reviewCommentsStore.clearScope(scope);
  });

  it("persists comments and resolved state to localStorage and restores on reload", () => {
    const storage = createMemoryStorage();
    const store1 = createReviewCommentsStore({ storage, registerPageHide: false });

    const added = store1.add({
      scopeKey: "diff:/repo\u0000\u0000",
      filePath: "src/main.ts",
      startLine: 5,
      endLine: 8,
      side: "new",
      snippet: "+ init();",
      note: "Check error handling",
    });
    expect(added).not.toBeNull();
    store1.toggleResolved("diff:/repo\u0000\u0000", added!.id);
    store1.flush();

    const raw = storage.getItem(REVIEW_COMMENTS_STORAGE_KEY);
    expect(raw).not.toBeNull();

    // Simulate full page reload by creating a fresh store instance over the same storage
    const store2 = createReviewCommentsStore({ storage, registerPageHide: false });
    const restored = store2.forScope("diff:/repo\u0000\u0000");
    expect(restored).toHaveLength(1);
    expect(restored[0]).toMatchObject({
      id: added!.id,
      filePath: "src/main.ts",
      startLine: 5,
      endLine: 8,
      side: "new",
      note: "Check error handling",
      resolved: true,
    });
  });

  it("flushes deferred writes on flushPendingWrites (pagehide/exit)", () => {
    const storage = createMemoryStorage();
    const store = createReviewCommentsStore({
      storage,
      flushDelayMs: 60_000,
      registerPageHide: true,
    });

    store.add({
      scopeKey: "diff:/flush-test",
      filePath: "src/flush.ts",
      startLine: 3,
      note: "Must survive abrupt exit",
    });
    // Not written yet while deferred timer is pending
    expect(storage.getItem(REVIEW_COMMENTS_STORAGE_KEY)).toBeNull();

    flushPendingWrites();
    expect(storage.getItem(REVIEW_COMMENTS_STORAGE_KEY)).toContain("Must survive abrupt exit");
  });

  it("handles corrupt JSON and storage quota errors without throwing", () => {
    const corruptStorage = createMemoryStorage();
    corruptStorage.setItem(REVIEW_COMMENTS_STORAGE_KEY, "{not-valid-json");
    const storeFromCorrupt = createReviewCommentsStore({
      storage: corruptStorage,
      registerPageHide: false,
    });
    expect(storeFromCorrupt.forScope("anything")).toEqual([]);

    const quotaStorage: ReviewCommentStorageLike = {
      getItem: () => null,
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    const storeQuota = createReviewCommentsStore({
      storage: quotaStorage,
      registerPageHide: false,
    });
    expect(() => {
      storeQuota.add({
        scopeKey: "s1",
        filePath: "src/a.ts",
        startLine: 1,
        note: "Still kept in memory",
      });
      storeQuota.flush();
    }).not.toThrow();
    expect(storeQuota.forScope("s1")).toHaveLength(1);
  });

  it("enforces LRU scope cap (64) and total stored comment cap (300)", () => {
    const storage = createMemoryStorage();
    const store = createReviewCommentsStore({ storage, registerPageHide: false });

    // Add 70 distinct scopes — oldest 6 should be evicted
    for (let i = 0; i < MAX_REVIEW_COMMENT_SCOPES + 6; i += 1) {
      store.add({
        scopeKey: `scope-${i}`,
        filePath: "src/file.ts",
        startLine: i + 1,
        note: `Comment in scope ${i}`,
      });
    }
    store.flush();
    expect(store.forScope("scope-0")).toHaveLength(0);
    expect(store.forScope("scope-5")).toHaveLength(0);
    expect(store.forScope("scope-6")).toHaveLength(1);
    expect(store.forScope(`scope-${MAX_REVIEW_COMMENT_SCOPES + 5}`)).toHaveLength(1);

    // Add 350 comments into a single scope — capped at 300 newest comments
    const bigScope = "big-scope";
    for (let i = 0; i < MAX_STORED_REVIEW_COMMENTS + 50; i += 1) {
      store.add({
        scopeKey: bigScope,
        filePath: "src/big.ts",
        startLine: i + 1,
        note: `Big note ${i}`,
      });
    }
    store.flush();
    const kept = store.forScope(bigScope);
    expect(kept).toHaveLength(MAX_STORED_REVIEW_COMMENTS);
    expect(kept[0].note).toBe("Big note 50");
    expect(kept[kept.length - 1].note).toBe(`Big note ${MAX_STORED_REVIEW_COMMENTS + 49}`);
  });

  it("caps formatted prompts at AGENT_MESSAGE_MAX_BYTES with an exact omission notice", () => {
    const encoder = new TextEncoder();
    const comments = Array.from({ length: 40 }, (_, i) => ({
      id: `c-${i}`,
      scopeKey: "diff:/big",
      filePath: `src/module-${i}.ts`,
      startLine: i + 1,
      endLine: i + 2,
      side: "new" as const,
      snippet: `+ const payload_${i} = "${"x".repeat(120)}";`,
      note: `Detailed review feedback #${i} with unicode — café 🚀 ${"y".repeat(180)}`,
      createdAt: i,
      resolved: false,
    }));

    const result = formatReviewCommentsForAgent(comments, { label: "large diff" });
    expect(result.totalCount).toBe(40);
    expect(result.includedCount).toBeGreaterThan(0);
    expect(result.omittedCount).toBeGreaterThan(0);
    expect(result.includedCount + result.omittedCount).toBe(40);
    expect(encoder.encode(result.text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(result.text).toContain(
      `(${result.omittedCount} additional review comment${result.omittedCount === 1 ? "" : "s"} omitted to fit the prompt size limit.)`,
    );
  });

  it("dispatches formatted comments to terminal or Mavi bridge and returns counts", async () => {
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
        resolved: false,
      },
      {
        id: "2",
        scopeKey: "pr:42",
        filePath: "src/app.ts",
        startLine: 9,
        endLine: 9,
        side: "new" as const,
        snippet: "+ return ok;",
        note: "Already fixed.",
        createdAt: 2,
        resolved: true,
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
    expect(resTerm.totalCount).toBe(1);
    expect(sendToTerminal).toHaveBeenCalledWith(expect.stringContaining("PR #42"), "/repo");
    expect(sendToTerminal).toHaveBeenCalledWith(expect.not.stringContaining("Already fixed."), "/repo");

    const resMavi = await dispatchReviewCommentsToAgent(
      comments,
      { target: "mavi", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resMavi.sent).toBe(true);
    expect(resMavi.includedCount).toBe(1);
    expect(sendToMavi).toHaveBeenCalledWith(expect.stringContaining("src/app.ts:7"));

    // When all comments are resolved, nothing is dispatched
    const resResolvedOnly = await dispatchReviewCommentsToAgent(
      [comments[1]],
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resResolvedOnly.sent).toBe(false);
    expect(resResolvedOnly.totalCount).toBe(0);
  });
});
