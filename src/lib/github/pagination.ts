import { invoke } from "../ipc/invoke";
import type {
  GitHubPageSection,
  GitHubSectionPage,
  PageMeta,
  WorkflowRunInfo,
} from "./types";

/** Hard ceiling for every paginated remote request (mirrors Rust `MAX_PAGE_SIZE`). */
export const MAX_PAGE_SIZE = 50;

/**
 * Fetches one page of a GitHub listing (`pull_requests`, `issues`, `workflows`,
 * `workflow_runs`, `releases`) using an opaque cursor returned by a prior load.
 */
export function loadGitHubPage(
  repoPath: string,
  section: GitHubPageSection,
  pageSize: number = MAX_PAGE_SIZE,
  cursor: string | null = null,
): Promise<GitHubSectionPage> {
  const bounded = Number.isFinite(pageSize)
    ? Math.max(1, Math.min(MAX_PAGE_SIZE, Math.trunc(pageSize)))
    : MAX_PAGE_SIZE;
  return invoke<GitHubSectionPage>("cmd_github_load_page", {
    repoPath,
    section,
    pageSize: bounded,
    cursor: cursor?.trim() ? cursor.trim() : null,
  });
}

/** True when more remote items exist beyond what has been loaded so far. */
export function hasMoreRemoteItems(
  page: PageMeta | undefined,
  truncated: boolean | undefined,
): boolean {
  if (page) return page.has_next_page;
  return truncated === true;
}

/**
 * Formats a compact count badge (`50 of 142`, `142`, or `50+` when total_count is omitted).
 */
export function formatTotalChip(
  loaded: number,
  page: PageMeta | undefined,
  truncated: boolean | undefined,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  const total = page?.total_count;
  const hasMore = hasMoreRemoteItems(page, truncated);
  if (typeof total === "number" && Number.isFinite(total)) {
    const safeTotal = Math.max(safeLoaded, Math.trunc(total));
    if (safeLoaded < safeTotal || hasMore) {
      return `${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()}`;
    }
    return safeTotal.toLocaleString();
  }
  if (hasMore) {
    return `${safeLoaded.toLocaleString()}+`;
  }
  return safeLoaded.toLocaleString();
}

/**
 * Formats a human-readable loaded vs remote total label (`50 of 142 pull requests`,
 * `50+ pull requests loaded` when a forge omits total_count, or `12 pull requests`).
 */
export function formatLoadedCount(
  loaded: number,
  page: PageMeta | undefined,
  truncated: boolean | undefined,
  noun: string,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  const word = noun.trim() || "items";
  const total = page?.total_count;
  const hasMore = hasMoreRemoteItems(page, truncated);
  if (typeof total === "number" && Number.isFinite(total)) {
    const safeTotal = Math.max(safeLoaded, Math.trunc(total));
    if (safeLoaded < safeTotal || hasMore) {
      return `${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()} ${word}`;
    }
    return `${safeTotal.toLocaleString()} ${word}`;
  }
  if (hasMore) {
    return `${safeLoaded.toLocaleString()}+ ${word} loaded`;
  }
  return `${safeLoaded.toLocaleString()} ${word}`;
}

/**
 * Formats an inline pagination button label (`Load 50 more pull requests (50 of 142)`
 * or `Load more pull requests (50+ loaded)` when total_count is omitted).
 */
export function formatLoadMoreLabel(
  loaded: number,
  page: PageMeta | undefined,
  pageSize: number,
  noun: string,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  const safePageSize = Number.isFinite(pageSize)
    ? Math.max(1, Math.min(MAX_PAGE_SIZE, Math.trunc(pageSize)))
    : MAX_PAGE_SIZE;
  const word = noun.trim() || "items";
  const total = page?.total_count;
  if (typeof total === "number" && Number.isFinite(total)) {
    const safeTotal = Math.max(safeLoaded, Math.trunc(total));
    const remaining = Math.max(0, safeTotal - safeLoaded);
    if (remaining > 0) {
      const nextBatch = Math.min(safePageSize, remaining);
      return `Load ${nextBatch.toLocaleString()} more ${word} (${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()})`;
    }
    return `Load more ${word} (${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()})`;
  }
  return `Load more ${word} (${safeLoaded.toLocaleString()}+ loaded)`;
}

/**
 * Appends `incoming` items onto `existing`, deduplicating by `keyOf(item)` while
 * preserving existing order (preventing duplicate rows when remote lists shift
 * between page fetches).
 */
export function appendUniqueByKey<T, K>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => K,
): T[] {
  const seen = new Set<K>();
  const merged: T[] = [];
  for (const item of existing) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  for (const item of incoming) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(item);
    }
  }
  return merged;
}

/**
 * Merges a fresh page-1 live poll of workflow runs onto any already-loaded older
 * pages so live polling updates recent runs without wiping extra loaded pages.
 */
export function mergePolledRuns(
  polledPage1: readonly WorkflowRunInfo[],
  existingRuns: readonly WorkflowRunInfo[],
): WorkflowRunInfo[] {
  return appendUniqueByKey(polledPage1, existingRuns, (run) => run.id);
}
