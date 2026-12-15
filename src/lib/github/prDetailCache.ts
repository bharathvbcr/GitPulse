/**
 * Bounded LRU + TTL cache for `cmd_github_pr_view` responses, shared between
 * hover previews in `GitHubPanel.svelte` and expanded views in
 * `PullRequestDetail.svelte`.
 *
 * Keyed on `(repoPath, number, updatedAt)` so any background refresh that
 * observes a new push or comment (`updated_at` changed) automatically misses
 * stale details without manual invalidation. Explicit review/merge mutations
 * still call `invalidatePrDetail(repoPath, number)` to drop all cached
 * versions of that pull request immediately.
 */
import type { PullRequestDetail } from "./types";

/** Maximum pull-request detail snapshots kept in memory at once. */
export const MAX_CACHED_PR_DETAILS = 32;

/** Cached details expire after 5 minutes even if `updated_at` did not change. */
export const PR_DETAIL_TTL_MS = 5 * 60 * 1000;

interface CachedEntry {
  readonly repoPath: string;
  readonly number: number;
  readonly updatedAt: string;
  readonly detail: PullRequestDetail;
  readonly cachedAt: number;
}

const cache = new Map<string, CachedEntry>();

/**
 * Session-wide circuit breaker: once `gh` reports a rate-limit error during a
 * hover prefetch, stop hover prefetching for the rest of the session so
 * previews degrade cleanly to list-only data without retries or error toasts.
 */
let hoverPrefetchRateLimited = false;

const RATE_LIMIT_PATTERN = /rate\s*limit|secondary\s+rate\s+limit|API\s+rate\s+limit|HTTP\s+429|403[^.\n]*rate/i;

function makeKey(repoPath: string, number: number, updatedAt: string): string {
  return `${repoPath}\0${number}\0${updatedAt}`;
}

/** Returns a fresh cached detail (and promotes it in LRU order), or null on miss/expiry. */
export function getCachedPrDetail(
  repoPath: string,
  number: number,
  updatedAt: string,
  now: number = Date.now(),
): PullRequestDetail | null {
  if (!repoPath || !updatedAt) return null;
  const key = makeKey(repoPath, number, updatedAt);
  const entry = cache.get(key);
  if (!entry) return null;
  if (now - entry.cachedAt > PR_DETAIL_TTL_MS) {
    cache.delete(key);
    return null;
  }
  // Re-insert so the Map maintains least-recently-used order (oldest first).
  cache.delete(key);
  cache.set(key, entry);
  return entry.detail;
}

/** Stores a detail snapshot under `(repoPath, number, updatedAt)` with LRU eviction. */
export function setCachedPrDetail(
  repoPath: string,
  number: number,
  updatedAt: string,
  detail: PullRequestDetail,
  now: number = Date.now(),
): void {
  if (!repoPath || !updatedAt) return;
  const key = makeKey(repoPath, number, updatedAt);
  cache.delete(key);
  cache.set(key, { repoPath, number, updatedAt, detail, cachedAt: now });
  while (cache.size > MAX_CACHED_PR_DETAILS) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

/** Drops every cached version of `(repoPath, number)` (e.g. after review or merge). */
export function invalidatePrDetail(repoPath: string, number: number): void {
  if (!repoPath) return;
  const prefix = `${repoPath}\0${number}\0`;
  for (const key of cache.keys()) {
    if (key.startsWith(prefix)) cache.delete(key);
  }
}

/** Clears all cached PR details (intended for tests). */
export function clearPrDetailCache(): void {
  cache.clear();
}

/** Current cache entry count (intended for tests). */
export function prDetailCacheSize(): number {
  return cache.size;
}

/** True when `error` looks like a GitHub / `gh` API rate-limit failure. */
export function isRateLimitError(error: unknown): boolean {
  const text = error instanceof Error ? error.message : String(error ?? "");
  return RATE_LIMIT_PATTERN.test(text);
}

/** True after a hover prefetch has tripped the session rate-limit circuit breaker. */
export function isHoverPrefetchRateLimited(): boolean {
  return hoverPrefetchRateLimited;
}

/** Trips the session-wide hover prefetch rate-limit breaker. */
export function noteHoverPrefetchRateLimit(): void {
  hoverPrefetchRateLimited = true;
}

/** Resets the session-wide rate-limit breaker (intended for tests). */
export function resetHoverPrefetchRateLimit(): void {
  hoverPrefetchRateLimited = false;
}
