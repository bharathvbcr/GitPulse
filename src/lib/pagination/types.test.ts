import { describe, expect, it } from "vitest";
import {
  formatLoadMoreLabel,
  formatPageProgress,
  mergePageItems,
} from "./types";

describe("pagination helpers", () => {
  it("deduplicates merged pages by key while preserving order", () => {
    const page1 = [
      { id: 1, title: "first" },
      { id: 2, title: "second" },
    ];
    const page2 = [
      { id: 2, title: "second-dup" },
      { id: 3, title: "third" },
    ];
    const merged = mergePageItems(page1, page2, (item) => item.id);
    expect(merged).toEqual([
      { id: 1, title: "first" },
      { id: 2, title: "second" },
      { id: 3, title: "third" },
    ]);
  });

  it("formats exact, approximate, and unknown page progress honestly", () => {
    expect(
      formatPageProgress({
        loaded: 50,
        total: 127,
        totalExact: true,
        hasMore: true,
        noun: "pull requests",
      }),
    ).toBe("Showing 50 of 127 pull requests");

    expect(
      formatPageProgress({
        loaded: 50,
        total: 140,
        totalExact: false,
        hasMore: true,
        noun: "issues",
      }),
    ).toBe("Showing 50 of ~140 issues");

    expect(
      formatPageProgress({
        loaded: 50,
        total: null,
        totalExact: false,
        hasMore: true,
        noun: "alerts",
      }),
    ).toBe("Showing 50+ alerts");

    expect(
      formatPageProgress({
        loaded: 50,
        total: 50,
        totalExact: true,
        hasMore: false,
        noun: "issues",
      }),
    ).toBe("Showing 50 of 50 issues");
  });

  it("computes accurate Load more labels for remaining count, pageSize, and unknown totals", () => {
    expect(
      formatLoadMoreLabel({
        loaded: 50,
        total: 127,
        totalExact: true,
        pageSize: 50,
      }),
    ).toBe("Load 50 more");

    expect(
      formatLoadMoreLabel({
        loaded: 100,
        total: 127,
        totalExact: true,
        pageSize: 50,
      }),
    ).toBe("Load 27 more");

    expect(
      formatLoadMoreLabel({
        loaded: 50,
        total: 140,
        totalExact: false,
        pageSize: 50,
      }),
    ).toBe("Load 50 more");

    expect(
      formatLoadMoreLabel({
        loaded: 50,
        total: null,
        totalExact: false,
      }),
    ).toBe("Load more");
  });
});
