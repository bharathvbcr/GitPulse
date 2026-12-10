/**
 * Pure pagination math, clamping, and formatting helpers shared across
 * GitHubPanel, HealthPanel / GithubAlertsSection, and ForgeImportModal.
 */

export const PAGE_SIZE_OPTIONS = [25, 50, 100] as const;
export type PageSizeOption = (typeof PAGE_SIZE_OPTIONS)[number];

export const DEFAULT_PAGE_SIZE = 50;
export const DEFAULT_RUNS_PAGE_SIZE = 25;
export const MAX_PAGE_SIZE = 100;

export interface PaginationViewState {
  page: number;
  perPage: number;
  totalCount: number | null;
  totalPages: number | null;
  itemCount: number;
  truncated: boolean;
  hasNextPage?: boolean;
}

export function clampPage(page: number, totalPages?: number | null): number {
  const safe = Number.isFinite(page) ? Math.trunc(page) : 1;
  const lower = Math.max(1, safe);
  if (typeof totalPages === "number" && Number.isFinite(totalPages) && totalPages >= 1) {
    return Math.min(lower, Math.trunc(totalPages));
  }
  return lower;
}

export function clampPerPage(perPage: number, fallback = DEFAULT_PAGE_SIZE): number {
  const safe = Number.isFinite(perPage) ? Math.trunc(perPage) : fallback;
  return Math.max(1, Math.min(MAX_PAGE_SIZE, safe));
}

export function computeTotalPages(
  totalCount: number | null | undefined,
  perPage: number,
): number | null {
  if (typeof totalCount !== "number" || !Number.isFinite(totalCount) || totalCount < 0) {
    return null;
  }
  const safePerPage = clampPerPage(perPage);
  return Math.max(1, Math.ceil(totalCount / safePerPage));
}

export function canGoPrev(state: Pick<PaginationViewState, "page">): boolean {
  return state.page > 1;
}

export function canGoNext(
  state: Pick<PaginationViewState, "page" | "totalPages" | "truncated" | "hasNextPage">,
): boolean {
  if (typeof state.totalPages === "number" && Number.isFinite(state.totalPages) && state.totalPages >= 1) {
    return state.page < state.totalPages;
  }
  if (typeof state.hasNextPage === "boolean") {
    return state.hasNextPage;
  }
  return state.truncated;
}

export function formatPageLabel(page: number, totalPages: number | null | undefined): string {
  const safePage = clampPage(page);
  if (typeof totalPages === "number" && Number.isFinite(totalPages) && totalPages >= 1) {
    return `Page ${safePage} of ${Math.trunc(totalPages)}`;
  }
  return `Page ${safePage}`;
}

/**
 * Formats the badge count for a section header. Uses the exact backend total
 * when available, dropping the `+` suffix; falls back to `itemCount+` only
 * when truncated without a known total.
 */
export function formatSectionHeaderCount(
  itemCount: number,
  totalCount: number | null | undefined,
  truncated: boolean,
): string {
  if (typeof totalCount === "number" && Number.isFinite(totalCount) && totalCount >= 0) {
    return String(Math.trunc(totalCount));
  }
  return truncated ? `${itemCount}+` : String(itemCount);
}

/**
 * Formats a subtle relative fetch timestamp (`just now`, `14s ago`, `3m ago`, `2h ago`).
 */
export function formatFetchedAgo(
  fetchedAtMs: number | null | undefined,
  nowMs = Date.now(),
): string {
  if (typeof fetchedAtMs !== "number" || !Number.isFinite(fetchedAtMs) || fetchedAtMs <= 0) {
    return "";
  }
  const deltaSec = Math.max(0, Math.floor((nowMs - fetchedAtMs) / 1000));
  if (deltaSec < 5) return "just now";
  if (deltaSec < 60) return `${deltaSec}s ago`;
  const deltaMin = Math.floor(deltaSec / 60);
  if (deltaMin < 60) return `${deltaMin}m ago`;
  const deltaHr = Math.floor(deltaMin / 60);
  if (deltaHr < 24) return `${deltaHr}h ago`;
  const deltaDays = Math.floor(deltaHr / 24);
  return `${deltaDays}d ago`;
}
