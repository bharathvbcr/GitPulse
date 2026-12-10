/**
 * Read-only branch, PR, and CI status projection for Mavi threads.
 *
 * Never triggers automatic background `cmd_github_context` polling per thread.
 * Instead, it reads from:
 *   1. `pullRequestReads` (already populated by Work / GitHub panels for free), and
 *   2. An explicit per-repository cache updated only when the user clicks a
 *      manual refresh action, which goes through `readGitHubContext` (sharing
 *      one in-flight / fresh read per parent repository via `sharedGitHubContext`).
 */
import { writable, type Readable } from "svelte/store";
import { notePullRequests, type PullRequestRead } from "../github/pullRequestReads";
import { asRunOutcome, type GitHubContext, type PullRequestInfo, type RunOutcome, type WorkflowRunInfo } from "../github/types";
import { readGitHubContext } from "../ipc/githubContext";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { branchPullRequest } from "../ui/viewBarGlance";
import type { ThreadRecord } from "./threads";

/** Cached GitHub reads older than this are marked stale (still shown with a refresh action). */
export const MAVI_GITHUB_STALE_MS = 5 * 60_000;

export type MaviCiState = RunOutcome | "none";
export type MaviGitCacheState = "fresh" | "stale" | "unavailable" | "error" | "loading";
export type MaviBadgeTone = "ok" | "danger" | "warn" | "neutral";

export interface MaviGitHubRepoEntry {
  readonly runs: readonly WorkflowRunInfo[];
  readonly prs: readonly PullRequestInfo[];
  /** Epoch ms of the last successful read, or null if no successful read yet. */
  readonly at: number | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly available: boolean;
}

export interface ThreadGitStatus {
  /** Recorded branch name from `record.worktree.branch`, if any. */
  readonly branch: string | null;
  /** Parent repository path used to key cached GitHub reads. */
  readonly parentRepo: string | null;
  /** Matching open pull request for this branch, if cached. */
  readonly pr: PullRequestInfo | null;
  /** Latest CI outcome for this branch (from workflow runs or PR `ci_status`). */
  readonly ci: MaviCiState | null;
  /** Short badge label for CI outcome, or null when no CI status is known. */
  readonly ciLabel: string | null;
  /** Semantic tone for the CI badge. */
  readonly ciTone: MaviBadgeTone;
  /** Explicit cache freshness / availability state. */
  readonly cacheState: MaviGitCacheState;
  /** Epoch ms when the displayed GitHub read was taken, if any. */
  readonly readAt: number | null;
  /** Last error message from a manual refresh, if any. */
  readonly error: string | null;
}

const cacheStore = writable<ReadonlyMap<string, MaviGitHubRepoEntry>>(new Map());

/** Reactive cache of manually refreshed GitHub contexts keyed by parent repository path. */
export const maviGitHubCache: Readable<ReadonlyMap<string, MaviGitHubRepoEntry>> = {
  subscribe: cacheStore.subscribe,
};

function findByRepo<T>(map: ReadonlyMap<string, T>, repoPath: string): T | undefined {
  const exact = map.get(repoPath);
  if (exact !== undefined) return exact;
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  for (const [key, value] of map) {
    if (sameRepo(key, repoPath, opts)) return value;
  }
  return undefined;
}

function latestRunForBranch(runs: readonly WorkflowRunInfo[], branch: string): WorkflowRunInfo | null {
  let latest: WorkflowRunInfo | null = null;
  let latestTs = -1;
  for (const run of runs) {
    if (run.head_branch !== branch) continue;
    const rawTs = run.updated_at || run.created_at;
    const ts = rawTs ? Date.parse(rawTs) : 0;
    const score = Number.isFinite(ts) ? ts : 0;
    if (!latest || score > latestTs) {
      latest = run;
      latestTs = score;
    }
  }
  return latest;
}

function ciFromPrStatus(status: string): MaviCiState {
  switch (status.toLowerCase()) {
    case "success":
      return "passed";
    case "failure":
      return "failed";
    case "pending":
      return "in_flight";
    case "none":
      return "none";
    default:
      return "unknown";
  }
}

const CI_META: Record<MaviCiState, { label: string; tone: MaviBadgeTone }> = {
  passed: { label: "CI passed", tone: "ok" },
  failed: { label: "CI failed", tone: "danger" },
  in_flight: { label: "CI running", tone: "warn" },
  needs_person: { label: "CI approval", tone: "warn" },
  cancelled: { label: "CI cancelled", tone: "neutral" },
  none: { label: "No CI", tone: "neutral" },
  unknown: { label: "CI unknown", tone: "neutral" },
};

/**
 * Pure projection of a thread's branch, PR, and CI badges from cached GitHub reads.
 *
 * Uses `record.worktree.branch` and `record.worktree.parentRepo` (falling back to
 * `record.target.root` for local threads if a branch was recorded).
 */
