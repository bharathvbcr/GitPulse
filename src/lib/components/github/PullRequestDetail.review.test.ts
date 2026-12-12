import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import {
  fetchPullRequestDiff,
  prReviewScopeKey,
  prViewedScopeKey,
} from "../../github/prDiffLoader";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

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

  it("renders anchored comments inside the matching split row and dispatches commit-scoped diffs", async () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Keep inline comment visible in split mode",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        layoutMode: "split",
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-split-view"');
    expect(body).toContain('data-testid="unified-line-comment-btn"');
    // The anchored comment must appear directly in the split-row segment for line 11, not detached.
    const splitRowSegments = body.split('data-testid="unified-split-row"').slice(1);
    const anchoredSegment = splitRowSegments.find((segment) =>
      segment.includes("if (!ok) throw new Error"),
    );
    expect(anchoredSegment).toBeDefined();
    expect(anchoredSegment).toContain('data-testid="unified-inline-comment"');
    expect(anchoredSegment).toContain("Keep inline comment visible in split mode");

    // Selecting a commit requests cmd_github_pr_commit_diff with that commit SHA;
    // selecting All changes ("") requests cmd_github_pr_diff.
    invoke.mockReset();
    const commitPatch = { number: 42, patch: SAMPLE_PATCH, truncated: false, total_bytes: SAMPLE_PATCH.length };
    const fullPatch = { number: 42, patch: "diff --git a/all.ts b/all.ts\n", truncated: false, total_bytes: 29 };
    invoke.mockResolvedValueOnce(commitPatch).mockResolvedValueOnce(fullPatch);

    const commitSha = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
    const selectedDiff = await fetchPullRequestDiff("/repo", 42, commitSha);
    expect(invoke).toHaveBeenNthCalledWith(1, "cmd_github_pr_commit_diff", {
      repoPath: "/repo",
      number: 42,
      commitSha,
    });
    expect(selectedDiff).toEqual(commitPatch);

    const allDiff = await fetchPullRequestDiff("/repo", 42, "");
    expect(invoke).toHaveBeenNthCalledWith(2, "cmd_github_pr_diff", {
      repoPath: "/repo",
      number: 42,
    });
    expect(allDiff).toEqual(fullPatch);

    // Review comment scopes isolate commits from all-changes and other commits.
    const scopeA = prReviewScopeKey("/repo", 42, "head1", commitSha);
    const scopeB = prReviewScopeKey("/repo", 42, "head1", "b2c3d4e5");
    const scopeAll = prReviewScopeKey("/repo", 42, "head1", "");
    expect(scopeA).not.toBe(scopeB);
    expect(scopeA).not.toBe(scopeAll);

    // Viewed scope for all-changes changes when base diff stats change even if head_oid is unchanged.
    const viewedBefore = prViewedScopeKey(
      "/repo",
      42,
      { head_oid: "head1", base_ref: "main", changed_files: 2, additions: 10, deletions: 4 },
      "",
    );
    const viewedAfterBaseAdvance = prViewedScopeKey(
      "/repo",
      42,
      { head_oid: "head1", base_ref: "main", changed_files: 3, additions: 14, deletions: 4 },
      "",
    );
    expect(viewedBefore).not.toBe(viewedAfterBaseAdvance);

    // Agent prompt preserves commitSha when dispatching commit-scoped comments.
    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();
    await dispatchReviewCommentsToAgent(
      reviewCommentsStore.forScope("pr:/repo#42"),
      { target: "terminal", checkout: "/repo", prNumber: 42, commitSha },
      { sendToTerminal, sendToMavi },
    );
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("PR #42 at commit a1b2c3d4e5f6:");

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain("viewedFilesStore");
    expect(prSource).toContain('data-testid="pr-commit-selector"');
    expect(prSource).toContain("fetchPullRequestDiff");
    expect(prSource).toContain("viewedScopeKey");
  });
});
