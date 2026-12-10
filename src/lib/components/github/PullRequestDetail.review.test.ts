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
    expect(prSource).toContain('data-testid="pr-pending-review-banner"');
    expect(prSource).toContain('data-testid="pr-finish-pending-review"');
    expect(prSource).toContain('data-testid="pr-discard-pending-review"');
    expect(prSource).toContain('data-testid="pr-pending-review-verdict"');
  });

  it("renders remote GitHub threads and pending badges separately from local agent notes", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Private agent refactor note",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        remoteComments: [
          {
            id: 101,
            review_id: 500,
            in_reply_to_id: null,
            path: "src/auth.ts",
            line: 11,
            start_line: null,
            side: "RIGHT",
            body: "Published GitHub thread",
            author: "alice",
            created_at: "2026-12-01T10:00:00Z",
            updated_at: "2026-12-01T10:00:00Z",
            html_url: "https://github.com/acme/gitpulse/pull/42#discussion_r101",
            is_pending: false,
          },
          {
            id: 202,
            review_id: 777,
            in_reply_to_id: null,
            path: "src/auth.ts",
            line: 11,
            start_line: null,
            side: "RIGHT",
            body: "Draft pending GitHub comment",
            author: "bob",
            created_at: "2026-12-01T11:00:00Z",
            updated_at: "2026-12-01T11:00:00Z",
            html_url: "https://github.com/acme/gitpulse/pull/42#discussion_r202",
            is_pending: true,
          },
        ],
        hasPendingReview: true,
        onAddComment: () => {},
        onRemoveComment: () => {},
        onPostSingleComment: () => true,
        onAddPendingReviewComment: () => true,
      },
    });

    expect(body).toContain('data-testid="unified-remote-comment"');
    expect(body).toContain("@alice");
    expect(body).toContain("Published GitHub thread");
    expect(body).toContain("@bob");
    expect(body).toContain("Draft pending GitHub comment");
    expect(body).toContain('data-testid="unified-remote-comment-pending"');
    expect(body).toContain("Pending");
    expect(body).toContain('data-testid="unified-inline-comment"');
    expect(body).toContain("Agent note");
    expect(body).toContain("Private agent refactor note");
    expect(body).toContain('data-testid="unified-file-remote-comment-count"');
    expect(body).toContain("2 GitHub comments");

    const patchViewSource = readFileSync(new URL("../UnifiedPatchView.svelte", import.meta.url), "utf8");
    expect(patchViewSource).toContain('data-testid="unified-composer-post-single"');
    expect(patchViewSource).toContain('data-testid="unified-composer-pending-review"');
    expect(patchViewSource).toContain('data-testid="unified-composer-save-agent"');
  });
});
