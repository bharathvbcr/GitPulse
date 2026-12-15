import { describe, expect, it, vi } from "vitest";
import {
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  reviewCommentsStore,
  toDraftReviewCommentInput,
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
        target: "agent" as const,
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

  it("tracks agent vs github targets, clears by target, and maps multi-line ranges to GraphQL drafts", () => {
    const scope = "pr:/repo:1884:head";
    reviewCommentsStore.clearScope(scope);

    const agentComment = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/a.ts",
      startLine: 10,
      note: "Ask Mavi to refactor this.",
    });
    const githubComment = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/b.ts",
      startLine: 15,
      endLine: 20,
      side: "old",
      target: "github",
      note: "Please restore this guard.",
    });

    expect(agentComment?.target).toBe("agent");
    expect(githubComment?.target).toBe("github");

    const draft = toDraftReviewCommentInput(githubComment!);
    expect(draft).toEqual({
      path: "src/b.ts",
      line: 20,
      start_line: 15,
      side: "LEFT",
      start_side: "LEFT",
      body: "Please restore this guard.",
    });

    reviewCommentsStore.setTarget(scope, agentComment!.id, "github");
    expect(reviewCommentsStore.forScope(scope).every((c) => c.target === "github")).toBe(true);

    reviewCommentsStore.setTarget(scope, agentComment!.id, "agent");
    reviewCommentsStore.clearTarget(scope, "github");
    expect(reviewCommentsStore.forScope(scope)).toHaveLength(1);
    expect(reviewCommentsStore.forScope(scope)[0].target).toBe("agent");
    reviewCommentsStore.clearScope(scope);
  });
});
