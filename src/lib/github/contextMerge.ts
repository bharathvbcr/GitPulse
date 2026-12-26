// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a refresh of the Remote panel does to the pull requests on screen.
 *
 * A context can come back usable with only its pull-request listing failed:
 * `available`, no `error`, an empty `pull_requests` and a `prs_error`. Taken
 * as it is, that empties a good list and closes the pull request being read.
 */

import type { GitHubContext } from "./types";

/**
 * `next`, keeping the pull requests of `prev` when only their listing failed.
 * `prs_error` stays set, so the panel can say the rows are from an older read.
 */
export function mergeContext(prev: GitHubContext | null, next: GitHubContext): GitHubContext {
  if (!next.prs_error || !prev || prev.error || prev.pull_requests.length === 0) return next;
  // The remote may have been pointed elsewhere since; #12 there is another pull request.
  if (prev.host !== next.host || prev.owner !== next.owner || prev.repo !== next.repo) return next;
  return {
    ...next,
    pull_requests: prev.pull_requests,
    prs_truncated: prev.prs_truncated,
    // Where the next page continues from, and out of how many: both are the kept list's.
    prs_end_cursor: prev.prs_end_cursor,
    prs_total_count: prev.prs_total_count,
  };
}
