import { invoke } from "./invoke";
import type { PullRequestDetail, PullRequestDiff } from "../github/types";

/**
 * Shared frontend read cache for `cmd_github_pr_view` and `cmd_github_pr_diff`.
 *
 * Collapsing a pull request unmounts `PullRequestDetail.svelte` and used to
 * destroy its component-local `detail` and `diff` state, forcing fresh `gh`
 * subprocesses on every re-expand. Keeping PR metadata (TTL-bounded) and
 * `head_oid`-keyed unified diffs (bounded LRU entry cap + byte budget) here
 * makes re-expanding an unchanged PR instantaneous while never retaining
 * rejected reads or unbounded diff payloads (each diff can be up to 512 KiB).
 */
export const PR_DETAIL_TTL_MS = 60_000;
export const PR_DETAIL_MAX_ENTRIES = 64;
export const PR_DIFF_MAX_ENTRIES = 16;
export const PR_DIFF_MAX_BYTES = 4 * 1024 * 1024;

export interface GitHubPrCacheConfig {
  detailTtlMs?: number;
  maxDetailEntries?: number;
  maxDiffEntries?: number;
  maxDiffBytes?: number;
}

export interface PeekedPrDetail {
  detail: PullRequestDetail;
  fresh: boolean;
}

export interface PrCacheStats {
  detailEntries: number;
  diffEntries: number;
  diffBytes: number;
  detailInflight: number;
  diffInflight: number;
}

interface DetailEntry {
  repoPath: string;
  number: number;
  value: PullRequestDetail;
  keptAt: number;
}

interface DiffEntry {
  repoPath: string;
  number: number;
  headOid: string;
  value: PullRequestDiff;
  bytes: number;
}

const utf8Encoder = new TextEncoder();

function detailKey(repoPath: string, number: number): string {
  return `${repoPath}\0${number}`;
}

function diffKey(repoPath: string, number: number, headOid: string): string {
  return `${repoPath}\0${number}\0${headOid}`;
}

/** Exact UTF-8 byte length of a cached unified diff payload. */
export function diffPayloadBytes(diff: PullRequestDiff): number {
  return utf8Encoder.encode(diff.patch).byteLength;
}

