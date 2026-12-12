import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";
import { createForgeRemoteListStore } from "../../forge/remoteListStore.svelte";
import type {
  ForgeIssue,
  ForgePipelineRun,
  ForgePullRequest,
  ForgeRepoRef,
} from "../../forge/client";

const GITLAB_REPO: ForgeRepoRef = {
  kind: "git_lab",
  host: "gitlab.com",
  owner: "acme/platform",
  name: "core",
  full_path: "acme/platform/core",
};

function makePr(number: number): ForgePullRequest {
  return {
    number,
    title: `feat: merge request ${number}`,
    state: "OPEN",
    head_ref: `feat/mr-${number}`,
    base_ref: "main",
    url: `https://gitlab.com/acme/platform/core/-/merge_requests/${number}`,
    is_draft: false,
    ci_status: "passed",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-02T00:00:00Z",
    author: "ada",
  };
}

function makeIssue(number: number): ForgeIssue {
  return {
    number,
    title: `Fix issue ${number}`,
    state: "OPEN",
    url: `https://gitlab.com/acme/platform/core/-/issues/${number}`,
    labels: ["bug", "p1"],
    updated_at: "2026-01-02T00:00:00Z",
    author: "grace",
  };
}

function makePipeline(id: number): ForgePipelineRun {
  return {
    id,
    name: `Pipeline #${id}`,
    status: "completed",
    conclusion: id % 2 === 0 ? "success" : "failure",
    branch: "main",
    sha: "deadbeef1234",
    url: `https://gitlab.com/acme/platform/core/-/pipelines/${id}`,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:05:00Z",
  };
}

describe("ForgeImportModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="forge-discover-btn"');
    expect(body).toContain('data-testid="forge-load-btn"');
    expect(body).toContain("GitLab");
    expect(body).toContain("Bitbucket");
  });

  it("renders Linear/Jira tracker controls when open on trackers tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
  });

  it("renders 5-row bounded MR list, exact upstream totals, preview toggle, Load more, and review note composer", async () => {
    const store = createForgeRemoteListStore({
      listPullRequests: vi.fn().mockResolvedValue({
        items: Array.from({ length: 8 }, (_, idx) => makePr(42 - idx)),
        total_count: 142,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      }),
      listIssues: vi.fn().mockResolvedValue({
        items: [makeIssue(1)],
        total_count: 64,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      }),
      listPipelines: vi.fn().mockResolvedValue({
        items: [makePipeline(210)],
        total_count: 210,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      }),
    });
    await store.selectRepo(GITLAB_REPO, "pull_requests");

    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", remoteListStore: store },
    });

    expect(body).toContain('data-testid="forge-context-view"');
    expect(body).toContain("Merge Requests (142)");
    expect(body).toContain("Showing 5 of 8 loaded (142 total)");
    expect(body).toContain("Page 1 loaded");
    // First 5 rows rendered, 6th row (!37) hidden by LIST_PREVIEW_ROWS
    expect(body).toContain("!42 feat: merge request 42");
    expect(body).toContain("!38 feat: merge request 38");
    expect(body).not.toContain("!37 feat: merge request 37");
    // Preview toggle & Load more controls present
    expect(body).toContain("Show all 8 loaded");
    expect(body).toContain('data-testid="forge-load-more-btn"');
    expect(body).toContain("Load next 30 (134 more)");
    // Review note composer present on MRs tab
    expect(body).toContain("Post review note on Merge Request");
    expect(body).toContain('data-testid="forge-post-note-btn"');
  });

  it("renders Issues and Pipelines tabs with per-section error isolation and Retry", async () => {
    const store = createForgeRemoteListStore({
      listPullRequests: vi.fn().mockResolvedValue({
        items: [makePr(12)],
        total_count: 12,
        has_more: false,
        next_cursor: null,
        truncated: false,
      }),
      listIssues: vi
        .fn()
        .mockRejectedValue(new Error("Bitbucket API returned HTTP 404 for acme/web")),
      listPipelines: vi.fn().mockResolvedValue({
        items: [makePipeline(99), makePipeline(98)],
        total_count: 210,
        has_more: true,
        next_cursor: "2",
        truncated: true,
      }),
    });

    await store.selectRepo(
      {
        kind: "bitbucket",
        host: "bitbucket.org",
        owner: "acme",
        name: "web",
        full_path: "acme/web",
      },
      "pull_requests",
    );
    await store.setActiveTab("issues");

    const issuesRender = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", remoteListStore: store },
    });
    expect(issuesRender.body).toContain("Pull Requests (12)");
    expect(issuesRender.body).toContain('data-testid="forge-section-error"');
    expect(issuesRender.body).toContain("HTTP 404");
    expect(issuesRender.body).toContain('data-testid="forge-section-retry-btn"');
    // Review note composer is only shown on the MRs/PRs tab
    expect(issuesRender.body).not.toContain('data-testid="forge-post-note-btn"');

    // Switch to Pipelines tab — healthy and paginated
    await store.setActiveTab("pipelines");
    const pipesRender = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", remoteListStore: store },
    });
    expect(pipesRender.body).toContain("Pipelines (210)");
    expect(pipesRender.body).toContain('data-testid="forge-pipeline-list"');
    expect(pipesRender.body).toContain("Pipeline #99");
    expect(pipesRender.body).toContain('data-testid="forge-load-more-btn"');
  });
});
