import { describe, expect, it } from "vitest";
import {
  canLoadMore,
  displayTotal,
  MAX_SHOW_ALL_PAGES,
  mergeUniqueByKey,
  parseLocalQuery,
  shouldContinueShowAll,
  shouldUseServerSearch,
  SHOW_ALL_SAFETY_LIMIT,
} from "./pagination";

describe("github/pagination", () => {
  it("merges pages without duplicating existing keys and preserves order", () => {
    const existing = [
      { number: 1, title: "First" },
      { number: 2, title: "Second" },
    ];
    const incoming = [
      { number: 2, title: "Second duplicate" },
      { number: 3, title: "Third" },
      { number: 3, title: "Third duplicate" },
    ];
    const merged = mergeUniqueByKey(existing, incoming, (item) => item.number);
    expect(merged).toEqual([
      { number: 1, title: "First" },
      { number: 2, title: "Second" },
      { number: 3, title: "Third" },
    ]);
  });

  it("returns true remote total when present and never below loaded count", () => {
    expect(displayTotal(50, 180)).toBe(180);
    expect(displayTotal(50, null)).toBe(50);
    expect(displayTotal(50, undefined)).toBe(50);
    expect(displayTotal(55, 50)).toBe(55);
  });

  it("gates Load more on truncated flag and non-empty cursor", () => {
    expect(canLoadMore(true, "Y3Vyc29yOjUw")).toBe(true);
    expect(canLoadMore(true, "   ")).toBe(false);
    expect(canLoadMore(true, null)).toBe(false);
    expect(canLoadMore(false, "Y3Vyc29yOjUw")).toBe(false);
  });

  it("enforces Show all safety limits on item count and page count", () => {
    expect(shouldContinueShowAll(100, 2, true, "cur_3")).toBe(true);
    expect(shouldContinueShowAll(SHOW_ALL_SAFETY_LIMIT, 2, true, "cur_3")).toBe(false);
    expect(shouldContinueShowAll(100, MAX_SHOW_ALL_PAGES, true, "cur_3")).toBe(false);
    expect(shouldContinueShowAll(100, 2, false, "cur_3")).toBe(false);
    expect(shouldContinueShowAll(100, 2, true, null)).toBe(false);
  });

  it("parses GitKraken-style structured qualifiers and quoted labels", () => {
    const parsed = parseLocalQuery(
      'author:@alice label:bug label:"good first issue" draft:true base:main head:feat/paging cursor',
    );
    expect(parsed).toEqual({
      text: "cursor",
      author: "alice",
      labels: ["bug", "good first issue"],
      draft: true,
      base: "main",
      head: "feat/paging",
      hasQualifiers: true,
    });
  });

  it("triggers server search when list is truncated or structured qualifiers are used", () => {
    expect(shouldUseServerSearch("", true)).toBe(false);
    expect(shouldUseServerSearch("pagination", false)).toBe(false);
    expect(shouldUseServerSearch("pagination", true)).toBe(true);
    expect(shouldUseServerSearch("author:alice", false)).toBe(true);
    expect(shouldUseServerSearch("is:draft", false)).toBe(true);
  });
});
