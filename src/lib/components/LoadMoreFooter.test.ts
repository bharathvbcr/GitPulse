import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LoadMoreFooter from "./LoadMoreFooter.svelte";

describe("LoadMoreFooter", () => {
  it("renders exact progress and bounded Load N more button", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 50,
        totalCount: 127,
        totalExact: true,
        hasMore: true,
        pageSize: 50,
        noun: "pull requests",
        onLoadMore: () => {},
      },
    });
    expect(body).toContain("data-load-more-footer");
    expect(body).toContain("Showing 50 of 127 pull requests");
    expect(body).toContain("Load 50 more");
  });

  it("clamps Load N more to remaining items when fewer than pageSize remain", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 100,
        totalCount: 127,
        totalExact: true,
        hasMore: true,
        pageSize: 50,
        noun: "pull requests",
        onLoadMore: () => {},
      },
    });
    expect(body).toContain("Showing 100 of 127 pull requests");
    expect(body).toContain("Load 27 more");
  });

  it("renders unknown total with + suffix when totalCount is null and hasMore is true", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 50,
        totalCount: null,
        totalExact: false,
        hasMore: true,
        noun: "alerts",
        onLoadMore: () => {},
      },
    });
    expect(body).toContain("Showing 50+ alerts");
    expect(body).toContain("Load more");
  });

  it("renders approximate total with tilde when totalExact is false", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 50,
        totalCount: 140,
        totalExact: false,
        hasMore: true,
        pageSize: 50,
        noun: "issues",
        onLoadMore: () => {},
      },
    });
    expect(body).toContain("Showing 50 of ~140 issues");
    expect(body).toContain("Load 50 more");
  });

  it("preserves progress and renders fail-closed inline alert with Retry button on error", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 50,
        totalCount: 127,
        totalExact: true,
        hasMore: true,
        error: "Rate limit exceeded on page 2",
        noun: "pull requests",
        onLoadMore: () => {},
      },
    });
    expect(body).toContain('role="alert"');
    expect(body).toContain("Rate limit exceeded on page 2");
    expect(body).toContain("Showing 50 of 127 pull requests");
    expect(body).toContain("Retry load more");
  });

  it("hides itself at exact boundary when all items are loaded and there is no error", () => {
    const { body } = render(LoadMoreFooter, {
      props: {
        loaded: 50,
        totalCount: 50,
        totalExact: true,
        hasMore: false,
        error: null,
        noun: "issues",
        onLoadMore: () => {},
      },
    });
    expect(body).not.toContain("data-load-more-footer");
  });
});
