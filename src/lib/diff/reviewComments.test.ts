import { describe, expect, it, vi } from "vitest";
import {
  createReviewCommentsStore,
  dispatchReviewCommentsToAgent,
  formatDispatchToast,
  formatFullReviewBundleMarkdown,
  formatReviewCommentsForAgent,
  reviewCommentsStore,
  type ReviewComment,
  type ReviewCommentsIpc,
} from "./reviewComments";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

function makeComment(overrides: Partial<ReviewComment> = {}): ReviewComment {
  return {
    id: overrides.id ?? "c1",
    scopeKey: overrides.scopeKey ?? "diff:/repo|HEAD|main",
    repoPath: overrides.repoPath ?? "/repo",
    runId: overrides.runId ?? null,
    filePath: overrides.filePath ?? "src/a.ts",
    startLine: overrides.startLine ?? 10,
    endLine: overrides.endLine ?? 10,
    side: overrides.side ?? "new",
    snippet: overrides.snippet ?? "+ const x = 1;",
    note: overrides.note ?? "Check edge case.",
    resolved: overrides.resolved ?? false,
    createdAt: overrides.createdAt ?? 1000,
    updatedAt: overrides.updatedAt ?? 1000,
  };
}

describe("reviewCommentsStore and agent dispatch", () => {
  it("adds, updates, resolves, removes, and formats anchored multi-file review comments in memory fallback", () => {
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
    expect(formatted.includedCount).toBe(2);
    expect(formatted.omittedCount).toBe(0);
    expect(formatted.totalCount).toBe(2);
    expect(formatted.text).toContain("Please address these 2 review comments (worktree diff):");
    expect(formatted.text).toContain("1. src/a.ts:12-14");
    expect(formatted.text).toContain("+ const x = foo();");
    expect(formatted.text).toContain("Note: Handle null case here.");
    expect(formatted.text).toContain("2. src/b.ts:40");
    expect(formatted.text).toContain("Note: Keep backwards compat.");

    reviewCommentsStore.update(scope, c1!.id, "Updated note.");
    expect(reviewCommentsStore.forScope(scope)[0].note).toBe("Updated note.");

    // Resolving c1 excludes it from default agent prompt formatting.
    reviewCommentsStore.toggleResolved(scope, c1!.id);
    expect(reviewCommentsStore.forScope(scope)[0].resolved).toBe(true);
    const unresolvedOnly = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope));
    expect(unresolvedOnly.totalCount).toBe(1);
    expect(unresolvedOnly.includedCount).toBe(1);
    expect(unresolvedOnly.text).not.toContain("Updated note.");
    expect(unresolvedOnly.text).toContain("Keep backwards compat.");

    const includingResolved = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope), {
      includeResolved: true,
    });
    expect(includingResolved.totalCount).toBe(2);
    expect(includingResolved.text).toContain("Updated note.");

    reviewCommentsStore.remove(scope, c1!.id);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(1);
    reviewCommentsStore.clearScope(scope);
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(0);
  });

  it("persists through IPC round-trips and synchronizes across windows", async () => {
    const db = new Map<string, ReviewComment[]>();
    let changeHandler: ((scopeKey: string) => void) | null = null;

    const ipc: ReviewCommentsIpc = {
      list: vi.fn(async (scopeKey) => [...(db.get(scopeKey) ?? [])]),
      add: vi.fn(async (input) => {
        const saved: ReviewComment = {
          ...input,
          resolved: false,
          createdAt: 2000,
          updatedAt: 2000,
        };
        db.set(input.scopeKey, [...(db.get(input.scopeKey) ?? []), saved]);
        return saved;
      }),
      update: vi.fn(async (scopeKey, id, note) => {
        const list = db.get(scopeKey) ?? [];
        const updated = list.map((c) => (c.id === id ? { ...c, note, updatedAt: 3000 } : c));
        db.set(scopeKey, updated);
        return updated.find((c) => c.id === id)!;
      }),
      toggleResolved: vi.fn(async (scopeKey, id, resolved) => {
        const list = db.get(scopeKey) ?? [];
        const updated = list.map((c) =>
          c.id === id ? { ...c, resolved: resolved ?? !c.resolved, updatedAt: 4000 } : c,
        );
        db.set(scopeKey, updated);
        return updated.find((c) => c.id === id)!;
      }),
      remove: vi.fn(async (scopeKey, id) => {
        const list = db.get(scopeKey) ?? [];
        db.set(
          scopeKey,
          list.filter((c) => c.id !== id),
        );
        return true;
      }),
      clearScope: vi.fn(async (scopeKey) => {
        const count = db.get(scopeKey)?.length ?? 0;
        db.delete(scopeKey);
        return count;
      }),
    };

    const store = createReviewCommentsStore({
      ipc,
      ipcEnabled: () => true,
      subscribeChanged: async (handler) => {
        changeHandler = handler;
        return () => {
          changeHandler = null;
        };
      },
    });

    const scope = "diff:/repo|HEAD|main";
    await store.hydrate(scope);
    expect(store.forScope(scope)).toHaveLength(0);

    const added = store.add({
      scopeKey: scope,
      repoPath: "/repo",
      runId: "run_99",
      filePath: "src/main.ts",
      startLine: 5,
      note: "Initial note",
    });
    expect(added).not.toBeNull();
    await store.whenIdle();
    expect(ipc.add).toHaveBeenCalledTimes(1);
    expect(store.forScope(scope)[0].createdAt).toBe(2000);

    store.update(scope, added!.id, "Revised note");
    await store.whenIdle();
    expect(store.forScope(scope)[0].note).toBe("Revised note");
    expect(store.forScope(scope)[0].updatedAt).toBe(3000);

    store.toggleResolved(scope, added!.id);
    await store.whenIdle();
    expect(store.forScope(scope)[0].resolved).toBe(true);

    // Simulate another window adding a comment and emitting review-comments-changed.
    db.set(scope, [
      ...(db.get(scope) ?? []),
      makeComment({ id: "remote-2", scopeKey: scope, note: "From second window" }),
    ]);
    changeHandler?.(scope);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(2);
    expect(store.forScope(scope)[1].note).toBe("From second window");

    store.remove(scope, added!.id);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(1);

    store.clearScope(scope);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(0);
    store.dispose();
  });

  it("rolls back optimistic mutations when IPC fails", async () => {
    const errors: unknown[] = [];
    const existing = makeComment({ id: "keep-1", note: "Original note", resolved: false });
    const ipc: ReviewCommentsIpc = {
      list: vi.fn(async () => [existing]),
      add: vi.fn(async () => {
        throw new Error("sqlite busy");
      }),
      update: vi.fn(async () => {
        throw new Error("update failed");
      }),
      toggleResolved: vi.fn(async () => {
        throw new Error("toggle failed");
      }),
      remove: vi.fn(async () => {
        throw new Error("remove failed");
      }),
      clearScope: vi.fn(async () => {
        throw new Error("clear failed");
      }),
    };

    const store = createReviewCommentsStore({
      ipc,
      ipcEnabled: () => true,
      subscribeChanged: async () => () => {},
      onError: (err) => errors.push(err),
    });

    const scope = existing.scopeKey;
    await store.hydrate(scope);
    expect(store.forScope(scope)).toHaveLength(1);

    // Optimistic add rolls back on error.
    const added = store.add({
      scopeKey: scope,
      filePath: "src/new.ts",
      startLine: 2,
      note: "Will fail",
    });
    expect(added).not.toBeNull();
    expect(store.forScope(scope)).toHaveLength(2);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(1);
    expect(store.forScope(scope)[0].id).toBe("keep-1");

    // Optimistic update rolls back on error.
    store.update(scope, "keep-1", "Should revert");
    expect(store.forScope(scope)[0].note).toBe("Should revert");
    await store.whenIdle();
    expect(store.forScope(scope)[0].note).toBe("Original note");

    // Optimistic toggleResolved rolls back on error.
    store.toggleResolved(scope, "keep-1");
    expect(store.forScope(scope)[0].resolved).toBe(true);
    await store.whenIdle();
    expect(store.forScope(scope)[0].resolved).toBe(false);

    // Optimistic remove rolls back on error.
    store.remove(scope, "keep-1");
    expect(store.forScope(scope)).toHaveLength(0);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(1);
    expect(store.forScope(scope)[0].id).toBe("keep-1");

    // Optimistic clearScope rolls back on error.
    store.clearScope(scope);
    expect(store.forScope(scope)).toHaveLength(0);
    await store.whenIdle();
    expect(store.forScope(scope)).toHaveLength(1);
    expect(errors).toHaveLength(5);
    store.dispose();
  });

  it("enforces AGENT_MESSAGE_MAX_BYTES with an explicit omission footer and writes a bundle artifact on overflow", async () => {
    const encoder = new TextEncoder();
    const comments: ReviewComment[] = Array.from({ length: 30 }, (_, idx) =>
      makeComment({
        id: `c-${idx + 1}`,
        filePath: `src/module_${idx + 1}.ts`,
        startLine: idx + 1,
        endLine: idx + 1,
        snippet: `+ export const value_${idx + 1} = "${"a".repeat(120)}";`,
        note: `Please refactor module ${idx + 1}: ${"details ".repeat(35)}`,
      }),
    );

    const formatted = formatReviewCommentsForAgent(comments, { label: "large review" });
    expect(encoder.encode(formatted.text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(formatted.totalCount).toBe(30);
    expect(formatted.includedCount).toBeGreaterThan(0);
    expect(formatted.omittedCount).toBe(30 - formatted.includedCount);
    expect(formatted.omittedCount).toBeGreaterThan(0);
    expect(formatted.text).toContain(
      `(${formatted.omittedCount} additional review comments omitted to fit the ${AGENT_MESSAGE_MAX_BYTES}-byte limit.)`,
    );

    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();
    const writeReviewBundle = vi.fn(async (input) => ({
      path: "/tmp/profile/review-bundles/run-r1.md",
      bytes: input.content.length,
      runId: input.runId ?? null,
    }));

    const res = await dispatchReviewCommentsToAgent(
      comments,
      {
        target: "terminal",
        checkout: "/repo",
        repoPath: "/repo",
        scopeKey: "diff:/repo|HEAD|main",
        runId: "run_r1",
        label: "large review",
      },
      { sendToTerminal, sendToMavi, writeReviewBundle },
    );

    expect(res.sent).toBe(true);
    expect(writeReviewBundle).toHaveBeenCalledTimes(1);
    expect(res.bundlePath).toBe("/tmp/profile/review-bundles/run-r1.md");
    expect(encoder.encode(res.text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(res.text).toContain("Full review bundle saved to: /tmp/profile/review-bundles/run-r1.md");

    const fullMd = formatFullReviewBundleMarkdown(comments, { label: "large review" });
    expect(fullMd).toContain("30. src/module_30.ts:30");

    const toast = formatDispatchToast(res, "terminal");
    expect(toast.kind).toBe("warning");
    expect(toast.message).toContain(`${res.includedCount} of 30`);
    expect(toast.message).toContain(`${res.omittedCount} omitted`);
    expect(toast.message).toContain("/tmp/profile/review-bundles/run-r1.md");
  });

  it("dispatches formatted comments to terminal or Mavi bridge", async () => {
    const sendToTerminal = vi.fn(async () => true);
    const sendToMavi = vi.fn();
    const comments = [
      makeComment({
        id: "1",
        scopeKey: "pr:42",
        filePath: "src/app.ts",
        startLine: 7,
        endLine: 7,
        side: "new",
        snippet: "+ return null;",
        note: "Should throw instead.",
      }),
    ];

    const resTerm = await dispatchReviewCommentsToAgent(
      comments,
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resTerm.sent).toBe(true);
    expect(resTerm.includedCount).toBe(1);
    expect(resTerm.omittedCount).toBe(0);
    expect(sendToTerminal).toHaveBeenCalledWith(expect.stringContaining("PR #42"), "/repo");

    const resMavi = await dispatchReviewCommentsToAgent(
      comments,
      { target: "mavi", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resMavi.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledWith(expect.stringContaining("src/app.ts:7"));
  });
});
