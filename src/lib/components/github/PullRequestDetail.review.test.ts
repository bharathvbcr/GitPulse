import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DiffSurface from "../DiffSurface.svelte";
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

describe("PullRequestDetail & DiffSurface inline review comments", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo#42");
  });

  it("renders per-line review comment action and anchored comment pill in DiffSurface", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Use typed DomainError here",
    });

    const { body } = render(DiffSurface, {
      props: {
        source: {
          kind: "pr",
          patch: SAMPLE_PATCH,
          selectedFilePath: "src/auth.ts",
          readOnly: true,
          files: [{ path: "src/auth.ts", status: "modified", additions: 1, deletions: 0, page: 1 }],
          comments: reviewCommentsStore.forScope("pr:/repo#42"),
          onAddComment: () => {},
          onRemoveComment: () => {},
        },
      },
    });

    expect(body).toContain('data-testid="diff-line-comment-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("preserves redaction and truncation banners in read-only checkpoint mode", () => {
    const { body } = render(DiffSurface, {
      props: {
        source: {
          kind: "checkpoint",
          patch: SAMPLE_PATCH,
          readOnly: true,
          redacted: true,
          truncated: true,
          totalBytes: 2 * 1024 * 1024,
        },
        showFileRail: false,
      },
    });

    expect(body).toContain('data-testid="diff-surface-banner"');
    expect(body).toContain("redacted");
    expect(body).toContain("2.0 MB");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and uses paginated PR file IPC", async () => {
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
    expect(prSource).toContain('"cmd_github_pr_files"');
    expect(prSource).toContain('"cmd_github_pr_file_diff"');
    expect(prSource).toContain("DiffSurface");
    expect(prSource).not.toContain("UnifiedPatchView");
  });
});
