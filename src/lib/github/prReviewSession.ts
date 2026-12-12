/**
 * Pull request pending review state machine synced with GitHub draft reviews.
 *
 * Tracks the viewer's active GitHub `PENDING` review ID, published review
 * threads, optimistic inline mutations with rollback on failure, head-commit
 * drift against `detail.head_oid`, and recovery when a pending review already
 * exists or was submitted/deleted in another client (e.g. GitHub web).
 */

import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import { confirmAndRunPrAction } from "./prActions";
import type {
  PendingPullRequestReview,
  PrReviewMutation,
  PrReviewMutationResult,
  PrReviewVerdict,
  PullRequestDetail,
  PullRequestReviewComment,
  PullRequestReviewState,
  PullRequestReviewThread,
} from "./types";

export type PrReviewSessionPhase = "idle" | "loading" | "ready" | "mutating" | "error";

export interface PrReviewSessionState {
  readonly phase: PrReviewSessionPhase;
  readonly pullRequestId: string;
  readonly remoteHeadOid: string;
  readonly expectedHeadOid: string;
  readonly headDrifted: boolean;
  readonly viewerLogin: string;
  readonly pendingReview: PendingPullRequestReview | null;
  readonly threads: readonly PullRequestReviewThread[];
  readonly error: string | null;
  readonly syncingIds: readonly string[];
}

export interface AddPendingCommentInput {
  path: string;
  line: number;
  side: "old" | "new" | "ctx";
  body: string;
}

export interface InspectorItem {
  readonly id: string;
  readonly kind: "pending" | "open" | "outdated";
  readonly path: string;
  readonly line: number;
  readonly side: string;
  readonly author: string;
  readonly body: string;
  readonly threadId?: string;
  readonly commentId?: string;
  readonly replyCount: number;
  readonly isResolved: boolean;
  readonly isOutdated: boolean;
}

export interface InspectorSections {
  readonly pending: readonly InspectorItem[];
  readonly openThreads: readonly InspectorItem[];
  readonly outdatedThreads: readonly InspectorItem[];
}

export interface PrReviewSessionDeps {
  fetchState: (repoPath: string, number: number) => Promise<PullRequestReviewState>;
  mutate: (repoPath: string, mutation: PrReviewMutation) => Promise<Guarded<PrReviewMutationResult>>;
  confirmAction: typeof confirmAndRunPrAction;
  recordVerdict: typeof harnessStore.recordVerdict;
}

const DEFAULT_DEPS: PrReviewSessionDeps = {
  fetchState: (repoPath, number) =>
    invoke<PullRequestReviewState>("cmd_github_pr_review_state", { repoPath, number }),
  mutate: (repoPath, mutation) =>
    invoke<Guarded<PrReviewMutationResult>>("cmd_github_pr_review_mutation", {
      repoPath,
      mutation,
    }),
  confirmAction: confirmAndRunPrAction,
  recordVerdict: (verdict, repoPath) => harnessStore.recordVerdict(verdict, repoPath),
};

function initialState(): PrReviewSessionState {
  return {
    phase: "idle",
    pullRequestId: "",
    remoteHeadOid: "",
    expectedHeadOid: "",
    headDrifted: false,
    viewerLogin: "",
    pendingReview: null,
    threads: [],
    error: null,
    syncingIds: [],
  };
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message.trim()) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  if (error && typeof error === "object" && "message" in error) {
    const msg = (error as { message?: unknown }).message;
    if (typeof msg === "string" && msg.trim()) return msg;
  }
  return "GitHub review request failed.";
}

/** True when GitHub rejected `addPullRequestReview` because a pending review already exists. */
export function isDuplicatePendingReviewError(error: unknown): boolean {
  const msg = errorMessage(error).toLowerCase();
  return (
    msg.includes("only have one pending review") ||
    (msg.includes("pending review") && (msg.includes("already") || msg.includes("exists")))
  );
}

/** True when a pending review was already submitted or deleted in another client. */
export function isStalePendingReviewError(error: unknown): boolean {
  const msg = errorMessage(error).toLowerCase();
  return (
    msg.includes("not found") ||
    msg.includes("could not resolve to a node") ||
    msg.includes("already submitted") ||
    msg.includes("not pending") ||
    msg.includes("has already been")
  );
}

function computeDrift(
  remoteHeadOid: string,
  expectedHeadOid: string,
  pendingCommitOid?: string | null,
): boolean {
  const remote = remoteHeadOid.trim().toLowerCase();
  const expected = expectedHeadOid.trim().toLowerCase();
  const pendingCommit = (pendingCommitOid ?? "").trim().toLowerCase();
  if (remote && expected && remote !== expected) return true;
  const currentHead = remote || expected;
  return Boolean(pendingCommit && currentHead && pendingCommit !== currentHead);
}

