/**
 * Shared per-repository Pull Request detail cache (TTL + in-flight
 * deduplication) and debounced PR hover preview controller.
 *
 * Feeds both the debounced PR hover cards in `GitHubPanel.svelte` and the
 * expanded `PullRequestDetail.svelte` view so expanding a hovered PR row
 * reuses the same `cmd_github_pr_view` response without issuing a second
 * GitHub CLI call.
 *
 * Guardrails:
 * - Never caches failed `cmd_github_pr_view` reads.
 * - Minimum 350 ms dwell delay before firing `cmd_github_pr_view` on hover.
 * - Evicts cached entries on repository switch or PR list reloads.
 * - Never auto-polls or prefetches unhovered rows.
 */
import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { formatError } from "../ui/formatError";
import type { PullRequestDetail, PullRequestInfo } from "./types";

/** Default TTL for cached `cmd_github_pr_view` payloads (60 seconds). */
export const PR_DETAIL_TTL_MS = 60_000;
/** Minimum pointer dwell before `cmd_github_pr_view` hydrates a PR hover card. */
export const PR_HOVER_DELAY_MS = 350;

interface CacheEntry {
  detail: PullRequestDetail;
  storedAt: number;
}

export interface PrDetailCacheDeps {
  fetchPrDetail?: (repoPath: string, number: number) => Promise<PullRequestDetail>;
  ttlMs?: number;
  now?: () => number;
}

export interface PrDetailCache {
  getCached(repoPath: string, number: number): PullRequestDetail | null;
  load(repoPath: string, number: number, options?: { force?: boolean }): Promise<PullRequestDetail>;
  invalidatePr(repoPath: string, number: number): void;
  invalidateRepo(repoPath: string): void;
  clear(): void;
}

function defaultFetchPrDetail(repoPath: string, number: number): Promise<PullRequestDetail> {
  return invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
}

export function createPrDetailCache(deps: PrDetailCacheDeps = {}): PrDetailCache {
  const fetchPrDetail = deps.fetchPrDetail ?? defaultFetchPrDetail;
  const ttlMs = Math.max(1_000, deps.ttlMs ?? PR_DETAIL_TTL_MS);
  const now = deps.now ?? (() => Date.now());

  const cache = new Map<string, CacheEntry>();
  const inflight = new Map<string, Promise<PullRequestDetail>>();
  /** Generation per key so invalidation while a request is in flight avoids caching stale data. */
  const generations = new Map<string, number>();

  const keyOf = (repoPath: string, number: number) => `${repoPath}\u0000${number}`;
  const repoPrefix = (repoPath: string) => `${repoPath}\u0000`;

  function bumpGeneration(key: string): number {
    const next = (generations.get(key) ?? 0) + 1;
    generations.set(key, next);
    return next;
  }

  function getCached(repoPath: string, number: number): PullRequestDetail | null {
    if (!repoPath) return null;
    const key = keyOf(repoPath, number);
    const entry = cache.get(key);
    if (!entry) return null;
    if (now() - entry.storedAt > ttlMs) {
      cache.delete(key);
      return null;
    }
    return entry.detail;
  }

  function load(
    repoPath: string,
    number: number,
    options?: { force?: boolean },
  ): Promise<PullRequestDetail> {
    const force = options?.force === true;
    const key = keyOf(repoPath, number);

    if (!force) {
      const cached = getCached(repoPath, number);
      if (cached) return Promise.resolve(cached);
      const pending = inflight.get(key);
      if (pending) return pending;
    } else {
      cache.delete(key);
      inflight.delete(key);
    }

    const gen = bumpGeneration(key);
    const request = fetchPrDetail(repoPath, number).then(
      (detail) => {
        if (inflight.get(key) === request) inflight.delete(key);
        if (generations.get(key) === gen) {
          cache.set(key, { detail, storedAt: now() });
        }
        return detail;
      },
      (error) => {
        if (inflight.get(key) === request) inflight.delete(key);
        // Never cache failed reads.
        throw error;
      },
    );

    inflight.set(key, request);
    return request;
  }

  function invalidatePr(repoPath: string, number: number): void {
    const key = keyOf(repoPath, number);
    bumpGeneration(key);
    cache.delete(key);
    inflight.delete(key);
  }

  function invalidateRepo(repoPath: string): void {
    const prefix = repoPrefix(repoPath);
    for (const key of [...cache.keys()]) {
      if (key.startsWith(prefix)) {
        bumpGeneration(key);
        cache.delete(key);
      }
    }
    for (const key of [...inflight.keys()]) {
      if (key.startsWith(prefix)) {
        bumpGeneration(key);
        inflight.delete(key);
      }
    }
  }

  function clear(): void {
    for (const key of [...cache.keys(), ...inflight.keys()]) {
      bumpGeneration(key);
    }
    cache.clear();
    inflight.clear();
  }

  return {
    getCached,
    load,
    invalidatePr,
    invalidateRepo,
    clear,
  };
}

