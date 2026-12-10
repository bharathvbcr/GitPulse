/**
 * Configurable display caps and true-total formatting for the Remote view.
 *
 * Pure helpers so section count badges, `Showing N of M` banners, client-side
 * search scope labels, and remote forge links stay consistent across sections
 * and can be unit-tested without mounting the full Svelte panel.
 */

export const DISPLAY_CAP_OPTIONS = [50, 100, 250, 500] as const;
export type DisplayCap = (typeof DISPLAY_CAP_OPTIONS)[number];
export const DEFAULT_DISPLAY_CAP: DisplayCap = 50;

export type RemoteSectionKind = "pulls" | "issues" | "runs" | "releases";

/** True remote total when reported by the forge, else the loaded slice length. */
export function sectionTotalCount(loaded: number, total?: number | null): number {
  if (typeof total === "number" && Number.isFinite(total) && total >= 0) {
    return Math.max(loaded, Math.floor(total));
  }
  return loaded;
}

/** True when more items exist on the remote forge than are currently loaded. */
export function isPartiallyLoaded(
  loaded: number,
  total?: number | null,
  truncated?: boolean,
): boolean {
  if (typeof total === "number" && Number.isFinite(total) && total > loaded) {
    return true;
  }
  return truncated === true;
}

/**
 * Human-readable truncation banner copy.
 *
 * Shows `Showing N of M <noun>` whenever the remote total is known and larger
 * than the loaded slice; falls back to the explicit-unknown wording when the
 * forge did not report a total.
 */
export function formatShowingBanner(
  loaded: number,
  total: number | null | undefined,
  kind: RemoteSectionKind,
): string {
  const hasKnownTotal = typeof total === "number" && Number.isFinite(total) && total > loaded;
  if (hasKnownTotal) {
    const noun =
      kind === "pulls"
        ? "pull requests"
        : kind === "issues"
          ? "issues"
          : kind === "runs"
            ? "runs"
            : "releases";
    return `Showing ${loaded.toLocaleString("en-US")} of ${Math.floor(total).toLocaleString("en-US")} ${noun}`;
  }
  switch (kind) {
    case "pulls":
      return `Showing ${loaded} pull requests; more open PRs exist.`;
    case "issues":
      return `Showing ${loaded} issues; more open issues exist.`;
    case "runs":
      return `Showing the ${loaded} most recent runs; older runs exist.`;
    case "releases":
      return `Showing ${loaded} releases; more releases exist.`;
  }
}

/**
 * Filter counter copy that clarifies local search scope when `loaded < total`.
 *
 * Example: `12 of 250 loaded (1,200 total)` when truncated with a known total,
 * `12 of 50 loaded (more on remote)` when truncated without a total, or
 * `12 of 40` when all items are loaded.
 */
export function formatFilterScope(
  matched: number,
  loaded: number,
  total: number | null | undefined,
  truncated?: boolean,
): string {
  const matchedText = matched.toLocaleString("en-US");
  const loadedText = loaded.toLocaleString("en-US");
  if (typeof total === "number" && Number.isFinite(total) && total > loaded) {
    return `${matchedText} of ${loadedText} loaded (${Math.floor(total).toLocaleString("en-US")} total)`;
  }
  if (truncated) {
    return `${matchedText} of ${loadedText} loaded (more on remote)`;
  }
  return `${matchedText} of ${loadedText}`;
}

/** Builds the remote web URL for viewing the full untruncated section list. */
export function remoteSectionUrl(
  htmlUrl: string | null | undefined,
  kind: RemoteSectionKind,
): string | null {
  const base = (htmlUrl ?? "").trim().replace(/\/+$/, "");
  if (!base) return null;
  const isGitLab = /gitlab/i.test(base);
  const isBitbucket = /bitbucket\.org/i.test(base);
  switch (kind) {
    case "pulls":
      if (isGitLab) return `${base}/-/merge_requests`;
      if (isBitbucket) return `${base}/pull-requests`;
      return `${base}/pulls`;
    case "issues":
      if (isGitLab) return `${base}/-/issues`;
      return `${base}/issues`;
    case "runs":
      if (isGitLab) return `${base}/-/pipelines`;
      if (isBitbucket) return `${base}/pipelines`;
      return `${base}/actions`;
    case "releases":
      if (isGitLab) return `${base}/-/releases`;
      return `${base}/releases`;
  }
}