/** Projects review session state into the three Review Inspector rail tabs. */
export function selectInspectorSections(state: PrReviewSessionState): InspectorSections {
  const pending: InspectorItem[] = (state.pendingReview?.comments ?? []).map((comment) => ({
    id: comment.id,
    kind: "pending",
    path: comment.path,
    line: comment.line ?? comment.original_line ?? 1,
    side: comment.side,
    author: comment.author || state.viewerLogin || "you",
    body: comment.body,
    commentId: comment.id,
    replyCount: 0,
    isResolved: false,
    isOutdated: comment.outdated,
  }));

  const openThreads: InspectorItem[] = [];
  const outdatedThreads: InspectorItem[] = [];

  for (const thread of state.threads) {
    const first = thread.comments[0];
    const item: InspectorItem = {
      id: thread.id,
      kind: thread.is_outdated ? "outdated" : "open",
      path: thread.path,
      line: thread.line ?? thread.original_line ?? first?.line ?? first?.original_line ?? 1,
      side: thread.side,
      author: first?.author ?? "reviewer",
      body: first?.body ?? "(empty thread)",
      threadId: thread.id,
      replyCount: Math.max(0, thread.comments.length - 1),
      isResolved: thread.is_resolved,
      isOutdated: thread.is_outdated,
    };
    if (thread.is_outdated) {
      outdatedThreads.push(item);
    } else if (!thread.is_resolved) {
      openThreads.push(item);
    }
  }

  return { pending, openThreads, outdatedThreads };
}

export interface PrReviewSession extends Readable<PrReviewSessionState> {
  getState(): PrReviewSessionState;
  reset(): void;
  setExpectedHeadOid(oid: string): void;
  load(expectedHeadOid?: string): Promise<PullRequestReviewState | null>;
  addPendingComment(input: AddPendingCommentInput): Promise<boolean>;
  editPendingComment(commentId: string, body: string): Promise<boolean>;
  deletePendingComment(commentId: string): Promise<boolean>;
  replyToThread(threadId: string, body: string): Promise<boolean>;
  toggleResolveThread(threadId: string, resolve: boolean): Promise<boolean>;
  submitPendingReview(
    verdict: PrReviewVerdict,
    body: string,
    context?: { pr?: PullRequestDetail | null },
  ): Promise<{ submitted: boolean; message?: string }>;
  discardPendingReview(
    context?: { pr?: PullRequestDetail | null },
  ): Promise<{ discarded: boolean; message?: string }>;
}

/**
 * Creates a pull request review session state machine for `(repoPath, number, slug)`.
 */
