// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import {
  describeReviewCommentDispatch,
  dispatchReviewCommentsToAgent,
  formatReviewCommentsForAgent,
  partitionReviewCommentsForAgent,
  reviewCommentsStore,
  type ReviewComment,
} from "./reviewComments";

const bytes = (text: string) => new TextEncoder().encode(text).length;

function comment(index: number, note: string, snippet = ""): ReviewComment {
  return {
    id: `c${index}`,
    scopeKey: "pr:big",
    filePath: `src/file${index}.ts`,
    startLine: index,
    endLine: index,
    side: "new",
    snippet,
    note,
    createdAt: index,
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

  it("keeps a queue that fits one message as a single unnumbered batch", () => {
    const comments = [comment(1, "First."), comment(2, "Second.")];
    const batches = partitionReviewCommentsForAgent(comments, { prNumber: 7 });
    expect(batches).toHaveLength(1);
    expect(batches[0].text).toContain("Please address these 2 review comments on PR #7:");
    expect(batches[0].text).not.toContain("batch");
    expect(batches[0].truncated).toBe(false);
    expect(describeReviewCommentDispatch(
      { sent: true, text: batches[0].text, includedCount: 2, omittedCount: 0, batchIndex: 0, batchCount: 1, truncated: false },
      "terminal",
    )).toEqual({ kind: "success", message: "Sent 2 review comments to agent." });
  });

  it("splits a queue larger than one agent message into batches that drop no comment", () => {
    // Twelve ~1.5 KB notes: about 18 KB, more than two messages' worth.
    const comments = Array.from({ length: 12 }, (_, i) => comment(i + 1, `note-${i + 1} ${"é".repeat(750)}`));
    const batches = partitionReviewCommentsForAgent(comments, { label: "worktree diff" });

    expect(batches.length).toBeGreaterThan(2);
    for (const batch of batches) {
      expect(bytes(batch.text)).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
      expect(batch.batchCount).toBe(batches.length);
      expect(batch.truncated).toBe(false);
      expect(batch.text).toContain(
        `Please address these ${batch.comments.length} review comments (worktree diff, batch ${batch.batchIndex + 1} of ${batches.length}):`,
      );
    }
    // Every comment is in exactly one batch, in order, under its queue-wide number.
    expect(batches.flatMap((b) => b.comments.map((c) => c.id))).toEqual(comments.map((c) => c.id));
    const all = batches.map((b) => b.text).join("\n");
    comments.forEach((c, i) => {
      expect(all).toContain(`${i + 1}. ${c.filePath}:${c.startLine}`);
      expect(all).toContain(`Note: note-${i + 1} `);
    });
    // The default format is the first batch, and it no longer claims the whole queue.
    expect(formatReviewCommentsForAgent(comments, { label: "worktree diff" })).toBe(batches[0].text);
    expect(batches[0].text).not.toContain("these 12 review comments");
    expect(formatReviewCommentsForAgent(comments, { label: "worktree diff", batchIndex: 1 })).toBe(batches[1].text);
  });

  it("reports how many comments one dispatch carried and sends the rest batch by batch", async () => {
    const comments = Array.from({ length: 12 }, (_, i) => comment(i + 1, `note-${i + 1} ${"x".repeat(1500)}`));
    const batches = partitionReviewCommentsForAgent(comments, { prNumber: 42 });
    const sendToTerminal = vi.fn(async (_text: string, _checkout?: string) => true);
    const sendToMavi = vi.fn();

    const first = await dispatchReviewCommentsToAgent(comments, { target: "terminal", prNumber: 42 }, { sendToTerminal, sendToMavi });
    expect(first.sent).toBe(true);
    expect(first.batchIndex).toBe(0);
    expect(first.batchCount).toBe(batches.length);
    expect(first.includedCount).toBe(batches[0].comments.length);
    expect(first.includedCount).toBeLessThan(comments.length);
    expect(first.includedCount + first.omittedCount).toBe(comments.length);

    const outcome = describeReviewCommentDispatch(first, "terminal");
    expect(outcome.kind).toBe("warning");
    expect(outcome.message).toContain(`Sent batch 1 of ${batches.length} (${first.includedCount} review comments) to agent.`);
    expect(outcome.message).toContain(`${first.omittedCount} more in ${batches.length - 1} other batches`);
    expect(describeReviewCommentDispatch(first, "mavi").message).toContain(`Opened Mavi composer with batch 1 of ${batches.length}`);

    let delivered = first.includedCount;
    for (let i = 1; i < batches.length; i += 1) {
      const next = await dispatchReviewCommentsToAgent(
        comments,
        { target: "terminal", prNumber: 42, batchIndex: i },
        { sendToTerminal, sendToMavi },
      );
      expect(next.batchIndex).toBe(i);
      delivered += next.includedCount;
    }
    expect(delivered).toBe(comments.length);
    expect(sendToTerminal).toHaveBeenCalledTimes(batches.length);
    const sentText = sendToTerminal.mock.calls.map((call) => call[0]).join("\n");
    for (let i = 1; i <= comments.length; i += 1) expect(sentText).toContain(`Note: note-${i} `);
  });

  it("shortens a single comment larger than a whole message instead of sending an empty prompt", async () => {
    const huge = comment(1, "🙂".repeat(AGENT_MESSAGE_MAX_BYTES), "+ const kept = false;");
    const batches = partitionReviewCommentsForAgent([huge, comment(2, "Small one.")]);

    expect(batches.map((b) => b.comments.length)).toEqual([1, 1]);
    expect(batches[0].truncated).toBe(true);
    expect(bytes(batches[0].text)).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(batches[0].text).toContain("1. src/file1.ts:1\nNote: 🙂");
    expect(batches[0].text.endsWith("…")).toBe(true);
    // No lone surrogate from cutting an emoji in half.
    expect(batches[0].text).toBe(new TextDecoder().decode(new TextEncoder().encode(batches[0].text)));
    expect(batches[0].text).not.toContain("\uFFFD");
    expect(batches[1].truncated).toBe(false);
    expect(batches[1].text).toContain("2. src/file2.ts:2\nNote: Small one.");

    const sendToMavi = vi.fn();
    const res = await dispatchReviewCommentsToAgent([huge], { target: "mavi" }, { sendToTerminal: vi.fn(async () => true), sendToMavi });
    expect(res).toMatchObject({ sent: true, includedCount: 1, omittedCount: 0, batchCount: 1, truncated: true });
    expect(describeReviewCommentDispatch(res, "mavi")).toEqual({
      kind: "warning",
      message: "Opened Mavi composer with 1 review comment. A comment too long for one message was shortened.",
    });
  });

  it("sends nothing for an empty queue", async () => {
    const sendToTerminal = vi.fn(async () => true);
    expect(partitionReviewCommentsForAgent([])).toEqual([]);
    expect(formatReviewCommentsForAgent([])).toBe("");
    const res = await dispatchReviewCommentsToAgent([], { target: "terminal" }, { sendToTerminal, sendToMavi: vi.fn() });
    expect(res.sent).toBe(false);
    expect(sendToTerminal).not.toHaveBeenCalled();
  });
});
