// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The open repository's pull requests by head branch, as one store.
 *
 * The sidebar, the worktree list, the stack and the commit views each ask for
 * the same answer. Built here once per read, a virtualised branch row costs a
 * map lookup rather than a scan of the list.
 */

import { derived, type Readable } from "svelte/store";
import type { PullRequestInfo } from "./types";
import { isCaseInsensitiveFs } from "../repos/paths";
import { repoStore } from "../stores/repoStore";
import { pullRequestsByHead, type PullRequestsByHead } from "./pullRequestMatch";
import { pullRequestReads, readForCheckout, type PullRequestRead } from "./pullRequestReads";

export interface CurrentPullRequests {
  readonly repoPath: string | null;
  /** Null when nothing has read this repository: unknown, not "none". */
  readonly read: PullRequestRead | null;
  readonly byHead: PullRequestsByHead;
}

let mapped: readonly PullRequestInfo[] | null = null;
let byHead: PullRequestsByHead = new Map();

export const currentPullRequests: Readable<CurrentPullRequests> = derived(
  [pullRequestReads, repoStore.currentPath, repoStore.openTabs],
  ([reads, repoPath, tabs]) => {
    const read = readForCheckout(reads, repoPath, tabs, { caseInsensitive: isCaseInsensitiveFs() });
    const prs = read?.prs ?? null;
    // A tab change republishes the same read; its map is still good.
    if (prs !== mapped) {
      mapped = prs;
      byHead = pullRequestsByHead(prs ?? []);
    }
    return { repoPath, read, byHead };
  },
);
