import { describe, expect, it } from "vitest";
import {
  applyGitHubSectionPage,
  applyWorkflowsPage,
  formatSectionBadge,
  formatSectionSummary,
  mergeUniqueByKey,
} from "./pagination";
import type { GitHubContext, GitHubSectionPage, WorkflowsReport } from "./types";

function makeContext(): GitHubContext {
  return {
    available: true,
    cli_present: true,
    host: "github.com",
    owner: "acme",
    repo: "waylode",
    html_url: "https://github.com/acme/waylode",
    pull_requests: [
      {
        number: 1,
        title: "PR 1",
        state: "OPEN",
        head_ref: "feat/1",
        base_ref: "main",
        url: "https://github.com/acme/waylode/pull/1",
        is_draft: false,
        ci_status: "success",
        created_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:00:00Z",
        review_decision: "",
        first_review_at: "",
      },
    ],
    prs_truncated: true,
    prs_total: 42,
    prs_next_cursor: "2",
    issues: [
      {
        number: 10,
        title: "Issue 10",
        state: "OPEN",
        labels: [],
        url: "https://github.com/acme/waylode/issues/10",
        created_at: "2026-01-01T00:00:00Z",
      },
    ],
    issues_truncated: true,
    issues_next_cursor: "2",
    workflow_runs: [
      {
        outcome: "passed",
        id: 100,
        name: "CI",
        title: "Run 100",
        status: "completed",
        conclusion: "success",
        head_branch: "main",
        url: "https://github.com/acme/waylode/actions/runs/100",
        created_at: "2026-01-01T00:00:00Z",
        started_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:01:00Z",
        head_sha: "abc",
        event: "push",
      },
    ],
    runs_truncated: true,
    runs_total: 120,
    runs_next_cursor: "2",
    releases: [
      {
        tag_name: "v1.0.0",
        name: "v1.0.0",
        is_draft: false,
        is_prerelease: false,
        published_at: "2026-01-01T00:00:00Z",
        url: "https://github.com/acme/waylode/releases/tag/v1.0.0",
      },
    ],
    releases_truncated: true,
    releases_next_cursor: "2",
  };
}

function emptyPage(section: string): GitHubSectionPage {
  return {
    section,
    truncated: false,
  };
}

describe("github pagination helpers", () => {
  it("formats section badges and summaries with true totals and truncation fallback", () => {
    expect(formatSectionBadge(30, true, 85)).toBe("30/85");
    expect(formatSectionBadge(30, true, null)).toBe("30+");
    expect(formatSectionBadge(12, false, 12)).toBe("12");

    expect(formatSectionSummary(30, true, 85)).toBe("Showing 30 of 85");
    expect(formatSectionSummary(30, true, null)).toBe("Showing 30+");
    expect(formatSectionSummary(12, false, 12)).toBeNull();
  });

  it("deduplicates appended items while preserving existing order", () => {
    const merged = mergeUniqueByKey(
      [{ id: 1 }, { id: 2 }],
      [{ id: 2 }, { id: 3 }],
      (item) => item.id,
    );
    expect(merged.map((i) => i.id)).toEqual([1, 2, 3]);
  });

  it("merges pull_requests, issues, workflow_runs, and releases section pages", () => {
    let ctx = makeContext();

    ctx = applyGitHubSectionPage(ctx, {
      ...emptyPage("pull_requests"),
      pull_requests: [
        ctx.pull_requests[0],
        { ...ctx.pull_requests[0], number: 2, title: "PR 2" },
      ],
      truncated: false,
      total_count: 2,
    });
    expect(ctx.pull_requests.map((p) => p.number)).toEqual([1, 2]);
    expect(ctx.prs_truncated).toBe(false);
    expect(ctx.prs_total).toBe(2);
    expect(ctx.prs_next_cursor).toBeUndefined();

    ctx = applyGitHubSectionPage(ctx, {
      ...emptyPage("issues"),
      issues: [{ ...ctx.issues[0], number: 11, title: "Issue 11" }],
      truncated: true,
      total_count: 55,
      next_cursor: "3",
    });
    expect(ctx.issues.map((i) => i.number)).toEqual([10, 11]);
    expect(ctx.issues_truncated).toBe(true);
    expect(ctx.issues_total).toBe(55);
    expect(ctx.issues_next_cursor).toBe("3");

    ctx = applyGitHubSectionPage(ctx, {
      ...emptyPage("workflow_runs"),
      workflow_runs: [{ ...ctx.workflow_runs[0], id: 101 }],
      truncated: false,
      total_count: 120,
    });
    expect(ctx.workflow_runs.map((r) => r.id)).toEqual([100, 101]);
    expect(ctx.runs_truncated).toBe(false);
    expect(ctx.runs_total).toBe(120);

    ctx = applyGitHubSectionPage(ctx, {
      ...emptyPage("releases"),
      releases: [{ ...ctx.releases[0], tag_name: "v1.1.0" }],
      truncated: false,
    });
    expect(ctx.releases.map((r) => r.tag_name)).toEqual(["v1.0.0", "v1.1.0"]);
    expect(ctx.releases_truncated).toBe(false);
  });

  it("merges workflows pages onto WorkflowsReport", () => {
    const report: WorkflowsReport = {
      available: true,
      cli_present: true,
      workflows: [{ id: 1, path: ".github/workflows/ci.yml", name: "CI", state: "active" }],
      truncated: true,
      total_count: 45,
      next_cursor: "2",
      error: null,
    };
    const next = applyWorkflowsPage(report, {
      ...emptyPage("workflows"),
      workflows: [
        { id: 1, path: ".github/workflows/ci.yml", name: "CI", state: "active" },
        { id: 2, path: ".github/workflows/release.yml", name: "Release", state: "active" },
      ],
      truncated: false,
      total_count: 45,
    });
    expect(next.workflows.map((w) => w.id)).toEqual([1, 2]);
    expect(next.truncated).toBe(false);
    expect(next.total_count).toBe(45);
    expect(next.next_cursor).toBeUndefined();
  });
});
