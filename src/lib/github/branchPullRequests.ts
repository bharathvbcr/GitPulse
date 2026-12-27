// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pull requests for rows that know only a branch's name: a worktree, a stack
 * node, a Fleet repository. The matching rule itself is `pullRequestMatch.ts`.
 */

import type { PathIdentityOptions } from "../repos/paths";
import { branchNames, pullRequestForBranch, pullRequestsByHead, type BranchRef, type BranchScope, type PullRequestsByHead } from "./pullRequestMatch";
import { readForCheckout, type CheckoutTab, type PullRequestRead } from "./pullRequestReads";
import type { PullRequestInfo } from "./types";

/**
 * Finds a local branch's pull request by its name. The branch list supplies
 * the upstream, so a branch pushed under another name is still matched; one
 * the list does not hold is matched by name alone.
 */
export function localBranchPullRequests(
  byHead: PullRequestsByHead,
  branches: readonly BranchRef[],
  scope: Omit<BranchScope, "branchNames">,
): (name: string | null | undefined) => PullRequestInfo | null {
  if (byHead.size === 0) return () => null;
  const local = new Map(branches.filter((branch) => !branch.is_remote).map((branch) => [branch.name, branch]));
  const known: BranchScope = { ...scope, branchNames: branchNames(branches) };
  return (name) => (name ? pullRequestForBranch(byHead, local.get(name) ?? { name }, known) : null);
}

/**
 * The checked-out branch's pull request per checkout path. A repository that
 * nothing has read this session is absent, as is one whose branch matches
 * nothing: a row without a chip says neither "none" nor "closed". A row knows
 * no upstream, so a branch that tracks another remote's branch of the same
 * name is matched by that name alone.
 */
export function pullRequestsByCheckout(
  reads: ReadonlyMap<string, PullRequestRead>,
  rows: readonly { readonly path: string; readonly branch: string | null }[],
  tabs: readonly CheckoutTab[],
  options: PathIdentityOptions,
): ReadonlyMap<string, PullRequestInfo> {
  const found = new Map<string, PullRequestInfo>();
  if (reads.size === 0) return found;
  const heads = new Map<PullRequestRead, PullRequestsByHead>();
  for (const row of rows) {
    if (!row.branch) continue;
    const read = readForCheckout(reads, row.path, tabs, options);
    if (!read) continue;
    let byHead = heads.get(read);
    if (!byHead) heads.set(read, (byHead = pullRequestsByHead(read.prs)));
    const pr = pullRequestForBranch(byHead, { name: row.branch });
    if (pr) found.set(row.path, pr);
  }
  return found;
}
