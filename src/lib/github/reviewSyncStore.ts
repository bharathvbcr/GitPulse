/**
 * Per-PR store for server-synced GitHub review threads and pending drafts.
 *
 * Keeps inline drafts synchronized with GitHub's single server-side `PENDING`
 * review object, applies optimistic updates for responsive editing, surfaces
 * retryable sync errors when offline or rate-limited, and reconciles conflicts
 * if a concurrent browser session submits or deletes the pending review.
 */

import { writable } from "svelte/store";
import { confirmAndRunReviewSyncAction, loadPrReviewState } from "./prActions";
import type {
  PendingReviewDraft,
  PrReviewVerdict,
  PullRequestDetail,
  PullRequestReviewState,
  ReviewSyncAction,
  ReviewSyncStatus,
  ReviewThread,
  ReviewThreadFilter,
} from "./types";

export interface PrReviewEntry {
  state: PullRequestReviewState | null;
  status: ReviewSyncStatus;
  error: string | null;
  conflictNotice: string | null;
  pendingAction: {
    action: ReviewSyncAction;
    slug: string;
    pr: PullRequestDetail | null;
    draftCount?: number;
  } | null;
}

export interface ReviewNavigatorItem {
  id: string;
  anchorId: string;
  kind: "thread" | "pending";
  path: string;
  line: number | null;
  preview: string;
  author: string;
  isResolved: boolean;
  isOutdated: boolean;
  replyCount: number;
}

export interface ReviewMutationOutcome {
  ok: boolean;
  cancelled?: boolean;
  conflict?: boolean;
  message?: string;
}

const EMPTY_ENTRY: PrReviewEntry = {
  state: null,
  status: "idle",
  error: null,
  conflictNotice: null,
  pendingAction: null,
};

export function reviewScopeKey(repoPath: string, number: number): string {
  return `${repoPath}:${number}`;
}

/**
 * Classifies GraphQL errors caused by a concurrent browser session modifying,
 * deleting, or submitting the viewer's pending review.
 */
export function isReviewConflictError(error: unknown): boolean {
  const text = (error instanceof Error ? error.message : String(error ?? "")).toLowerCase();
  return (
    text.includes("only have one pending review") ||
    text.includes("already been submitted") ||
    text.includes("pull request review is not pending") ||
    text.includes("could not resolve to a node") ||
    (text.includes("pull request review comment") && text.includes("not found")) ||
    (text.includes("review thread") && text.includes("not found"))
  );
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message.trim()) return error.message.trim();
  const text = String(error ?? "").trim();
  return text || "GitHub review sync failed.";
}

/**
 * Projects server-synced threads and pending drafts into flat navigator items
 * filtered by status (`all`, `unresolved`, `pending`, `outdated`).
 */
export function filterReviewNavigatorItems(
  state: PullRequestReviewState | null,
  filter: ReviewThreadFilter,
): ReviewNavigatorItem[] {
  if (!state) return [];
  const items: ReviewNavigatorItem[] = [];

  for (const thread of state.threads) {
    const first = thread.comments[0];
    items.push({
      id: thread.id,
      anchorId: `review-thread-${thread.id}`,
      kind: "thread",
      path: thread.path,
      line: thread.line ?? thread.original_line,
      preview: first ? `${first.author}: ${first.body}` : "(empty thread)",
      author: first?.author ?? "",
      isResolved: thread.is_resolved,
      isOutdated: thread.is_outdated,
      replyCount: Math.max(0, thread.comments.length - 1),
    });
  }

  for (const draft of state.pending_review?.drafts ?? []) {
    items.push({
      id: draft.comment_id,
      anchorId: `review-draft-${draft.comment_id}`,
      kind: "pending",
      path: draft.path,
      line: draft.line,
      preview: draft.body,
      author: state.viewer_login || "you",
      isResolved: false,
      isOutdated: false,
      replyCount: 0,
    });
  }

  return items.filter((item) => {
    switch (filter) {
      case "unresolved":
        return item.kind === "thread" && !item.isResolved;
      case "pending":
        return item.kind === "pending";
      case "outdated":
        return item.kind === "thread" && item.isOutdated;
      default:
        return true;
    }
  });
}

/** Counts items per filter category for badges in the Review tab and sidebar. */
export function countReviewItems(state: PullRequestReviewState | null): {
  all: number;
  unresolved: number;
  pending: number;
  outdated: number;
} {
  if (!state) return { all: 0, unresolved: 0, pending: 0, outdated: 0 };
  const unresolved = state.threads.filter((t) => !t.is_resolved).length;
  const outdated = state.threads.filter((t) => t.is_outdated).length;
  const pending = state.pending_review?.drafts.length ?? 0;
  return {
    all: state.threads.length + pending,
    unresolved,
    pending,
    outdated,
  };
}

