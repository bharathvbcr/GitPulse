import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PullRequestConversation from "./PullRequestConversation.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import { formatSuggestionBlock, parseSuggestionBlocks } from "../../github/reviewSuggestions";
import type { PrConversation, PrReviewThread } from "../../github/types";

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
    expect(prSource).toContain('data-testid="pr-publish-github-review"');
    expect(prSource).toContain('data-testid="pr-batch-review-summary"');
    expect(prSource).toContain('data-testid="pr-batch-review-verdict"');
    expect(prSource).toContain("cmd_github_pr_conversation");
  });

  it("overlays active GitHub threads inline, groups outdated threads, and renders suggestion fences", () => {
    const activeThread: PrReviewThread = {
      id: "PRRT_active_1",
      path: "src/auth.ts",
      line: 11,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: false,
      viewer_can_resolve: true,
      viewer_can_unresolve: false,
      comments: [
        {
          id: "PRRC_1",
          author: "alexchen",
          body: "Pin commit_id to head_oid.\n```suggestion\n  if (!ok) throw new AuthError('bad');\n```",
          created_at: "2026-12-10T11:05:00Z",
          url: "https://github.com/acme/repo/pull/42#discussion_r1",
        },
      ],
    };
    const outdatedThread: PrReviewThread = {
      id: "PRRT_old_1",
      path: "src/legacy.ts",
      line: 3,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: true,
      viewer_can_resolve: true,
      viewer_can_unresolve: false,
      comments: [
        {
          id: "PRRC_2",
          author: "ada",
          body: "Old note",
          created_at: "2026-12-09T11:05:00Z",
          url: "https://github.com/acme/repo/pull/42#discussion_r2",
        },
      ],
    };

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        threads: [activeThread, outdatedThread],
        onReplyThread: () => true,
        onToggleResolveThread: () => true,
      },
    });

    expect(body).toContain('data-testid="unified-inline-thread"');
    expect(body).toContain("@alexchen");
    expect(body).toContain("Unresolved");
    expect(body).toContain('data-testid="unified-thread-reply-btn"');
    expect(body).toContain('data-testid="unified-thread-resolve-btn"');
    expect(body).toContain('data-testid="review-suggestion-block"');
    expect(body).toContain("AuthError");
    expect(body).toContain('data-testid="unified-outdated-threads-toggle"');
    expect(body).toContain("Outdated threads (1)");

    const conv: PrConversation = {
      number: 42,
      comments: [
        {
          id: "IC_1",
          author: "bharathvbcr",
          body: "Ready for review",
          created_at: "2026-12-10T09:00:00Z",
          url: "https://github.com/acme/repo/pull/42#issuecomment-1",
        },
      ],
      reviews: [
        {
          id: "PRR_1",
          author: "alexchen",
          state: "CHANGES_REQUESTED",
          body: "One small fix needed",
          submitted_at: "2026-12-10T11:00:00Z",
          url: "https://github.com/acme/repo/pull/42#pullrequestreview-1",
        },
      ],
      threads: [activeThread, { ...outdatedThread, is_resolved: true, viewer_can_resolve: false, viewer_can_unresolve: true }],
    };

    const { body: convBody } = render(PullRequestConversation, {
      props: {
        conversation: conv,
        onReplyThread: () => true,
        onToggleResolveThread: () => true,
      },
    });
    expect(convBody).toContain('data-testid="pr-conversation-thread"');
    expect(convBody).toContain('data-testid="pr-thread-reply-btn"');
    expect(convBody).toContain('data-testid="pr-thread-resolve-btn"');
    expect(convBody).toContain('data-testid="pr-thread-unresolve-btn"');
    expect(convBody).toContain("Ready for review");
    expect(convBody).toContain("One small fix needed");
  });

  it("formats and parses GitHub suggestion code fences cleanly", () => {
    const fenced = formatSuggestionBlock("+   return { ok: false };");
    expect(fenced).toBe("```suggestion\n  return { ok: false };\n```");
    const parsed = parseSuggestionBlocks(`Please tighten this:\n\n${fenced}`);
    expect(parsed).toEqual([
      { kind: "text", text: "Please tighten this:" },
      { kind: "suggestion", code: "  return { ok: false };" },
    ]);
  });
});