export function createPrReviewSession(
  params: { repoPath: string; number: number; slug: string },
  deps: Partial<PrReviewSessionDeps> = {},
): PrReviewSession {
  const io: PrReviewSessionDeps = { ...DEFAULT_DEPS, ...deps };
  const store = writable<PrReviewSessionState>(initialState());
  let generation = 0;

  function patch(updater: (current: PrReviewSessionState) => PrReviewSessionState) {
    store.update(updater);
  }

  function applyRemoteState(remote: PullRequestReviewState, expectedOverride?: string) {
    patch((current) => {
      const expected = expectedOverride ?? current.expectedHeadOid;
      return {
        ...current,
        phase: "ready",
        pullRequestId: remote.pull_request_id,
        remoteHeadOid: remote.head_oid,
        expectedHeadOid: expected,
        headDrifted: computeDrift(
          remote.head_oid,
          expected,
          remote.pending_review?.commit_oid,
        ),
        viewerLogin: remote.viewer_login,
        pendingReview: remote.pending_review,
        threads: remote.threads,
        error: null,
      };
    });
  }

  async function reconcileAfterFailure(
    error: unknown,
    syncingId: string | null,
    fallback: (current: PrReviewSessionState) => Partial<PrReviewSessionState>,
  ) {
    const msg = errorMessage(error);
    try {
      const refreshed = await io.fetchState(params.repoPath, params.number);
      generation += 1;
      patch((current) => ({
        ...current,
        phase: "ready",
        pullRequestId: refreshed.pull_request_id,
        remoteHeadOid: refreshed.head_oid,
        headDrifted: computeDrift(
          refreshed.head_oid,
          current.expectedHeadOid,
          refreshed.pending_review?.commit_oid,
        ),
        viewerLogin: refreshed.viewer_login,
        pendingReview: refreshed.pending_review,
        threads: refreshed.threads,
        syncingIds: syncingId
          ? current.syncingIds.filter((id) => id !== syncingId)
          : current.syncingIds,
        error: msg,
      }));
    } catch {
      patch((current) => ({
        ...current,
        ...fallback(current),
        phase: "ready",
        syncingIds: syncingId
          ? current.syncingIds.filter((id) => id !== syncingId)
          : current.syncingIds,
        error: msg,
      }));
    }
  }

  async function runGuardedMutation(mutation: PrReviewMutation): Promise<PrReviewMutationResult> {
    const res = await io.mutate(params.repoPath, mutation);
    io.recordVerdict(res.policy, params.repoPath);
    return res.output;
  }

  async function load(expectedHeadOid?: string): Promise<PullRequestReviewState | null> {
    const token = ++generation;
    patch((current) => {
      const nextExpected = expectedHeadOid ?? current.expectedHeadOid;
      return {
        ...current,
        phase: current.phase === "idle" ? "loading" : current.phase,
        expectedHeadOid: nextExpected,
        headDrifted: computeDrift(
          current.remoteHeadOid,
          nextExpected,
          current.pendingReview?.commit_oid,
        ),
        error: null,
      };
    });
    try {
      const remote = await io.fetchState(params.repoPath, params.number);
      if (token !== generation) return null;
      applyRemoteState(remote, expectedHeadOid);
      return remote;
    } catch (error) {
      if (token !== generation) return null;
      patch((current) => ({
        ...current,
        phase: "error",
        error: errorMessage(error),
      }));
      return null;
    }
  }

  async function ensureLoaded(): Promise<PrReviewSessionState | null> {
    const current = get(store);
    if (current.pullRequestId) return current;
    const loaded = await load();
    return loaded ? get(store) : null;
  }

  async function addPendingComment(input: AddPendingCommentInput): Promise<boolean> {
    const body = input.body.trim();
    if (!body) return false;
    const current = await ensureLoaded();
    if (!current || !current.pullRequestId) return false;

    const normalizedSide = input.side === "old" ? "old" : "new";
    const tempId = `optimistic-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const snapshot = current.pendingReview;
    const optimisticComment: PullRequestReviewComment = {
      id: tempId,
      body,
      author: current.viewerLogin || "you",
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
      url: "",
      state: "PENDING",
      path: input.path,
      line: input.line,
      original_line: input.line,
      start_line: null,
      side: normalizedSide,
      outdated: false,
      viewer_did_author: true,
      review_id: snapshot?.id ?? null,
      reply_to_id: null,
    };

    patch((state) => ({
      ...state,
      phase: "mutating",
      error: null,
      syncingIds: [...state.syncingIds, tempId],
      pendingReview: state.pendingReview
        ? {
            ...state.pendingReview,
            comments: [...state.pendingReview.comments, optimisticComment],
          }
        : {
            id: "optimistic-review",
            body: "",
            commit_oid: state.remoteHeadOid || state.expectedHeadOid,
            author: state.viewerLogin || "you",
            comments: [optimisticComment],
          },
    }));

    let createdOrAdoptedReviewId: string | null = null;
    try {
      let reviewId = snapshot?.id ?? null;
      if (!reviewId) {
        try {
          const started = await runGuardedMutation({
            kind: "start_pending_review",
            pull_request_id: current.pullRequestId,
            commit_oid: current.remoteHeadOid || current.expectedHeadOid || null,
            body: "",
          });
          reviewId = started.review_id;
          if (reviewId) createdOrAdoptedReviewId = reviewId;
        } catch (startError) {
          if (isDuplicatePendingReviewError(startError)) {
            // Another client (e.g. GitHub web) already started a pending review.
            // Reload remote state and adopt that pending review ID seamlessly.
            const refreshed = await io.fetchState(params.repoPath, params.number);
            applyRemoteState(refreshed);
            reviewId = refreshed.pending_review?.id ?? null;
            if (reviewId) createdOrAdoptedReviewId = reviewId;
            if (!reviewId) throw startError;
          } else {
            throw startError;
          }
        }
      }

      if (!reviewId) {
        throw new Error("GitHub did not return a pending review ID.");
      }

      const added = await runGuardedMutation({
        kind: "add_pending_thread",
        pull_request_id: current.pullRequestId,
        review_id: reviewId,
        path: input.path,
        line: input.line,
        side: input.side,
        body,
      });

      const resolvedId = added.comment_id ?? tempId;
      generation += 1;
      patch((state) => {
        const baseReview: PendingPullRequestReview = state.pendingReview
          ? { ...state.pendingReview, id: reviewId }
          : {
              id: reviewId,
              body: "",
              commit_oid: state.remoteHeadOid || state.expectedHeadOid,
              author: state.viewerLogin || "you",
              comments: [],
            };
        const hasOptimistic = baseReview.comments.some((c) => c.id === tempId);
        const reconciledComments = hasOptimistic
          ? baseReview.comments.map((c) =>
              c.id === tempId
                ? { ...c, id: resolvedId, review_id: reviewId, body: added.body ?? body }
                : c,
            )
          : [
              ...baseReview.comments,
              {
                ...optimisticComment,
                id: resolvedId,
                review_id: reviewId,
                body: added.body ?? body,
              },
            ];
        return {
          ...state,
          phase: "ready",
          pendingReview: { ...baseReview, comments: reconciledComments },
          syncingIds: state.syncingIds.filter((id) => id !== tempId),
        };
      });
      return true;
    } catch (error) {
      await reconcileAfterFailure(error, tempId, (state) => ({
        pendingReview: createdOrAdoptedReviewId
          ? {
              id: createdOrAdoptedReviewId,
              body: state.pendingReview?.body ?? "",
              commit_oid:
                state.pendingReview?.commit_oid ||
                state.remoteHeadOid ||
                state.expectedHeadOid,
              author: state.pendingReview?.author || state.viewerLogin || "you",
              comments: (state.pendingReview?.comments ?? []).filter((c) => c.id !== tempId),
            }
          : snapshot,
      }));
      return false;
    }
  }

  async function editPendingComment(commentId: string, body: string): Promise<boolean> {
    const trimmed = body.trim();
    if (!trimmed) return false;
    const current = get(store);
    const snapshot = current.pendingReview;
    if (!snapshot) return false;

    patch((state) => ({
      ...state,
      phase: "mutating",
      error: null,
      syncingIds: [...state.syncingIds, commentId],
      pendingReview: state.pendingReview
        ? {
            ...state.pendingReview,
            comments: state.pendingReview.comments.map((c) =>
              c.id === commentId ? { ...c, body: trimmed } : c,
            ),
          }
        : null,
    }));

    try {
      const updated = await runGuardedMutation({
        kind: "update_pending_comment",
        comment_id: commentId,
        body: trimmed,
      });
      generation += 1;
      patch((state) => ({
        ...state,
        phase: "ready",
        syncingIds: state.syncingIds.filter((id) => id !== commentId),
        pendingReview: state.pendingReview
          ? {
              ...state.pendingReview,
              comments: state.pendingReview.comments.map((c) =>
                c.id === commentId ? { ...c, body: updated.body ?? trimmed } : c,
              ),
            }
          : null,
      }));
      return true;
    } catch (error) {
      await reconcileAfterFailure(error, commentId, () => ({ pendingReview: snapshot }));
      return false;
    }
  }

  async function deletePendingComment(commentId: string): Promise<boolean> {
    const current = get(store);
    const snapshot = current.pendingReview;
    if (!snapshot) return false;

    patch((state) => ({
      ...state,
      phase: "mutating",
      error: null,
      syncingIds: [...state.syncingIds, commentId],
      pendingReview: state.pendingReview
        ? {
            ...state.pendingReview,
            comments: state.pendingReview.comments.filter((c) => c.id !== commentId),
          }
        : null,
    }));

    try {
      await runGuardedMutation({
        kind: "delete_pending_comment",
        comment_id: commentId,
      });
      generation += 1;
      patch((state) => ({
        ...state,
        phase: "ready",
        syncingIds: state.syncingIds.filter((id) => id !== commentId),
      }));
      return true;
    } catch (error) {
      await reconcileAfterFailure(error, commentId, () => ({ pendingReview: snapshot }));
      return false;
    }
  }

  async function replyToThread(threadId: string, body: string): Promise<boolean> {
    const trimmed = body.trim();
    if (!trimmed) return false;
    const current = get(store);
    const snapshotThreads = current.threads;

    patch((state) => ({
      ...state,
      phase: "mutating",
      error: null,
      syncingIds: [...state.syncingIds, threadId],
    }));

    try {
      const result = await runGuardedMutation({
        kind: "reply_to_thread",
        thread_id: threadId,
        review_id: null,
        body: trimmed,
      });
      const replyComment: PullRequestReviewComment = {
        id: result.comment_id ?? `reply-${Date.now()}`,
        body: result.body ?? trimmed,
        author: current.viewerLogin || "you",
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
        url: "",
        state: result.state ?? "SUBMITTED",
        path: snapshotThreads.find((t) => t.id === threadId)?.path ?? "",
        line: snapshotThreads.find((t) => t.id === threadId)?.line ?? null,
        original_line: snapshotThreads.find((t) => t.id === threadId)?.original_line ?? null,
        start_line: null,
        side: snapshotThreads.find((t) => t.id === threadId)?.side ?? "new",
        outdated: false,
        viewer_did_author: true,
        review_id: result.review_id,
        reply_to_id: snapshotThreads.find((t) => t.id === threadId)?.comments[0]?.id ?? null,
      };
      generation += 1;
      patch((state) => ({
        ...state,
        phase: "ready",
        syncingIds: state.syncingIds.filter((id) => id !== threadId),
        threads: state.threads.map((t) =>
          t.id === threadId ? { ...t, comments: [...t.comments, replyComment] } : t,
        ),
      }));
      return true;
    } catch (error) {
      await reconcileAfterFailure(error, threadId, () => ({ threads: snapshotThreads }));
      return false;
    }
  }

  async function toggleResolveThread(threadId: string, resolve: boolean): Promise<boolean> {
    const current = get(store);
    const snapshotThreads = current.threads;

    patch((state) => ({
      ...state,
      phase: "mutating",
      error: null,
      syncingIds: [...state.syncingIds, threadId],
      threads: state.threads.map((t) =>
        t.id === threadId ? { ...t, is_resolved: resolve } : t,
      ),
    }));

    try {
      const result = await runGuardedMutation(
        resolve
          ? { kind: "resolve_thread", thread_id: threadId }
          : { kind: "unresolve_thread", thread_id: threadId },
      );
      generation += 1;
      patch((state) => ({
        ...state,
        phase: "ready",
        syncingIds: state.syncingIds.filter((id) => id !== threadId),
        threads: state.threads.map((t) =>
          t.id === threadId ? { ...t, is_resolved: result.is_resolved ?? resolve } : t,
        ),
      }));
      return true;
    } catch (error) {
      await reconcileAfterFailure(error, threadId, () => ({ threads: snapshotThreads }));
      return false;
    }
  }

  async function submitPendingReview(
    verdict: PrReviewVerdict,
    body: string,
    context: { pr?: PullRequestDetail | null } = {},
  ): Promise<{ submitted: boolean; message?: string }> {
    const current = get(store);
    const pending = current.pendingReview;
    if (!pending) return { submitted: false };

    patch((state) => ({ ...state, phase: "mutating", error: null }));
    try {
      const result = await io.confirmAction(
        params.repoPath,
        {
          kind: "submit_pending_review",
          number: params.number,
          review_id: pending.id,
          verdict,
          body,
          pending_count: pending.comments.length,
        },
        params.slug,
        context,
      );
      if (!result) {
        patch((state) => ({ ...state, phase: "ready" }));
        return { submitted: false };
      }
      patch((state) => ({ ...state, phase: "ready", pendingReview: null }));
      await load();
      return { submitted: true, message: result.output || "Submitted pending review." };
    } catch (error) {
      await reconcileAfterFailure(error, null, () => ({}));
      return { submitted: false };
    }
  }

  async function discardPendingReview(
    context: { pr?: PullRequestDetail | null } = {},
  ): Promise<{ discarded: boolean; message?: string }> {
    const current = get(store);
    const pending = current.pendingReview;
    if (!pending) return { discarded: false };

    patch((state) => ({ ...state, phase: "mutating", error: null }));
    try {
      const result = await io.confirmAction(
        params.repoPath,
        {
          kind: "discard_pending_review",
          number: params.number,
          review_id: pending.id,
          pending_count: pending.comments.length,
        },
        params.slug,
        context,
      );
      if (!result) {
        patch((state) => ({ ...state, phase: "ready" }));
        return { discarded: false };
      }
      patch((state) => ({ ...state, phase: "ready", pendingReview: null }));
      await load();
      return { discarded: true, message: result.output || "Discarded pending review." };
    } catch (error) {
      await reconcileAfterFailure(error, null, () => ({}));
      return { discarded: false };
    }
  }

  return {
    subscribe: store.subscribe,
    getState: () => get(store),
    reset() {
      generation += 1;
      store.set(initialState());
    },
    setExpectedHeadOid(oid: string) {
      patch((current) => ({
        ...current,
        expectedHeadOid: oid,
        headDrifted: computeDrift(
          current.remoteHeadOid,
          oid,
          current.pendingReview?.commit_oid,
        ),
      }));
    },
    load,
    addPendingComment,
    editPendingComment,
    deletePendingComment,
    replyToThread,
    toggleResolveThread,
    submitPendingReview,
    discardPendingReview,
  };
}
