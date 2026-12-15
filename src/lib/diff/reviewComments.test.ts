import { describe, expect, it, vi } from "vitest";
import {
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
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

  it("excludes resolved comments by default, sorts deterministically, and appends omission footer past 8 KiB", () => {
    const scope = "diff:/tmp/repo\u0000\u0000";
    reviewCommentsStore.clearScope(scope);

    const zComment = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/z.ts",
      startLine: 10,
      note: "Last file alphabetically.",
    })!;
    const aComment = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/a.ts",
      startLine: 5,
      note: "First file alphabetically.",
    })!;
    const resolvedComment = reviewCommentsStore.add({
      scopeKey: scope,
      filePath: "src/m.ts",
      startLine: 1,
      note: "Already fixed.",
    })!;
    reviewCommentsStore.setResolved(scope, resolvedComment.id, true);

    const formatted = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope));
    expect(formatted).toContain("Please address these 2 review comments:");
    expect(formatted).not.toContain("Already fixed.");
    expect(formatted.indexOf("src/a.ts:5")).toBeLessThan(formatted.indexOf("src/z.ts:10"));
    expect(zComment.resolved).toBe(false);
    expect(aComment.resolved).toBe(false);

    const withResolved = formatReviewCommentsForAgent(reviewCommentsStore.forScope(scope), {
      includeResolved: true,
    });
    expect(withResolved).toContain("Already fixed.");

    // Build > 8 KiB of comments to verify explicit omission footer + UTF-8 byte bound.
    const largeScope = "diff:/tmp/repo\u0000large\u0000";
    reviewCommentsStore.clearScope(largeScope);
    for (let i = 1; i <= 30; i += 1) {
      reviewCommentsStore.add({
        scopeKey: largeScope,
        filePath: `src/file-${String(i).padStart(2, "0")}.ts`,
        startLine: i * 10,
        snippet: `+ const payload_${i} = "${"x".repeat(180)}";`,
        note: `Detailed review feedback item #${i}: ${"please refactor this carefully ".repeat(6)}`,
      });
    }

    const capped = formatReviewCommentsForAgent(reviewCommentsStore.forScope(largeScope));
    const byteLength = new TextEncoder().encode(capped).length;
    expect(byteLength).toBeLessThanOrEqual(8192);
    expect(capped).toMatch(/\.\.\. \(\d+ more review comments? omitted to fit the 8192-byte limit/);
    expect(capped).toContain("waylode_review_comments_list");

    const fullCopy = formatReviewCommentsForAgent(reviewCommentsStore.forScope(largeScope), {
      maxBytes: Infinity,
    });
    expect(new TextEncoder().encode(fullCopy).length).toBeGreaterThan(8192);
    expect(fullCopy).toContain("src/file-30.ts:300");
    expect(fullCopy).not.toContain("omitted to fit");

    reviewCommentsStore.clearScope(scope);
    reviewCommentsStore.clearScope(largeScope);
  });
});
