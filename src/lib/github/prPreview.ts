import { invoke } from "../ipc/invoke";
import type { PullRequestCheck, PullRequestDetail } from "./types";

/** Cache lifetime for hovered PR previews before re-fetching from GitHub. */
export const PR_PREVIEW_TTL_MS = 60_000;

/** Hover intent delay before fetching/showing an inline PR preview. */
export const PR_PREVIEW_HOVER_DELAY_MS = 220;

/** Grace period on pointer leave so moving into the preview stays stable. */
export const PR_PREVIEW_LEAVE_DELAY_MS = 140;

const MAX_CACHE_ENTRIES = 64;

interface CacheEntry {
  detail: PullRequestDetail;
  storedAt: number;
}

export interface PrPreviewCache {
  peek(repoPath: string, number: number): PullRequestDetail | null;
  load(repoPath: string, number: number): Promise<PullRequestDetail>;
  invalidate(repoPath?: string, number?: number): void;
}

function cacheKey(repoPath: string, number: number): string {
  return `${repoPath}#${number}`;
}

export function createPrPreviewCache(
  loader: (repoPath: string, number: number) => Promise<PullRequestDetail>,
  options?: { ttlMs?: number; maxEntries?: number; now?: () => number },
): PrPreviewCache {
  const ttlMs = options?.ttlMs ?? PR_PREVIEW_TTL_MS;
  const maxEntries = options?.maxEntries ?? MAX_CACHE_ENTRIES;
  const now = options?.now ?? (() => Date.now());

  const entries = new Map<string, CacheEntry>();
  const inflight = new Map<string, Promise<PullRequestDetail>>();

  function pruneExpired(currentNow: number): void {
    for (const [key, entry] of entries) {
      if (currentNow - entry.storedAt > ttlMs) {
        entries.delete(key);
      }
    }
  }

  function peek(repoPath: string, number: number): PullRequestDetail | null {
    const key = cacheKey(repoPath, number);
    const entry = entries.get(key);
    if (!entry) return null;
    if (now() - entry.storedAt > ttlMs) {
      entries.delete(key);
      return null;
    }
    return entry.detail;
  }

  function load(repoPath: string, number: number): Promise<PullRequestDetail> {
    const fresh = peek(repoPath, number);
    if (fresh) return Promise.resolve(fresh);

    const key = cacheKey(repoPath, number);
    const existing = inflight.get(key);
    if (existing) return existing;

    const promise = loader(repoPath, number)
      .then((detail) => {
        const currentNow = now();
        pruneExpired(currentNow);
        if (entries.size >= maxEntries) {
          const oldestKey = entries.keys().next().value;
          if (oldestKey !== undefined) entries.delete(oldestKey);
        }
        entries.set(key, { detail, storedAt: currentNow });
        return detail;
      })
      .finally(() => {
        inflight.delete(key);
      });

    inflight.set(key, promise);
    return promise;
  }

  function invalidate(repoPath?: string, number?: number): void {
    if (repoPath === undefined) {
      entries.clear();
      return;
    }
    if (number !== undefined) {
      entries.delete(cacheKey(repoPath, number));
      return;
    }
    const prefix = `${repoPath}#`;
    for (const key of entries.keys()) {
      if (key.startsWith(prefix)) entries.delete(key);
    }
  }

  return { peek, load, invalidate };
}

/** Shared preview cache backed by `cmd_github_pr_view`. */
export const prPreviewCache = createPrPreviewCache((repoPath, number) =>
  invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }),
);

export interface PrExcerpt {
  text: string;
  truncated: boolean;
}

/**
 * Produce a compact Markdown excerpt suitable for an inline hover preview.
 * Strips HTML template comments and collapses excess blank lines before
 * capping cleanly at a word or line boundary.
 */
export function extractPrPreviewExcerpt(body: string, maxChars = 280): PrExcerpt {
  const cleaned = body
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/\r\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();

  if (!cleaned) return { text: "", truncated: false };
  if (cleaned.length <= maxChars) return { text: cleaned, truncated: false };

  const slice = cleaned.slice(0, maxChars);
  const lastBreak = Math.max(slice.lastIndexOf("\n"), slice.lastIndexOf(" "));
  const cut = lastBreak > Math.floor(maxChars * 0.6) ? slice.slice(0, lastBreak) : slice;
  return {
    text: `${cut.trimEnd()}…`,
    truncated: true,
  };
}

export interface PrCheckSummary {
  total: number;
  passed: number;
  failed: number;
  running: number;
}

/** Count PR checks by their Rust-normalized outcome without duplicating conclusion tables. */
export function summarizePrChecks(checks: PullRequestCheck[] | undefined): PrCheckSummary {
  const list = checks ?? [];
  let passed = 0;
  let failed = 0;
  let running = 0;
  for (const check of list) {
    if (check.outcome === "passed") passed += 1;
    else if (check.outcome === "failed") failed += 1;
    else if (check.outcome === "in_flight" || check.outcome === "needs_person") running += 1;
  }
  return { total: list.length, passed, failed, running };
}

export interface MergeReadinessBadge {
  label: string;
  tone: "ok" | "warn" | "danger" | "neutral";
}

export function formatMergeReadiness(detail: PullRequestDetail): MergeReadinessBadge {
  if (detail.is_draft) {
    return { label: "Draft", tone: "neutral" };
  }
  if (detail.mergeable === "CONFLICTING" || detail.merge_state_status === "DIRTY") {
    return { label: "Conflicts", tone: "danger" };
  }
  if (detail.review_decision === "CHANGES_REQUESTED") {
    return { label: "Changes requested", tone: "danger" };
  }
  if (detail.merge_state_status === "CLEAN" || detail.review_decision === "APPROVED") {
    return { label: "Ready to merge", tone: "ok" };
  }
  if (detail.merge_state_status === "BLOCKED") {
    return { label: "Blocked", tone: "warn" };
  }
  if (detail.review_decision === "REVIEW_REQUIRED") {
    return { label: "Review required", tone: "warn" };
  }
  return { label: "Open", tone: "neutral" };
}
