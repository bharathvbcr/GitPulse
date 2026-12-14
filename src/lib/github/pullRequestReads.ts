/**
 * The last pull-request list each repository's `cmd_github_context` returned,
 * whoever asked for it (Work's load, the Remote panel, the Policy panel).
 *
 * Row 2's glance shows the current branch's pull request from here, so it
 * costs no `gh` call of its own: a repository no panel has read shows no
 * chip. A read that failed, or whose pull-request listing failed, does not
 * replace the last good one; the chip names the time of the read it shows.
 */
import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { FleetMetrics, FleetPullRequest, FleetSnapshot } from "../fleet/types";
import type { GitHubContext, PullRequestInfo } from "./types";

export interface PullRequestRead {
  readonly prs: readonly PullRequestInfo[];
  /** When the read returned (epoch ms). */
  readonly at: number;
}

/** Repositories remembered at once; the oldest read is dropped past this. */
export const MAX_REMEMBERED_REPOSITORIES = 64;

const store = writable<ReadonlyMap<string, PullRequestRead>>(new Map());
/** Repositories whose local ledger has already been checked this session. */
const ledgerChecked = new Set<string>();

export const pullRequestReads: Readable<ReadonlyMap<string, PullRequestRead>> = { subscribe: store.subscribe };

function recordRead(repoPath: string, prs: readonly PullRequestInfo[], at: number, onlyIfNewer: boolean): boolean {
  if (!repoPath || !Number.isFinite(at)) return false;
  let updated = false;
  store.update((current) => {
    const existing = current.get(repoPath);
    if (onlyIfNewer && existing && existing.at >= at) return current;
    const next = new Map(current);
    // Re-inserted so the map's order is oldest read first.
    next.delete(repoPath);
    next.set(repoPath, { prs, at });
    while (next.size > MAX_REMEMBERED_REPOSITORIES) {
      const oldest = next.keys().next().value;
      if (oldest === undefined) break;
      next.delete(oldest);
    }
    updated = true;
    return next;
  });
  return updated;
}

export function notePullRequests(repoPath: string, context: GitHubContext, at: number = Date.now()): void {
  if (!repoPath || !context.available || context.error || context.prs_error) return;
  ledgerChecked.add(repoPath);
  recordRead(repoPath, context.pull_requests, at, false);
}

function cachedToPullRequestInfo(pr: FleetPullRequest): PullRequestInfo {
  return {
    number: pr.number,
    title: pr.title,
    state: pr.state,
    head_ref: pr.head_ref,
    base_ref: pr.base_ref,
    url: pr.url,
    is_draft: pr.is_draft,
    ci_status: pr.ci_status,
    created_at: "",
    updated_at: pr.updated_at,
    review_decision: pr.review_decision,
    first_review_at: "",
    is_cross_repository: false,
    head_owner: "",
  };
}

/**
 * Seeds `pullRequestReads` from a repository's persisted ledger metrics,
 * preserving the original `prs_at` timestamp so age labels remain honest.
 * Never overwrites a newer in-memory read, and ignores unscanned ledgers.
 */
export function hydratePullRequestsFromMetrics(metrics: FleetMetrics | null | undefined): boolean {
  if (!metrics || !metrics.repo_path || metrics.prs_open === null || !metrics.prs_at) return false;
  const at = Date.parse(metrics.prs_at);
  if (!Number.isFinite(at)) return false;
  ledgerChecked.add(metrics.repo_path);
  const prs = (metrics.prs ?? []).map(cachedToPullRequestInfo);
  return recordRead(metrics.repo_path, prs, at, true);
}

/** Hydrates `pullRequestReads` for every repository carrying a persisted PR snapshot. */
export function hydratePullRequestsFromSnapshot(snapshot: FleetSnapshot | null | undefined): void {
  if (!snapshot) return;
  for (const facet of snapshot.repos) {
    if (facet.metrics_ok) {
      ledgerChecked.add(facet.repo_path);
      if (facet.metrics) hydratePullRequestsFromMetrics(facet.metrics);
    }
  }
}

/**
 * Reads a single repository's local SQLite ledger via `cmd_fleet_snapshot` on
 * cold start (zero `gh` calls) and hydrates `pullRequestReads` if a snapshot
 * exists. Deduplicated per repository path so tab switching never re-reads.
 */
export async function hydratePullRequestsFromLedger(
  repoPath: string,
  invokeFn: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> = invoke,
): Promise<void> {
  if (!repoPath || ledgerChecked.has(repoPath) || get(pullRequestReads).has(repoPath)) return;
  ledgerChecked.add(repoPath);
  try {
    const snapshot = await invokeFn<FleetSnapshot>("cmd_fleet_snapshot", {
      repoPaths: [repoPath],
      windowDays: null,
    });
    hydratePullRequestsFromSnapshot(snapshot);
  } catch {
    // Best-effort local hydration; allow a later retry if the read threw.
    ledgerChecked.delete(repoPath);
  }
}

/** Test-only helper to clear the per-session ledger check cache. */
export function resetLedgerHydrationCache(): void {
  ledgerChecked.clear();
}
