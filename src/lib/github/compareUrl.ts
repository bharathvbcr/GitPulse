/**
 * The GitHub "open a pull request" URL for a pair of branches.
 *
 * GitPulse does not create the pull request itself — that is a mutation the
 * browser form owns, with its own review and draft controls. What this app
 * can do honestly is land the user on that form with the branches filled in,
 * which is the same bridge GitHub Desktop uses when `gh` is not the writer.
 */

import type { ForgeKind } from "../forge/client";

const REPO_URL = /^https:\/\/[^/\s]+\/[^/\s]+\/[^/\s]+$/i;
const MULTI_SEGMENT_REPO_URL = /^https:\/\/[^/\s]+(?:\/[^/\s]+){2,}$/i;

/**
 * True when a ref is safe to place on one side of GitHub's `base...head`
 * compare delimiter. Empty, whitespace, or a ref that itself contains `...`
 * would build a URL that names the wrong comparison or none at all.
 */
export function isCompareRef(value: string): boolean {
  if (!value) return false;
  if (/\s/.test(value)) return false;
  if (value.includes("...")) return false;
  if (value.includes("?")) return false;
  if (value.includes("#")) return false;
  return true;
}

/**
 * Returns the forge's "open a pull/merge request" URL for a pair of branches,
 * or null when the URL would be a lie: missing repo, identical sides, or a ref
 * that would break the delimiter.
 *
 * - GitHub: `https://github.com/owner/repo/compare/base...head?expand=1`
 * - GitLab: `https://gitlab.com/group/sub/repo/-/merge_requests/new?merge_request[source_branch]=...&merge_request[target_branch]=...`
 */
export function pullRequestCreateUrl(
  htmlUrl: string,
  base: string,
  head: string,
  forgeKind: ForgeKind = "git_hub",
): string | null {
  const repo = htmlUrl.trim().replace(/\/+$/, "");
  if (!isCompareRef(base) || !isCompareRef(head)) return null;
  if (base === head) return null;
  if (forgeKind === "git_lab") {
    if (!MULTI_SEGMENT_REPO_URL.test(repo)) return null;
    const src = encodeURIComponent(head);
    const dst = encodeURIComponent(base);
    return `${repo}/-/merge_requests/new?merge_request[source_branch]=${src}&merge_request[target_branch]=${dst}`;
  }
  if (!REPO_URL.test(repo)) return null;
  return `${repo}/compare/${encodeURIComponent(base)}...${encodeURIComponent(head)}?expand=1`;
}
