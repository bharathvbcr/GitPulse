import { describe, expect, it } from "vitest";
import type { GitHubContext, GitHubRunsReport, PullRequestInfo, WorkflowRunInfo } from "../github/types";
import {
  applyRunsReport,
  ciOutcomeDisplay,
  classifyGitHubDegraded,
  selectThreadGitStatus,
  snapshotFromContext,
  threadRepoPath,
} from "./gitStatus";

function makePr(extra: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 42,
    title: "Unify Mavi worktree lifecycle",
    state: "OPEN",
    head_ref: "mavi/worktree-hooks-a1b2",
    base_ref: "main",
    url: "https://github.com/acme/app/pull/42",
    is_draft: false,
    ci_status: "SUCCESS",
    created_at: "2026-12-10T01:00:00Z",
    updated_at: "2026-12-10T02:00:00Z",
    review_decision: "",
    first_review_at: "",
    ...extra,
  };
}

function makeRun(extra: Partial<WorkflowRunInfo> = {}): WorkflowRunInfo {
  return {
    outcome: "passed",
    id: 100,
    name: "CI",
    title: "CI run",
    status: "completed",
    conclusion: "success",
    head_branch: "mavi/worktree-hooks-a1b2",
    url: "https://github.com/acme/app/actions/runs/100",
    created_at: "2026-12-10T01:00:00Z",
    started_at: "2026-12-10T01:01:00Z",
    updated_at: "2026-12-10T01:05:00Z",
    head_sha: "a".repeat(40),
    event: "push",
    ...extra,
  };
}

function makeContext(extra: Partial<GitHubContext> = {}): GitHubContext {
  return {
    available: true,
    cli_present: true,
    host: "github.com",
    owner: "acme",
    repo: "app",
    html_url: "https://github.com/acme/app",
    pull_requests: [makePr()],
    workflow_runs: [makeRun()],
    issues: [],
    issues_truncated: false,
    releases: [],
    error: null,
    prs_error: null,
    runs_error: null,
    ...extra,
  };
}

describe("threadRepoPath", () => {
  it("prefers parentRepo for Mavi-owned worktrees and returns null for SSH", () => {
    expect(
      threadRepoPath({
        target: { kind: "local", root: "/code/app.wt-fix" },
        parentRepo: "/code/app",
      }),
    ).toBe("/code/app");
    expect(threadRepoPath({ target: { kind: "local", root: "/code/app" } })).toBe("/code/app");
    expect(threadRepoPath({ target: { kind: "ssh", host: "devbox", dir: "~/app" } })).toBeNull();
  });
});

describe("classifyGitHubDegraded", () => {
  it("surfaces untrusted, missing gh, rate-limited, and generic errors honestly", () => {
    expect(
      classifyGitHubDegraded({ available: false, error: "Repository is not trusted; trust gate refused gh" }),
    ).toMatchObject({ kind: "untrusted", label: "Untrusted repository" });

    expect(classifyGitHubDegraded({ available: false, cli_present: false, error: "gh not found" })).toMatchObject({
      kind: "gh_missing",
      label: "gh unavailable",
    });

    expect(classifyGitHubDegraded({ available: false, error: "API rate limit exceeded" })).toMatchObject({
      kind: "rate_limited",
      label: "GitHub rate limited",
    });

    expect(classifyGitHubDegraded({ available: false, error: "network timeout" })).toMatchObject({
      kind: "error",
      label: "GitHub unavailable",
    });

    expect(classifyGitHubDegraded({ available: true, checked: true, cli_present: true })).toBeNull();
  });
});

describe("selectThreadGitStatus", () => {
  it("joins branch against PRs and all five CI outcomes", () => {
    const outcomes = ["in_flight", "passed", "failed", "cancelled", "needs_person"] as const;
    for (const outcome of outcomes) {
      expect(ciOutcomeDisplay(outcome)).not.toBeNull();
      const snapshot = snapshotFromContext(
        "/code/app",
        makeContext({
          pull_requests: [makePr({ number: 77, head_ref: "mavi/fix-1" })],
          workflow_runs: [makeRun({ head_branch: "mavi/fix-1", outcome })],
        }),
        1000,
      );
      const status = selectThreadGitStatus({
        repoPath: "/code/app",
        branch: "mavi/fix-1",
        snapshot,
      });
      expect(status.branch).toBe("mavi/fix-1");
      expect(status.pr?.number).toBe(77);
      expect(status.ci?.outcome).toBe(outcome);
      expect(status.degraded).toBeNull();
    }
  });

  it("reuses pullRequestReads when no full snapshot has arrived yet", () => {
    const status = selectThreadGitStatus({
      repoPath: "/code/app",
      branch: "mavi/worktree-hooks-a1b2",
      prRead: { prs: [makePr({ number: 88 })], at: 500 },
      snapshot: null,
    });
    expect(status.pr?.number).toBe(88);
    expect(status.ci).toBeNull();
    expect(status.degraded).toBeNull();
  });

  it("surfaces degraded state instead of hiding failures as no PR / no CI", () => {
    const untrusted = snapshotFromContext(
      "/code/app",
      makeContext({
        available: false,
        pull_requests: [],
        workflow_runs: [],
        error: "Repository is not trusted",
      }),
    );
    const status = selectThreadGitStatus({
      repoPath: "/code/app",
      branch: "mavi/worktree-hooks-a1b2",
      snapshot: untrusted,
    });
    expect(status.pr).toBeNull();
    expect(status.ci).toBeNull();
    expect(status.degraded?.kind).toBe("untrusted");
  });

  it("updates CI runs via applyRunsReport and surfaces unchecked reports as degraded", () => {
    const initial = snapshotFromContext(
      "/code/app",
      makeContext({ workflow_runs: [makeRun({ id: 10, outcome: "in_flight" })] }),
      1000,
    );
    const settledReport: GitHubRunsReport = {
      available: true,
      checked: true,
      cli_present: true,
      owner: "acme",
      repo: "app",
      runs: [makeRun({ id: 10, outcome: "failed", conclusion: "failure" })],
      truncated: false,
      error: null,
      went_red: [],
    };
    const updated = applyRunsReport(initial, "/code/app", settledReport, 2000);
    expect(selectThreadGitStatus({ repoPath: "/code/app", branch: "mavi/worktree-hooks-a1b2", snapshot: updated }).ci?.outcome).toBe("failed");

    const unchecked: GitHubRunsReport = {
      available: false,
      checked: false,
      cli_present: false,
      owner: "",
      repo: "",
      runs: [],
      truncated: false,
      error: "gh not found",
      went_red: [],
    };
    const degraded = applyRunsReport(updated, "/code/app", unchecked, 3000);
    expect(degraded.degraded?.kind).toBe("gh_missing");
  });
});
