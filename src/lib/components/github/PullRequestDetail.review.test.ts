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
    expect(prSource).toContain('data-testid="pr-review-tab"');
    expect(prSource).toContain('data-testid="pr-pending-review-bar"');
    expect(prSource).toContain('data-testid="pr-review-thread-navigator"');
    expect(prSource).toContain('data-testid="pr-submit-pending-review-btn"');
  });

  it("renders published GitHub review threads and synced Pending draft cards inline in UnifiedPatchView", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        reviewThreads: [
          {
            id: "PRRT_1",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            start_line: null,
            diff_side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            is_collapsed: false,
            comments: [
              {
                id: "PRRC_1",
                database_id: 101,
                author: "maya-patel",
                body: "Should we return a typed error here?",
                created_at: "2026-12-09T18:00:00Z",
                updated_at: "2026-12-09T18:00:00Z",
                is_pending: false,
                url: "",
              },
            ],
          },
        ],
        pendingDrafts: [
          {
            comment_id: "PRRC_DRAFT_1",
            thread_id: "PRRT_DRAFT",
            path: "src/auth.ts",
            line: 12,
            start_line: null,
            diff_side: "RIGHT",
            body: "Add unit test for invalid auth token.",
            created_at: "2026-12-09T19:00:00Z",
            updated_at: "2026-12-09T19:00:00Z",
          },
        ],
        onAddComment: () => {},
        onAddGitHubDraft: async () => true,
        onUpdateGitHubDraft: async () => true,
        onDeleteGitHubDraft: async () => true,
        onReplyToThread: async () => true,
        onToggleResolveThread: async () => true,
      },
    });

    expect(body).toContain('data-testid="unified-github-thread"');
    expect(body).toContain("maya-patel");
    expect(body).toContain("Should we return a typed error here?");
    expect(body).toContain("Resolve thread");
    expect(body).toContain('data-testid="unified-pending-draft"');
    expect(body).toContain("Synced with github.com");
    expect(body).toContain("Add unit test for invalid auth token.");
  });
});
