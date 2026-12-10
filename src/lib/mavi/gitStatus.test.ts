import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { notePullRequests, pullRequestReads } from "../github/pullRequestReads";
import type { GitHubContext, PullRequestInfo, WorkflowRunInfo } from "../github/types";
import {
  MAVI_GITHUB_STALE_MS,
  maviGitHubCache,
  projectThreadGitStatus,
  refreshMaviGitHubContext,
  resetMaviGitHubCache,
} from "./gitStatus";
import type { ThreadRecord } from "./threads";

function pr(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 42,
    title: "Fix worktree cleanup",
    state: "OPEN",
    head_ref: "mavi/fix-cleanup",
    base_ref: "main",
    url: "https://github.com/org/repo/pull/42",
    is_draft: false,
    ci_status: "success",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T01:00:00Z",
    review_decision: "",
    first_review_at: "",
    ...overrides,
  };
}

function run(overrides: Partial<WorkflowRunInfo> = {}): WorkflowRunInfo {
  return {
    outcome: "failed",
    id: 101,
    name: "CI",
    title: "CI",
    status: "completed",
    conclusion: "failure",
    head_branch: "mavi/fix-cleanup",
    url: "https://github.com/org/repo/actions/runs/101",
    created_at: "2026-01-01T02:00:00Z",
    started_at: "2026-01-01T02:00:10Z",
    updated_at: "2026-01-01T02:05:00Z",
    head_sha: "abc123",
    event: "pull_request",
    ...overrides,
  };
}

function ghContext(overrides: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true,
    cli_present: true,
    owner: "org",
    repo: "repo",
    host: "github.com",
    html_url: "https://github.com/org/repo",
    pull_requests: [pr()],
    workflow_runs: [run()],
    releases: [],
    issues: [],
    issues_truncated: false,
    ...overrides,
  };
}

function threadWithWorktree(branch = "mavi/fix-cleanup", parentRepo = "/code/repo"): Pick<ThreadRecord, "target" | "worktree"> {
  return {
    target: { kind: "local", root: "/code/repo.wt-fix-cleanup" },
    worktree: {
      parentRepo,
      worktreePath: "/code/repo.wt-fix-cleanup",
      branch,
      ownedByMavi: true,
    },
  };
}

describe("projectThreadGitStatus", () => {
  beforeEach(() => {
    resetMaviGitHubCache();
  });

  it("returns unavailable when no cached read exists for parentRepo", () => {
    const status = projectThreadGitStatus(
      threadWithWorktree("mavi/no-cache", "/code/unseen"),
      new Map(),
      new Map(),
      10_000,
    );
    expect(status.branch).toBe("mavi/no-cache");
    expect(status.pr).toBeNull();
    expect(status.ci).toBeNull();
    expect(status.cacheState).toBe("unavailable");
  });

  it("matches record.worktree.branch against pullRequestReads and reports fresh vs stale", () => {
    const prReads = new Map([["/code/repo", { prs: [pr({ number: 77, ci_status: "pending" })], at: 1_000 }]]);
    const fresh = projectThreadGitStatus(threadWithWorktree(), prReads, new Map(), 1_000 + 60_000);
    expect(fresh.pr?.number).toBe(77);
    expect(fresh.ci).toBe("in_flight");
    expect(fresh.ciLabel).toBe("CI running");
    expect(fresh.ciTone).toBe("warn");
    expect(fresh.cacheState).toBe("fresh");

    const stale = projectThreadGitStatus(
      threadWithWorktree(),
      prReads,
      new Map(),
      1_000 + MAVI_GITHUB_STALE_MS + 1,
    );
    expect(stale.pr?.number).toBe(77);
    expect(stale.cacheState).toBe("stale");
  });

  it("prefers latest workflow run outcome for the branch over PR ci_status", () => {
    const ghCache = new Map([
      [
        "/code/repo",
        {
          runs: [
            run({ id: 1, outcome: "passed", updated_at: "2026-01-01T01:00:00Z" }),
            run({ id: 2, outcome: "failed", updated_at: "2026-01-01T03:00:00Z" }),
          ],
          prs: [pr({ ci_status: "success" })],
          at: 5_000,
          loading: false,
          error: null,
          available: true,
        },
      ],
    ]);
    const status = projectThreadGitStatus(threadWithWorktree(), new Map(), ghCache, 6_000);
    expect(status.pr?.number).toBe(42);
    expect(status.ci).toBe("failed");
    expect(status.ciLabel).toBe("CI failed");
    expect(status.ciTone).toBe("danger");
    expect(status.cacheState).toBe("fresh");
  });

  it("updates both maviGitHubCache and pullRequestReads on manual refresh", async () => {
    const read = vi.fn(async () => ghContext({ pull_requests: [pr({ number: 88 })], workflow_runs: [run({ outcome: "passed" })] }));
    await refreshMaviGitHubContext("/code/manual", { read, now: () => 20_000 });
    expect(read).toHaveBeenCalledTimes(1);
    expect(read).toHaveBeenCalledWith("/code/manual", { force: false });
    expect(get(pullRequestReads).get("/code/manual")?.prs[0]?.number).toBe(88);

    const status = projectThreadGitStatus(
      threadWithWorktree("mavi/fix-cleanup", "/code/manual"),
      get(pullRequestReads),
      get(maviGitHubCache),
      21_000,
    );
    expect(status.pr?.number).toBe(88);
    expect(status.ci).toBe("passed");
    expect(status.ciLabel).toBe("CI passed");
    expect(status.cacheState).toBe("fresh");
  });

  it("surfaces explicit error state when manual refresh fails without prior cache", async () => {
    const read = vi.fn(async () => {
      throw new Error("gh auth required");
    });
    await refreshMaviGitHubContext("/code/err-repo", { read, now: () => 30_000 });
    const status = projectThreadGitStatus(
      threadWithWorktree("mavi/fix-cleanup", "/code/err-repo"),
      new Map(),
      get(maviGitHubCache),
      31_000,
    );
    expect(status.cacheState).toBe("error");
    expect(status.error).toContain("gh auth required");
  });

  it("reads from notePullRequests populated by other panels without calling readGitHubContext", () => {
    notePullRequests("/code/from-work", ghContext({ pull_requests: [pr({ number: 99, ci_status: "success" })] }), 50_000);
    const status = projectThreadGitStatus(
      threadWithWorktree("mavi/fix-cleanup", "/code/from-work"),
      get(pullRequestReads),
      get(maviGitHubCache),
      51_000,
    );
    expect(status.pr?.number).toBe(99);
    expect(status.ci).toBe("passed");
    expect(status.cacheState).toBe("fresh");
  });
});
