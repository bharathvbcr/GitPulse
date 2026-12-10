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
    expect(prSource).toContain('data-testid="pr-tab-discussion"');
    expect(prSource).toContain('data-testid="pr-tab-checks"');
    expect(prSource).toContain('data-testid="pr-tab-files"');
    expect(prSource).toContain('data-testid="pr-publish-review-toggle"');
    expect(prSource).toContain("Publish review to GitHub");
  });

  it("renders omitted file manifest when diff is truncated and renders GitHub inline review threads", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        truncated: true,
        totalBytes: 600 * 1024,
        manifestFiles: [
          { path: "src/auth.ts", additions: 1, deletions: 0, status: "modified" },
          { path: "src/omitted.ts", additions: 42, deletions: 3, status: "modified" },
        ],
        onLoadOmittedFile: () => {},
        reviewThreads: [
          {
            id: "PRRT_1",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_1",
                author: "carol",
                body: "Consider returning Result here",
                created_at: "2026-11-10T11:00:00Z",
                url: "https://github.com/acme/repo/pull/42#discussion_r1",
              },
            ],
          },
        ],
      },
    });

    expect(body).toContain('data-testid="unified-omitted-files"');
    expect(body).toContain("src/omitted.ts");
    expect(body).toContain('data-testid="unified-load-omitted-file"');
    expect(body).toContain('data-testid="unified-review-thread"');
    expect(body).toContain("Consider returning Result here");
    expect(body).toContain("carol");
  });
});
