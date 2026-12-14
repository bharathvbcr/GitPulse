import type { ForgeKind } from "../forge/client";

/**
 * The forge "open a pull/merge request" URL for a pair of branches.
 *
 * Lands the user on the forge's browser form with the branches prefilled
 * (GitHub `/compare/...`, GitLab `/-/merge_requests/new`, Bitbucket `/pull-requests/new`).
 */

const REPO_URL = /^https:\/\/[^/\s]+\/[^/\s]+(?:\/[^/\s]+)+$/i;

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
 * Forge web URL for opening a PR/MR from `head` into `base`, or null when
 * the URL would be a lie: missing repo, identical sides, or an unsafe ref.
 */
export function pullRequestCreateUrl(
  htmlUrl: string,
  base: string,
  head: string,
  forgeKind: ForgeKind = "git_hub",
): string | null {
  const repo = htmlUrl.trim().replace(/\/+$/, "");
  if (!REPO_URL.test(repo)) return null;
  if (!isCompareRef(base) || !isCompareRef(head)) return null;
  if (base === head) return null;
  if (forgeKind === "git_lab") {
    return `${repo}/-/merge_requests/new?merge_request%5Bsource_branch%5D=${encodeURIComponent(head)}&merge_request%5Btarget_branch%5D=${encodeURIComponent(base)}`;
  }
  if (forgeKind === "bitbucket") {
    return `${repo}/pull-requests/new?source=${encodeURIComponent(head)}&dest=${encodeURIComponent(base)}`;
  }
  return `${repo}/compare/${encodeURIComponent(base)}...${encodeURIComponent(head)}?expand=1`;
}
