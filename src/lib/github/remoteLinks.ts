/**
 * Truthful count formatting and validated forge deep links for the Remote view.
 *
 * Keeps URL construction strict: every external link is derived from a
 * validated `https://` repository URL plus a constant, forge-specific path
 * suffix so malformed or untrusted `html_url` values can never produce an
 * unsafe target.
 */

import type { ForgeKind } from "../forge/client";

export type RemoteListingSection = "prs" | "issues" | "workflows" | "runs" | "releases";

const FORGE_SECTION_SUFFIXES: Readonly<Record<ForgeKind, Readonly<Record<RemoteListingSection, string>>>> = {
  git_hub: {
    prs: "/pulls",
    issues: "/issues",
    workflows: "/actions",
    runs: "/actions",
    releases: "/releases",
  },
  git_lab: {
    prs: "/-/merge_requests",
    issues: "/-/issues",
    workflows: "/-/pipelines",
    runs: "/-/pipelines",
    releases: "/-/releases",
  },
  bitbucket: {
    prs: "/pull-requests",
    issues: "/issues",
    workflows: "/pipelines",
    runs: "/pipelines",
    releases: "/downloads",
  },
};

/**
 * Formats a section count truthfully:
 * - Returns the exact `totalCount` when provided and at least `loaded`.
 * - Returns `${loaded}+` when `truncated` is true and no exact total is known.
 * - Returns `${loaded}` otherwise.
 */
export function formatRemoteCount(
  loaded: number,
  truncated = false,
  totalCount?: number | null,
): string {
  const safeLoaded = Number.isFinite(loaded) ? Math.max(0, Math.trunc(loaded)) : 0;
  if (
    totalCount != null &&
    Number.isFinite(totalCount) &&
    Math.trunc(totalCount) >= safeLoaded
  ) {
    return Math.trunc(totalCount).toLocaleString();
  }
  if (truncated) {
    return `${safeLoaded.toLocaleString()}+`;
  }
  return safeLoaded.toLocaleString();
}

/**
 * Infers the forge kind from an explicit discovered kind, host, or repository URL.
 */
export function resolveForgeKind(
  host?: string | null,
  htmlUrl?: string | null,
  discovered?: ForgeKind | null,
): ForgeKind {
  if (discovered) return discovered;
  let candidate = (host ?? "").trim().toLowerCase();
  if (!candidate && htmlUrl) {
    try {
      candidate = new URL(htmlUrl.trim()).hostname.toLowerCase();
    } catch {
      candidate = "";
    }
  }
  if (candidate === "bitbucket.org" || candidate.endsWith(".bitbucket.org")) {
    return "bitbucket";
  }
  if (
    candidate === "gitlab.com" ||
    candidate.endsWith(".gitlab.com") ||
    candidate.startsWith("gitlab.")
  ) {
    return "git_lab";
  }
  return "git_hub";
}

/**
 * Validates `htmlUrl` as a clean `https://` repository URL and appends the
 * forge-specific listing path for `section`. Returns `null` if the URL is
 * missing, non-HTTPS, embeds credentials, carries query/hash parts, or lacks
 * at least an owner and repository path segment.
 */
export function forgeListingUrl(
  htmlUrl: string | null | undefined,
  section: RemoteListingSection,
  forgeKind?: ForgeKind | null,
): string | null {
  if (typeof htmlUrl !== "string") return null;
  const trimmed = htmlUrl.trim();
  if (!trimmed) return null;

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }

  if (parsed.protocol !== "https:") return null;
  if (parsed.username !== "" || parsed.password !== "") return null;
  if (parsed.search !== "" || parsed.hash !== "") return null;
  if (!parsed.hostname) return null;

  const segments = parsed.pathname.split("/").filter(Boolean);
  if (segments.length < 2) return null;
  if (segments.some((seg) => seg === "." || seg === ".." || /\s/.test(seg))) return null;

  const kind = resolveForgeKind(parsed.hostname, trimmed, forgeKind);
  const base = `${parsed.origin}/${segments.join("/")}`;
  return `${base}${FORGE_SECTION_SUFFIXES[kind][section]}`;
}
