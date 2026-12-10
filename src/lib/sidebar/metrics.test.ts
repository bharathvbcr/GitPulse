import { describe, expect, it } from "vitest";
import {
  BRANCH_OVERSCAN,
  BRANCH_ROW_HEIGHT,
  SECTION_PAGER_ROW_HEIGHT,
  SIDEBAR_COLLAPSED_WIDTH,
  SIDEBAR_DEFAULT_WIDTH,
  SIDEBAR_MAX_WIDTH,
  SIDEBAR_MIN_WIDTH,
  SIDEBAR_RESIZE_STEP,
  branchRowHeight,
  clampSidebarWidth,
  sidebarRowHeight,
} from "./metrics";

describe("branchRowHeight", () => {
  it("returns three strictly increasing heights across compact, comfortable, and spacious", () => {
    expect(branchRowHeight("compact")).toBe(BRANCH_ROW_HEIGHT.compact);
    expect(branchRowHeight("comfortable")).toBe(BRANCH_ROW_HEIGHT.comfortable);
    expect(branchRowHeight("spacious")).toBe(BRANCH_ROW_HEIGHT.spacious);
    expect(BRANCH_ROW_HEIGHT.compact).toBeLessThan(BRANCH_ROW_HEIGHT.comfortable);
    expect(BRANCH_ROW_HEIGHT.comfortable).toBeLessThan(BRANCH_ROW_HEIGHT.spacious);
  });

  it("scales proportionally with cssScale and fails closed on non-finite scale", () => {
    expect(branchRowHeight("comfortable", 1.5)).toBe(Math.round(BRANCH_ROW_HEIGHT.comfortable * 1.5));
    expect(branchRowHeight("comfortable", Number.NaN)).toBe(BRANCH_ROW_HEIGHT.comfortable);
  });

  it("falls back to the spacious height for unknown density strings", () => {
    // Density arrives from a persisted store; a corrupted value must not
    // yield an undefined row height that breaks window math.
    expect(branchRowHeight("garbage" as "spacious")).toBe(BRANCH_ROW_HEIGHT.spacious);
    expect(branchRowHeight(undefined as unknown as "spacious")).toBe(
      BRANCH_ROW_HEIGHT.spacious,
    );
  });
});

describe("sidebarRowHeight section-pager", () => {
  it("returns dedicated pager row heights per density", () => {
    expect(sidebarRowHeight("section-pager", "spacious", "two-line")).toBe(SECTION_PAGER_ROW_HEIGHT.spacious);
    expect(sidebarRowHeight("section-pager", "compact", "two-line")).toBe(SECTION_PAGER_ROW_HEIGHT.compact);
    expect(sidebarRowHeight("section-pager", "comfortable", "two-line")).toBe(
      SECTION_PAGER_ROW_HEIGHT.comfortable,
    );
    expect(SECTION_PAGER_ROW_HEIGHT.spacious).toBeGreaterThan(SECTION_PAGER_ROW_HEIGHT.comfortable);
    expect(SECTION_PAGER_ROW_HEIGHT.comfortable).toBeGreaterThan(SECTION_PAGER_ROW_HEIGHT.compact);
  });

  it("scales pager rows with the css-fallback scale like every other sidebar row", () => {
    expect(sidebarRowHeight("section-pager", "comfortable", "two-line", 1.5)).toBe(
      Math.round(SECTION_PAGER_ROW_HEIGHT.comfortable * 1.5),
    );
  });
});

describe("clampSidebarWidth", () => {
  it("keeps in-range widths intact", () => {
    for (const w of [SIDEBAR_MIN_WIDTH, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH]) {
      expect(clampSidebarWidth(w)).toBe(w);
    }
  });

  it("clamps below the minimum and above the maximum", () => {
    expect(clampSidebarWidth(0)).toBe(SIDEBAR_MIN_WIDTH);
    expect(clampSidebarWidth(SIDEBAR_MIN_WIDTH - 1)).toBe(SIDEBAR_MIN_WIDTH);
    expect(clampSidebarWidth(100_000)).toBe(SIDEBAR_MAX_WIDTH);
    expect(clampSidebarWidth(SIDEBAR_MAX_WIDTH + 1)).toBe(SIDEBAR_MAX_WIDTH);
  });

  it("fail-closes hostile inputs to the default width", () => {
    expect(clampSidebarWidth(Number.NaN)).toBe(SIDEBAR_DEFAULT_WIDTH);
    expect(clampSidebarWidth(Number.POSITIVE_INFINITY)).toBe(SIDEBAR_DEFAULT_WIDTH);
    expect(clampSidebarWidth(Number.NEGATIVE_INFINITY)).toBe(SIDEBAR_DEFAULT_WIDTH);
  });

  it("rounds fractional drag output to whole pixels", () => {
    expect(clampSidebarWidth(SIDEBAR_DEFAULT_WIDTH + 0.4)).toBe(SIDEBAR_DEFAULT_WIDTH);
    expect(clampSidebarWidth(SIDEBAR_DEFAULT_WIDTH + 0.6)).toBe(SIDEBAR_DEFAULT_WIDTH + 1);
  });
});

describe("invariants", () => {
  it("resize step stays positive and collapsed rail is narrower than any open width", () => {
    expect(SIDEBAR_RESIZE_STEP).toBeGreaterThan(0);
    expect(BRANCH_OVERSCAN).toBeGreaterThanOrEqual(0);
    expect(SIDEBAR_COLLAPSED_WIDTH).toBeLessThan(SIDEBAR_MIN_WIDTH);
    expect(SIDEBAR_MIN_WIDTH).toBeLessThan(SIDEBAR_DEFAULT_WIDTH);
    expect(SIDEBAR_DEFAULT_WIDTH).toBeLessThan(SIDEBAR_MAX_WIDTH);
  });
});
