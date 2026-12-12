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
  });

  it("renders grouped remote GitHub review threads under anchored lines separately from local draft notes", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Local draft for agent",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        remoteThreads: [
          {
            root_id: 200,
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            side: "RIGHT",
            comments: [
              {
                id: 200,
                in_reply_to_id: null,
                path: "src/auth.ts",
                line: 11,
                original_line: 11,
                side: "RIGHT",
                author: "maya-patel",
                body: "Consider throwing a typed error here.",
                body_truncated: false,
                created_at: "2026-12-09T10:00:00Z",
                updated_at: "2026-12-09T10:00:00Z",
                html_url: "https://github.com/acme/repo/pull/42#discussion_r200",
              },
              {
                id: 201,
                in_reply_to_id: 200,
                path: "src/auth.ts",
                line: 11,
                original_line: 11,
                side: "RIGHT",
                author: "alex-chen",
                body: "Agreed, `AuthError` fits well.",
                body_truncated: false,
                created_at: "2026-12-09T10:05:00Z",
                updated_at: "2026-12-09T10:05:00Z",
                html_url: "https://github.com/acme/repo/pull/42#discussion_r201",
              },
            ],
          },
        ],
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-remote-thread"');
    expect(body).toContain('data-testid="unified-inline-comment"');
    expect(body).toContain('data-testid="unified-file-remote-thread-count"');
    expect(body).toContain("maya-patel");
    expect(body).toContain("alex-chen");
    expect(body).toContain("Consider throwing a typed error here.");
    expect(body).toContain("Local draft for agent");
    // REST API does not expose isResolved; never fabricate resolved labels.
    expect(body).not.toMatch(/resolved/i);
  });

  it("wires PullRequestDetail Overview, Conversation, and Files tabs through MarkdownBody and cmd_github_pr_review_comments", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('import MarkdownBody from "../MarkdownBody.svelte";');
    expect(prSource).toContain('data-testid="pr-tab-conversation"');
    expect(prSource).toContain('data-testid="pr-conversation-panel"');
    expect(prSource).toContain('data-testid="pr-overview-body"');
    expect(prSource).toContain('invoke<PullRequestReviewCommentsReport>("cmd_github_pr_review_comments"');
    expect(prSource).toContain('data-testid="pr-unanchored-threads-panel"');
    expect(prSource).toContain('data-testid="pr-review-threads-error"');
    expect(prSource).not.toContain("isResolved");
  });
});
