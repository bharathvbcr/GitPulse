import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PrConversationTimeline from "./PrConversationTimeline.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import type { PrReviewThread, PullRequestTimeline } from "../../github/types";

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
    expect(prSource).toContain('data-testid="pr-tab-conversation"');
    expect(prSource).toContain('data-testid="pr-tab-conversation-badge"');
    expect(prSource).toContain('data-testid="pr-publish-inline-request-changes"');
  });

  it("renders chronological timeline, collapsible threads, truncation notice, and action buttons in PrConversationTimeline", () => {
    const unresolvedThread: PrReviewThread = {
      id: "PRRT_open",
      path: "src/auth.ts",
      line: 11,
      original_line: 11,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: false,
      diff_hunk: "@@ -10,2 +10,3 @@\n const ok = true;\n+if (!ok) throw new Error('bad');\n return ok;",
      created_at: "2026-12-01T11:00:00Z",
      comments: [
        {
          id: "PRRC_1",
          author: "carol",
          body: "Use typed AuthError instead of raw Error.",
          created_at: "2026-12-01T11:00:00Z",
          url: "https://github.com/acme/repo/pull/42#discussion_r1",
        },
      ],
      comments_truncated: false,
    };
    const resolvedThread: PrReviewThread = {
      ...unresolvedThread,
      id: "PRRT_done",
      path: "src/old.ts",
      line: 4,
      is_resolved: true,
      comments: [
        {
          id: "PRRC_2",
          author: "dan",
          body: "Hidden by default when resolved",
          created_at: "2026-12-01T10:30:00Z",
          url: "",
        },
      ],
    };
    const timeline: PullRequestTimeline = {
      number: 42,
      events: [
        {
          id: "commit-1",
          kind: "commit",
          created_at: "2026-12-01T10:00:00Z",
          author: "ada",
          title: "feat: harden auth check",
          body: "",
          oid: "1111111",
          state: null,
          url: null,
          thread_id: null,
        },
        {
          id: "check-1",
          kind: "check",
          created_at: "2026-12-01T10:15:00Z",
          author: "",
          title: "CI / vitest",
          body: "",
          oid: null,
          state: "passed",
          url: null,
          thread_id: null,
        },
        {
          id: "thread-event-PRRT_done",
          kind: "review_thread",
          created_at: "2026-12-01T10:30:00Z",
          author: "dan",
          title: "src/old.ts",
          body: "Hidden by default when resolved",
          oid: null,
          state: "RESOLVED",
          url: null,
          thread_id: "PRRT_done",
        },
        {
          id: "thread-event-PRRT_open",
          kind: "review_thread",
          created_at: "2026-12-01T11:00:00Z",
          author: "carol",
          title: "src/auth.ts",
          body: "Use typed AuthError instead of raw Error.",
          oid: null,
          state: "UNRESOLVED",
          url: null,
          thread_id: "PRRT_open",
        },
      ],
      review_threads: [unresolvedThread, resolvedThread],
      checks: [
        {
          name: "CI / vitest",
          status: "COMPLETED",
          conclusion: "SUCCESS",
          outcome: "passed",
          details_url: "",
          completed_at: "2026-12-01T10:15:00Z",
        },
      ],
      unresolved_thread_count: 1,
      resolved_thread_count: 1,
      truncated: true,
      truncation_notice: "Timeline preview bounded: older timeline activity omitted.",
    };

    const { body } = render(PrConversationTimeline, {
      props: {
        timeline,
        open: true,
        onJumpToFile: () => {},
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
        onPostComment: () => {},
        onSendThreadToAgent: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-timeline-filter-unresolved"');
    expect(body).toContain('data-testid="pr-timeline-truncation-notice"');
    expect(body).toContain("feat: harden auth check");
    expect(body).toContain("CI / vitest");
    // Unresolved thread is expanded with snippet, View in Files, Resolve, and Send thread to agent
    expect(body).toContain("Use typed AuthError instead of raw Error.");
    expect(body).toContain('data-testid="pr-thread-view-in-files"');
    expect(body).toContain('data-testid="pr-thread-resolve-btn"');
    expect(body).toContain('data-testid="pr-send-thread-to-agent"');
    // Resolved thread starts collapsed
    expect(body).toContain("src/old.ts:4");
    expect(body).not.toContain("Hidden by default when resolved");
  });

  it("renders GitHub review threads inline on matching diff lines in UnifiedPatchView", () => {
    const thread: PrReviewThread = {
      id: "PRRT_inline",
      path: "src/auth.ts",
      line: 11,
      original_line: 11,
      start_line: null,
      diff_side: "RIGHT",
      is_resolved: false,
      is_outdated: false,
      diff_hunk: "+if (!ok) throw new Error('bad');",
      created_at: "2026-12-01T11:00:00Z",
      comments: [
        {
          id: "PRRC_inline",
          author: "carol",
          body: "Inline GitHub review note",
          created_at: "2026-12-01T11:00:00Z",
          url: "",
        },
      ],
      comments_truncated: false,
    };

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        reviewThreads: [thread],
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
        onSendThreadToAgent: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-file-thread-count"');
    expect(body).toContain('data-testid="unified-review-thread"');
    expect(body).toContain("Inline GitHub review note");
    expect(body).toContain('data-testid="unified-thread-resolve-btn"');
    expect(body).toContain('data-testid="pr-send-thread-to-agent"');
  });
});
