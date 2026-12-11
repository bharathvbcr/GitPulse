/**
 * Bounded client-side LRU cache for paginated per-file PR diffs loaded via
 * `cmd_github_pr_file_diff`. Prevents WebView memory exhaustion on very large
 * pull requests while making previously viewed files instant on revisit.
 */

import { invoke } from "../ipc/invoke";
import type { PullRequestFileDiff } from "./types";

export const DEFAULT_PR_DIFF_CACHE_MAX_ENTRIES = 40;
export const DEFAULT_PR_DIFF_CACHE_MAX_BYTES = 4 * 1024 * 1024; // 4 MiB

export interface PrDiffCacheKey {
  repoPath: string;
  number: number;
  headOid: string;
  filePath: string;
}

export interface PrDiffCacheOptions {
  maxEntries?: number;
  maxBytes?: number;
  loader?: (
    repoPath: string,
    number: number,
    filePath: string,
    pageHint?: number,
  ) => Promise<PullRequestFileDiff>;
}

interface CacheEntry {
  diff: PullRequestFileDiff;
  bytes: number;
}

export function formatPrDiffCacheKey(key: PrDiffCacheKey): string {
  return `${key.repoPath}\0${key.number}\0${key.headOid}\0${key.filePath}`;
}

function estimateBytes(diff: PullRequestFileDiff): number {
  // UTF-16 string in JS is ~2 bytes per char; add small fixed struct overhead.
  return diff.patch.length * 2 + diff.path.length * 2 + 256;
}

async function defaultLoader(
  repoPath: string,
  number: number,
  filePath: string,
  pageHint?: number,
): Promise<PullRequestFileDiff> {
  return invoke<PullRequestFileDiff>("cmd_github_pr_file_diff", {
    repoPath,
    number,
    filePath,
    pageHint: pageHint ?? null,
  });
}

export class PrDiffLruCache {
  private readonly maxEntries: number;
  private readonly maxBytes: number;
  private readonly loader: NonNullable<PrDiffCacheOptions["loader"]>;
  private readonly entries = new Map<string, CacheEntry>();
  private readonly inflight = new Map<string, Promise<PullRequestFileDiff>>();
  private totalBytes = 0;

  constructor(options: PrDiffCacheOptions = {}) {
    this.maxEntries = Math.max(1, options.maxEntries ?? DEFAULT_PR_DIFF_CACHE_MAX_ENTRIES);
    this.maxBytes = Math.max(1024, options.maxBytes ?? DEFAULT_PR_DIFF_CACHE_MAX_BYTES);
    this.loader = options.loader ?? defaultLoader;
  }

  get size(): number {
    return this.entries.size;
  }

  get bytes(): number {
    return this.totalBytes;
  }

  has(key: PrDiffCacheKey): boolean {
    return this.entries.has(formatPrDiffCacheKey(key));
  }

  get(key: PrDiffCacheKey): PullRequestFileDiff | undefined {
    const id = formatPrDiffCacheKey(key);
    const existing = this.entries.get(id);
    if (!existing) return undefined;
    // Refresh recency by reinserting at the tail of Map iteration order.
    this.entries.delete(id);
    this.entries.set(id, existing);
    return existing.diff;
  }

  set(key: PrDiffCacheKey, diff: PullRequestFileDiff): void {
    const id = formatPrDiffCacheKey(key);
    const bytes = estimateBytes(diff);
    const prev = this.entries.get(id);
    if (prev) {
      this.totalBytes -= prev.bytes;
      this.entries.delete(id);
    }
    this.entries.set(id, { diff, bytes });
    this.totalBytes += bytes;
    this.evictIfNeeded();
  }

  async load(key: PrDiffCacheKey, pageHint?: number): Promise<PullRequestFileDiff> {
    const cached = this.get(key);
    if (cached) return cached;

    const id = formatPrDiffCacheKey(key);
    const pending = this.inflight.get(id);
    if (pending) return pending;

    const request = this.loader(key.repoPath, key.number, key.filePath, pageHint)
      .then((diff) => {
        this.set(key, diff);
        return diff;
      })
      .finally(() => {
        this.inflight.delete(id);
      });

    this.inflight.set(id, request);
    return request;
  }

  invalidatePr(repoPath: string, number: number): void {
    const prefix = `${repoPath}\0${number}\0`;
    for (const [id, entry] of this.entries.entries()) {
      if (id.startsWith(prefix)) {
        this.totalBytes -= entry.bytes;
        this.entries.delete(id);
      }
    }
  }

  clear(): void {
    this.entries.clear();
    this.inflight.clear();
    this.totalBytes = 0;
  }

  private evictIfNeeded(): void {
    while (
      this.entries.size > 1 &&
      (this.entries.size > this.maxEntries || this.totalBytes > this.maxBytes)
    ) {
      const oldest = this.entries.entries().next().value;
      if (!oldest) break;
      const [oldestKey, oldestEntry] = oldest;
      this.entries.delete(oldestKey);
      this.totalBytes -= oldestEntry.bytes;
    }
  }
}

export const prDiffCache = new PrDiffLruCache();
