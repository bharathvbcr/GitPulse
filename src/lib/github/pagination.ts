/**
 * Pure formatting and merge helpers for paginated forge and tracker listings.
 *
 * Truthful counting rule: when a listing is truncated (`truncated === true`),
 * never present `loaded` as an exact total. Show `loaded of total` when the
 * upstream API reported a total count, or `loaded+` when only `has_more` is
 * known.
 */

/**
 * Formats a section's loaded/total count badge.
 *
 * - Complete list: `"12"` (or `"12"` even if `totalCount` equals `loaded`).
 * - Truncated with known total: `"30 of 84"`.
 * - Truncated without known total: `"30+"`.
 */
export function formatCountBadge(
  loaded: number,
  totalCount: number | null | undefined,
  truncated: boolean,
): string {
  if (typeof totalCount === "number" && totalCount > loaded) {
    return `${loaded} of ${totalCount}`;
  }
  if (truncated) {
    return `${loaded}+`;
  }
  return `${loaded}`;
}

/**
 * Formats a PR facet count.
 *
 * For the `"all"` facet, we know the overall PR total when the backend reports
 * it (`formatCountBadge`). For filtered facets (`awaiting`, `failing`,
 * `draft`), the backend only returns the overall total — never a per-facet
 * total — so when the PR list is truncated, a non-zero facet count is a lower
 * bound (`"4+"`) rather than an exact queue count.
 */
export function formatFacetCount(
  facet: "all" | "awaiting" | "failing" | "draft",
  count: number,
  totalPrCount: number | null | undefined,
  prsTruncated: boolean,
): string {
  if (facet === "all") {
    return formatCountBadge(count, totalPrCount, prsTruncated);
  }
  if (prsTruncated && count > 0) {
    return `${count}+`;
  }
  return `${count}`;
}

/**
 * Appends `incoming` items onto `existing`, deduplicating by `keyOf(item)`
 * while preserving the order of `existing` items and appending only unseen
 * items from `incoming`.
 */
export function appendUniqueByKey<T, K>(
  existing: readonly T[],
  incoming: readonly T[],
  keyOf: (item: T) => K,
): T[] {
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
