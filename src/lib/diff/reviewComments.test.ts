import { describe, expect, it, vi } from "vitest";
import {
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  resolveMaviThreadKeyForRepo,
  reviewCommentsStore,
} from "./reviewComments";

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
    expect(sendToTerminal).toHaveBeenCalledWith(expect.stringContaining("PR #42"), "/repo");

    const resMavi = await dispatchReviewCommentsToAgent(
      comments,
      { target: "mavi", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(resMavi.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledWith(expect.stringContaining("src/app.ts:7"));
  });

  it("resolves activeThreadKey or matching local worktree thread and awaits async sendToMavi", async () => {
    const records = [
      { key: "t-ssh", target: { kind: "ssh" as const, host: "box", dir: "/repo" } },
      { key: "t-a", target: { kind: "local" as const, root: "/worktrees/feat-a/" } },
      { key: "t-b", target: { kind: "local" as const, root: "/worktrees/feat-a" } },
    ];

    expect(resolveMaviThreadKeyForRepo("/worktrees/feat-a", "explicit-key", records, "t-b")).toBe(
      "explicit-key",
    );
    expect(resolveMaviThreadKeyForRepo("/worktrees/feat-a", null, records, "t-b")).toBe("t-b");
    expect(resolveMaviThreadKeyForRepo("/worktrees/feat-a/", null, records, null)).toBe("t-a");
    expect(resolveMaviThreadKeyForRepo("/worktrees/other", null, records, "t-b")).toBeNull();

    let resolved = false;
    const sendToMavi = vi.fn(async () => {
      await Promise.resolve();
      resolved = true;
    });
    const res = await dispatchReviewCommentsToAgent(
      [
        {
          id: "2",
          scopeKey: "mavi:t-b",
          filePath: "src/x.ts",
          startLine: 3,
          endLine: 3,
          side: "new",
          snippet: "+ foo()",
          note: "Rename foo",
          createdAt: 2,
        },
      ],
      { target: "mavi" },
      { sendToTerminal: vi.fn(async () => true), sendToMavi },
    );
    expect(res.sent).toBe(true);
    expect(resolved).toBe(true);
  });
});
