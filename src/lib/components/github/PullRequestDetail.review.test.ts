import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import ReviewInspectorRail from "./ReviewInspectorRail.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import { buildUnifiedRangeAnchor, splitUnifiedPatch } from "../../diff/unifiedPatch";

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

  it("renders per-line review comment action, inline edit control, and anchored comment pill in UnifiedPatchView", () => {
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
        onUpdateComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain('data-testid="unified-inline-edit-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("anchors multi-line Shift-click ranges with full startLine-endLine and combined diff snippet", () => {
    const [file] = splitUnifiedPatch(SAMPLE_PATCH);
    const anchor = buildUnifiedRangeAnchor(
      file,
      { hunkIdx: 0, lineIdx: 0 },
      { hunkIdx: 0, lineIdx: 2 },
    );
    expect(anchor).not.toBeNull();
    expect(anchor!.filePath).toBe("src/auth.ts");
    expect(anchor!.startLine).toBe(10);
    expect(anchor!.endLine).toBe(12);
    expect(anchor!.snippet).toContain("  const ok = true;");
    expect(anchor!.snippet).toContain("+   if (!ok) throw new Error('bad');");
    expect(anchor!.snippet).toContain("  return ok;");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and wires shared ReviewCommentsDrawer", async () => {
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
    expect(terminalRes.includedCount).toBe(1);
    expect(terminalRes.omittedCount).toBe(0);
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
    expect(prSource).toContain("ReviewCommentsDrawer");
    expect(prSource).toContain('sendTestId="pr-send-review-comments"');
    expect(prSource).toContain('maviTestId="pr-send-review-comments-mavi"');
    expect(prSource).toContain("onUpdateComment={updatePrComment}");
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

  it("renders synced GitHub pending comments, published threads, and local agent notes distinctly in UnifiedPatchView", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Private agent instruction",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        pendingComments: [
          {
            id: "PRRC_pending_1",
            body: "Synced pending review note",
            author: "bharathvbcr",
            created_at: "2026-12-09T10:00:00Z",
            updated_at: "2026-12-09T10:00:00Z",
            url: "",
            state: "PENDING",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            start_line: null,
            side: "new",
            outdated: false,
            viewer_did_author: true,
            review_id: "PRR_1",
            reply_to_id: null,
          },
        ],
        reviewThreads: [
          {
            id: "PRRT_1",
            path: "src/auth.ts",
            line: 12,
            original_line: 12,
            side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_pub_1",
                database_id: 1,
                author: "alexchen",
                avatar_url: "",
                body: "Published thread comment",
                created_at: "2026-12-09T09:50:00Z",
                url: "",
              },
            ],
          },
        ],
        canGithubReview: true,
        onAddComment: () => {},
        onRemoveComment: () => {},
        onAddGithubComment: () => {},
        onEditPendingComment: () => {},
        onDeletePendingComment: () => {},
        onReplyThread: () => {},
        onToggleThreadResolved: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-pending-comment"');
    expect(body).toContain("Synced pending review note");
    expect(body).toContain("draft on GitHub");
    expect(body).toContain('data-testid="unified-github-thread"');
    expect(body).toContain("Published thread comment");
    expect(body).toContain("Unresolved");
    expect(body).toContain('data-testid="unified-inline-comment"');
    expect(body).toContain("Private agent instruction");
  });

  it("renders ReviewInspectorRail with Pending, Open threads, Outdated tabs, head drift warning, and Finish review", () => {
    const { body } = render(ReviewInspectorRail, {
      props: {
        number: 184,
        open: true,
        state: {
          phase: "ready",
          pullRequestId: "PR_184",
          remoteHeadOid: "9f4c2a1000000000000000000000000000000000",
          expectedHeadOid: "1111111000000000000000000000000000000000",
          headDrifted: true,
          viewerLogin: "bharathvbcr",
          pendingReview: {
            id: "PRR_1",
            body: "",
            commit_oid: "9f4c2a1000000000000000000000000000000000",
            author: "bharathvbcr",
            comments: [
              {
                id: "PRRC_1",
                body: "Validate empty review body.",
                author: "bharathvbcr",
                created_at: "",
                updated_at: "",
                url: "",
                state: "PENDING",
                path: "src/lib/github/prActions.ts",
                line: 44,
                original_line: 44,
                start_line: null,
                side: "new",
                outdated: false,
                viewer_did_author: true,
                review_id: "PRR_1",
                reply_to_id: null,
              },
            ],
          },
          error: null,
          syncingIds: [],
        },
        onJumpToLine: () => {},
        onSubmitPendingReview: () => {},
        onDiscardPendingReview: () => {},
        onRefresh: () => {},
        onCollapse: () => {},
      },
    });

    expect(body).toContain("Review Inspector");
    expect(body).toContain("PR #184");
    expect(body).toContain("Pending (1)");
    expect(body).toContain("Open threads (0)");
    expect(body).toContain("Outdated (0)");
    expect(body).toContain("Finish review");
    expect(body).toContain("Submit review (1)");
    expect(body).toContain("Discard pending review");
    expect(body).toContain('data-testid="review-head-drift-banner"');
  });

  it("tracks activeAction per PR action, derives busy for onBusyChange, and renders spinners with active labels", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

    expect(prSource).toMatch(/import \{[^}]*\bLoader\b[^}]*\} from "@lucide\/svelte";/);
    const activeActionType = prSource.slice(
      prSource.indexOf("type PrActiveAction ="),
      prSource.indexOf("let detail = $state<"),
    );
    for (const member of [
      "worktree",
      "checkout",
      "approve",
      "comment",
      "request_changes",
      "merge",
      "pending_submit",
      "pending_discard",
      "inline_review",
    ]) {
      expect(activeActionType).toContain(`"${member}"`);
    }
    expect(prSource).toContain("let activeAction = $state<PrActiveAction | null>(null);");
    expect(prSource).toContain("const busy = $derived(activeAction !== null);");
    expect(prSource).toContain("onBusyChange?.(busy);");

    // Cancelled confirmation returns null; finally must still clear activeAction.
    const runFn = prSource.slice(
      prSource.indexOf("async function run("),
      prSource.indexOf("async function checkoutInPlace()"),
    );
    expect(runFn).toContain("if (!result) return;");
    expect(runFn).toContain("finally {");
    expect(runFn).toContain("activeAction = null;");

    for (const [action, label] of [
      ["worktree", "Opening worktree…"],
      ["checkout", "Checking out…"],
      ["approve", "Approving…"],
      ["comment", "Commenting…"],
      ["request_changes", "Requesting changes…"],
      ["merge", "Merging…"],
    ] as const) {
      expect(prSource).toContain(`aria-busy={activeAction === "${action}"}`);
      expect(prSource).toContain(`{#if activeAction === "${action}"}`);
      expect(prSource).toContain(label);
    }
    expect(prSource).toContain('<Loader size={12} class="animate-spin" />');
  });

  it("tracks sendingTarget and reports failed review comment dispatches without duplicating terminal toasts", async () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Check error handling",
    });
    if (!c1) throw new Error("Expected ReviewComment to be created");

    const failedTerminal = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal: vi.fn().mockResolvedValue(false), sendToMavi: vi.fn() },
    );
    expect(failedTerminal.sent).toBe(false);
    expect(failedTerminal.text.length).toBeGreaterThan(0);

    const emptyDispatch = await dispatchReviewCommentsToAgent(
      [],
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal: vi.fn().mockResolvedValue(true), sendToMavi: vi.fn() },
    );
    expect(emptyDispatch).toMatchObject({ sent: false, text: "" });

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('let sendingTarget = $state<"terminal" | "mavi" | null>(null);');
    expect(prSource).toContain("const sendingComments = $derived(sendingTarget !== null);");
    // The send buttons live in the shared ReviewCommentsDrawer; the PR view hands it the target.
    expect(prSource).toContain("sendingTarget={sendingTarget}");
    const drawerSource = readFileSync(new URL("../ReviewCommentsDrawer.svelte", import.meta.url), "utf8");
    expect(drawerSource).toContain('aria-busy={sendingTarget === "terminal"}');
    expect(drawerSource).toContain('aria-busy={sendingTarget === "mavi"}');
    expect(drawerSource).toContain("Sending…");
    expect(drawerSource).toContain("Opening Mavi…");

    const sendFn = prSource.slice(
      prSource.indexOf("async function sendPrCommentsToAgent("),
      prSource.indexOf("async function loadDiff("),
    );
    expect(sendFn).toContain("if (res.sent) {");
    expect(sendFn).toContain("} else {");
    expect(sendFn).toContain("actionError = message;");
    expect(sendFn).toContain("if (!res.text) {");
    expect(sendFn).toContain("toastStore.error(message);");
    expect(sendFn).toContain("} catch (error) {");
    expect(sendFn).toContain("sendingTarget = null;");
  });

  it("wires viewedFilesStore + commit selector in PullRequestDetail", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain("viewedFilesStore");
    expect(prSource).toContain('data-testid="pr-commit-selector"');
    expect(prSource).toContain('"cmd_github_pr_commit_diff"');
    expect(prSource).toContain("viewedScopeKey");
  });
});
