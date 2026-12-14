/**
 * Shared cursor-pagination metadata contract mirroring Rust `crate::pagination::PageMeta`.
 */
export interface PageMeta {
  /** Total matching items reported by the provider or git, when known. */
  total_count?: number;
  /** True when `total_count` is exact; false when approximate or absent. */
  total_exact: boolean;
  /** True when at least one more page can be fetched. */
  has_more: boolean;
  /** Opaque provider cursor or offset for fetching the next page. */
  next_cursor?: string;
}

/**
 * Appends `incoming` items onto `existing` while preserving order and
 * deduplicating by `keyOf`. Prevents duplicate rows when upstream lists shift
 * between cursor fetches.
 */
export function mergePageItems<T, K>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => K,
): T[] {
  if (incoming.length === 0) return [...existing];
  const seen = new Set<K>();
  const out: T[] = [];
  for (const item of existing) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      out.push(item);
    }
  }
  for (const item of incoming) {
    const key = keyOf(item);
    if (!seen.has(key)) {
      seen.add(key);
      out.push(item);
    }
  }
  return out;
}

/**
 * Formats a human-readable loaded-vs-total summary for pagination footers,
 * e.g. `Showing 50 of 184 open pull requests` or `Showing 50 of ~184 issues`.
 */
export function formatPageProgress(opts: {
  loaded: number;
  total?: number | null;
  totalExact?: boolean;
  hasMore?: boolean;
  noun: string;
}): string {
  const { loaded, total, totalExact = true, hasMore = false, noun } = opts;
  if (typeof total === "number" && total >= loaded) {
    const prefix = totalExact ? "" : "~";
    return `Showing ${loaded} of ${prefix}${total} ${noun}`;
  }
  if (hasMore) {
    return `Showing ${loaded}+ ${noun}`;
  }
  return `Showing ${loaded} ${noun}`;
}

/**
 * Computes the `Load N more` label, clamping `pageSize` to the remaining count
 * when an exact total is known.
 */
export function formatLoadMoreLabel(opts: {
  loaded: number;
  total?: number | null;
  totalExact?: boolean;
  pageSize?: number;
  noun?: string;
}): string {
  const { loaded, total, totalExact = true, pageSize, noun } = opts;
  if (typeof pageSize === "number" && pageSize > 0) {
    const step =
      typeof total === "number" && totalExact && total > loaded
        ? Math.min(pageSize, total - loaded)
        : pageSize;
    return `Load ${step} more`;
  }
  return noun ? `Load more ${noun}` : "Load more";
}
