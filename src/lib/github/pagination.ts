import { invoke } from "../ipc/invoke";
import { formatSectionCount } from "../health/counts";
import type { GitHubListPage, GitHubListSection } from "./types";

/**
 * Append incoming paginated items while deduplicating by primary key.
 * Existing items keep their original position; when a newer page returns an
 * item with the same key, the newer copy refreshes it in place.
 */
export function dedupeByKey<T>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => string | number,
): T[] {
  const result: T[] = [...existing];
  const indexByKey = new Map<string | number, number>();
  for (let i = 0; i < result.length; i += 1) {
    indexByKey.set(keyOf(result[i]), i);
  }
  for (const item of incoming) {
    const key = keyOf(item);
    const idx = indexByKey.get(key);
    if (idx !== undefined) {
      result[idx] = item;
    } else {
      indexByKey.set(key, result.length);
      result.push(item);
    }
  }
  return result;
}

/**
 * Merge a freshly fetched first page (or live poll) on top of already-loaded
 * rows. Fresh items keep their order at the front and always win on duplicate
 * keys; previously loaded older rows not present in `fresh` follow in their
 * original order.
 */
export function mergeFreshFirstPage<T>(
  fresh: readonly T[],
  existing: readonly T[],
  keyOf: (item: T) => string | number,
): T[] {
  const result: T[] = [];
  const seen = new Set<string | number>();
  for (const item of fresh) {
    const key = keyOf(item);
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(item);
  }
  for (const item of existing) {
    const key = keyOf(item);
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(item);
  }
  return result;
}

/**
 * Compact badge/chip count for a remote list:
 * - Exact total when the provider reported `totalCount` (clamped up to `loaded`).
 * - Floor format (`50+`) when `truncated` is true and no exact total is available.
 * - Loaded count otherwise.
 */
export function formatRemoteCount(
  loaded: number,
  total: number | null | undefined,
  truncated: boolean,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  if (typeof total === "number" && Number.isFinite(total)) {
    return Math.max(safeLoaded, Math.trunc(total)).toLocaleString();
  }
  if (truncated) {
    return `${safeLoaded.toLocaleString()}+`;
  }
  return safeLoaded.toLocaleString();
}

/**
 * Section summary string backed by `formatSectionCount` so bounded counts
 * always disclose what they are short of (e.g. `128; showing 50` or
 * `at least 50; showing 50` / `50+`).
 */
export function formatRemoteSummary(
  loaded: number,
  total: number | null | undefined,
  truncated: boolean,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  if (typeof total === "number" && Number.isFinite(total)) {
    const observed = Math.max(safeLoaded, Math.trunc(total));
    return formatSectionCount({
      shown: safeLoaded,
      total: observed,
      atLeast: false,
    });
  }
  if (truncated) {
    return formatSectionCount({
      shown: safeLoaded,
      total: safeLoaded,
      atLeast: true,
    });
  }
  return formatSectionCount({
    shown: safeLoaded,
    total: safeLoaded,
    atLeast: false,
  });
}

/** Fetch one additional page of a GitHub remote list via `cmd_github_list_page`. */
export function loadGitHubListPage(params: {
  repoPath: string;
  section: GitHubListSection;
  cursor?: string | null;
  pageSize?: number;
}): Promise<GitHubListPage> {
  return invoke<GitHubListPage>("cmd_github_list_page", {
    repoPath: params.repoPath,
    section: params.section,
    cursor: params.cursor ?? null,
    pageSize: params.pageSize ?? null,
  });
}
