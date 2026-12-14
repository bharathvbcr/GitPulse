export type ResourceStatus = "idle" | "loading" | "ready" | "partial" | "error";

export function remainingCount(
  loadedCount: number,
  totalCount: number | null | undefined,
): number | null {
  if (
    totalCount === null ||
    totalCount === undefined ||
    !Number.isFinite(totalCount)
  ) {
    return null;
  }
  const diff = Math.max(0, Math.floor(totalCount) - loadedCount);
  return diff > 0 ? diff : null;
}

export function formatResourceCount(params: {
  loadedCount: number;
  visibleCount?: number | null;
  totalCount?: number | null;
  truncated?: boolean;
  filtered?: boolean;
}): string {
  const {
    loadedCount,
    visibleCount,
    totalCount,
    truncated = false,
    filtered = false,
  } = params;
  const shown =
    filtered && visibleCount !== null && visibleCount !== undefined
      ? visibleCount
      : loadedCount;
  if (
    filtered &&
    visibleCount !== null &&
    visibleCount !== undefined &&
    visibleCount !== loadedCount
  ) {
    if (
      totalCount !== null &&
      totalCount !== undefined &&
      totalCount > loadedCount
    ) {
      return `Showing ${shown} of ${loadedCount} loaded (${totalCount} total)`;
    }
    return `Showing ${shown} of ${loadedCount}${truncated ? "+" : ""}`;
  }
  if (
    totalCount !== null &&
    totalCount !== undefined &&
    totalCount >= loadedCount
  ) {
    return `Showing ${loadedCount} of ${totalCount}`;
  }
  if (truncated) {
    return `Showing ${loadedCount}+`;
  }
  return `${loadedCount}`;
}
