import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import PrRow from "./PrRow.svelte";
import PrPaginationBar from "./PrPaginationBar.svelte";
import type { PullRequestInfo } from "../../github/types";

const SAMPLE_PR: PullRequestInfo = {
  number: 42,
  title: "Extract PR visibility seams",
  state: "OPEN",
  head_ref: "feat/seams",
  base_ref: "main",
  url: "https://github.com/acme/repo/pull/42",
  is_draft: false,
  ci_status: "success",
  created_at: "2026-12-12T10:00:00Z",
  updated_at: "2026-12-12T12:00:00Z",
  review_decision: "",
  first_review_at: "",
  is_cross_repository: false,
  head_owner: "acme",
};

describe("PrRow and PrPaginationBar", () => {
  it("renders PR metadata, action buttons, and optional hover-preview slot", () => {
    const hoverPreview = createRawSnippet<[PullRequestInfo]>((pr) => ({
      render: () => `<div data-testid="hover-preview-content">Preview #${pr().number}</div>`,
    }));

    const { body } = render(PrRow, {
      props: {
        pr: SAMPLE_PR,
        repoPath: "/repo",
        slug: "acme/repo",
        expanded: false,
        locked: false,
        openingWorktree: false,
        checkingOut: false,
        velocityNow: Date.parse("2026-12-12T14:00:00Z"),
        freshness: null,
        ciClass: () => "text-ok",
        hoverPreview,
        onToggleExpand: () => {},
        onOpenWorktree: () => {},
        onCheckout: () => {},
        onOpenExternal: () => {},
        onChanged: () => {},
        onCheckedOut: () => {},
        onWorktreeOpened: () => {},
        onBusyChange: () => {},
      },
    });

    expect(body).toContain('data-pr-row="42"');
    expect(body).toContain("#42 Extract PR visibility seams");
    expect(body).toContain("feat/seams → main");
    expect(body).toContain("CI success");
    expect(body).toContain("awaiting review");
    expect(body).toContain('data-pr-row-hover-slot="42"');
    expect(body).toContain('data-testid="hover-preview-content"');
    expect(body).toContain("Preview #42");
  });

  it("renders truncation notice and optional Load more button in PrPaginationBar", () => {
    const truncatedOnly = render(PrPaginationBar, {
      props: {
        loadedCount: 50,
        truncated: true,
      },
    });
    expect(truncatedOnly.body).toContain(
      "Showing 50 pull requests; more open PRs exist. This is not complete coverage.",
    );
    expect(truncatedOnly.body).not.toContain("Load more");

    const withPagination = render(PrPaginationBar, {
      props: {
        loadedCount: 50,
        truncated: true,
        hasMore: true,
        onLoadMore: () => {},
      },
    });
    expect(withPagination.body).toContain("Load more");
  });
});
