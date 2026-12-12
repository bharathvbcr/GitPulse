/**
 * Pull-request diff loading and review/viewed scope key helpers.
 *
 * Isolates per-commit vs. all-changes IPC dispatch and scope key derivation so
 * `PullRequestDetail.svelte` and unit tests share one source of truth for
 * commit-scoped diff reads, comment isolation, and viewed-file invalidation.
 */

import { invoke } from "../ipc/invoke";
import type { PullRequestDetail, PullRequestDiff } from "./types";

/**
 * Fetches either the full pull-request diff (`cmd_github_pr_diff`) or one
 * commit's patch (`cmd_github_pr_commit_diff`) when `commitSha` is non-empty.
 */
export async function fetchPullRequestDiff(
  repoPath: string,
  number: number,
  commitSha: string,
): Promise<PullRequestDiff> {
  if (commitSha) {
    return invoke<PullRequestDiff>("cmd_github_pr_commit_diff", {
      repoPath,
      number,
      commitSha,
    });
  }
  return invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
}

/**
 * Cache key for the currently loaded PR diff, capturing both the PR head and
 * selected commit SHA so in-flight responses are never stamped onto a newer head.
 */
export function prDiffCacheKey(
  repoPath: string,
  number: number,
  headOid: string,
  commitSha: string,
): string {
  return `${repoPath}:${number}:${headOid}:${commitSha}`;
}

/**
 * Storage scope key for inline review comments so comments authored on one
 * commit diff never leak onto unrelated lines of another commit or all-changes.
 */
export function prReviewScopeKey(
  repoPath: string,
  number: number,
  headOid: string,
  commitSha: string,
): string {
  return `pr:${repoPath}:${number}:${headOid}:${commitSha || "all"}`;
}

/**
 * Storage scope key for viewed-file marks. For per-commit diffs, the commit SHA
 * identifies the immutable patch; for all-changes diffs, base ref and diff
 * summary stats are included alongside `head_oid` so base-branch updates that
 * change the PR diff invalidate stale viewed marks.
 */
export function prViewedScopeKey(
  repoPath: string,
  number: number,
  detail: Pick<PullRequestDetail, "head_oid" | "base_ref" | "changed_files" | "additions" | "deletions"> | null,
  commitSha: string,
): string {
  const headOid = detail?.head_oid ?? "";
  if (commitSha) {
    return `pr:${repoPath}:${number}:${headOid}:commit:${commitSha}`;
  }
  const baseRef = detail?.base_ref ?? "";
  const stats = `${detail?.changed_files ?? 0}:${detail?.additions ?? 0}:${detail?.deletions ?? 0}`;
  return `pr:${repoPath}:${number}:${baseRef}..${headOid}:${stats}`;
}
