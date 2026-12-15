import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PullRequestDetailComponent from "./PullRequestDetail.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import type { PrChangedFile, PrReviewSessionSnapshot, PrReviewThread, PullRequestDetail } from "../../github/types";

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

const SAMPLE_DETAIL: PullRequestDetail = {
  number: 42,
  title: "Harden auth verification",
  state: "OPEN",
  url: "https://github.com/acme/gitpulse/pull/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/auth",
  base_ref: "main",
  head_oid: "a".repeat(40),
  body: "Adds typed error handling.",
  body_truncated: false,
  additions: 12,
  deletions: 3,
  changed_files: 2,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "REVIEW_REQUIRED",
  ci_status: "success",
};

const SAMPLE_THREAD: PrReviewThread = {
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
      author: "grace",
      body: "Please return a typed AuthError here.",
      created_at: "2026-04-01T10:00:00Z",
      updated_at: "2026-04-01T10:00:00Z",
      url: "https://github.com/acme/gitpulse/pull/42#discussion_r1",
      is_pending: false,
      is_minimized: false,
    },
  ],
};

function makeSession(overrides: Partial<PrReviewSessionSnapshot> = {}): PrReviewSessionSnapshot {
  return {
    repo_slug: "acme/gitpulse",
    pr_number: 42,
    pr_node_id: "PR_kwDO_42",
    head_oid: "a".repeat(40),
    base_oid: "b".repeat(40),
    viewer_login: "ada",
    pending_review_id: "PRR_pending_1",
    pending_review_updated_at: "2026-04-02T12:00:00Z",
    draft_verdict: "request_changes",
    draft_body: "Persisted draft summary from SQLite",
    sync_state: "synced",
    conflict_reason: null,
    remote_error: null,
    draft_comments: [
      {
        id: "draft-1",
        file_path: "src/auth.ts",
        start_line: 11,
        end_line: 11,
        side: "new",
        snippet: "+ if (!ok) throw new Error('bad');",
        body: "Use typed DomainError here",
        head_oid: "a".repeat(40),
        remote_thread_id: "PRRT_pending_1",
        remote_comment_id: "PRRC_pending_1",
        sync_status: "pending_synced",
        sync_error: null,
        created_at: 1700000000000,
        updated_at: 1700000000000,
      },
    ],
    threads: [SAMPLE_THREAD],
    reviews: [],
    viewed_files: ["src/auth.ts"],
    ...overrides,
  };
}

describe("PullRequestDetail & UnifiedPatchView inline review comments", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo#42");
  });

  it("renders per-line review comment action, sync badge, inline GitHub threads, and context expansion in UnifiedPatchView", () => {
    const lazyFiles: PrChangedFile[] = [
      {
        path: "src/auth.ts",
        old_path: null,
        status: "modified",
        additions: 1,
        deletions: 0,
        binary: false,
        patch_available: true,
      },
    ];

    const { body } = render(UnifiedPatchView, {
      props: {
        lazyFiles,
        loadedPatches: { "src/auth.ts": SAMPLE_PATCH },
        comments: [
          {
            id: "draft-1",
            scopeKey: "pr:acme/gitpulse:42",
            filePath: "src/auth.ts",
            startLine: 11,
            endLine: 11,
            side: "new",
            snippet: "if (!ok) throw new Error('bad');",
            note: "Use typed DomainError here",
            createdAt: 1700000000000,
          },
        ],
        draftSyncStatuses: {
          "draft-1": { status: "pending_synced", error: null },
        },
        threads: [SAMPLE_THREAD],
        viewedFiles: new Set(["src/auth.ts"]),
        onToggleFileViewed: () => {},
        onAddComment: () => {},
        onRemoveComment: () => {},
        onReplyThread: () => {},
        onResolveThread: () => {},
        onExpandContext: async () => ["const pre = 1;"],
        unlimitedLines: true,
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
    expect(body).toContain('data-testid="unified-comment-sync-badge"');
    expect(body).toContain("Pending on GitHub");
    expect(body).toContain('data-testid="unified-inline-thread"');
    expect(body).toContain("Please return a typed AuthError here.");
    expect(body).toContain('data-testid="unified-expand-context-btn"');
    expect(body).toContain("Expand context (lines 1–9)");
    expect(body).toContain('data-testid="unified-file-viewed-btn"');
  });

  it("hydrates durable SQLite review session, renders conversation threads, and surfaces conflict banners", () => {
    const conflictSession = makeSession({
      sync_state: "conflict",
      conflict_reason:
        "Your GitHub pending review for PR #42 was edited externally (e.g. in the browser). Refresh or acknowledge the conflict before submitting so nothing is overwritten.",
    });

    const { body } = render(PullRequestDetailComponent, {
      props: {
        repoPath: "/repo",
        number: 42,
        slug: "acme/gitpulse",
        onChanged: () => {},
        onCheckedOut: () => {},
        initialDetail: SAMPLE_DETAIL,
        initialSession: conflictSession,
      },
    });

    expect(body).toContain('data-testid="pr-pending-review-badge"');
    expect(body).toContain("Pending review");
    expect(body).toContain('data-testid="pr-review-conflict-banner"');
    expect(body).toContain("edited externally");
    expect(body).toContain("Refresh session");
    expect(body).toContain("Acknowledge &amp; re-anchor");
    expect(body).toContain('data-testid="pr-review-threads-section"');
    expect(body).toContain("Please return a typed AuthError here.");
    expect(body).toContain("Persisted draft summary from SQLite");
    expect(body).toContain('data-testid="pr-send-review-comments"');
    expect(body).toContain('data-testid="pr-send-review-comments-mavi"');
    expect(body).toContain("Discard pending review");
  });

  it("dispatches anchored PR comments from canonical session via send_to_agent / Mavi bridge without duplicate in-memory store", async () => {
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
    expect(prSource).toContain("cmd_github_pr_session_load");
    expect(prSource).toContain("cmd_github_pr_files");
    expect(prSource).toContain("cmd_github_pr_file_patch");
    expect(prSource).toContain("cmd_github_pr_file_context");
    expect(prSource).not.toContain("cmd_github_pr_diff");
    expect(prSource).not.toContain("reviewCommentsStore");
    expect(prSource).toContain('data-testid="pr-send-review-comments"');
    expect(prSource).toContain('data-testid="pr-send-review-comments-mavi"');
    expect(prSource).toContain("Send {prComments.length} review comment");
  });
});