export function projectThreadGitStatus(
  record: Pick<ThreadRecord, "target" | "worktree"> | null | undefined,
  prReads: ReadonlyMap<string, PullRequestRead>,
  ghCache: ReadonlyMap<string, MaviGitHubRepoEntry>,
  now: number = Date.now(),
): ThreadGitStatus {
  const branch = record?.worktree?.branch ?? null;
  const parentRepo =
    record?.worktree?.parentRepo ?? (record?.target.kind === "local" ? record.target.root : null);

  if (!branch || !parentRepo) {
    return {
      branch,
      parentRepo,
      pr: null,
      ci: null,
      ciLabel: null,
      ciTone: "neutral",
      cacheState: "unavailable",
      readAt: null,
      error: null,
    };
  }

  const prRead = findByRepo(prReads, parentRepo);
  const ghEntry = findByRepo(ghCache, parentRepo);

  // Pick the newest available PR list between `pullRequestReads` and `ghCache`.
  const prReadAt = prRead?.at ?? null;
  const ghReadAt = ghEntry?.at ?? null;
  const readAt =
    prReadAt !== null && ghReadAt !== null
      ? Math.max(prReadAt, ghReadAt)
      : (prReadAt ?? ghReadAt);

  const prs: readonly PullRequestInfo[] =
    ghEntry && ghEntry.at !== null && (prReadAt === null || ghEntry.at >= prReadAt)
      ? ghEntry.prs
      : (prRead?.prs ?? []);

  const pr = branchPullRequest(prs, branch);
  const latestRun = ghEntry && ghEntry.runs.length > 0 ? latestRunForBranch(ghEntry.runs, branch) : null;

  let ci: MaviCiState | null = null;
  if (latestRun) {
    ci = asRunOutcome(latestRun.outcome);
  } else if (pr) {
    ci = ciFromPrStatus(pr.ci_status);
  }

  const meta = ci ? CI_META[ci] : null;

  let cacheState: MaviGitCacheState;
  if (ghEntry?.loading) {
    cacheState = "loading";
  } else if (readAt === null) {
    cacheState = ghEntry?.error || (ghEntry && !ghEntry.available) ? "error" : "unavailable";
  } else if (now - readAt > MAVI_GITHUB_STALE_MS) {
    cacheState = "stale";
  } else {
    cacheState = "fresh";
  }

  return {
    branch,
    parentRepo,
    pr,
    ci,
    ciLabel: meta?.label ?? null,
    ciTone: meta?.tone ?? "neutral",
    cacheState,
    readAt,
    error: ghEntry?.error ?? null,
  };
}

/**
 * Manually refreshes GitHub context for `repoPath` through the shared read
 * (`sharedGitHubContext`) and updates both `maviGitHubCache` and `pullRequestReads`.
 *
 * Call this only from explicit user actions (e.g. a refresh button), never from
 * automatic timers or per-thread mount effects.
 */
export async function refreshMaviGitHubContext(
  repoPath: string,
  options: { force?: boolean; read?: typeof readGitHubContext<GitHubContext>; now?: () => number } = {},
): Promise<void> {
  const key = repoPath.trim();
  if (!key) return;
  const readFn = options.read ?? readGitHubContext<GitHubContext>;
  const nowFn = options.now ?? Date.now;

  cacheStore.update((current) => {
    const next = new Map(current);
    const prev = next.get(key);
    next.set(key, {
      runs: prev?.runs ?? [],
      prs: prev?.prs ?? [],
      at: prev?.at ?? null,
      loading: true,
      error: null,
      available: prev?.available ?? true,
    });
    return next;
  });

  try {
    const ctx = await readFn(key, { force: options.force ?? false });
    const at = nowFn();
    notePullRequests(key, ctx, at);
    const errText = ctx.error || ctx.prs_error || ctx.runs_error || (!ctx.available ? "GitHub context unavailable" : null);
    cacheStore.update((current) => {
      const next = new Map(current);
      const prev = next.get(key);
      const usable = ctx.available && !ctx.error;
      next.set(key, {
        runs: usable && !ctx.runs_error ? ctx.workflow_runs : (prev?.runs ?? []),
        prs: usable && !ctx.prs_error ? ctx.pull_requests : (prev?.prs ?? []),
        at: usable ? at : (prev?.at ?? null),
        loading: false,
        error: errText,
        available: ctx.available,
      });
      return next;
    });
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    cacheStore.update((current) => {
      const next = new Map(current);
      const prev = next.get(key);
      next.set(key, {
        runs: prev?.runs ?? [],
        prs: prev?.prs ?? [],
        at: prev?.at ?? null,
        loading: false,
        error: message,
        available: prev?.available ?? false,
      });
      return next;
    });
  }
}

/** Test-only reset for `maviGitHubCache`. */
export function resetMaviGitHubCache(): void {
  cacheStore.set(new Map());
}
