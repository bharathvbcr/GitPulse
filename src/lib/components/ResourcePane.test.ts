import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ResourcePane from "./ResourcePane.svelte";

describe("ResourcePane", () => {
  it("renders skeleton when loading with zero items", () => {
    const { body } = render(ResourcePane, {
      props: {
        title: "Open merge requests",
        status: "loading",
        loadedCount: 0,
        testId: "mrs-pane",
      },
    });
    expect(body).toContain('data-testid="mrs-pane-loading"');
    expect(body).toContain('data-resource-status="loading"');
  });

  it("renders danger .gp-notice and retry action when in error state", () => {
    const { body } = render(ResourcePane, {
      props: {
        title: "Pipelines",
        status: "error",
        loadedCount: 0,
        error: "HTTP 401 Unauthorized",
        onRetry: () => {},
        testId: "pipelines-pane",
      },
    });
    expect(body).toContain('data-testid="pipelines-pane-error"');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain("HTTP 401 Unauthorized");
    expect(body).toContain('data-testid="pipelines-pane-retry"');
  });

  it("renders exact/total count, truncation notice, and Load more remaining button", () => {
    const { body } = render(ResourcePane, {
      props: {
        title: "Open merge requests",
        status: "partial",
        loadedCount: 30,
        totalCount: 114,
        truncated: true,
        hasMore: true,
        onLoadMore: () => {},
        testId: "mrs-pane",
      },
    });
    expect(body).toContain("Showing 30 of 114");
    expect(body).toContain('data-testid="mrs-pane-truncated"');
    expect(body).toContain('data-testid="mrs-pane-load-more"');
    expect(body).toContain("Load more (84 remaining)");
  });

  it("preserves truncation notice on filtered zero-match state with Clear filter", () => {
    const { body } = render(ResourcePane, {
      props: {
        title: "Open pull requests",
        status: "partial",
        loadedCount: 50,
        visibleCount: 0,
        truncated: true,
        filtered: true,
        onClearFilter: () => {},
        testId: "prs-pane",
      },
    });
    expect(body).toContain('data-testid="prs-pane-truncated"');
    expect(body).toContain("No matches for this filter");
    expect(body).toContain("Clear filter");
  });
});
