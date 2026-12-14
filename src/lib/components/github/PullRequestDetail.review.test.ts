import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";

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
    expect(prSource).toContain('data-testid="pr-publish-review-toggle"');
    expect(prSource).toContain('data-testid="pr-batch-publish-submit"');
    expect(prSource).toContain('data-testid="pr-threads-error-banner"');
    expect(prSource).toContain('data-testid="pr-threads-summary-bar"');
  });

  it("renders anchored GitHub threads with resolved/outdated badges and disables resolve on REST fallback", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        canInteractThreads: true,
        onToggleThreadResolved: () => {},
        onReplyThread: () => true,
        reviewThreads: [
          {
            id: "PRRT_open_1",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: true,
            comments: [
              {
                id: 101,
                author: "alice",
                body: "Check error type here",
                created_at: "2026-12-13T10:00:00Z",
                html_url: "https://github.com/acme/waylode/pull/42#discussion_r101",
                in_reply_to_id: null,
              },
            ],
          },
          {
            id: "rest-202",
            path: "src/auth.ts",
            line: 12,
            original_line: 12,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: 202,
                author: "bob",
                body: "REST fallback comment",
                created_at: "2026-12-13T11:00:00Z",
                html_url: "https://github.com/acme/waylode/pull/42#discussion_r202",
                in_reply_to_id: null,
              },
            ],
          },
        ],
      },
    });

    expect(body).toContain('data-pr-thread="PRRT_open_1"');
    expect(body).toContain("Check error type here");
    expect(body).toContain("alice");
    expect(body).toContain('data-testid="pr-thread-outdated-badge"');
    expect(body).toContain('data-pr-thread="rest-202"');
    expect(body).toContain("Resolving threads requires GitHub GraphQL metadata");
  });

  it("hides resolved GitHub threads when hideResolvedThreads is enabled", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        hideResolvedThreads: true,
        reviewThreads: [
          {
            id: "PRRT_resolved_1",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            side: "RIGHT",
            is_resolved: true,
            is_outdated: false,
            comments: [
              {
                id: 301,
                author: "alice",
                body: "Already fixed",
                created_at: "2026-12-13T10:00:00Z",
                html_url: "https://github.com/acme/waylode/pull/42#discussion_r301",
                in_reply_to_id: null,
              },
            ],
          },
        ],
      },
    });

    expect(body).not.toContain('data-pr-thread="PRRT_resolved_1"');
  });
});
