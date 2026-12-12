import { describe, expect, it, vi } from "vitest";
import {
  createPrReviewSession,
  isDuplicatePendingReviewError,
  isStalePendingReviewError,
  selectInspectorSections,
} from "./prReviewSession";
import type {
  PrReviewMutation,
  PrReviewMutationResult,
  PullRequestReviewState,
} from "./types";

function sampleState(overrides: Partial<PullRequestReviewState> = {}): PullRequestReviewState {
  return {
    pull_request_id: "PR_kwDO184",
    head_oid: "9f4c2a1000000000000000000000000000000000",
    viewer_login: "bharathvbcr",
    pending_review: {
      id: "PRR_pending_1",
      body: "",
      commit_oid: "9f4c2a1000000000000000000000000000000000",
      author: "bharathvbcr",
      comments: [
        {
          id: "PRRC_pending_1",
          body: "Validate empty review body before opening confirmation modal.",
          author: "bharathvbcr",
          created_at: "2026-12-09T10:00:00Z",
          updated_at: "2026-12-09T10:00:00Z",
          url: "https://github.com/acme/waylode/pull/184#discussion_r1",
          state: "PENDING",
          path: "src/lib/github/prActions.ts",
          line: 44,
          original_line: 44,
          start_line: null,
          side: "new",
          outdated: false,
          viewer_did_author: true,
          review_id: "PRR_pending_1",
          reply_to_id: null,
        },
      ],
    },
    threads: [
      {
        id: "PRRT_open_1",
        path: "src/lib/github/prActions.ts",
        line: 47,
        original_line: 47,
        start_line: null,
        side: "new",
        is_resolved: false,
        is_outdated: false,
        is_collapsed: false,
        comments: [
          {
            id: "PRRC_pub_1",
            body: "Should we pass commit_id explicitly here?",
            author: "alexchen",
            created_at: "2026-12-09T09:46:00Z",
            updated_at: "2026-12-09T09:46:00Z",
            url: "",
            state: "SUBMITTED",
            path: "src/lib/github/prActions.ts",
            line: 47,
            original_line: 47,
            start_line: null,
            side: "new",
            outdated: false,
            viewer_did_author: false,
            review_id: "PRR_pub_1",
            reply_to_id: null,
          },
        ],
      },
      {
        id: "PRRT_outdated_1",
        path: "src/components/ReviewModal.tsx",
        line: null,
        original_line: 112,
        start_line: null,
        side: "new",
        is_resolved: false,
        is_outdated: true,
        is_collapsed: false,
        comments: [
          {
            id: "PRRC_outdated_1",
            body: "Disable submit button while pending comments are syncing.",
            author: "alexchen",
            created_at: "2026-12-09T09:00:00Z",
            updated_at: "2026-12-09T09:00:00Z",
            url: "",
            state: "SUBMITTED",
            path: "src/components/ReviewModal.tsx",
            line: null,
            original_line: 112,
            start_line: null,
            side: "new",
            outdated: true,
            viewer_did_author: false,
            review_id: "PRR_pub_2",
            reply_to_id: null,
          },
        ],
      },
    ],
    ...overrides,
  };
}

function okMutation(output: Partial<PrReviewMutationResult> = {}) {
  return {
    policy: null,
    output: {
      review_id: null,
      thread_id: null,
      comment_id: null,
      is_resolved: null,
      body: null,
      state: null,
      message: "ok",
      ...output,
    },
  };
}

