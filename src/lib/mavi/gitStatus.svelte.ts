/**
 * Shared reactive Git / PR / CI status store for Mavi surfaces.
 *
 * - Reuses `pullRequestReads` (zero extra `gh` calls when Work or Remote already loaded PRs).
 * - Deduplicates `cmd_github_context` through `readGitHubContext` (`sharedGitHubContext`).
 * - Polls `cmd_github_runs` conservatively (30s) only for trusted repositories
 *   that currently have an `in_flight` workflow run on a watched Mavi thread.
 */
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { readGitHubContext } from "../ipc/githubContext";
import { notePullRequests, pullRequestReads, type PullRequestRead } from "../github/pullRequestReads";
import type { GitHubContext, GitHubRunsReport } from "../github/types";
import { isTauri } from "../platform";
import type { ThreadRecord } from "./threads";
import {
  applyRunsReport,
  classifyGitHubDegraded,
  selectThreadGitStatus,
  snapshotFromContext,
  threadRepoPath,
  type RepoGitHubSnapshot,
  type ThreadGitStatus,
} from "./gitStatus";

/** Minimum interval between `cmd_github_runs` refreshes for a repository with in-flight CI. */
export const IN_FLIGHT_POLL_MS = 30_000;
/** Minimum interval before re-reading a clean repository context automatically. */
const CONTEXT_RECHECK_MS = 60_000;

class MaviGitStatusStore {
  snapshots = $state<Record<string, RepoGitHubSnapshot>>({});
  #prReads = $state<ReadonlyMap<string, PullRequestRead>>(get(pullRequestReads));
  #inFlightContext = new Set<string>();
  #inFlightRuns = new Set<string>();
  #pollTimers = new Map<string, ReturnType<typeof setTimeout>>();

  constructor() {
    pullRequestReads.subscribe((value) => {
      this.#prReads = value;
    });
  }

  /** Ensures each local repository path has been read through `readGitHubContext`. */
  ensureRepos(repoPaths: Iterable<string>): void {
    if (!isTauri()) return;
    for (const raw of repoPaths) {
      const repoPath = raw.trim();
      if (!repoPath) continue;
      void this.#ensureRepo(repoPath);
    }
  }

  async refreshRepo(repoPath: string, options: { force?: boolean } = {}): Promise<void> {
    if (!isTauri() || !repoPath.trim()) return;
    await this.#fetchContext(repoPath.trim(), options.force === true);
  }

  /** Joins a thread's branch against cached PR reads and the repository's GitHub snapshot. */
  statusFor(
    record: Pick<ThreadRecord, "target" | "parentRepo" | "branch"> | null | undefined,
    fallbackBranch: string | null = null,
  ): ThreadGitStatus {
    const repoPath = threadRepoPath(record);
    const branch = record?.branch?.trim() || fallbackBranch?.trim() || null;
    const prRead = repoPath ? this.#prReads.get(repoPath) ?? null : null;
    const snapshot = repoPath ? this.snapshots[repoPath] ?? null : null;
    return selectThreadGitStatus({ repoPath, branch, prRead, snapshot });
  }

  async #ensureRepo(repoPath: string): Promise<void> {
    const existing = this.snapshots[repoPath];
    if (existing) {
      if (existing.loading) return;
      if (existing.degraded?.kind === "untrusted" || existing.degraded?.kind === "gh_missing") return;
      if (existing.updatedAt !== null && Date.now() - existing.updatedAt < CONTEXT_RECHECK_MS) return;
    }
    await this.#fetchContext(repoPath, false);
  }

  async #fetchContext(repoPath: string, force: boolean): Promise<void> {
    if (this.#inFlightContext.has(repoPath)) return;
    this.#inFlightContext.add(repoPath);
    const prev = this.snapshots[repoPath];
    this.snapshots[repoPath] = {
      repoPath,
      loading: true,
      prs: prev?.prs ?? [],
      runs: prev?.runs ?? [],
      prsChecked: prev?.prsChecked ?? false,
      runsChecked: prev?.runsChecked ?? false,
      degraded: prev?.degraded ?? null,
      updatedAt: prev?.updatedAt ?? null,
    };
    try {
      const ctx = await readGitHubContext<GitHubContext>(repoPath, { force });
      notePullRequests(repoPath, ctx);
      const next = snapshotFromContext(repoPath, ctx);
      this.snapshots[repoPath] = next;
      this.#scheduleRunsPoll(repoPath, next);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      this.snapshots[repoPath] = {
        repoPath,
        loading: false,
        prs: prev?.prs ?? [],
        runs: prev?.runs ?? [],
        prsChecked: prev?.prsChecked ?? false,
        runsChecked: false,
        degraded: classifyGitHubDegraded({ available: false, error: detail }),
        updatedAt: Date.now(),
      };
      this.#clearPoll(repoPath);
    } finally {
      this.#inFlightContext.delete(repoPath);
    }
  }

  async #pollRuns(repoPath: string): Promise<void> {
    if (!isTauri() || this.#inFlightRuns.has(repoPath)) return;
    const current = this.snapshots[repoPath];
    if (!current || current.degraded) return;
    this.#inFlightRuns.add(repoPath);
    try {
      const report = await invoke<GitHubRunsReport>("cmd_github_runs", { repoPath });
      const next = applyRunsReport(this.snapshots[repoPath], repoPath, report);
      this.snapshots[repoPath] = next;
      this.#scheduleRunsPoll(repoPath, next);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      const prev = this.snapshots[repoPath];
      this.snapshots[repoPath] = {
        repoPath,
        loading: false,
        prs: prev?.prs ?? [],
        runs: prev?.runs ?? [],
        prsChecked: prev?.prsChecked ?? false,
        runsChecked: false,
        degraded: classifyGitHubDegraded({ checked: false, error: detail }),
        updatedAt: Date.now(),
      };
      this.#clearPoll(repoPath);
    } finally {
      this.#inFlightRuns.delete(repoPath);
    }
  }

  #scheduleRunsPoll(repoPath: string, snapshot: RepoGitHubSnapshot): void {
    this.#clearPoll(repoPath);
    if (snapshot.degraded || !snapshot.runsChecked) return;
    const hasInFlight = snapshot.runs.some((run) => run.outcome === "in_flight");
    if (!hasInFlight) return;
    const timer = setTimeout(() => {
      this.#pollTimers.delete(repoPath);
      void this.#pollRuns(repoPath);
    }, IN_FLIGHT_POLL_MS);
    this.#pollTimers.set(repoPath, timer);
  }

  #clearPoll(repoPath: string): void {
    const existing = this.#pollTimers.get(repoPath);
    if (existing !== undefined) {
      clearTimeout(existing);
      this.#pollTimers.delete(repoPath);
    }
  }
}

export const maviGitStatus = new MaviGitStatusStore();