function applyOptimisticMutation(
  prev: PullRequestReviewState | null,
  action: ReviewSyncAction,
): PullRequestReviewState | null {
  if (!prev) return prev;
  switch (action.kind) {
    case "add_draft_comment": {
      const optimisticDraft: PendingReviewDraft = {
        comment_id: `optimistic-${Date.now()}`,
        thread_id: null,
        path: action.path,
        line: action.line,
        start_line: action.start_line,
        diff_side: action.side,
        body: action.body,
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      };
      const existingPending = prev.pending_review;
      return {
        ...prev,
        pending_review: existingPending
          ? { ...existingPending, drafts: [...existingPending.drafts, optimisticDraft] }
          : {
              id: "optimistic-pending-review",
              body: "",
              commit_oid: action.commit_oid ?? prev.head_oid,
              drafts: [optimisticDraft],
            },
      };
    }
    case "update_draft_comment": {
      if (!prev.pending_review) return prev;
      return {
        ...prev,
        pending_review: {
          ...prev.pending_review,
          drafts: prev.pending_review.drafts.map((d) =>
            d.comment_id === action.comment_id ? { ...d, body: action.body } : d,
          ),
        },
      };
    }
    case "delete_draft_comment": {
      if (!prev.pending_review) return prev;
      return {
        ...prev,
        pending_review: {
          ...prev.pending_review,
          drafts: prev.pending_review.drafts.filter((d) => d.comment_id !== action.comment_id),
        },
      };
    }
    case "resolve_thread":
    case "unresolve_thread": {
      const nextResolved = action.kind === "resolve_thread";
      return {
        ...prev,
        threads: prev.threads.map((t) =>
          t.id === action.thread_id ? { ...t, is_resolved: nextResolved } : t,
        ),
      };
    }
    default:
      return prev;
  }
}