export function createGitHubPrCache(config: GitHubPrCacheConfig = {}) {
  const detailTtlMs = config.detailTtlMs ?? PR_DETAIL_TTL_MS;
  const maxDetailEntries = Math.max(1, config.maxDetailEntries ?? PR_DETAIL_MAX_ENTRIES);
  const maxDiffEntries = Math.max(1, config.maxDiffEntries ?? PR_DIFF_MAX_ENTRIES);
  const maxDiffBytes = Math.max(1, config.maxDiffBytes ?? PR_DIFF_MAX_BYTES);

  const details = new Map<string, DetailEntry>();
  const detailInflight = new Map<string, Promise<PullRequestDetail>>();

  const diffs = new Map<string, DiffEntry>();
  const diffInflight = new Map<string, Promise<PullRequestDiff>>();
  let totalDiffBytes = 0;

  function touchDetail(key: string, entry: DetailEntry): void {
    details.delete(key);
    details.set(key, entry);
  }

  function storeDetail(repoPath: string, number: number, value: PullRequestDetail, nowMs: number): void {
    const key = detailKey(repoPath, number);
    details.delete(key);
    details.set(key, { repoPath, number, value, keptAt: nowMs });
    while (details.size > maxDetailEntries) {
      const oldest = details.keys().next().value;
      if (oldest === undefined) break;
      details.delete(oldest);
    }
  }

  function touchDiff(key: string, entry: DiffEntry): void {
    diffs.delete(key);
    diffs.set(key, entry);
  }

  function deleteDiffKey(key: string): void {
    const existing = diffs.get(key);
    if (!existing) return;
    diffs.delete(key);
    totalDiffBytes = Math.max(0, totalDiffBytes - existing.bytes);
  }

  function storeDiff(repoPath: string, number: number, headOid: string, value: PullRequestDiff): void {
    const key = diffKey(repoPath, number, headOid);
    const bytes = diffPayloadBytes(value);
    deleteDiffKey(key);
    // Never retain a single diff larger than the entire byte budget.
    if (bytes > maxDiffBytes) return;
    diffs.set(key, { repoPath, number, headOid, value, bytes });
    totalDiffBytes += bytes;
    while (diffs.size > maxDiffEntries || totalDiffBytes > maxDiffBytes) {
      const oldest = diffs.keys().next().value;
      if (oldest === undefined) break;
      deleteDiffKey(oldest);
    }
  }

  /**
   * Synchronously reads a cached PR detail if present, returning whether it is
   * still within `detailTtlMs`. Updates LRU recency on hit.
   */
  function peekDetail(
    repoPath: string,
    number: number,
    options: { now?: () => number } = {},
  ): PeekedPrDetail | null {
    const key = detailKey(repoPath, number);
    const entry = details.get(key);
    if (!entry) return null;
    touchDetail(key, entry);
    const now = options.now ?? Date.now;
    return { detail: entry.value, fresh: now() - entry.keptAt < detailTtlMs };
  }

  /**
   * Reads `cmd_github_pr_view` through the shared cache with TTL freshness and
   * in-flight deduplication. Rejected reads are never stored.
   */
  function readDetail(
    repoPath: string,
    number: number,
    options: {
      force?: boolean;
      now?: () => number;
      read?: () => Promise<PullRequestDetail>;
    } = {},
  ): Promise<PullRequestDetail> {
    const now = options.now ?? Date.now;
    const key = detailKey(repoPath, number);
    if (!options.force) {
      const cached = details.get(key);
      if (cached && now() - cached.keptAt < detailTtlMs) {
        touchDetail(key, cached);
        return Promise.resolve(cached.value);
      }
      const pending = detailInflight.get(key);
      if (pending) return pending;
    }

    const fetcher =
      options.read ?? (() => invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }));

    let inner: Promise<PullRequestDetail>;
    try {
      inner = Promise.resolve(fetcher());
    } catch (error) {
      inner = Promise.reject(error);
    }

    let promise!: Promise<PullRequestDetail>;
    promise = inner.then(
      (payload) => {
        // Only populate the cache if this request was not invalidated or
        // superseded while in flight.
        if (detailInflight.get(key) === promise) {
          detailInflight.delete(key);
          storeDetail(repoPath, number, payload, now());
        }
        return payload;
      },
      (error: unknown) => {
        if (detailInflight.get(key) === promise) {
          detailInflight.delete(key);
        }
        throw error;
      },
    );
    detailInflight.set(key, promise);
    return promise;
  }

  /**
   * Synchronously reads a cached `head_oid`-keyed PR diff if present. Updates
   * LRU recency on hit.
   */
  function peekDiff(repoPath: string, number: number, headOid: string): PullRequestDiff | null {
    const key = diffKey(repoPath, number, headOid);
    const entry = diffs.get(key);
    if (!entry) return null;
    touchDiff(key, entry);
    return entry.value;
  }

  /**
   * Reads `cmd_github_pr_diff` through the shared `head_oid`-keyed LRU cache
   * with in-flight deduplication and strict entry + byte caps. Rejected reads
   * are never stored.
   */
  function readDiff(
    repoPath: string,
    number: number,
    headOid: string,
    options: {
      force?: boolean;
      read?: () => Promise<PullRequestDiff>;
    } = {},
  ): Promise<PullRequestDiff> {
    const key = diffKey(repoPath, number, headOid);
    if (!options.force) {
      const cached = diffs.get(key);
      if (cached) {
        touchDiff(key, cached);
        return Promise.resolve(cached.value);
      }
      const pending = diffInflight.get(key);
      if (pending) return pending;
    }

    const fetcher =
      options.read ?? (() => invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number }));

    let inner: Promise<PullRequestDiff>;
    try {
      inner = Promise.resolve(fetcher());
    } catch (error) {
      inner = Promise.reject(error);
    }

    let promise!: Promise<PullRequestDiff>;
    promise = inner.then(
      (payload) => {
        if (diffInflight.get(key) === promise) {
          diffInflight.delete(key);
          storeDiff(repoPath, number, headOid, payload);
        }
        return payload;
      },
      (error: unknown) => {
        if (diffInflight.get(key) === promise) {
          diffInflight.delete(key);
        }
        throw error;
      },
    );
    diffInflight.set(key, promise);
    return promise;
  }

  /**
   * Drops cached PR details and diffs for all repositories, one repository, or
   * one pull request. Also detaches matching in-flight reads so pre-invalidation
   * responses cannot repopulate the cache when they settle.
   */
  function invalidate(repoPath?: string, number?: number): void {
    if (repoPath === undefined) {
      details.clear();
      detailInflight.clear();
      diffs.clear();
      diffInflight.clear();
      totalDiffBytes = 0;
      return;
    }
    if (number === undefined) {
      const prefix = `${repoPath}\0`;
      for (const key of [...details.keys()]) {
        if (key.startsWith(prefix)) details.delete(key);
      }
      for (const key of [...detailInflight.keys()]) {
        if (key.startsWith(prefix)) detailInflight.delete(key);
      }
      for (const key of [...diffs.keys()]) {
        if (key.startsWith(prefix)) deleteDiffKey(key);
      }
      for (const key of [...diffInflight.keys()]) {
        if (key.startsWith(prefix)) diffInflight.delete(key);
      }
      return;
    }
    const dKey = detailKey(repoPath, number);
    details.delete(dKey);
    detailInflight.delete(dKey);
    const diffPrefix = `${repoPath}\0${number}\0`;
    for (const key of [...diffs.keys()]) {
      if (key.startsWith(diffPrefix)) deleteDiffKey(key);
    }
    for (const key of [...diffInflight.keys()]) {
      if (key.startsWith(diffPrefix)) diffInflight.delete(key);
    }
  }

  function stats(): PrCacheStats {
    return {
      detailEntries: details.size,
      diffEntries: diffs.size,
      diffBytes: totalDiffBytes,
      detailInflight: detailInflight.size,
      diffInflight: diffInflight.size,
    };
  }

  return {
    peekDetail,
    readDetail,
    peekDiff,
    readDiff,
    invalidate,
    stats,
  };
}

const sharedPrCache = createGitHubPrCache();

export const peekPullRequestDetail = sharedPrCache.peekDetail;
export const readPullRequestDetail = sharedPrCache.readDetail;
export const peekPullRequestDiff = sharedPrCache.peekDiff;
export const readPullRequestDiff = sharedPrCache.readDiff;
export const invalidatePrCache = sharedPrCache.invalidate;
export const prCacheStats = sharedPrCache.stats;
