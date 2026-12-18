import type { BranchInfo } from "./types";
import type { MutationTarget } from "../stores/repoStore";

/** Context needed to open the Set Upstream picker for a local branch. */
export interface SetUpstreamRequest {
  repoPath: string;
  branchName: string;
  currentUpstream: string | null;
  isGone: boolean;
  target: MutationTarget | null;
}

/**
 * Returns remote-tracking branches eligible as upstream targets (excluding
 * symbolic `remote/HEAD` pointers), optionally narrowed by a search query.
 */
export function remoteUpstreamCandidates(
  branches: readonly BranchInfo[],
  query = "",
): BranchInfo[] {
  const needle = query.trim().toLowerCase();
  const remotes = branches.filter(
    (branch) => branch.is_remote && !branch.name.endsWith("/HEAD"),
  );
  const filtered = needle
    ? remotes.filter((branch) => branch.name.toLowerCase().includes(needle))
    : remotes;
  return [...filtered].sort((a, b) => {
    if (needle) {
      const aExact = a.name.toLowerCase() === needle;
      const bExact = b.name.toLowerCase() === needle;
      if (aExact !== bExact) return aExact ? -1 : 1;
    }
    return a.name.localeCompare(b.name);
  });
}

/**
 * Suggests an initial remote-tracking branch for `branchName` when it has no
 * upstream yet: prefers `origin/<branchName>`, then any remote branch with the
 * same leaf name.
 */
export function suggestedUpstream(
  branchName: string,
  remoteBranches: readonly BranchInfo[],
): string | null {
  const originMatch = remoteBranches.find((b) => b.name === `origin/${branchName}`);
  if (originMatch) return originMatch.name;
  const suffix = `/${branchName}`;
  const anyMatch = remoteBranches.find((b) => b.name.endsWith(suffix));
  return anyMatch?.name ?? null;
}
