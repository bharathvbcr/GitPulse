import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { describeReviewSyncAction } from "./prActions";
import {
  countReviewItems,
  filterReviewNavigatorItems,
  isReviewConflictError,
  reviewScopeKey,
  reviewSyncStore,
} from "./reviewSyncStore";
import type { PullRequestDetail, PullRequestReviewState } from "./types";

const invoke = vi.hoisted(() => vi.fn());
const askConfirm = vi.hoisted(() => vi.fn());

vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/modalStore", () => ({ askConfirm: (...args: unknown[]) => askConfirm(...args) }));

const REPO = "/work/core";
const PR_NUM = 142;
const SLUG = "waylode/core";

const PR_DETAIL: PullRequestDetail = {
  number: PR_NUM,
  title: "Fix race condition in worktree refresh",
  state: "OPEN",
  url: "https://github.com/waylode/core/pull/142",
  is_draft: false,
  author: "bharath",
  head_ref: "fix/worktree-race",
  base_ref: "main",
  head_oid: "8f3c1a2".padEnd(40, "0"),
  body: "",
  body_truncated: false,
  additions: 14,
  deletions: 6,
  changed_files: 3,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "success",
};

function sampleState(overrides: Partial<PullRequestReviewState> = {}): PullRequestReviewState {
  return {
    pull_request_id: "PR_142",
    number: PR_NUM,
    viewer_login: "bharath",
    head_oid: PR_DETAIL.head_oid,
    threads: [
      {
        id: "PRRT_1",
        path: "src-tauri/src/github/mod.rs",
        line: 2914,
        original_line: 2914,
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: false,
        is_collapsed: false,
        comments: [
          {
            id: "PRRC_1",
            database_id: 1001,
            author: "maya-patel",
            body: "Guard against dropped sender?",
            created_at: "2026-12-09T18:00:00Z",
            updated_at: "2026-12-09T18:00:00Z",
            is_pending: false,
            url: "https://github.com/waylode/core/pull/142#discussion_r1001",
          },
        ],
      },
      {
        id: "PRRT_OUTDATED",
        path: "src/lib/github/prActions.ts",
        line: null,
        original_line: 42,
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: true,
        is_outdated: true,
        is_collapsed: false,
        comments: [
          {
            id: "PRRC_2",
            database_id: 1002,
            author: "alex",
            body: "Already addressed in latest force-push.",
            created_at: "2026-12-09T17:00:00Z",
            updated_at: "2026-12-09T17:00:00Z",
            is_pending: false,
            url: "",
          },
        ],
      },
    ],
    pending_review: {
      id: "PRR_PENDING",
      body: "",
      commit_oid: PR_DETAIL.head_oid,
      drafts: [
        {
          comment_id: "PRRC_DRAFT_1",
          thread_id: "PRRT_DRAFT",
          path: "src-tauri/src/github/mod.rs",
          line: 2928,
          start_line: null,
          diff_side: "RIGHT",
          body: "Consider dropping the lock earlier.",
          created_at: "2026-12-09T19:00:00Z",
          updated_at: "2026-12-09T19:00:00Z",
        },
      ],
    },
    synced_at: "1700000000",
    has_more_threads: false,
    ...overrides,
  };
}

const ALLOW_POLICY = {
  verdict: "allow",
  reason: "ok",
  rule: null,
  command: ["gh", "api", "graphql"],
};

