// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which pull request a branch or commit belongs to: the one join.
 *
 * A fork's head is a branch of the contributor's repository, so it never
 * matches a branch here, however alike the names (a fork's `main` is not ours).
 */

import { isForkPr } from "../provenance/pullRequests";
import type { PullRequestInfo } from "./types";

export interface BranchRef {
  readonly name: string;
  /** Upstream short name (`origin/feature/x`), when it has one. */
  readonly upstream?: string | null;
  readonly is_remote?: boolean;
  /** Commits its upstream does not have. */
  readonly ahead_count?: number;
}

export type PullRequestsByHead = ReadonlyMap<string, PullRequestInfo>;

/** Merged and closed pull requests no longer speak for their branch. */
export function isOpenPullRequest(pr: Pick<PullRequestInfo, "state">): boolean {
  const state = pr.state.toUpperCase();
  return state !== "CLOSED" && state !== "MERGED";
}

/** This repository's open pull requests by head branch; built once per read, not per row. */
export function pullRequestsByHead(prs: readonly PullRequestInfo[]): PullRequestsByHead {
  const byHead = new Map<string, PullRequestInfo>();
  for (const pr of prs) {
    if (!pr.head_ref || isForkPr(pr) || !isOpenPullRequest(pr)) continue;
    if (!byHead.has(pr.head_ref)) byHead.set(pr.head_ref, pr);
  }
  return byHead;
}

/** What a branch's name is judged against. Each part is optional; one that is unknown rules nothing out. */
export interface BranchScope {
  readonly defaultBranch?: string | null;
  /** The remote the pull requests were read from. A branch of another remote is another repository's. */
  readonly remote?: string | null;
  /** Every branch's name, remote ones with their remote (`origin/feat`). */
  readonly branchNames?: ReadonlySet<string>;
}

export function branchNames(branches: readonly BranchRef[]): ReadonlySet<string> {
  return new Set(branches.map((branch) => branch.name));
}

/** `origin/feature/x` as a branch of `remote`; empty when it is on another one. */
function onRemote(ref: string, remote: string | null | undefined): string {
  if (remote) return ref.startsWith(`${remote}/`) ? ref.slice(remote.length + 1) : "";
  const slash = ref.indexOf("/");
  return slash > 0 ? ref.slice(slash + 1) : "";
}

/**
 * The open pull request of a branch: the one its own name heads, or, for a
 * branch pushed under another name, the one its upstream heads.
 *
 * An upstream alone proves little: `git switch -c part-2 origin/part-1` tracks
 * `part-1` without being its head, and pushing `part-2` does not change that.
 * So the branch's own name wins, and an upstream says nothing when it is the
 * default branch, when a local branch has its name, when this branch was pushed
 * under its own, or when this branch has commits the upstream lacks: one cut
 * from it and one pushed to it look the same then, and no chip is better than
 * another pull request's.
 */
export function pullRequestForBranch(
  byHead: PullRequestsByHead,
  branch: BranchRef | null | undefined,
  { defaultBranch, remote, branchNames: names }: BranchScope = {},
): PullRequestInfo | null {
  if (!branch?.name || byHead.size === 0) return null;
  if (branch.is_remote) return byHead.get(onRemote(branch.name, remote)) ?? null;
  // `develop` tracking `alice/develop` is that repository's branch, not this one's.
  if (remote && branch.upstream?.endsWith(`/${branch.name}`) && !onRemote(branch.upstream, remote)) return null;
  const own = byHead.get(branch.name);
  if (own) return own;
  const upstream = branch.upstream ? onRemote(branch.upstream, remote) : "";
  if (!branch.upstream || !upstream || upstream === defaultBranch || branch.ahead_count) return null;
  const pushedAs = branch.upstream.slice(0, -upstream.length) + branch.name;
  if (names?.has(upstream) || names?.has(pushedAs)) return null;
  return byHead.get(upstream) ?? null;
}

/** The pull request whose head is exactly this commit. Its earlier commits are not known here. */
export function pullRequestForCommit(prs: readonly PullRequestInfo[], sha: string): PullRequestInfo | null {
  if (!sha) return null;
  return prs.find((pr) => pr.head_oid === sha) ?? null;
}
