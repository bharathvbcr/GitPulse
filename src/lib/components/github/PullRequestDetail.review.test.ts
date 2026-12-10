import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import {
  dispatchReviewCommentsToAgent,
  dispatchReviewThreadToAgent,
  reviewCommentsStore,
} from "../../diff/reviewComments";
import type { PullRequestReviewThread } from "../../github/types";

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
    expect(prSource).toContain('data-testid="pr-submit-review-toggle"');
    expect(prSource).toContain("Send {prComments.length} review comment");
  });

  it("renders unresolved GitHub threads expanded, resolved threads collapsed, and outdated/unmapped threads in a banner", () => {
    const threads: PullRequestReviewThread[] = [
      {
        id: "PRRT_unresolved",
        path: "src/auth.ts",
        line: 11,
        original_line: 11,
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: false,
        comments: [
          {
            id: "PRRC_1",
            author: "alice",
            body: "Please return a typed AuthError instead of throwing Error.",
            created_at: "2026-01-02T03:04:05Z",
            url: "https://github.com/acme/gitpulse/pull/42#discussion_r1",
          },
        ],
        comments_truncated: false,
      },
      {
        id: "PRRT_resolved",
        path: "src/auth.ts",
        line: 10,
        original_line: 10,
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: true,
        is_outdated: false,
        comments: [
          {
            id: "PRRC_2",
            author: "bob",
            body: "Nit: rename ok variable",
            created_at: "2026-01-02T03:05:05Z",
            url: "https://github.com/acme/gitpulse/pull/42#discussion_r2",
          },
        ],
        comments_truncated: false,
      },
      {
        id: "PRRT_outdated",
        path: "src/truncated.ts",
        line: null,
        original_line: 88,
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: true,
        comments: [
          {
            id: "PRRC_3",
            author: "carol",
            body: "This line moved after force push.",
            created_at: "2026-01-02T03:06:05Z",
            url: "https://github.com/acme/gitpulse/pull/42#discussion_r3",
          },
        ],
        comments_truncated: false,
      },
    ];

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        reviewThreads: threads,
        onReplyThread: async () => true,
        onResolveThread: async () => true,
        onSendThreadToAgent: () => {},
      },
    });

    // Unresolved inline thread is expanded with Reply, Resolve, Send thread to agent.
    expect(body).toContain('data-thread-id="PRRT_unresolved"');
    expect(body).toContain("Please return a typed AuthError instead of throwing Error.");
    expect(body).toContain('data-testid="gh-thread-reply-open"');
    expect(body).toContain('data-testid="gh-thread-resolve-action"');
    expect(body).toContain('data-testid="gh-thread-send-agent"');

    // Resolved thread starts collapsed into a one-line summary toggle.
    expect(body).toContain('data-thread-id="PRRT_resolved"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain("Resolved");

    // Outdated / unmapped thread renders in the top banner with file:line reference.
    expect(body).toContain('data-testid="unified-unmapped-threads-banner"');
    expect(body).toContain("1 outdated or unmapped review thread");
    expect(body).toContain("src/truncated.ts:88");
    expect(body).toContain("This line moved after force push.");
  });

  it("dispatches a GitHub review thread to terminal or Mavi agent", async () => {
    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();
    const thread: PullRequestReviewThread = {
      id: "PRRT_1",
      path: "src/auth.ts",
      line: 11,
      original_line: 11,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: false,
      comments: [
        {
          id: "PRRC_1",
          author: "alice",
          body: "Check null token",
          created_at: "2026-01-02T03:04:05Z",
          url: "",
        },
      ],
      comments_truncated: false,
    };

    const res = await dispatchReviewThreadToAgent(
      thread,
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(res.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("PR #42 at src/auth.ts:11");
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("@alice:\nCheck null token");

    const maviRes = await dispatchReviewThreadToAgent(
      thread,
      { target: "mavi", checkout: "/repo", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);
  });
});
