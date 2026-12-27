// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * One pending "show pull request N", handed from whichever door was used to
 * the Remote panel, which mounts lazily and so cannot be called directly.
 * The navigation half is `openPullRequest.ts`, kept apart so this module stays
 * free of the repository store.
 */

import { get, writable } from "svelte/store";

export type PullRequestTab = "overview" | "conversation" | "files";

export interface PullRequestFocusRequest {
  readonly repoPath: string;
  readonly number: number;
  readonly tab: PullRequestTab;
  readonly seq: number;
}

const pending = writable<PullRequestFocusRequest | null>(null);
let nextSeq = 0;

export const pullRequestFocusRequest = { subscribe: pending.subscribe };

/** Records the request, replacing an older one; null when the number or path is unusable. */
export function requestPullRequestFocus(
  repoPath: string,
  number: number,
  tab: PullRequestTab = "overview",
): PullRequestFocusRequest | null {
  if (!repoPath || !Number.isSafeInteger(number) || number < 1) return null;
  nextSeq += 1;
  const request = { repoPath, number, tab, seq: nextSeq };
  pending.set(request);
  return request;
}

/** Takes the request meant for this repository. Another repository's stays for its own panel. */
export function takePullRequestFocus(repoPath: string | null): PullRequestFocusRequest | null {
  const request = get(pending);
  if (!request || request.repoPath !== repoPath) return null;
  pending.set(null);
  return request;
}

/** Drops a request whose panel turned out not to open, so it cannot fire on a later visit. */
export function dropPullRequestFocus(seq: number): void {
  if (get(pending)?.seq === seq) pending.set(null);
}
