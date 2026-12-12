import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";
import type { GitHubContext, PullRequestInfo } from "../../github/types";
import { mergeForgePageIntoContext } from "../../forge/client";
import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";

function makePr(number: number): PullRequestInfo {
  return {
    number,
    title: `MR #${number}`,
    state: "OPEN",
    head_ref: `feat/mr-${number}`,
    base_ref: "main",
    url: `https://gitlab.com/acme/platform/core/-/merge_requests/${number}`,
    is_draft: false,
    ci_status: "passed",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-02T00:00:00Z",
    review_decision: "",
    first_review_at: "",
  };
}

function makeTruncatedContext(): GitHubContext {
  const prs = Array.from({ length: 30 }, (_, idx) => makePr(42 - idx));
  return {
    available: true,
    cli_present: true,
    host: "gitlab.com",
    owner: "acme/platform",
    repo: "core",
    html_url: "https://gitlab.com/acme/platform/core",
    pull_requests: prs,
    prs_truncated: true,
    prs_total: 142,
    prs_next_cursor: "2",
    issues: Array.from({ length: 30 }, (_, idx) => ({
      number: idx + 1,
      title: `Issue #${idx + 1}`,
      state: "OPEN",
      url: `https://gitlab.com/acme/platform/core/-/issues/${idx + 1}`,
      labels: [],
      updated_at: "2026-01-02T00:00:00Z",
      author: "ada",
    })),
    issues_truncated: true,
    issues_total: 64,
    issues_next_cursor: "2",
    workflow_runs: Array.from({ length: 20 }, (_, idx) => ({
      outcome: "passed",
      id: 100 + idx,
      name: `Pipeline #${100 + idx}`,
      title: `Pipeline #${100 + idx}`,
      status: "completed",
      conclusion: "success",
      head_branch: "main",
      url: `https://gitlab.com/acme/platform/core/-/pipelines/${100 + idx}`,
      created_at: "2026-01-01T00:00:00Z",
      started_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:05:00Z",
      head_sha: "abcdef1",
      event: "",
    })),
    runs_truncated: true,
    runs_total: 210,
    runs_next_cursor: "2",
    releases: [],
    warnings: [],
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

  it("bounds initial MR rendering to 5 rows, shows true totals, ListPreviewToggle, truncation notice, and Load more", () => {
    const ctx = makeTruncatedContext();
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", initialForgeContext: ctx },
    });

    expect(body).toContain('data-testid="forge-truncation-notice"');
    expect(body).toContain(
      "Showing first 30 of 142 open merge requests, 30 of 64 issues, and 20 of 210 pipelines. Load more to inspect older items.",
    );
    expect(body).toContain("30 of 142 MRs");
    expect(body).toContain("30 of 64 issues");
    expect(body).toContain("20 of 210 pipelines");
    expect(body).toContain("Showing 5 of 30 loaded (142 total)");

    // Only the first LIST_PREVIEW_ROWS (5) MRs are rendered while collapsed.
    const prItemMatches = body.match(/<li\b[^>]*class="gp-card/g) ?? [];
    expect(prItemMatches).toHaveLength(LIST_PREVIEW_ROWS);
    expect(body).toContain("!42 MR #42");
    expect(body).toContain("!38 MR #38");
    expect(body).not.toContain("!37 MR #37");

    // Shared ListPreviewToggle and Load more button are both present.
    expect(body).toContain("data-list-preview-toggle");
    expect(body).toContain("Show all 30 merge requests");
    expect(body).toContain('data-testid="forge-load-more-prs-btn"');
    expect(body).toContain("Load more (112 remaining)");
  });

  it("renders 30+ and warning notices when upstream omits total_count or a section fails", () => {
    const ctx: GitHubContext = {
      ...makeTruncatedContext(),
      prs_total: undefined,
      issues: [],
      issues_truncated: false,
      issues_total: undefined,
      issues_next_cursor: undefined,
      issues_error: "Issue tracker disabled",
      warnings: ["Bitbucket issues: Issue tracker disabled"],
    };
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", initialForgeContext: ctx },
    });

    expect(body).toContain("30+ MRs");
    expect(body).toContain("Showing 5 of 30+ loaded");
    expect(body).toContain('data-testid="forge-warnings-notice"');
    expect(body).toContain("Bitbucket issues: Issue tracker disabled");
    expect(body).toContain('data-testid="forge-load-more-prs-btn"');
    expect(body).not.toContain("remaining)");
  });

  it("appends subsequent pages via Load more while keeping previewSlice expansion accurate", () => {
    const initial = makeTruncatedContext();
    const page2 = mergeForgePageIntoContext(initial, {
      section: "pull_requests",
      pull_requests: [makePr(12), makePr(11)],
      total_count: 142,
      next_cursor: "3",
      truncated: true,
    });
    expect(page2.pull_requests).toHaveLength(32);
    expect(previewSlice(page2.pull_requests, false, LIST_PREVIEW_ROWS)).toHaveLength(5);
    expect(previewSlice(page2.pull_requests, true, LIST_PREVIEW_ROWS)).toHaveLength(32);

    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", initialForgeContext: page2 },
    });
    expect(body).toContain("32 of 142 MRs");
    expect(body).toContain("Show all 32 merge requests");
    expect(body).toContain("Load more (110 remaining)");
  });
});
