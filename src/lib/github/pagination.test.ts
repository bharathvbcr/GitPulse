import { describe, expect, it } from "vitest";
import { appendUniqueByKey, formatCountBadge, formatFacetCount } from "./pagination";

describe("github/pagination", () => {
  describe("formatCountBadge", () => {
    it("shows exact loaded count when not truncated and no higher total exists", () => {
      expect(formatCountBadge(12, 12, false)).toBe("12");
      expect(formatCountBadge(0, 0, false)).toBe("0");
      expect(formatCountBadge(5, null, false)).toBe("5");
    });

    it("shows 'loaded of total' when total exceeds loaded", () => {
      expect(formatCountBadge(30, 84, true)).toBe("30 of 84");
      expect(formatCountBadge(25, 100, false)).toBe("25 of 100");
    });

    it("shows 'loaded+' when truncated without a known higher total", () => {
      expect(formatCountBadge(30, null, true)).toBe("30+");
      expect(formatCountBadge(30, undefined, true)).toBe("30+");
      expect(formatCountBadge(30, 30, true)).toBe("30+");
    });
  });

  describe("formatFacetCount", () => {
    it("uses total count for the 'all' facet when truncated", () => {
      expect(formatFacetCount("all", 30, 74, true)).toBe("30 of 74");
      expect(formatFacetCount("all", 30, null, true)).toBe("30+");
      expect(formatFacetCount("all", 14, 14, false)).toBe("14");
    });

    it("marks non-zero sub-facets as lower bounds when PRs are truncated", () => {
      expect(formatFacetCount("awaiting", 7, 74, true)).toBe("7+");
      expect(formatFacetCount("failing", 2, null, true)).toBe("2+");
      expect(formatFacetCount("draft", 0, 74, true)).toBe("0");
      expect(formatFacetCount("awaiting", 7, 14, false)).toBe("7");
    });
  });

  describe("appendUniqueByKey", () => {
    it("preserves existing order and deduplicates overlapping page boundaries", () => {
      const page1 = [
        { id: 10, title: "first" },
        { id: 9, title: "second" },
      ];
      const page2 = [
        { id: 9, title: "duplicate-of-second" },
        { id: 8, title: "third" },
        { id: 8, title: "dup-in-page2" },
      ];
      const merged = appendUniqueByKey(page1, page2, (x) => x.id);
      expect(merged).toEqual([
        { id: 10, title: "first" },
        { id: 9, title: "second" },
        { id: 8, title: "third" },
      ]);
    });
  });
});
