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
    expect(prSource).toContain('data-testid="pr-submit-batched-review"');
    expect(prSource).toContain('data-testid="pr-batched-review-verdict"');
    expect(prSource).toContain('data-testid="pr-threads-filter-all"');
    expect(prSource).toContain('data-testid="pr-threads-filter-unresolved"');
  });

  it("renders GitHub inline review threads, respects unresolved filter, and collapses outdated threads", () => {
    const threads = [
      {
        id: "PRRT_open",
        path: "src/auth.ts",
        line: 11,
        original_line: 11,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: false,
        comments: [
          {
            id: "PRRC_1",
            author: "maya-patel",
            body: "Should we return a typed error here?",
            created_at: "2026-12-09T10:00:00Z",
            url: "https://github.com/acme/repo/pull/42#discussion_r1",
          },
          {
            id: "PRRC_2",
            author: "alex-chen",
            body: "Good catch, updating.",
            created_at: "2026-12-09T10:05:00Z",
            url: "https://github.com/acme/repo/pull/42#discussion_r2",
          },
        ],
      },
      {
        id: "PRRT_resolved",
        path: "src/auth.ts",
        line: 12,
        original_line: 12,
        diff_side: "RIGHT",
        is_resolved: true,
        is_outdated: false,
        comments: [
          {
            id: "PRRC_3",
            author: "sam-lee",
            body: "Resolved nitpick.",
            created_at: "2026-12-09T09:00:00Z",
            url: "https://github.com/acme/repo/pull/42#discussion_r3",
          },
        ],
      },
      {
        id: "PRRT_outdated",
        path: "src/auth.ts",
        line: null,
        original_line: 4,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: true,
        comments: [
          {
            id: "PRRC_4",
            author: "maya-patel",
            body: "Old line comment.",
            created_at: "2026-12-09T08:00:00Z",
            url: "https://github.com/acme/repo/pull/42#discussion_r4",
          },
        ],
      },
    ];

    const allRendered = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        threads,
        threadFilter: "all",
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
      },
    });
    expect(allRendered.body).toContain('data-testid="unified-review-thread"');
    expect(allRendered.body).toContain("maya-patel");
    expect(allRendered.body).toContain("Should we return a typed error here?");
    expect(allRendered.body).toContain("Good catch, updating.");
    expect(allRendered.body).toContain("Resolved nitpick.");
    expect(allRendered.body).toContain('data-testid="unified-outdated-threads-banner"');
    expect(allRendered.body).toContain("1 outdated or unanchored thread");
    expect(allRendered.body).toContain("Resolve thread");
    expect(allRendered.body).toContain("Unresolve thread");

    const unresolvedOnly = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        threads,
        threadFilter: "unresolved",
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
      },
    });
    expect(unresolvedOnly.body).toContain("Should we return a typed error here?");
    expect(unresolvedOnly.body).not.toContain("Resolved nitpick.");

    const unifiedSource = readFileSync(new URL("../UnifiedPatchView.svelte", import.meta.url), "utf8");
    expect(unifiedSource).toContain('placeholder="Write review comment…"');
  });
});
