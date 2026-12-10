import { describe, expect, it } from "vitest";
import {
  formatLoadedVsTotal,
  formatLoadMoreLabel,
  mergeUniqueByKey,
  remainingCount,
} from "./pagination";

describe("github/pagination", () => {
  it("deduplicates appended rows by stable key while preserving order", () => {
    const page1 = [
      { number: 10, title: "First" },
      { number: 9, title: "Second" },
    ];
    const page2 = [
      { number: 9, title: "Second (refreshed)" },
      { number: 8, title: "Third" },
      { number: 7, title: "Fourth" },
    ];
    const merged = mergeUniqueByKey(page1, page2, (item) => item.number);
    expect(merged).toEqual([
      { number: 10, title: "First" },
      { number: 9, title: "Second (refreshed)" },
      { number: 8, title: "Third" },
      { number: 7, title: "Fourth" },
    ]);
  });

  it("formats loaded-vs-total counts accurately for known totals and unknown totals", () => {
    expect(formatLoadedVsTotal(50, 137, true)).toBe("50 / 137");
    expect(formatLoadedVsTotal(137, 137, false)).toBe("137");
    expect(formatLoadedVsTotal(50, null, true)).toBe("50+");
    expect(formatLoadedVsTotal(12, undefined, false)).toBe("12");
  });

  it("formats Load more labels with clamped batch size and remaining count", () => {
    expect(formatLoadMoreLabel(50, 137, 50)).toBe("Load 50 more (87 remaining)");
    expect(formatLoadMoreLabel(100, 120, 50)).toBe("Load 20 more (20 remaining)");
    expect(formatLoadMoreLabel(50, null, 50)).toBe("Load more");
    expect(formatLoadMoreLabel(50, 112, 50, "more alerts")).toBe(
      "Load 50 more alerts (62 remaining)",
    );
  });

  it("computes remainingCount safely", () => {
    expect(remainingCount(20, 85)).toBe(65);
    expect(remainingCount(85, 85)).toBe(0);
    expect(remainingCount(90, 85)).toBe(0);
    expect(remainingCount(20, null)).toBeNull();
  });
});