/** Shared process-wide cache feeding both `GitHubPanel` hover cards and `PullRequestDetail`. */
export const prDetailCache = createPrDetailCache();

export interface PrHoverAnchor {
  x: number;
  y: number;
  width?: number;
  height?: number;
}

export type PrDetailFacet =
  | { state: "idle" }
  | { state: "loading" }
  | { state: "ready"; value: PullRequestDetail }
  | { state: "error"; error: string };

export interface PrHoverState {
  repoPath: string;
  pr: PullRequestInfo;
  anchor: PrHoverAnchor;
  detail: PrDetailFacet;
}

export interface PrHoverDeps {
  cache?: PrDetailCache;
  delayMs?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface PrHoverController extends Readable<PrHoverState | null> {
  show(repoPath: string, pr: PullRequestInfo, anchor: PrHoverAnchor): void;
  /** Cancels any pending dwell timer without immediately dismissing an already-open card. */
  cancelPending(): void;
  hide(): void;
  reset(repoPath?: string): void;
}

export function createPrHover(deps: PrHoverDeps = {}): PrHoverController {
  const detailCache = deps.cache ?? prDetailCache;
  const delayMs = Math.max(PR_HOVER_DELAY_MS, deps.delayMs ?? PR_HOVER_DELAY_MS);
  const setTimer = deps.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const { subscribe, set, update } = writable<PrHoverState | null>(null);
  let timer: unknown = null;
  let epoch = 0;
  let current: { repoPath: string; number: number } | null = null;

  function cancelTimer(): void {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
  }

  function isShowing(mine: number, repoPath: string, number: number): boolean {
    return mine === epoch && current?.repoPath === repoPath && current.number === number;
  }

  return {
    subscribe,
    show(repoPath, pr, anchor) {
      if (!repoPath) return;
      if (current?.repoPath === repoPath && current.number === pr.number) {
        update((prev) => (prev ? { ...prev, pr, anchor } : prev));
        return;
      }

      cancelTimer();
      const mine = ++epoch;
      current = { repoPath, number: pr.number };

      const cached = detailCache.getCached(repoPath, pr.number);
      if (cached) {
        set({
          repoPath,
          pr,
          anchor,
          detail: { state: "ready", value: cached },
        });
        return;
      }

      // Immediately show PullRequestInfo fields; hydrate PullRequestDetail after dwell delay.
      set({
        repoPath,
        pr,
        anchor,
        detail: { state: "idle" },
      });

      timer = setTimer(() => {
        timer = null;
        if (!isShowing(mine, repoPath, pr.number)) return;
        update((prev) => (prev ? { ...prev, detail: { state: "loading" } } : prev));
        void detailCache.load(repoPath, pr.number).then(
          (detail) => {
            if (isShowing(mine, repoPath, pr.number)) {
              update((prev) => (prev ? { ...prev, detail: { state: "ready", value: detail } } : prev));
            }
          },
          (error) => {
            if (isShowing(mine, repoPath, pr.number)) {
              update((prev) =>
                prev ? { ...prev, detail: { state: "error", error: formatError(error) } } : prev,
              );
            }
          },
        );
      }, delayMs);
    },

    cancelPending() {
      cancelTimer();
    },

    hide() {
      cancelTimer();
      epoch += 1;
      current = null;
      set(null);
    },

    reset(repoPath) {
      cancelTimer();
      epoch += 1;
      current = null;
      set(null);
      if (repoPath) detailCache.invalidateRepo(repoPath);
      else detailCache.clear();
    },
  };
}
