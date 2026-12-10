import { describe, expect, it, vi } from "vitest";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import {
  buildReviewBundlePointerPrompt,
  createReviewCommentsStore,
  dispatchReviewCommentsToAgent,
  estimateReviewBundle,
  extractRepoPathFromScope,
  formatReviewCommentsForAgent,
  formatReviewCommentsMarkdown,
  reviewCommentsStore,
  type ReviewComment,
  type ReviewSessionPersistence,
} from "./reviewComments";

function makeComment(index: number, noteLength = 30): ReviewComment {
  return {
    id: `c-${index}`,
    scopeKey: "diff:/repo\u0000\u0000",
    filePath: `src/file-${index % 5}.ts`,
    startLine: 10 + index,
    endLine: 12 + index,
    side: "new",
    snippet: `+ const value${index} = computeSomething(${index});`,
    note: `Review note ${index}: ${"x".repeat(noteLength)}`,
    createdAt: 1000 + index,
  };
}

describe("reviewCommentsStore and agent dispatch", () => {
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

  it("dispatches formatted comments inline to terminal or Mavi bridge when under 8,192 bytes", async () => {
    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();
    const writeBundle = vi.fn(async () => "/tmp/unused.md");
    const comments = [
      {
        id: "1",
        scopeKey: "pr:/repo:42:abc",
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
      { sendToTerminal, sendToMavi, writeBundle },
    );
    expect(resTerm.sent).toBe(true);
    expect(resTerm.mode).toBe("inline");
    expect(resTerm.includedCount).toBe(1);
    expect(resTerm.bundlePath).toBeNull();
    expect(writeBundle).not.toHaveBeenCalled();
    expect(sendToTerminal).toHaveBeenCalledWith(expect.stringContaining("PR #42"), "/repo");

    const resMavi = await dispatchReviewCommentsToAgent(
      comments,
      { target: "mavi", prNumber: 42 },
      { sendToTerminal, sendToMavi, writeBundle },
    );
    expect(resMavi.sent).toBe(true);
    expect(resMavi.mode).toBe("inline");
    expect(resMavi.includedCount).toBe(1);
    expect(resMavi.bundlePath).toBeNull();
    expect(sendToMavi).toHaveBeenCalledWith(expect.stringContaining("src/app.ts:7"));
  });

  it("switches to file-backed handoff when payload exceeds AGENT_MESSAGE_MAX_BYTES without dropping comments", async () => {
    const comments = Array.from({ length: 24 }, (_, idx) => makeComment(idx + 1, 500));
    const estimate = estimateReviewBundle(comments, { label: "worktree diff" });
    expect(estimate.byteLength).toBeGreaterThan(AGENT_MESSAGE_MAX_BYTES);
    expect(estimate.requiresFileBundle).toBe(true);

    const fullMarkdown = formatReviewCommentsMarkdown(comments, { label: "worktree diff" });
    expect(fullMarkdown).toContain("1. src/file-1.ts:11-13");
    expect(fullMarkdown).toContain("24. src/file-4.ts:34-36");

    const bundlePath = "/Users/dev/.cache/waylode/review-bundles/review-bundle-abc123.md";
    const writeBundle = vi.fn(async () => bundlePath);
    const sendToTerminal = vi.fn<(text: string, checkout?: string) => Promise<boolean>>(
      async () => true,
    );
    const sendToMavi = vi.fn<(text: string) => void>();

    const result = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", label: "worktree diff" },
      { sendToTerminal, sendToMavi, writeBundle },
    );

    expect(result.sent).toBe(true);
    expect(result.mode).toBe("file-bundle");
    expect(result.includedCount).toBe(24);
    expect(result.bundlePath).toBe(bundlePath);
    expect(writeBundle).toHaveBeenCalledWith("/repo", fullMarkdown, "worktree diff");
    expect(sendToTerminal).toHaveBeenCalledTimes(1);

    const dispatchedPrompt = sendToTerminal.mock.calls[0]?.[0] ?? "";
    expect(new TextEncoder().encode(dispatchedPrompt).length).toBeLessThanOrEqual(
      AGENT_MESSAGE_MAX_BYTES,
    );
    expect(dispatchedPrompt).toContain(bundlePath);
    expect(dispatchedPrompt).toContain("all 24 review comments");
  });

  it("surfaces an explicit error instead of silently truncating if writing the bundle file fails", async () => {
    const comments = Array.from({ length: 20 }, (_, idx) => makeComment(idx + 1, 600));
    const writeBundle = vi.fn(async () => {
      throw new Error("disk full");
    });
    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();

    const result = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", label: "worktree diff" },
      { sendToTerminal, sendToMavi, writeBundle },
    );

    expect(result.sent).toBe(false);
    expect(result.mode).toBe("file-bundle");
    expect(result.includedCount).toBe(0);
    expect(result.bundlePath).toBeNull();
    expect(result.error).toContain("disk full");
    expect(sendToTerminal).not.toHaveBeenCalled();
    expect(sendToMavi).not.toHaveBeenCalled();
  });

  it("hydrates from persistence and debounces save/clear mutations", async () => {
    const scopeKey = "diff:/work/app\u0000\u0000";
    const persistedComment: ReviewComment = {
      id: "persisted-1",
      scopeKey,
      filePath: "src/index.ts",
      startLine: 5,
      endLine: 8,
      side: "new",
      snippet: "+ init();",
      note: "Survived restart",
      createdAt: 500,
    };

    const persistence: ReviewSessionPersistence = {
      load: vi.fn(async () => ({ [scopeKey]: [persistedComment] })),
      save: vi.fn(async () => {}),
      clear: vi.fn(async () => {}),
      writeBundle: vi.fn(async () => "/tmp/b.md"),
    };

    const store = createReviewCommentsStore(persistence, 10);
    await store.hydrateRepo("/work/app");
    expect(store.forScope(scopeKey)).toHaveLength(1);
    expect(store.forScope(scopeKey)[0].note).toBe("Survived restart");

    const added = store.add({
      scopeKey,
      filePath: "src/index.ts",
      startLine: 20,
      endLine: 22,
      note: "New note",
    });
    expect(added).not.toBeNull();

    store.update(scopeKey, added!.id, "Edited note");
    await store.flushPendingForTest();
    expect(persistence.save).toHaveBeenCalledTimes(1);
    expect(persistence.save).toHaveBeenCalledWith(
      "/work/app",
      scopeKey,
      expect.arrayContaining([
        expect.objectContaining({ id: "persisted-1" }),
        expect.objectContaining({ id: added!.id, note: "Edited note" }),
      ]),
    );

    store.clearScope(scopeKey);
    expect(store.forScope(scopeKey)).toHaveLength(0);
    expect(persistence.clear).toHaveBeenCalledWith("/work/app", scopeKey);
  });

  it("extracts repo paths from diff and PR scope keys including Windows drive letters", () => {
    expect(extractRepoPathFromScope("diff:/Users/dev/repo\u0000abc\u0000")).toBe("/Users/dev/repo");
    expect(extractRepoPathFromScope("pr:/Users/dev/repo:42:deadbeef")).toBe("/Users/dev/repo");
    expect(extractRepoPathFromScope("pr:C:\\work\\repo:12:abc")).toBe("C:\\work\\repo");
    expect(extractRepoPathFromScope("unknown")).toBeNull();
  });

  it("keeps pointer prompt strictly within AGENT_MESSAGE_MAX_BYTES even with many files", () => {
    const comments = Array.from({ length: 40 }, (_, i) => ({
      ...makeComment(i, 20),
      filePath: `src/deeply/nested/module-${i}/component-${i}.svelte`,
    }));
    const prompt = buildReviewBundlePointerPrompt(comments, "/tmp/review-bundle.md", {
      prNumber: 99,
    });
    expect(new TextEncoder().encode(prompt).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(prompt).toContain("/tmp/review-bundle.md");
    expect(prompt).toContain("more file(s)");
  });
});