function createReviewSyncStore() {
  const entries = new Map<string, PrReviewEntry>();
  const { subscribe, set } = writable<Record<string, PrReviewEntry>>({});

  function publish() {
    const snapshot: Record<string, PrReviewEntry> = {};
    for (const [k, v] of entries.entries()) {
      snapshot[k] = v;
    }
    set(snapshot);
  }

  function getEntry(key: string): PrReviewEntry {
    return entries.get(key) ?? EMPTY_ENTRY;
  }

  function setEntry(key: string, next: PrReviewEntry) {
    entries.set(key, next);
    publish();
  }

  async function load(repoPath: string, number: number, force = false): Promise<PullRequestReviewState | null> {
    const key = reviewScopeKey(repoPath, number);
    const current = getEntry(key);
    if (!force && current.state && (current.status === "synced" || current.status === "loading")) {
      return current.state;
    }
    setEntry(key, {
      ...current,
      status: "loading",
      error: null,
    });
    try {
      const nextState = await loadPrReviewState(repoPath, number);
      setEntry(key, {
        state: nextState,
        status: "synced",
        error: null,
        conflictNotice: null,
        pendingAction: null,
      });
      return nextState;
    } catch (err) {
      setEntry(key, {
        ...getEntry(key),
        status: "error",
        error: errorMessage(err),
      });
      return null;
    }
  }

  async function runAction(
    repoPath: string,
    action: ReviewSyncAction,
    slug: string,
    pr: PullRequestDetail | null,
    draftCount?: number,
  ): Promise<ReviewMutationOutcome> {
    const key = reviewScopeKey(repoPath, action.number);
    const prevEntry = getEntry(key);
    const optimisticState = applyOptimisticMutation(prevEntry.state, action);

    setEntry(key, {
      ...prevEntry,
      state: optimisticState,
      status: "syncing",
      error: null,
      conflictNotice: null,
      pendingAction: { action, slug, pr, draftCount },
    });

    try {
      const result = await confirmAndRunReviewSyncAction(repoPath, action, slug, {
        pr,
        draftCount,
      });
      if (!result) {
        // User cancelled the confirmation dialog: roll back optimistic state.
        setEntry(key, {
          ...prevEntry,
          pendingAction: null,
        });
        return { ok: false, cancelled: true };
      }
      setEntry(key, {
        state: result.output.state,
        status: "synced",
        error: null,
        conflictNotice: result.output.conflict_reconciled
          ? "Reconciled with an existing pending review on GitHub."
          : null,
        pendingAction: null,
      });
      return { ok: true, message: result.output.message };
    } catch (err) {
      const conflict = isReviewConflictError(err);
      const msg = errorMessage(err);
      if (conflict) {
        // Concurrent browser session modified/deleted/submitted the pending
        // review: refresh remote state and keep unsent composer text in UI.
        let refreshed: PullRequestReviewState | null = prevEntry.state;
        try {
          refreshed = await loadPrReviewState(repoPath, action.number);
        } catch {
          // Keep previous state if the refresh itself also fails.
        }
        setEntry(key, {
          state: refreshed,
          status: "conflict",
          error: null,
          conflictNotice: `Pending review changed on GitHub (${msg}). Remote state was refreshed and your draft text was kept.`,
          pendingAction: null,
        });
        return { ok: false, conflict: true, message: msg };
      }

      setEntry(key, {
        state: prevEntry.state,
        status: "error",
        error: msg,
        conflictNotice: null,
        pendingAction: { action, slug, pr, draftCount },
      });
      return { ok: false, message: msg };
    }
  }

  return {
    subscribe,
    entryFor(repoPath: string, number: number): PrReviewEntry {
      return getEntry(reviewScopeKey(repoPath, number));
    },
    load,
    async addDraftComment(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      input: { path: string; line: number; startLine?: number | null; side: "LEFT" | "RIGHT"; body: string },
    ): Promise<ReviewMutationOutcome> {
      const current = getEntry(reviewScopeKey(repoPath, number)).state;
      if (!current?.pull_request_id) {
        return { ok: false, message: "Pull request review state is not loaded yet." };
      }
      return runAction(
        repoPath,
        {
          kind: "add_draft_comment",
          number,
          pull_request_id: current.pull_request_id,
          pending_review_id: current.pending_review?.id ?? null,
          path: input.path,
          line: input.line,
          start_line: input.startLine ?? null,
          side: input.side,
          body: input.body,
          commit_oid: pr?.head_oid ?? current.head_oid ?? null,
        },
        slug,
        pr,
      );
    },
    async updateDraftComment(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      commentId: string,
      body: string,
    ): Promise<ReviewMutationOutcome> {
      return runAction(
        repoPath,
        { kind: "update_draft_comment", number, comment_id: commentId, body },
        slug,
        pr,
      );
    },
    async deleteDraftComment(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      commentId: string,
    ): Promise<ReviewMutationOutcome> {
      return runAction(
        repoPath,
        { kind: "delete_draft_comment", number, comment_id: commentId },
        slug,
        pr,
      );
    },
    async submitPendingReview(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      verdict: PrReviewVerdict,
      body: string,
    ): Promise<ReviewMutationOutcome> {
      const current = getEntry(reviewScopeKey(repoPath, number)).state;
      const reviewId = current?.pending_review?.id;
      if (!reviewId) {
        return { ok: false, message: "No active pending review to submit." };
      }
      return runAction(
        repoPath,
        {
          kind: "submit_pending_review",
          number,
          pull_request_review_id: reviewId,
          verdict,
          body,
        },
        slug,
        pr,
        current?.pending_review?.drafts.length ?? 0,
      );
    },
    async replyToThread(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      threadId: string,
      body: string,
    ): Promise<ReviewMutationOutcome> {
      return runAction(
        repoPath,
        {
          kind: "reply_to_thread",
          number,
          thread_id: threadId,
          pull_request_review_id: null,
          body,
        },
        slug,
        pr,
      );
    },
    async setThreadResolved(
      repoPath: string,
      number: number,
      slug: string,
      pr: PullRequestDetail | null,
      threadId: string,
      resolve: boolean,
    ): Promise<ReviewMutationOutcome> {
      return runAction(
        repoPath,
        resolve
          ? { kind: "resolve_thread", number, thread_id: threadId }
          : { kind: "unresolve_thread", number, thread_id: threadId },
        slug,
        pr,
      );
    },
    async retryLastAction(repoPath: string, number: number): Promise<ReviewMutationOutcome> {
      const entry = getEntry(reviewScopeKey(repoPath, number));
      if (!entry.pendingAction) {
        const reloaded = await load(repoPath, number, true);
        return { ok: reloaded !== null };
      }
      const { action, slug, pr, draftCount } = entry.pendingAction;
      return runAction(repoPath, action, slug, pr, draftCount);
    },
    clearScope(repoPath: string, number: number): void {
      const key = reviewScopeKey(repoPath, number);
      if (!entries.has(key)) return;
      entries.delete(key);
      publish();
    },
  };
}

export const reviewSyncStore = createReviewSyncStore();
