// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * When the Remote panel reads the cross-pull-request merge order.
 *
 * Outside the component because the schedule is the part that broke. An effect
 * cancelled its own read whenever the context object was replaced (the mount
 * read landing over the cached one, the once-a-minute refresh), then saw the
 * same pull requests and started nothing: "Analyzing…" stayed on for good with
 * its Refresh disabled. Here `sync` may be called any number of times; only a
 * change of the pull requests themselves supersedes a read.
 */

import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import { formatError } from "../ui/formatError";
import type { PrOrderReport, PullRequestInfo } from "./types";

export interface MergeOrderState {
  readonly order: PrOrderReport | null;
  readonly loading: boolean;
  readonly error: string | null;
}

export const NO_MERGE_ORDER: MergeOrderState = { order: null, loading: false, error: null };

type Listed = Pick<PullRequestInfo, "number" | "updated_at">;

export interface MergeOrderLoader {
  /** What is on screen now. Reads only when the repository or its pull requests changed. */
  sync(repoPath: string | null, prs: readonly Listed[]): void;
  /** Reads again, for a Refresh; null when no repository is open or the read failed. */
  load(): Promise<PrOrderReport | null>;
  dispose(): void;
}

export function createMergeOrderLoader(
  read: (repoPath: string) => Promise<PrOrderReport>,
  onState: (state: MergeOrderState) => void,
): MergeOrderLoader {
  let state = NO_MERGE_ORDER;
  let guard: AsyncGuard | null = null;
  let repo: string | null = null;
  let signature = "";

  function publish(next: MergeOrderState) {
    state = next;
    onState(next);
  }

  async function load(): Promise<PrOrderReport | null> {
    const from = repo;
    if (!from) return null;
    guard?.cancel();
    const mine = createAsyncGuard();
    guard = mine;
    publish({ order: state.order, loading: true, error: null });
    try {
      const order = await read(from);
      if (!mine.isLive()) return null;
      publish({ order, loading: false, error: null });
      return order;
    } catch (error) {
      if (mine.isLive()) publish({ order: state.order, loading: false, error: formatError(error) });
      return null;
    }
  }

  return {
    load,
    sync(repoPath, prs) {
      if (!repoPath || prs.length === 0) {
        // Still nothing listed: an order the reader asked for meanwhile stays.
        if (repo === repoPath && signature === "") return;
        guard?.cancel();
        // Kept, so a Refresh still reads for a pull request opened without a list.
        repo = repoPath;
        signature = "";
        if (state !== NO_MERGE_ORDER) publish(NO_MERGE_ORDER);
        return;
      }
      const next = `${repoPath}|${prs.map((pr) => `${pr.number}:${pr.updated_at}`).join(",")}`;
      if (next === signature) return;
      // Another repository's order would put its numbers on these rows.
      if (repo !== repoPath && state.order) state = NO_MERGE_ORDER;
      repo = repoPath;
      signature = next;
      void load();
    },
    dispose() {
      guard?.cancel();
      repo = null;
    },
  };
}
