/**
 * Pure pagination helpers shared by GitHubPanel and HealthPanel/GithubAlertsSection.
 * Keeps deduplication, loaded-vs-total formatting, and "Load more" button copy
 * consistent and unit-testable.
 */

/**
 * Appends `incoming` items onto `existing`, deduplicating by a stable key
 * (`number`, `id`, `tag_name`). Existing item order is preserved; if an
 * incoming item shares a key with an existing item, the existing entry is
 * updated in place so live state (e.g. CI status or alert fields) stays fresh
 * without introducing duplicate rows or shifting scroll position.
 */
export function mergeUniqueByKey<T, K extends string | number>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => K,
): T[] {
  if (incoming.length === 0) return [...existing];
  const indexByKey = new Map<K, number>();
  const merged: T[] = [];
  for (const item of existing) {
    const key = keyOf(item);
    if (!indexByKey.has(key)) {
      indexByKey.set(key, merged.length);
      merged.push(item);
    }
  }
  for (const item of incoming) {
    const key = keyOf(item);
    const prevIdx = indexByKey.get(key);
    if (prevIdx !== undefined) {
      merged[prevIdx] = item;
    } else {
      indexByKey.set(key, merged.length);
      merged.push(item);
    }
  }
  return merged;
}

/**
 * Returns the remaining remote item count when an exact remote total is known
 * and exceeds `loaded`, or `null` otherwise.
 */
export function remainingCount(
  loaded: number,
  totalCount: number | null | undefined,
): number | null {
  if (typeof totalCount !== "number" || !Number.isFinite(totalCount)) {
    return null;
  }
  const rem = totalCount - loaded;
  return rem > 0 ? rem : 0;
}

/**
 * Compact loaded-vs-total count string for section headers and badges.
 *
 * Examples:
 * - loaded=50, totalCount=137, hasMore=true  -> "50 / 137"
 * - loaded=137, totalCount=137, hasMore=false -> "137"
 * - loaded=50, totalCount=null, hasMore=true -> "50+"
 * - loaded=12, totalCount=null, hasMore=false -> "12"
 */
export function formatLoadedVsTotal(
  loaded: number,
  totalCount: number | null | undefined,
  hasMore: boolean,
): string {
  if (typeof totalCount === "number" && Number.isFinite(totalCount)) {
    if (loaded < totalCount) {
      return `${loaded} / ${totalCount}`;
    }
    return String(totalCount);
  }
  return hasMore ? `${loaded}+` : String(loaded);
}

/**
 * Button label for inline cursor-pagination footers.
 *
 * Examples:
 * - loaded=50, totalCount=137, pageSize=50 -> "Load 50 more (87 remaining)"
 * - loaded=100, totalCount=120, pageSize=50 -> "Load 20 more (20 remaining)"
 * - loaded=50, totalCount=null, pageSize=50 -> "Load more"
 */
export function formatLoadMoreLabel(
  loaded: number,
  totalCount: number | null | undefined,
  pageSize: number,
  noun = "more",
): string {
  const rem = remainingCount(loaded, totalCount);
  if (rem !== null && rem > 0) {
    const batch = Math.min(pageSize, rem);
    return `Load ${batch} ${noun} (${rem} remaining)`;
  }
  return `Load ${noun}`;
}
