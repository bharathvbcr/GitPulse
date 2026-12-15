/**
 * Dwell-triggered, single-flight hover prefetch coordinator for PR previews.
 *
 * Enforces:
 * - A 350ms dwell delay before any `cmd_github_pr_view` IPC call fires.
 * - Zero IPC calls on cache hit or when the user scans quickly across rows.
 * - At most one in-flight hover prefetch at a time across the panel.
 * - `createAsyncGuard` cancellation so late responses after pointer leave,
 *   scroll, popover close, or repository switch are discarded.
 * - Session-wide stop on rate-limit errors (clean fallback to list-only data).
 */
import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import {
  getCachedPrDetail,
  isHoverPrefetchRateLimited,
  isRateLimitError,
  noteHoverPrefetchRateLimit,
  setCachedPrDetail,
} from "./prDetailCache";
import type { PullRequestDetail } from "./types";

/** Hover/focus dwell required before issuing `cmd_github_pr_view`. */
export const HOVER_DWELL_MS = 350;

export interface HoverPrefetchTarget {
  readonly repoPath: string;
  readonly number: number;
  readonly updatedAt: string;
}

export interface HoverPrefetchCallbacks {
  /** Called synchronously on cache hit or asynchronously once prefetch resolves. */
  readonly onResolved: (detail: PullRequestDetail) => void;
  /** Called when the loading state of the active hover target changes. */
  readonly onLoadingChange?: (loading: boolean) => void;
}

export type FetchPrDetail = (repoPath: string, number: number) => Promise<PullRequestDetail>;

export interface PrHoverPrefetcher {
  /**
   * Begins tracking a hovered/focused PR row. Returns the cached detail
   * synchronously on a cache hit (issuing zero IPC calls), or null when a
   * dwell timer was scheduled (or skipped due to rate limit).
   */
  schedule: (target: HoverPrefetchTarget, callbacks: HoverPrefetchCallbacks) => PullRequestDetail | null;
  /** Cancels any pending dwell timer and discards any late in-flight response. */
  cancel: () => void;
}

export function createPrHoverPrefetcher(
  fetchDetail: FetchPrDetail,
  dwellMs: number = HOVER_DWELL_MS,
): PrHoverPrefetcher {
  let dwellTimer: ReturnType<typeof setTimeout> | null = null;
  let activeGuard: AsyncGuard | null = null;
  let inFlightCount = 0;
  let queued: { target: HoverPrefetchTarget; callbacks: HoverPrefetchCallbacks } | null = null;

  function clearTimer(): void {
    if (dwellTimer !== null) {
      clearTimeout(dwellTimer);
      dwellTimer = null;
    }
  }

  function startFetch(target: HoverPrefetchTarget, callbacks: HoverPrefetchCallbacks): void {
    if (isHoverPrefetchRateLimited()) {
      callbacks.onLoadingChange?.(false);
      return;
    }
    const cached = getCachedPrDetail(target.repoPath, target.number, target.updatedAt);
    if (cached) {
      callbacks.onLoadingChange?.(false);
      callbacks.onResolved(cached);
      return;
    }
    // Enforce at most one in-flight hover prefetch at a time across the panel.
    if (inFlightCount > 0) {
      queued = { target, callbacks };
      return;
    }

    activeGuard?.cancel();
    const guard = createAsyncGuard();
    activeGuard = guard;
    inFlightCount += 1;
    callbacks.onLoadingChange?.(true);

    void fetchDetail(target.repoPath, target.number)
      .then((detail) => {
        setCachedPrDetail(target.repoPath, target.number, target.updatedAt, detail);
        if (guard.isLive()) {
          callbacks.onLoadingChange?.(false);
          callbacks.onResolved(detail);
        }
      })
      .catch((error) => {
        if (isRateLimitError(error)) {
          noteHoverPrefetchRateLimit();
        }
        if (guard.isLive()) {
          callbacks.onLoadingChange?.(false);
        }
      })
      .finally(() => {
        inFlightCount = Math.max(0, inFlightCount - 1);
        const next = queued;
        queued = null;
        if (next && !isHoverPrefetchRateLimited()) {
          startFetch(next.target, next.callbacks);
        }
      });
  }

  function cancel(): void {
    clearTimer();
    queued = null;
    activeGuard?.cancel();
    activeGuard = null;
  }

  function schedule(
    target: HoverPrefetchTarget,
    callbacks: HoverPrefetchCallbacks,
  ): PullRequestDetail | null {
    clearTimer();
    queued = null;
    activeGuard?.cancel();
    activeGuard = null;

    if (!target.repoPath || !target.updatedAt) {
      callbacks.onLoadingChange?.(false);
      return null;
    }

    const cached = getCachedPrDetail(target.repoPath, target.number, target.updatedAt);
    if (cached) {
      callbacks.onLoadingChange?.(false);
      callbacks.onResolved(cached);
      return cached;
    }

    if (isHoverPrefetchRateLimited()) {
      callbacks.onLoadingChange?.(false);
      return null;
    }

    dwellTimer = setTimeout(() => {
      dwellTimer = null;
      startFetch(target, callbacks);
    }, dwellMs);

    return null;
  }

  return { schedule, cancel };
}
