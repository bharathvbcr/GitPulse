import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PullRequestHoverPreview from "./PullRequestHoverPreview.svelte";
import type { PullRequestDetail, PullRequestInfo } from "../../github/types";

const samplePr: PullRequestInfo = {
  number: 108,
  title: "Add inline hover previews",
  state: "OPEN",
  head_ref: "feat/hover-preview",
  base_ref: "main",
  url: "https://github.com/acme/gitpulse/pull/108",
  is_draft: false,
  ci_status: "passed",
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T01:00:00Z",
  review_decision: "APPROVED",
  first_review_at: "2026-01-01T00:30:00Z",
};

const sampleDetail: PullRequestDetail = {
  number: 108,
  title: "Add inline hover previews",
  body: "Adds **Markdown** preview with `prPreviewCache` & <b>escaped</b> HTML.",
  state: "OPEN",
  is_draft: false,
  author: "bharathvbcr",
  head_ref: "feat/hover-preview",
  base_ref: "main",
  head_oid: "deadbeef",
  url: "https://github.com/acme/gitpulse/pull/108",
  mergeable: "MERGEABLE",
  merge_state_status: "CLEAN",
  review_decision: "APPROVED",
  additions: 215,
  deletions: 14,
  changed_files: 6,
  checks: [
    {
      name: "Vitest",
      workflow_name: "CI",
      status: "COMPLETED",
      conclusion: "SUCCESS",
      outcome: "passed",
      url: "https://github.com/acme/gitpulse/actions/runs/9/job/10",
      run_id: 9,
      job_id: 10,
      started_at: "",
      completed_at: "",
    },
  ],
};

describe("PullRequestHoverPreview", () => {
  it("renders loaded PR metadata, diff stats, check summary, and safe Markdown excerpt", () => {
    const { body } = render(PullRequestHoverPreview, {
      props: {
        pr: samplePr,
        detail: sampleDetail,
        loading: false,
        error: null,
        onOpenDetails: () => {},
        onClose: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-hover-preview"');
    expect(body).toContain("@bharathvbcr");
    expect(body).toContain("+215");
    expect(body).toContain("−14");
    expect(body).toContain("in 6 files");
    expect(body).toContain("Ready to merge");
    expect(body).toContain("1/1 checks passed");
    expect(body).toContain("Adds **Markdown** preview");
    expect(body).not.toContain("<b>escaped</b>");
  });

  it("renders loading and error states gracefully", () => {
    const loadingView = render(PullRequestHoverPreview, {
      props: {
        pr: samplePr,
        detail: null,
        loading: true,
        error: null,
        onOpenDetails: () => {},
        onClose: () => {},
      },
    });
    expect(loadingView.body).toContain("Loading PR preview…");

    const errorView = render(PullRequestHoverPreview, {
      props: {
        pr: samplePr,
        detail: null,
        loading: false,
        error: "gh rate limited",
        onOpenDetails: () => {},
        onClose: () => {},
      },
    });
    expect(errorView.body).toContain("Preview unavailable: gh rate limited");
  });

  it("wires hover/focus preview triggers into GitHubPanel PR rows", () => {
    const panel = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");
    expect(panel).toContain("PullRequestHoverPreview");
    expect(panel).toContain("prPreviewCache");
    expect(panel).toContain('data-testid="github-pr-row"');
    expect(panel).toContain("schedulePrPreview(pr.number)");
  });
});
