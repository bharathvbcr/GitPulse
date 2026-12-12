import { invoke } from "../ipc/invoke";
import type { PullRequestDetail } from "./types";

/**
 * Bounded LRU + TTL cache for `PullRequestDetail` payloads (`cmd_github_pr_view`).
 *
 * Shared between the hover/focus preview popover in `GitHubPanel.svelte` and
 * the expanded `PullRequestDetail.svelte` card so hovering a PR warms the
 * expanded view without triggering a redundant `gh pr view` round-trip.
 *
 * Keyed by `(repoPath, number, updatedAt)` so any new push or comment that
 * advances `updated_at` in the list payload naturally misses stale entries.
 * Mirrors the Map-insertion-order LRU pattern in `src/lib/panels/repoPanelCache.ts`.
 */

export const PR_DETAIL_CACHE_TTL_MS = 120_000;
export const PR_DETAIL_CACHE_MAX_ENTRIES = 32;

export interface PullRequestDetailCacheOptions {
  maxEntries?: number;
  ttlMs?: number;
  now?: () => number;
}

interface CacheEntry {
  detail: PullRequestDetail;
  cachedAt: number;
  repoPath: string;
  number: number;
}

interface InflightEntry {
  promise: Promise<PullRequestDetail>;
  repoPath: string;
  number: number;
}

export interface PullRequestDetailCache {
  /** Returns a fresh cached detail and refreshes its LRU recency, or `undefined`. */
  get(repoPath: string, number: number, updatedAt: string): PullRequestDetail | undefined;
  /** Stores a detail entry, refreshing LRU recency and evicting oldest entries above capacity. */
  set(repoPath: string, number: number, updatedAt: string, detail: PullRequestDetail): void;
  /**
   * Returns a cached entry synchronously when fresh, joins an identical
   * in-flight fetch, or runs `fetcher` once and caches the resolved value.
   * Failed fetches are never cached.
   */
  getOrFetch(
    repoPath: string,
    number: number,
    updatedAt: string,
    fetcher: () => Promise<PullRequestDetail>,
  ): Promise<PullRequestDetail>;
  /** Drops entries for one PR (`number` given) or all PRs in `repoPath`. */
  invalidate(repoPath: string, number?: number): void;
  /** Drops all cached entries and detaches any in-flight writes. */
  clear(): void;
  readonly size: number;
}

function makeKey(repoPath: string, number: number, updatedAt: string): string {
  return `${repoPath}\0${number}\0${updatedAt}`;
}

export function createPullRequestDetailCache(
  options?: PullRequestDetailCacheOptions,
): PullRequestDetailCache {
  const maxEntries = Math.max(1, options?.maxEntries ?? PR_DETAIL_CACHE_MAX_ENTRIES);
  const ttlMs = Math.max(1, options?.ttlMs ?? PR_DETAIL_CACHE_TTL_MS);
  const now = options?.now ?? Date.now;

  // Map iterates in insertion order: re-inserting on hit/write moves the entry
  // to the tail, so the head is always the least-recently-used eviction victim.
  const entries = new Map<string, CacheEntry>();
  const inflight = new Map<string, InflightEntry>();

  function isExpired(entry: CacheEntry): boolean {
    return now() - entry.cachedAt >= ttlMs;
  }

  function evictOverflow(): void {
    while (entries.size > maxEntries) {
      const oldestKey = entries.keys().next().value;
      if (oldestKey === undefined) break;
      entries.delete(oldestKey);
    }
  }

  function get(repoPath: string, number: number, updatedAt: string): PullRequestDetail | undefined {
    const key = makeKey(repoPath, number, updatedAt);
    const entry = entries.get(key);
    if (!entry) return undefined;
    if (isExpired(entry)) {
      entries.delete(key);
      return undefined;
    }
    entries.delete(key);
    entries.set(key, entry);
    return entry.detail;
  }

  function set(repoPath: string, number: number, updatedAt: string, detail: PullRequestDetail): void {
    const key = makeKey(repoPath, number, updatedAt);
    entries.delete(key);
    entries.set(key, { detail, cachedAt: now(), repoPath, number });
    evictOverflow();
  }

  function getOrFetch(
    repoPath: string,
    number: number,
    updatedAt: string,
    fetcher: () => Promise<PullRequestDetail>,
  ): Promise<PullRequestDetail> {
    const cached = get(repoPath, number, updatedAt);
    if (cached) return Promise.resolve(cached);

    const key = makeKey(repoPath, number, updatedAt);
    const existing = inflight.get(key);
    if (existing) return existing.promise;

    const record: InflightEntry = {
      repoPath,
      number,
      promise: Promise.resolve() as unknown as Promise<PullRequestDetail>,
    };

    record.promise = fetcher().then(
      (detail) => {
        // Only write to cache if this request was not invalidated while in flight.
        if (inflight.get(key) === record) {
          inflight.delete(key);
          set(repoPath, number, updatedAt, detail);
        }
        return detail;
      },
      (error: unknown) => {
        if (inflight.get(key) === record) {
          inflight.delete(key);
        }
        throw error;
      },
    );

    inflight.set(key, record);
    return record.promise;
  }

  function invalidate(repoPath: string, number?: number): void {
    for (const [key, entry] of entries) {
      if (entry.repoPath === repoPath && (number === undefined || entry.number === number)) {
        entries.delete(key);
      }
    }
    for (const [key, entry] of inflight) {
      if (entry.repoPath === repoPath && (number === undefined || entry.number === number)) {
        inflight.delete(key);
      }
    }
  }

  function clear(): void {
    entries.clear();
    inflight.clear();
  }

  return {
    get,
    set,
    getOrFetch,
    invalidate,
    clear,
    get size(): number {
      return entries.size;
    },
  };
}

/** Shared PullRequestDetail cache used by both hover previews and expanded PR cards. */
export const prDetailCache = createPullRequestDetailCache();

/**
 * Fetches `PullRequestDetail` via `cmd_github_pr_view`, reusing a fresh cached
 * entry or joining an identical in-flight request unless `force` is true.
 */
export function fetchPullRequestDetail(
  repoPath: string,
  number: number,
  updatedAt: string,
  options: { force?: boolean } = {},
): Promise<PullRequestDetail> {
  if (options.force) {
    prDetailCache.invalidate(repoPath, number);
  }
  return prDetailCache.getOrFetch(repoPath, number, updatedAt, () =>
    invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }),
  );
}
