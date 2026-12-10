import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PullRequestThreadsDrawer from "./PullRequestThreadsDrawer.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import type { PullRequestCommentThread } from "../../github/types";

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
    expect(prSource).toContain('data-testid="pr-threads-toggle"');
  });

  it("renders remote GitHub comment count badges on matching diff lines", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        remoteCommentCounts: { "src/auth.ts:RIGHT:11": 2 },
        highlightedLineKey: "src/auth.ts:RIGHT:11",
        onSelectRemoteLine: () => {},
        onPostRemoteComment: () => true,
      },
    });

    expect(body).toContain('data-testid="unified-remote-comment-badge"');
    expect(body).toContain("2 comments");
    expect(body).toContain('data-diff-line-key="src/auth.ts:RIGHT:11"');
  });

  it("renders grouped GitHub threads with replies and reply composer in PullRequestThreadsDrawer", () => {
    const threads: PullRequestCommentThread[] = [
      {
        root_id: 200,
        path: "src/auth.ts",
        line: 11,
        side: "RIGHT",
        comments: [
          {
            id: 200,
            in_reply_to_id: null,
            path: "src/auth.ts",
            line: 11,
            side: "RIGHT",
            author: "maya-patel",
            body: "Should we return a typed error here?",
            created_at: "2026-12-09T10:00:00Z",
            updated_at: "2026-12-09T10:00:00Z",
            html_url: "https://github.com/acme/repo/pull/42#discussion_r200",
          },
          {
            id: 201,
            in_reply_to_id: 200,
            path: "src/auth.ts",
            line: 11,
            side: "RIGHT",
            author: "alex-chen",
            body: "Good catch — switching to AuthError.",
            created_at: "2026-12-09T10:08:00Z",
            updated_at: "2026-12-09T10:08:00Z",
            html_url: "https://github.com/acme/repo/pull/42#discussion_r201",
          },
        ],
      },
      {
        root_id: 300,
        path: "src/lib/github/prActions.ts",
        line: 104,
        side: "RIGHT",
        comments: [
          {
            id: 300,
            in_reply_to_id: null,
            path: "src/lib/github/prActions.ts",
            line: 104,
            side: "RIGHT",
            author: "maya-patel",
            body: "Confirm prompt looks clear.",
            created_at: "2026-12-09T09:50:00Z",
            updated_at: "2026-12-09T09:50:00Z",
            html_url: "https://github.com/acme/repo/pull/42#discussion_r300",
          },
        ],
      },
    ];

    const { body } = render(PullRequestThreadsDrawer, {
      props: {
        threads,
        selectedThreadId: 200,
        onSelectThread: () => {},
        onJumpToLine: () => {},
        onReply: () => true,
      },
    });

    expect(body).toContain('data-testid="pr-threads-drawer"');
    expect(body).toContain("2 threads");
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Jump to line");
    expect(body).toContain("maya-patel");
    expect(body).toContain("Should we return a typed error here?");
    expect(body).toContain("alex-chen");
    expect(body).toContain("Good catch — switching to AuthError.");
    expect(body).toContain('data-testid="pr-thread-reply-input"');
    expect(body).toContain("Post reply");
    expect(body).toContain("src/lib/github/prActions.ts:104");
    expect(body).toContain("1 comment");
  });
});
