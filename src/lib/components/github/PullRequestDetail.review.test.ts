import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import ReviewInspectorRail from "./ReviewInspectorRail.svelte";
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
  });

  it("renders synced GitHub pending comments, published threads, and local agent notes distinctly in UnifiedPatchView", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Private agent instruction",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        pendingComments: [
          {
            id: "PRRC_pending_1",
            body: "Synced pending review note",
            author: "bharathvbcr",
            created_at: "2026-12-09T10:00:00Z",
            updated_at: "2026-12-09T10:00:00Z",
            url: "",
            state: "PENDING",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            start_line: null,
            side: "new",
            outdated: false,
            viewer_did_author: true,
            review_id: "PRR_1",
            reply_to_id: null,
          },
        ],
        reviewThreads: [
          {
            id: "PRRT_1",
            path: "src/auth.ts",
            line: 12,
            original_line: 12,
            start_line: null,
            side: "new",
            is_resolved: false,
            is_outdated: false,
            is_collapsed: false,
            comments: [
              {
                id: "PRRC_pub_1",
                body: "Published thread comment",
                author: "alexchen",
                created_at: "2026-12-09T09:50:00Z",
                updated_at: "2026-12-09T09:50:00Z",
                url: "",
                state: "SUBMITTED",
                path: "src/auth.ts",
                line: 12,
                original_line: 12,
                start_line: null,
                side: "new",
                outdated: false,
                viewer_did_author: false,
                review_id: "PRR_pub",
                reply_to_id: null,
              },
            ],
          },
        ],
        hasPendingReview: true,
        canGithubReview: true,
        onAddComment: () => {},
        onRemoveComment: () => {},
        onAddGithubComment: () => {},
        onEditPendingComment: () => {},
        onDeletePendingComment: () => {},
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-pending-comment"');
    expect(body).toContain("Synced pending review note");
    expect(body).toContain("synced with GitHub");
    expect(body).toContain('data-testid="unified-review-thread"');
    expect(body).toContain("Published thread comment");
    expect(body).toContain("Unresolved");
    expect(body).toContain('data-testid="unified-inline-comment"');
    expect(body).toContain("Local agent note");
    expect(body).toContain("Private agent instruction");
  });

  it("renders ReviewInspectorRail with Pending, Open threads, Outdated tabs, head drift warning, and Finish review", () => {
    const { body } = render(ReviewInspectorRail, {
      props: {
        number: 184,
        open: true,
        state: {
          phase: "ready",
          pullRequestId: "PR_184",
          remoteHeadOid: "9f4c2a1000000000000000000000000000000000",
          expectedHeadOid: "1111111000000000000000000000000000000000",
          headDrifted: true,
          viewerLogin: "bharathvbcr",
          pendingReview: {
            id: "PRR_1",
            body: "",
            commit_oid: "9f4c2a1000000000000000000000000000000000",
            author: "bharathvbcr",
            comments: [
              {
                id: "PRRC_1",
                body: "Validate empty review body.",
                author: "bharathvbcr",
                created_at: "",
                updated_at: "",
                url: "",
                state: "PENDING",
                path: "src/lib/github/prActions.ts",
                line: 44,
                original_line: 44,
                start_line: null,
                side: "new",
                outdated: false,
                viewer_did_author: true,
                review_id: "PRR_1",
                reply_to_id: null,
              },
            ],
          },
          threads: [],
          error: null,
          syncingIds: [],
        },
        onJumpToLine: () => {},
        onSubmitPendingReview: () => {},
        onDiscardPendingReview: () => {},
        onRefresh: () => {},
        onCollapse: () => {},
      },
    });

    expect(body).toContain("Review Inspector");
    expect(body).toContain("PR #184");
    expect(body).toContain("Pending (1)");
    expect(body).toContain("Open threads (0)");
    expect(body).toContain("Outdated (0)");
    expect(body).toContain("Finish review");
    expect(body).toContain("Submit review (1)");
    expect(body).toContain("Discard pending review");
    expect(body).toContain('data-testid="review-head-drift-banner"');
  });
});
