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
    expect(prSource).toContain('data-testid="pr-publish-review-github"');
    expect(prSource).toContain('data-testid="pr-inline-review-verdict"');
    expect(prSource).toContain('data-testid="pr-inline-review-summary"');
    expect(prSource).toContain("cmd_github_pr_review_threads");
    expect(prSource).toContain('data-testid="pr-review-threads-degraded"');
  });

  it("renders active GitHub review threads inline and groups outdated threads in a collapsible drawer", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        reviewThreads: [
          {
            id: "PRRT_active",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_1",
                database_id: 1,
                author: "alexchen",
                avatar_url: "",
                body: "Pin commit_id to head_oid so stale diffs reject cleanly.",
                created_at: "2026-12-09T15:58:00Z",
                url: "https://github.com/acme/gitpulse/pull/42#discussion_r1",
              },
            ],
          },
          {
            id: "PRRT_outdated",
            path: "src/legacy.ts",
            line: null,
            original_line: 5,
            side: "RIGHT",
            is_resolved: true,
            is_outdated: true,
            comments: [
              {
                id: "PRRC_2",
                database_id: 2,
                author: "bharathvbcr",
                avatar_url: "",
                body: "Outdated comment",
                created_at: "2026-12-08T10:00:00Z",
                url: "https://github.com/acme/gitpulse/pull/42#discussion_r2",
              },
            ],
          },
        ],
        onReplyThread: () => {},
        onToggleThreadResolved: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-github-thread"');
    expect(body).toContain("@alexchen");
    expect(body).toContain("Unresolved");
    expect(body).toContain("Pin commit_id to head_oid so stale diffs reject cleanly.");
    expect(body).toContain('data-testid="unified-github-thread-reply-btn"');
    expect(body).toContain('data-testid="unified-github-thread-resolve-btn"');
    expect(body).toContain('data-testid="unified-outdated-threads"');
    expect(body).toContain("Outdated threads (1)");
  });

  it("places threads beyond the 2000-line render cap in the drawer and disables all thread actions when any thread is busy", () => {
    const bigLines = Array.from({ length: 2010 }, (_, idx) => `+const line_${idx + 1} = ${idx + 1};`);
    const bigPatch = [
      "diff --git a/src/big.ts b/src/big.ts",
      "index 1111111..2222222 100644",
      "--- a/src/big.ts",
      "+++ b/src/big.ts",
      `@@ -0,0 +1,${bigLines.length} @@`,
      ...bigLines,
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: bigPatch,
        threadBusyId: "PRRT_other",
        reviewThreads: [
          {
            id: "PRRT_visible",
            path: "src/big.ts",
            line: 2,
            original_line: 2,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_vis",
                database_id: 10,
                author: "reviewer",
                avatar_url: "",
                body: "Visible thread",
                created_at: "2026-12-09T15:58:00Z",
                url: "",
              },
            ],
          },
          {
            id: "PRRT_beyond_cap",
            path: "src/big.ts",
            line: 2005,
            original_line: 2005,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_cap",
                database_id: 11,
                author: "reviewer",
                avatar_url: "",
                body: "Thread past 2000-line cap",
                created_at: "2026-12-09T15:59:00Z",
                url: "",
              },
            ],
          },
        ],
        onReplyThread: () => true,
        onToggleThreadResolved: () => {},
      },
    });

    // Thread beyond line 2000 falls into the drawer so it remains accessible.
    expect(body).toContain('data-testid="unified-outdated-threads"');
    expect(body).toContain("Outdated threads (1)");
    // Visible thread's Reply/Resolve controls are disabled while another thread is busy.
    expect(body).toMatch(/disabled[^>]*data-testid="unified-github-thread-reply-btn"/);
    expect(body).toMatch(/disabled[^>]*data-testid="unified-github-thread-resolve-btn"/);
  });
});
