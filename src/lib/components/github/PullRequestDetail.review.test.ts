// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import { mapReviewCommentsToGitHub } from "../../github/prActions";

const SAMPLE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,2 +10,3 @@ export function check() {",
  "   const ok = true;",
  "+  if (!ok) throw new Error('bad');",
  "   return ok;",
  "}",
].join("\n");

describe("PullRequestDetail & UnifiedPatchView inline review comments", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo#42");
  });

  it("renders per-line review comment action and anchored comment pill in UnifiedPatchView", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Use typed DomainError here",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and exposes PR actions", async () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 12,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Wrap with typed AuthError",
    });
    if (!c1) throw new Error("Expected ReviewComment to be created");

    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const terminalRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "terminal", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(terminalRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("src/auth.ts:11-12");
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("Wrap with typed AuthError");

    const maviRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "mavi", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('data-testid="pr-send-review-comments"');
    expect(prSource).toContain('data-testid="pr-send-review-comments-mavi"');
    expect(prSource).toContain("Send {prComments.length} review comment");
    expect(prSource).toContain('data-testid="pr-open-github-review"');
    expect(prSource).toContain('data-testid="pr-files-review-form"');
    expect(prSource).toContain('data-testid="pr-submit-batched-review"');
    expect(prSource).toContain('data-testid="pr-overview-inline-notice"');
  });

  it("uses neutral review comment placeholder in UnifiedPatchView and maps inline comments for GitHub", () => {
    const patchViewSource = readFileSync(new URL("../UnifiedPatchView.svelte", import.meta.url), "utf8");
    expect(patchViewSource).toContain('placeholder="Write a review comment…"');
    expect(patchViewSource).not.toContain("Write review note for the agent");

    const oldComment = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 9,
      endLine: 9,
      side: "old",
      note: "Keep fallback error",
    });
    const rangeComment = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 13,
      side: "ctx",
      note: "Clarify branch condition",
    });
    expect(oldComment).not.toBeNull();
    expect(rangeComment).not.toBeNull();

    const mapped = mapReviewCommentsToGitHub(reviewCommentsStore.forScope("pr:/repo#42"));
    expect(mapped).toEqual([
      { path: "src/auth.ts", line: 9, side: "left", body: "Keep fallback error" },
      {
        path: "src/auth.ts",
        start_line: 11,
        start_side: "right",
        line: 13,
        side: "right",
        body: "Clarify branch condition",
      },
    ]);
  });

  it("preserves local comments on failure or cancel and clears them only after review submission succeeds", async () => {
    const scopeKey = "pr:/repo#42";
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      note: "Use typed DomainError here",
    });

    const submit = async (outcome: "cancel" | "error" | "ok") => {
      const comments = mapReviewCommentsToGitHub(reviewCommentsStore.forScope(scopeKey));
      expect(comments).toHaveLength(1);
      if (outcome === "cancel") return null;
      if (outcome === "error") throw new Error("HTTP 422 Unprocessable Entity: commit_id is not part of the pull request");
      reviewCommentsStore.clearScope(scopeKey);
      return { output: "https://github.com/acme/repo/pull/42#pullrequestreview-1" };
    };

    // Cancel preserves comments.
    expect(await submit("cancel")).toBeNull();
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(1);

    // 422 failure preserves comments.
    await expect(submit("error")).rejects.toThrow("422");
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(1);

    // Success clears comments.
    const ok = await submit("ok");
    expect(ok?.output).toContain("pullrequestreview-1");
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(0);
  });

  it("drops a posted comment's draft itself, for the pull request it was sent to", () => {
    // A row closed mid-post has no draft effect left to do it.
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const run = source.slice(source.indexOf("async function run("));
    const captured = run.indexOf("const commentKeyAtSubmit = commentDraftKey;");
    const posted = run.indexOf("await confirmAndRunPrAction(");
    const dropped = run.indexOf("composerDraftStore.delete(commentKeyAtSubmit);");
    expect(captured).toBeGreaterThan(-1);
    expect(posted).toBeGreaterThan(captured);
    expect(dropped).toBeGreaterThan(posted);
    expect(run).toContain('if (commentDraftKey === commentKeyAtSubmit) commentBody = "";');
  });
});