describe("prReviewSession state machine", () => {
  it("loads GitHub web pending reviews, detects head-commit drift, and builds inspector sections", async () => {
    const fetchState = vi.fn().mockResolvedValue(sampleState());
    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, recordVerdict: vi.fn() },
    );

    await session.load("1111111000000000000000000000000000000000");
    const state = session.getState();

    expect(state.phase).toBe("ready");
    expect(state.pendingReview?.id).toBe("PRR_pending_1");
    expect(state.headDrifted).toBe(true);

    const sections = selectInspectorSections(state);
    expect(sections.pending).toHaveLength(1);
    expect(sections.openThreads).toHaveLength(1);
    expect(sections.outdatedThreads).toHaveLength(1);
    expect(sections.outdatedThreads[0]?.line).toBe(112);

    session.setExpectedHeadOid("9f4c2a1000000000000000000000000000000000");
    expect(session.getState().headDrifted).toBe(false);
  });

  it("starts a pending review and adds a thread, recovering gracefully from duplicate pending review errors", async () => {
    const fetchState = vi
      .fn()
      .mockResolvedValueOnce(sampleState({ pending_review: null }))
      .mockResolvedValueOnce(sampleState({ pending_review: { id: "PRR_web_existing", body: "", commit_oid: "9f4c2a1", author: "bharathvbcr", comments: [] } }));

    const mutations: PrReviewMutation[] = [];
    const mutate = vi.fn().mockImplementation(async (_repo: string, m: PrReviewMutation) => {
      mutations.push(m);
      if (m.kind === "start_pending_review") {
        throw new Error("User can only have one pending review per pull request");
      }
      if (m.kind === "add_pending_thread") {
        return okMutation({
          review_id: m.review_id,
          thread_id: "PRRT_new",
          comment_id: "PRRC_new",
          body: m.body,
          state: "PENDING",
        });
      }
      return okMutation();
    });

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, mutate, recordVerdict: vi.fn() },
    );
    await session.load();

    const ok = await session.addPendingComment({
      path: "src/app.ts",
      line: 22,
      side: "new",
      body: "Guard against null input",
    });

    expect(ok).toBe(true);
    expect(mutations.map((m) => m.kind)).toEqual(["start_pending_review", "add_pending_thread"]);
    expect(mutations[1]).toMatchObject({
      kind: "add_pending_thread",
      review_id: "PRR_web_existing",
      path: "src/app.ts",
      line: 22,
      side: "new",
    });
    expect(session.getState().pendingReview?.id).toBe("PRR_web_existing");
    expect(session.getState().pendingReview?.comments.some((c) => c.id === "PRRC_new")).toBe(true);
  });

  it("edits and deletes pending comments with optimistic rollback on failure", async () => {
    const fetchState = vi.fn().mockResolvedValue(sampleState());
    const mutate = vi
      .fn()
      .mockResolvedValueOnce(okMutation({ comment_id: "PRRC_pending_1", body: "Updated body" }))
      .mockRejectedValueOnce(new Error("Network timeout"));

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, mutate, recordVerdict: vi.fn() },
    );
    await session.load();

    const edited = await session.editPendingComment("PRRC_pending_1", "Updated body");
    expect(edited).toBe(true);
    expect(session.getState().pendingReview?.comments[0]?.body).toBe("Updated body");

    const deleted = await session.deletePendingComment("PRRC_pending_1");
    expect(deleted).toBe(false);
    // Rolled back on error
    expect(session.getState().pendingReview?.comments).toHaveLength(1);
    expect(session.getState().error).toContain("Network timeout");
  });

  it("replies to and resolves/unresolves published threads", async () => {
    const fetchState = vi.fn().mockResolvedValue(sampleState());
    const mutate = vi
      .fn()
      .mockResolvedValueOnce(okMutation({ thread_id: "PRRT_open_1", comment_id: "PRRC_reply_1", body: "Good catch!" }))
      .mockResolvedValueOnce(okMutation({ thread_id: "PRRT_open_1", is_resolved: true }));

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, mutate, recordVerdict: vi.fn() },
    );
    await session.load();

    expect(await session.replyToThread("PRRT_open_1", "Good catch!")).toBe(true);
    expect(mutate).toHaveBeenNthCalledWith(1, "/repo", {
      kind: "reply_to_thread",
      thread_id: "PRRT_open_1",
      review_id: null,
      body: "Good catch!",
    });
    expect(session.getState().threads[0]?.comments).toHaveLength(2);

    expect(await session.toggleResolveThread("PRRT_open_1", true)).toBe(true);
    expect(session.getState().threads[0]?.is_resolved).toBe(true);
  });

  it("flags head drift when pending review commit_oid lags behind current PR head", async () => {
    const fetchState = vi.fn().mockResolvedValue(
      sampleState({
        head_oid: "bbbbbbbb00000000000000000000000000000000",
        pending_review: {
          id: "PRR_pending_stale",
          body: "Saved summary",
          commit_oid: "aaaaaaaa00000000000000000000000000000000",
          author: "bharathvbcr",
          comments: [],
        },
      }),
    );
    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, recordVerdict: vi.fn() },
    );

    await session.load("bbbbbbbb00000000000000000000000000000000");
    expect(session.getState().headDrifted).toBe(true);
  });

  it("reconciles with GitHub when add_pending_thread fails after start_pending_review succeeds", async () => {
    const createdReview = {
      id: "PRR_created_1",
      body: "",
      commit_oid: "9f4c2a1000000000000000000000000000000000",
      author: "bharathvbcr",
      comments: [],
    };
    const fetchState = vi
      .fn()
      .mockResolvedValueOnce(sampleState({ pending_review: null }))
      .mockResolvedValueOnce(sampleState({ pending_review: createdReview }));

    const mutate = vi
      .fn()
      .mockResolvedValueOnce(okMutation({ review_id: "PRR_created_1", state: "PENDING" }))
      .mockRejectedValueOnce(new Error("Line is not part of the pull request diff"));

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, mutate, recordVerdict: vi.fn() },
    );
    await session.load();

    const ok = await session.addPendingComment({
      path: "src/app.ts",
      line: 99,
      side: "new",
      body: "Out of hunk",
    });

    expect(ok).toBe(false);
    expect(session.getState().pendingReview?.id).toBe("PRR_created_1");
    expect(session.getState().error).toContain("not part of the pull request diff");
  });

  it("ignores stale in-flight load results that finish after a thread resolve confirms", async () => {
    let resolveStaleLoad: (value: PullRequestReviewState) => void = () => {};
    const staleLoadPromise = new Promise<PullRequestReviewState>((resolve) => {
      resolveStaleLoad = resolve;
    });
    const fetchState = vi
      .fn()
      .mockResolvedValueOnce(sampleState())
      .mockReturnValueOnce(staleLoadPromise);
    const mutate = vi
      .fn()
      .mockResolvedValueOnce(okMutation({ thread_id: "PRRT_open_1", is_resolved: true }));

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, mutate, recordVerdict: vi.fn() },
    );
    await session.load();

    const inFlightRefresh = session.load();
    expect(await session.toggleResolveThread("PRRT_open_1", true)).toBe(true);
    expect(session.getState().threads[0]?.is_resolved).toBe(true);

    // Stale refresh resolves with is_resolved: false — must not overwrite confirmed state.
    resolveStaleLoad(sampleState());
    await inFlightRefresh;
    expect(session.getState().threads[0]?.is_resolved).toBe(true);
  });

  it("routes submit and discard pending review through confirmAction and clears pending state", async () => {
    const fetchState = vi
      .fn()
      .mockResolvedValueOnce(sampleState())
      .mockResolvedValueOnce(sampleState({ pending_review: null }));
    const confirmAction = vi.fn().mockResolvedValue({ policy: null, output: "Submitted pending review to GitHub." });

    const session = createPrReviewSession(
      { repoPath: "/repo", number: 184, slug: "acme/waylode" },
      { fetchState, confirmAction, recordVerdict: vi.fn() },
    );
    await session.load();

    const res = await session.submitPendingReview("approve", "Looks great!");
    expect(res.submitted).toBe(true);
    expect(confirmAction).toHaveBeenCalledWith(
      "/repo",
      {
        kind: "submit_pending_review",
        number: 184,
        review_id: "PRR_pending_1",
        verdict: "approve",
        body: "Looks great!",
        pending_count: 1,
      },
      "acme/waylode",
      {},
    );
    expect(session.getState().pendingReview).toBeNull();
  });

  it("recognizes duplicate and stale pending review error strings", () => {
    expect(isDuplicatePendingReviewError(new Error("User can only have one pending review per pull request"))).toBe(true);
    expect(isStalePendingReviewError(new Error("Could not resolve to a node with the global id"))).toBe(true);
    expect(isStalePendingReviewError(new Error("Pull request review has already been submitted"))).toBe(true);
  });
});
