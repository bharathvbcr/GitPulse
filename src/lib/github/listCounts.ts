/**
 * Pure count formatting, client-side chunk stepping, and external forge URL
 * helpers for bounded multi-page listings in GitHubPanel and ForgeImportModal.
 *
 * Kept out of Svelte components so count badges (`200 of 640`), 50-item
 * stepping, and forge-specific "Open all N" links stay consistent and
 * unit-testable across GitHub, GitLab, and Bitbucket.
 */
import type { ForgeKind } from "../forge/client";

/** Number of prefetched rows revealed per client-side "Show more" click. */
export const CLIENT_PAGE_STEP = 50;

export type ForgeListSection = "pulls" | "issues" | "actions" | "releases";

function normalizedCount(value: number | null | undefined): number | null {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return null;
  return Math.trunc(value);
}

/**
 * Formats a compact count badge for section headers, PR facets, and chips.
 *
 * - Complete (not truncated): `"120"`
 * - Truncated with known total > loaded: `"200 of 640"`
 * - Truncated without a known remote total: `"200+"`
 */
export function formatCountBadge(
  loaded: number,
  total: number | null | undefined,
  truncated: boolean | null | undefined,
): string {
  const safeLoaded = normalizedCount(loaded) ?? 0;
  const safeTotal = normalizedCount(total);
  if (truncated === true) {
    if (safeTotal !== null && safeTotal > safeLoaded) {
      return `${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()}`;
    }
    return `${safeLoaded.toLocaleString()}+`;
  }
  return safeLoaded.toLocaleString();
}

/**
 * Formats a section summary phrase such as `"75 open"` or `"200 of 640 open"`.
 */
export function formatSectionCount(
  loaded: number,
  total: number | null | undefined,
  truncated: boolean | null | undefined,
  suffix: string,
): string {
  return `${formatCountBadge(loaded, total, truncated)} ${suffix}`;
}

/**
 * Next visible row cap when stepping through prefetched rows in 50-item chunks.
 */
export function nextPageLimit(
  currentLimit: number,
  totalLoaded: number,
  step = CLIENT_PAGE_STEP,
): number {
  const safeStep = Math.max(1, Math.trunc(step));
  const safeCurrent = Math.max(0, Math.trunc(currentLimit));
  const safeTotal = Math.max(0, Math.trunc(totalLoaded));
  return Math.min(safeTotal, safeCurrent + safeStep);
}

/**
 * How many additional prefetched rows the next "Show more" click will reveal.
 * Zero when all loaded rows are already visible.
 */
export function remainingPageStep(
  shown: number,
  totalLoaded: number,
  step = CLIENT_PAGE_STEP,
): number {
  const safeStep = Math.max(1, Math.trunc(step));
  const safeShown = Math.max(0, Math.trunc(shown));
  const safeTotal = Math.max(0, Math.trunc(totalLoaded));
  return Math.min(safeStep, Math.max(0, safeTotal - safeShown));
}

/**
 * Builds the external web URL for viewing the full remote list on GitHub,
 * GitLab, or Bitbucket. Returns an empty string when `htmlUrl` is blank.
 */
export function forgeExternalListUrl(
  htmlUrl: string | null | undefined,
  section: ForgeListSection,
  forgeKind: ForgeKind = "git_hub",
): string {
  const base = (htmlUrl ?? "").trim().replace(/\/+$/, "");
  if (!base) return "";
  if (forgeKind === "git_lab") {
    switch (section) {
      case "pulls":
        return `${base}/-/merge_requests`;
      case "issues":
        return `${base}/-/issues`;
      case "actions":
        return `${base}/-/pipelines`;
      case "releases":
        return `${base}/-/releases`;
    }
  }
  if (forgeKind === "bitbucket") {
    switch (section) {
      case "pulls":
        return `${base}/pull-requests`;
      case "issues":
        return `${base}/issues`;
      case "actions":
        return `${base}/pipelines`;
      case "releases":
        return `${base}/downloads`;
    }
  }
  switch (section) {
    case "pulls":
      return `${base}/pulls`;
    case "issues":
      return `${base}/issues`;
    case "actions":
      return `${base}/actions`;
    case "releases":
      return `${base}/releases`;
  }
}

export interface TruncationFooterCopy {
  summary: string;
  linkLabel: string;
}

/**
 * Builds the compact footer copy and external link label when a remote listing
 * exceeds the bounded prefetch ceiling.
 */
export function truncationFooterCopy(
  loaded: number,
  total: number | null | undefined,
  noun: string,
  forgeLabel = "GitHub",
): TruncationFooterCopy {
  const safeLoaded = normalizedCount(loaded) ?? 0;
  const safeTotal = normalizedCount(total);
  if (safeTotal !== null && safeTotal > safeLoaded) {
    return {
      summary: `Showing ${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()} ${noun}`,
      linkLabel: `Open all ${safeTotal.toLocaleString()} on ${forgeLabel}`,
    };
  }
  return {
    summary: `Showing ${safeLoaded.toLocaleString()} ${noun}; more exist`,
    linkLabel: `Open all on ${forgeLabel}`,
  };
}