describe("reviewSyncStore & confirmation contracts", () => {
  beforeEach(() => {
    invoke.mockReset();
    askConfirm.mockReset();
    reviewSyncStore.clearScope(REPO, PR_NUM);
  });

  it("keeps private pending drafts lightweight while requiring askConfirm for publishing actions", () => {
    expect(
      describeReviewSyncAction(
        {
          kind: "add_draft_comment",
          number: PR_NUM,
          pull_request_id: "PR_142",
          pending_review_id: "PRR_PENDING",
          path: "src/a.ts",
          line: 10,
          start_line: null,
          side: "RIGHT",
          body: "Draft note",
          commit_oid: null,
        },
        SLUG,
        { pr: PR_DETAIL },
      ),
    ).toBeNull();
    expect(
      describeReviewSyncAction(
        { kind: "update_draft_comment", number: PR_NUM, comment_id: "PRRC_1", body: "Edited" },
        SLUG,
        { pr: PR_DETAIL },
      ),
    ).toBeNull();
    expect(
      describeReviewSyncAction(
        { kind: "delete_draft_comment", number: PR_NUM, comment_id: "PRRC_1" },
        SLUG,
        { pr: PR_DETAIL },
      ),
    ).toBeNull();

    const submit = describeReviewSyncAction(
      {
        kind: "submit_pending_review",
        number: PR_NUM,
        pull_request_review_id: "PRR_PENDING",
        verdict: "approve",
        body: "Looks good",
      },
      SLUG,
      { pr: PR_DETAIL, draftCount: 2 },
    );
    expect(submit?.title).toBe("Submit Pending Approval");
    expect(submit?.message).toContain("Publishes 2 pending draft comments");
    expect(submit?.message).toContain("published on GitHub (waylode/core)");

    const reply = describeReviewSyncAction(
      {
        kind: "reply_to_thread",
        number: PR_NUM,
        thread_id: "PRRT_1",
        pull_request_review_id: null,
        body: "Done!",
      },
      SLUG,
      { pr: PR_DETAIL },
    );
    expect(reply?.title).toBe("Post Thread Reply");
    expect(reply?.message).toContain("Done!");
  });

  it("loads server review state and filters navigator items across all statuses", async () => {
    const initial = sampleState();
    invoke.mockResolvedValueOnce(initial);

    const loaded = await reviewSyncStore.load(REPO, PR_NUM);
    expect(loaded?.pending_review?.drafts).toHaveLength(1);
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_review_state", {
      repoPath: REPO,
      number: PR_NUM,
    });

    expect(countReviewItems(loaded)).toEqual({ all: 3, unresolved: 1, pending: 1, outdated: 1 });
    expect(filterReviewNavigatorItems(loaded, "all")).toHaveLength(3);
    expect(filterReviewNavigatorItems(loaded, "unresolved").map((i) => i.id)).toEqual(["PRRT_1"]);
    expect(filterReviewNavigatorItems(loaded, "pending").map((i) => i.id)).toEqual(["PRRC_DRAFT_1"]);
    expect(filterReviewNavigatorItems(loaded, "outdated").map((i) => i.id)).toEqual(["PRRT_OUTDATED"]);
  });

  it("catches concurrent browser pending-review conflict, refreshes remote state, and signals UI to keep composer text", async () => {
    invoke.mockResolvedValueOnce(sampleState());
    await reviewSyncStore.load(REPO, PR_NUM);

    // Concurrent session submitted the pending review on github.com.
    const refreshedWithoutPending = sampleState({ pending_review: null });
    invoke
      .mockRejectedValueOnce(new Error("Pull request review has already been submitted"))
      .mockResolvedValueOnce(refreshedWithoutPending);

    const res = await reviewSyncStore.addDraftComment(REPO, PR_NUM, SLUG, PR_DETAIL, {
      path: "src-tauri/src/github/mod.rs",
      line: 2930,
      side: "RIGHT",
      body: "Unsent draft that must not be lost",
    });

    expect(res.ok).toBe(false);
    expect(res.conflict).toBe(true);
    expect(isReviewConflictError("Pull request review has already been submitted")).toBe(true);

    const entry = get(reviewSyncStore)[reviewScopeKey(REPO, PR_NUM)];
    expect(entry?.status).toBe("conflict");
    expect(entry?.state?.pending_review).toBeNull();
    expect(entry?.conflictNotice).toContain("your draft text was kept");
  });

  it("rolls back optimistic updates on rate-limit errors and succeeds on retryLastAction", async () => {
    const initial = sampleState();
    invoke.mockResolvedValueOnce(initial);
    await reviewSyncStore.load(REPO, PR_NUM);

    invoke.mockRejectedValueOnce(new Error("API rate limit exceeded"));
    const failed = await reviewSyncStore.deleteDraftComment(
      REPO,
      PR_NUM,
      SLUG,
      PR_DETAIL,
      "PRRC_DRAFT_1",
    );
    expect(failed.ok).toBe(false);
    const afterFail = reviewSyncStore.entryFor(REPO, PR_NUM);
    expect(afterFail.status).toBe("error");
    // Optimistic deletion was rolled back
    expect(afterFail.state?.pending_review?.drafts).toHaveLength(1);

    const afterDelete = sampleState({
      pending_review: { ...initial.pending_review!, drafts: [] },
    });
    invoke.mockResolvedValueOnce({
      policy: ALLOW_POLICY,
      output: {
        state: afterDelete,
        message: "Pending draft deleted from GitHub.",
        conflict_reconciled: false,
      },
    });
    const retried = await reviewSyncStore.retryLastAction(REPO, PR_NUM);
    expect(retried.ok).toBe(true);
    expect(reviewSyncStore.entryFor(REPO, PR_NUM).status).toBe("synced");
    expect(reviewSyncStore.entryFor(REPO, PR_NUM).state?.pending_review?.drafts).toHaveLength(0);
  });

  it("confirms via askConfirm before submitting pending review and transitions state to published", async () => {
    invoke.mockResolvedValueOnce(sampleState());
    await reviewSyncStore.load(REPO, PR_NUM);

    askConfirm.mockResolvedValueOnce(true);
    const submittedState = sampleState({ pending_review: null });
    invoke.mockResolvedValueOnce({
      policy: ALLOW_POLICY,
      output: {
        state: submittedState,
        message: "Pending review approved and submitted.",
        conflict_reconciled: false,
      },
    });

    const outcome = await reviewSyncStore.submitPendingReview(
      REPO,
      PR_NUM,
      SLUG,
      PR_DETAIL,
      "approve",
      "Ship it!",
    );
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(outcome.ok).toBe(true);
    expect(reviewSyncStore.entryFor(REPO, PR_NUM).state?.pending_review).toBeNull();
  });
});
