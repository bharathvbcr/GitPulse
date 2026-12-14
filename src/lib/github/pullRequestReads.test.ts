import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import type { FleetMetrics, FleetSnapshot } from "../fleet/types";
import type { GitHubContext, PullRequestInfo } from "./types";
import {
  MAX_REMEMBERED_REPOSITORIES,
  hydratePullRequestsFromLedger,
  hydratePullRequestsFromMetrics,
  hydratePullRequestsFromSnapshot,
  notePullRequests,
  pullRequestReads,
  resetLedgerHydrationCache,
} from "./pullRequestReads";

const prs: PullRequestInfo[] = [{
  number: 7, title: "t", state: "OPEN", head_ref: "feat", base_ref: "main", url: "u", is_draft: false,
  ci_status: "success", created_at: "", updated_at: "", review_decision: "", first_review_at: "",
}];

function context(over: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true, owner: "o", repo: "r", workflow_runs: [], releases: [], cli_present: true, host: "github.com",
    html_url: "", pull_requests: prs, issues: [], issues_truncated: false, ...over,
  };
}

// The store is module state shared by every test here, so each test uses its
// own repository paths.
describe("pullRequestReads", () => {
  it("remembers the pull requests of a good read, with its time", () => {
    notePullRequests("/r/good", context(), 1000);
    expect(get(pullRequestReads).get("/r/good")).toEqual({ prs, at: 1000 });
  });

  it("does not record a read that failed, was unavailable or whose pull-request listing failed, and keeps the last good one", () => {
    notePullRequests("/r/keep", context(), 1000);
    notePullRequests("/r/keep", context({ error: "rate limited", pull_requests: [] }), 2000);
    notePullRequests("/r/keep", context({ prs_error: "parse", pull_requests: [] }), 3000);
    notePullRequests("/r/keep", context({ available: false, pull_requests: [] }), 4000);
    expect(get(pullRequestReads).get("/r/keep")?.at).toBe(1000);
    notePullRequests("/r/never", context({ error: "no gh" }), 1000);
    expect(get(pullRequestReads).has("/r/never")).toBe(false);
    notePullRequests("", context(), 1000);
    expect(get(pullRequestReads).has("")).toBe(false);
  });

  it("replaces an older read with a newer one", () => {
    notePullRequests("/r/new", context(), 1000);
    notePullRequests("/r/new", context({ pull_requests: [] }), 2000);
    expect(get(pullRequestReads).get("/r/new")).toEqual({ prs: [], at: 2000 });
  });

  it("is bounded: past the cap the least recently read repository is dropped", () => {
    notePullRequests("/r/bound-first", context(), 1);
    for (let i = 0; i < MAX_REMEMBERED_REPOSITORIES; i++) notePullRequests(`/r/bound-${i}`, context(), 2 + i);
    const reads = get(pullRequestReads);
    expect(reads.size).toBe(MAX_REMEMBERED_REPOSITORIES);
    expect(reads.has("/r/bound-first")).toBe(false);
    expect(reads.has(`/r/bound-${MAX_REMEMBERED_REPOSITORIES - 1}`)).toBe(true);
  });

  it("hydrates from persisted FleetMetrics preserving original prs_at and never regresses newer reads", () => {
    const stamp = "2026-12-13T09:00:00Z";
    const expectedAt = Date.parse(stamp);
    const metrics: FleetMetrics = {
      repo_path: "/r/hydrated",
      loc: null, loc_language: null, loc_truncated: false, loc_at: null,
      storage_bytes: null, storage_git_bytes: null, storage_reclaimable_bytes: null, storage_truncated: false, storage_at: null,
      vulns_critical: null, vulns_high: null, vulns_moderate: null, vulns_low: null, vulns_unknown: null, vulns_total: null, health_complete: false, health_at: null,
      coverage_pct: null, coverage_truncated: false, coverage_at: null,
      prs_open: 1, prs_failing: 1, prs_changes_requested: 0, prs_at: stamp,
      languages: [],
      prs: [{
        head_ref: "feat/cold-start",
        number: 55,
        title: "Cold start badge",
        state: "OPEN",
        base_ref: "main",
        url: "https://github.com/org/repo/pull/55",
        is_draft: false,
        ci_status: "failure",
        review_decision: "",
        updated_at: stamp,
      }],
      loc_prev: null, loc_prev_day: null, storage_prev_bytes: null, storage_prev_day: null,
      vulns_prev_total: null, vulns_prev_day: null, coverage_prev_pct: null, coverage_prev_day: null,
    };

    expect(hydratePullRequestsFromMetrics(metrics)).toBe(true);
    const entry = get(pullRequestReads).get("/r/hydrated");
    expect(entry?.at).toBe(expectedAt);
    expect(entry?.prs).toHaveLength(1);
    expect(entry?.prs[0]?.number).toBe(55);
    expect(entry?.prs[0]?.head_ref).toBe("feat/cold-start");

    // A newer live read is never overwritten by an older ledger snapshot.
    notePullRequests("/r/hydrated", context({ pull_requests: [] }), expectedAt + 60_000);
    expect(hydratePullRequestsFromMetrics(metrics)).toBe(false);
    expect(get(pullRequestReads).get("/r/hydrated")?.at).toBe(expectedAt + 60_000);

    // An unscanned repo (prs_open === null) does not seed pullRequestReads.
    expect(hydratePullRequestsFromMetrics({ ...metrics, repo_path: "/r/unscanned", prs_open: null, prs_at: null })).toBe(false);
    expect(get(pullRequestReads).has("/r/unscanned")).toBe(false);
  });

  it("hydrates once per repository from local ledger via cmd_fleet_snapshot without gh calls", async () => {
    resetLedgerHydrationCache();
    const stamp = "2026-12-13T08:00:00Z";
    const snapshot: FleetSnapshot = {
      requested: 1,
      scanned: 1,
      anchor_epoch: 0,
      truncated: false,
      duration_ms: 2,
      repos: [{
        repo_path: "/r/cold",
        ok: true,
        error: "",
        worktrees_ok: true,
        worktrees_error: "",
        worktrees: 1,
        agents: { ok: true, sessions: 0, kinds: [], truncated: false, live: { ok: true, sessions: 0, kinds: [], worktrees: [] } },
        last_commit_ok: true,
        last_commit_epoch: 0,
        commits_ok: true,
        commits_error: "",
        commits: null,
        metrics_ok: true,
        metrics_error: "",
        metrics: {
          repo_path: "/r/cold",
          loc: null, loc_language: null, loc_truncated: false, loc_at: null,
          storage_bytes: null, storage_git_bytes: null, storage_reclaimable_bytes: null, storage_truncated: false, storage_at: null,
          vulns_critical: null, vulns_high: null, vulns_moderate: null, vulns_low: null, vulns_unknown: null, vulns_total: null, health_complete: false, health_at: null,
          coverage_pct: null, coverage_truncated: false, coverage_at: null,
          prs_open: 1, prs_failing: 0, prs_changes_requested: 1, prs_at: stamp,
          languages: [],
          prs: [{
            head_ref: "feat/from-disk",
            number: 88,
            title: "Hydrated from SQLite",
            state: "OPEN",
            base_ref: "main",
            url: "https://github.com/org/repo/pull/88",
            is_draft: false,
            ci_status: "success",
            review_decision: "CHANGES_REQUESTED",
            updated_at: stamp,
          }],
          loc_prev: null, loc_prev_day: null, storage_prev_bytes: null, storage_prev_day: null,
          vulns_prev_total: null, vulns_prev_day: null, coverage_prev_pct: null, coverage_prev_day: null,
        },
      }],
    };
    const invokeMock = vi.fn(async (_cmd: string, _args?: Record<string, unknown>) => snapshot);
    const invokeFn = <T>(cmd: string, args?: Record<string, unknown>): Promise<T> =>
      invokeMock(cmd, args) as Promise<T>;

    await hydratePullRequestsFromLedger("/r/cold", invokeFn);
    await hydratePullRequestsFromLedger("/r/cold", invokeFn);

    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_fleet_snapshot", {
      repoPaths: ["/r/cold"],
      windowDays: null,
    });
    expect(get(pullRequestReads).get("/r/cold")?.at).toBe(Date.parse(stamp));
    expect(get(pullRequestReads).get("/r/cold")?.prs[0]?.number).toBe(88);

    // Direct snapshot hydration also works for recent repos.
    hydratePullRequestsFromSnapshot({
      ...snapshot,
      repos: [{
        ...snapshot.repos[0]!,
        repo_path: "/r/recent-snap",
        metrics: { ...snapshot.repos[0]!.metrics!, repo_path: "/r/recent-snap" },
      }],
    });
    expect(get(pullRequestReads).get("/r/recent-snap")?.prs[0]?.number).toBe(88);
  });
});
