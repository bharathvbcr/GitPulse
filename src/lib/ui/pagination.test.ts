import { describe, expect, it } from "vitest";
import {
  PAGE_SIZE_OPTIONS,
  canGoNext,
  canGoPrev,
  clampPage,
  clampPerPage,
  computeTotalPages,
  formatFetchedAgo,
  formatPageLabel,
  formatSectionHeaderCount,
} from "./pagination";

describe("ui/pagination helpers", () => {
  it("exposes standard page-size options [25, 50, 100]", () => {
    expect([...PAGE_SIZE_OPTIONS]).toEqual([25, 50, 100]);
  });

  it("clamps page numbers to [1, totalPages]", () => {
    expect(clampPage(0)).toBe(1);
    expect(clampPage(-4)).toBe(1);
    expect(clampPage(Number.NaN)).toBe(1);
    expect(clampPage(3.9)).toBe(3);
    expect(clampPage(5, 3)).toBe(3);
    expect(clampPage(2, 3)).toBe(2);
    expect(clampPage(4, null)).toBe(4);
  });

  it("clamps perPage to [1, 100] with fallback", () => {
    expect(clampPerPage(0)).toBe(1);
    expect(clampPerPage(250)).toBe(100);
    expect(clampPerPage(Number.NaN, 25)).toBe(25);
    expect(clampPerPage(50)).toBe(50);
  });

  it("computes total pages cleanly", () => {
    expect(computeTotalPages(null, 50)).toBeNull();
    expect(computeTotalPages(undefined, 50)).toBeNull();
    expect(computeTotalPages(-1, 50)).toBeNull();
    expect(computeTotalPages(0, 50)).toBe(1);
    expect(computeTotalPages(50, 50)).toBe(1);
    expect(computeTotalPages(51, 50)).toBe(2);
    expect(computeTotalPages(137, 25)).toBe(6);
  });

  it("computes previous/next availability from totalPages, hasNextPage, and truncated", () => {
    expect(canGoPrev({ page: 1 })).toBe(false);
    expect(canGoPrev({ page: 2 })).toBe(true);

    expect(canGoNext({ page: 1, totalPages: 3, truncated: false })).toBe(true);
    expect(canGoNext({ page: 3, totalPages: 3, truncated: true })).toBe(false);
    expect(canGoNext({ page: 1, totalPages: null, truncated: false, hasNextPage: true })).toBe(true);
    expect(canGoNext({ page: 1, totalPages: null, truncated: true, hasNextPage: false })).toBe(false);
    expect(canGoNext({ page: 1, totalPages: null, truncated: true })).toBe(true);
    expect(canGoNext({ page: 1, totalPages: null, truncated: false })).toBe(false);
  });

  it("formats page labels with and without known total pages", () => {
    expect(formatPageLabel(1, 4)).toBe("Page 1 of 4");
    expect(formatPageLabel(2, null)).toBe("Page 2");
    expect(formatPageLabel(0, 1)).toBe("Page 1 of 1");
  });

  it("formats section header counts using exact total when known and dropping +", () => {
    expect(formatSectionHeaderCount(50, 137, true)).toBe("137");
    expect(formatSectionHeaderCount(0, 0, false)).toBe("0");
    expect(formatSectionHeaderCount(50, null, true)).toBe("50+");
    expect(formatSectionHeaderCount(12, null, false)).toBe("12");
  });

  it("formats subtle relative fetched-ago labels", () => {
    const now = 1_700_000_000_000;
    expect(formatFetchedAgo(null, now)).toBe("");
    expect(formatFetchedAgo(now - 2_000, now)).toBe("just now");
    expect(formatFetchedAgo(now - 14_000, now)).toBe("14s ago");
    expect(formatFetchedAgo(now - 3 * 60_000, now)).toBe("3m ago");
    expect(formatFetchedAgo(now - 2 * 3_600_000, now)).toBe("2h ago");
    expect(formatFetchedAgo(now - 2 * 86_400_000, now)).toBe("2d ago");
  });
});
