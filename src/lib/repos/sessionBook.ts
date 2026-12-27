// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { HydrationFacet } from "./hydration";
import { createHydrateFlight } from "./hydrateFlight";

/**
 * Everything the repository store remembers about one open tab outside the
 * session record itself, and the one way to forget it.
 *
 * These maps are keyed by tab id or repository path and written by the
 * hydrate, poll, stats and mutation paths. Closing a tab used to remove them
 * by hand in each of three close routes, and the routes drifted: only
 * closeTab dropped `familyUnknown`, and no route dropped the rest, so a long
 * session that opened and closed many repositories grew them without bound.
 * `forget` is what every close route calls.
 */
export function createSessionBook(
  sameRepo: (a: string, b: string) => boolean,
  now: () => number = () => Date.now(),
) {
  /**
   * Tab ids whose family is unknown because no resolve has succeeded for them
   * yet (restored untrusted, or unreachable at restore). A resolve that
   * answered "no common directory" is an answer and is not listed. `hydrate`
   * asks again for these, once per hydrate: without it a family split at
   * restore stayed split until the app restarted.
   */
  const familyUnknown = new Set<string>();
  /**
   * Ordering token for snapshot fetches. `activateTab` starts a hydrate at
   * generation N; `refresh()` and watcher events start more at the SAME N
   * (refresh never bumps). Generation alone cannot order those, so the older
   * response could resolve last and overwrite fresher data. Only the
   * latest-started fetch may apply.
   */
  const snapshotRuns = new Map<string, number>();
  /** Per tab: the newest status poll. */
  const pollRuns = new Map<string, number>();
  /**
   * Per tab: how many status polls have applied their read. A snapshot read
   * that started before one of them holds statuses older than the poll's, so
   * it must not apply them (`hydrateFacet`).
   */
  const statusPollApplied = new Map<string, number>();
  /** Tabs whose branch stats are being read now. */
  const statsInflight = new Set<string>();
  /**
   * Per-repo deadline until which watcher events count as echoes of our own
   * just-landed mutation rather than external changes; see
   * WATCHER_ECHO_SUPPRESS_MS.
   */
  const mutationEchoUntil = new Map<string, number>();
  /**
   * Per tab: the one snapshot in flight and the one owed after it. Every
   * hydrate goes through it, so no caller can start a second beside a running
   * one (`hydrateFlight.ts`).
   */
  const hydrates = createHydrateFlight({ now });
  /** Per tab: everything asked of the snapshot not started yet, and the epoch that asked. */
  const owedFacets = new Map<string, { generation: number; facet: HydrationFacet }>();
  /** Per tab: when its last full snapshot landed, so an activation can tell a fresh one from a stale one. */
  const hydratedAt = new Map<string, number>();
  /**
   * Tabs that have completed a full (`"all"`) hydration, kept separate from
   * `session.hasHydrated` so background badge-only (`"status"`) hydration can
   * display dirty-file badges while `activateTab` still fetches branches and
   * metadata on demand.
   */
  const fullHydrated = new Set<string>();
  /**
   * Per tab: the tips (and the base they are measured against) of the last
   * branch-stats drain that finished cleanly. While the branch list still
   * has exactly these, a refresh has nothing to ask the backend about.
   */
  const statsDrained = new Map<string, { signature: string; comparedTo: string | null }>();

  return {
    familyUnknown,
    snapshotRuns,
    pollRuns,
    statusPollApplied,
    statsInflight,
    mutationEchoUntil,
    hydrates,
    owedFacets,
    hydratedAt,
    fullHydrated,
    statsDrained,
    /** Drop every record of a closed tab. An in-flight read that finds its run gone discards its result. */
    forget(id: string, path: string | null): void {
      familyUnknown.delete(id);
      snapshotRuns.delete(id);
      pollRuns.delete(id);
      statusPollApplied.delete(id);
      statsInflight.delete(id);
      hydrates.forget(id);
      owedFacets.delete(id);
      hydratedAt.delete(id);
      fullHydrated.delete(id);
      statsDrained.delete(id);
      if (path === null) return;
      for (const key of [...mutationEchoUntil.keys()]) if (sameRepo(key, path)) mutationEchoUntil.delete(key);
    },
    /**
     * Drop what is known about every session's loaded data, because the sessions
     * themselves were replaced by empty ones under the same ids (a workspace
     * restore). Left behind, `fullHydrated` vouched for branches the new session
     * never read. The ordering tokens stay: they only grow, which is what keeps a
     * read still in flight for the old session from matching the new one's.
     */
    forgetSnapshots(): void {
      familyUnknown.clear();
      hydratedAt.clear();
      fullHydrated.clear();
      statsDrained.clear();
    },
    /** How many records are held, for the tests and diagnostics that watch for growth. */
    size(): number {
      return (
        familyUnknown.size +
        snapshotRuns.size +
        pollRuns.size +
        statusPollApplied.size +
        statsInflight.size +
        mutationEchoUntil.size +
        hydrates.busy().length +
        owedFacets.size +
        hydratedAt.size +
        fullHydrated.size +
        statsDrained.size
      );
    },
  };
}
