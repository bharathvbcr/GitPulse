import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  buildOffsets,
  clampScrollTop,
  clampVariableScrollTop,
  computeAnchorDelta,
  computeVariableWindow,
  computeWindow,
  ensureNonEmptyVariableWindow,
  ensureNonEmptyWindow,
  findRowAtOffset,
  VariableHeightIndex,
} from "./virtualWindow";

describe("computeWindow", () => {
  it("returns an empty window for an empty list", () => {
    expect(computeWindow(0, 600, 0, 20, 20)).toEqual({ start: 0, end: 0 });
    // A scrolled position over nothing must stay empty, not negative.
    expect(computeWindow(9_999, 600, 0, 20, 20)).toEqual({ start: 0, end: 0 });
  });

  it("guards against degenerate row heights and NaN inputs", () => {
    expect(computeWindow(0, 600, 100, 0, 20)).toEqual({ start: 0, end: 0 });
    // A NaN scroll anchor fails closed: paint nothing rather than guess the
    // top band.
    expect(computeWindow(Number.NaN, 600, 100, 20, 20)).toEqual({ start: 0, end: 0 });
    // NaN viewport still renders the overscan band around the top.
    expect(computeWindow(0, Number.NaN, 100, 20, 20).end).toBeGreaterThan(0);
  });

  it("renders a tiny list whole regardless of overscan or scroll", () => {
    expect(computeWindow(0, 600, 5, 20, 20)).toEqual({ start: 0, end: 5 });
    expect(computeWindow(80, 600, 5, 20, 20)).toEqual({ start: 0, end: 5 });
    // Fewer rows than one viewport.
    expect(computeWindow(0, 1_000, 3, 20, 0)).toEqual({ start: 0, end: 3 });
  });

  it("clamps a scroll position beyond the end of the list", () => {
    // 100 rows × 20px = 2000px of content; scrollTop 5000 is past the end.
    const win = computeWindow(5_000, 600, 100, 20, 20);
    expect(win.start).toBeLessThanOrEqual(100);
    expect(win.end).toBe(100);
  });

  it("handles exact multiples of the viewport height", () => {
    // Viewport is exactly 30 rows; scrolling to row 30 (the second page)
    // starts exactly there with no fractional carry.
    const win = computeWindow(30 * 20, 30 * 20, 120, 20, 0);
    expect(win).toEqual({ start: 30, end: 60 });
  });

  it("applies overscan symmetrically around the visible band", () => {
    // Visible rows are [50, 60); with overscan 7 the window is [43, 67).
    const win = computeWindow(50 * 20, 10 * 20, 100, 20, 7);
    expect(win.start).toBe(43);
    // 50 + 10 + 7; a naive 50 + 10 + 14 expectation double-counts the
    // bottom overscan that the band already includes once.
    expect(win.end).toBe(67);
    const topEdge = computeWindow(0, 10 * 20, 100, 20, 7);
    expect(topEdge.start).toBe(0);
    expect(topEdge.end).toBe(17);
    const bottomEdge = computeWindow(95 * 20, 10 * 20, 100, 20, 7);
    expect(bottomEdge.start).toBe(88);
    expect(bottomEdge.end).toBe(100);
  });

  it("clamps the top edge to a single overscan band", () => {
    // scrollTop 0 clamps rawStart -7 up to 0; the band stays [0, 10 + 7) —
    // the clamp must not re-add the top overscan (which would yield 24).
    expect(computeWindow(0, 10 * 20, 100, 20, 7)).toEqual({ start: 0, end: 17 });
    // Negative scroll positions behave like scrollTop 0.
    expect(computeWindow(-37, 10 * 20, 100, 20, 7)).toEqual({ start: 0, end: 17 });
  });

  it("rounds fractional viewports up to whole rows", () => {
    expect(computeWindow(0, 205, 100, 20, 0)).toEqual({ start: 0, end: 11 });
    expect(computeWindow(0, 201, 100, 20, 0)).toEqual({ start: 0, end: 11 });
    expect(computeWindow(0, 200, 100, 20, 0)).toEqual({ start: 0, end: 10 });
  });

  it("fails closed for non-finite totals and row heights", () => {
    expect(computeWindow(Number.NaN, 600, Number.NaN, 20, 5)).toEqual({ start: 0, end: 0 });
    expect(computeWindow(120, 600, 100, Number.NaN, 5)).toEqual({ start: 0, end: 0 });
    expect(computeWindow(120, 600, 100, Number.POSITIVE_INFINITY, 5)).toEqual({ start: 0, end: 0 });
    expect(computeWindow(Number.POSITIVE_INFINITY, 600, 100, 20, 5)).toEqual({ start: 0, end: 0 });
  });

  it("never returns an inverted or out-of-range window", () => {
    for (let scrollTop = -40; scrollTop <= 2_400; scrollTop += 37) {
      for (const totalRows of [0, 1, 19, 20, 101]) {
        const win = computeWindow(scrollTop, 413, totalRows, 20, 6);
        expect(win.start).toBeGreaterThanOrEqual(0);
        expect(win.start).toBeLessThanOrEqual(totalRows);
        expect(win.end).toBeGreaterThanOrEqual(win.start);
        expect(win.end).toBeLessThanOrEqual(totalRows);
      }
    }
  });
});

describe("clampScrollTop", () => {
  // 100 rows x 20px = 2000px of content, 600px viewport: the deepest offset
  // that still pins row 99 to (the top of) the viewport.
  const MAX = 100 * 20 - 600;

  it("clamps a deep scroll to the last scrollable pixel", () => {
    expect(clampScrollTop(5_000, 100, 20, 600)).toBe(MAX);
    expect(clampScrollTop(0, 100, 20, 600)).toBe(0);
    expect(clampScrollTop(MAX - 0.5, 100, 20, 600)).toBe(MAX - 0.5);
    // An in-range anchor passes through untouched — clamping must not
    // disturb ordinary scrolling.
    expect(clampScrollTop(700, 100, 20, 600)).toBe(700);
  });

  it("keeps an exact-fit boundary scroll unchanged", () => {
    // scrollTop == max is the whole point: this is where the blank-frame bug
    // used to live (computeWindow saw a past-the-end offset and painted
    // {total, total}).
    expect(clampScrollTop(MAX, 100, 20, 600)).toBe(MAX);
  });

  it("fails closed to 0 for non-finite or negative scroll positions", () => {
    expect(clampScrollTop(Number.NaN, 100, 20, 600)).toBe(0);
    expect(clampScrollTop(Number.POSITIVE_INFINITY, 100, 20, 600)).toBe(0);
    expect(clampScrollTop(Number.NEGATIVE_INFINITY, 100, 20, 600)).toBe(0);
    expect(clampScrollTop(-0.0001, 100, 20, 600)).toBe(0);
    expect(clampScrollTop(-1e9, 100, 20, 600)).toBe(0);
  });

  it("fails closed to 0 for degenerate totals and row heights", () => {
    for (const total of [0, -3, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      expect(clampScrollTop(120, total, 20, 600)).toBe(0);
    }
    for (const rowHeight of [0, -1, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      expect(clampScrollTop(120, 100, rowHeight, 600)).toBe(0);
    }
  });

  it("fails closed to 0 for non-measurable viewports", () => {
    // A viewport that cannot bound scrolling yields no cap at all; zero and
    // positive values stay legitimate.
    for (const viewport of [
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      -50,
    ]) {
      expect(clampScrollTop(120, 100, 20, viewport)).toBe(0);
    }
  });

  it("caps at the full spacer height while the viewport is unmeasured", () => {
    // Pre-mount state: nothing visible yet, so the only cap is the content
    // height itself (VirtualList starts viewportHeight at 0).
    expect(clampScrollTop(9_999, 100, 20, 0)).toBe(2_000);
    // In-range anchors pass through untouched.
    expect(clampScrollTop(999, 100, 20, 0)).toBe(999);
    expect(clampScrollTop(-5, 100, 20, 0)).toBe(0);
  });

  it("returns 0 when the content exactly fits or underfills the viewport", () => {
    expect(clampScrollTop(2_000, 100, 20, 2_000)).toBe(0);
    expect(clampScrollTop(499, 25, 20, 500)).toBe(0);
    expect(clampScrollTop(500, 25, 20, 500)).toBe(0);
  });

  it("survives fractional DPR-ish geometry without drift", () => {
    expect(clampScrollTop(1_234.56, 5_000, 13.37, 601.5)).toBe(1_234.56);
    // Past-the-end fractional scroll lands exactly on the fractional cap.
    expect(clampScrollTop(70_000, 5_000, 13.37, 601.5)).toBe(5_000 * 13.37 - 601.5);
    expect(clampScrollTop(43 + 1, 100, 0.5, 7)).toBe(43);
  });

  it("is idempotent, so one clamp application converges the bindable", () => {
    // The projection property backing the component fix: feeding the
    // browser-clamped value back through the pipeline changes nothing.
    for (const raw of [-10, 0, 700, MAX, MAX + 0.25, 9_999]) {
      const once = clampScrollTop(raw, 100, 20, 600);
      expect(clampScrollTop(once, 100, 20, 600)).toBe(once);
    }
  });
});

describe("ensureNonEmptyWindow", () => {
  it("leaves every non-empty window untouched", () => {
    expect(ensureNonEmptyWindow({ start: 0, end: 38 }, 100, 20, 600)).toEqual({
      start: 0,
      end: 38,
    });
    expect(ensureNonEmptyWindow({ start: 99, end: 100 }, 100, 20, 600)).toEqual({
      start: 99,
      end: 100,
    });
    expect(ensureNonEmptyWindow({ start: 0, end: 0 }, 0, 20, 600)).toEqual({ start: 0, end: 0 });
  });

  it("paints the last row when renderable content collapsed to empty", () => {
    // The blank-frame shape: a bottom anchor whose window came back {T, T}.
    expect(ensureNonEmptyWindow({ start: 100, end: 100 }, 100, 20, 600)).toEqual({
      start: 99,
      end: 100,
    });
    // An interior collapse (not producible today, but total) pins to that row.
    expect(ensureNonEmptyWindow({ start: 5, end: 5 }, 100, 20, 600)).toEqual({ start: 5, end: 6 });
    // Single-row list.
    expect(ensureNonEmptyWindow({ start: 1, end: 1 }, 1, 20, 600)).toEqual({ start: 0, end: 1 });
  });

  it("fails open only where a row has no identity", () => {
    // Degenerate geometry or sub-array-scale totals: pass through unchanged.
    for (const total of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(ensureNonEmptyWindow({ start: 3, end: 3 }, total, 20, 600)).toEqual({
        start: 3,
        end: 3,
      });
    }
    for (const rowHeight of [0, -1, Number.NaN]) {
      expect(ensureNonEmptyWindow({ start: 3, end: 3 }, 100, rowHeight, 600)).toEqual({
        start: 3,
        end: 3,
      });
    }
    for (const viewport of [0, -1, Number.NaN]) {
      expect(ensureNonEmptyWindow({ start: 3, end: 3 }, 100, 20, viewport)).toEqual({
        start: 3,
        end: 3,
      });
    }
    // Past MAX_SAFE_INTEGER rows there is no representable "last row"; the
    // input window is returned rather than an invented one.
    const beyond = { start: Number.MAX_SAFE_INTEGER, end: Number.MAX_SAFE_INTEGER };
    expect(
      ensureNonEmptyWindow(beyond, Number.MAX_SAFE_INTEGER + 1, 20, 600)
    ).toEqual(beyond);
    // Fractional totals still yield a non-empty band inside [0, total].
    expect(ensureNonEmptyWindow({ start: 2.5, end: 2.5 }, 2.5, 20, 600)).toEqual({
      start: 1.5,
      end: 2.5,
    });
  });
});

describe("every fixed-row list windows through this owner", () => {
  const read = (path: string) =>
    readFileSync(new URL(`../components/${path}`, import.meta.url), "utf8");

  // BranchList is deliberately NOT in these lists any more: a two-line branch
  // row is taller than the headers around it, so it windows through
  // sidebar/rowWindow.ts instead. The equivalent registry for that owner —
  // same "no hand-rolled arithmetic" property — lives in
  // sidebar/rowWindow.test.ts, and BranchList must appear in exactly one of
  // the two. `no list escapes both owners` below is what enforces that.
  it.each([["VirtualList.svelte"], ["CommitTable.svelte"]])(
    "%s derives its window here rather than re-deriving the arithmetic",
    (file) => {
      const source = read(file);
      expect(source).toContain("computeWindow(");
      // The hand-rolled shape this replaced. CommitTable's copy had drifted:
      // no scroll clamp, and an asymmetric overscan band.
      expect(source).not.toMatch(/Math\.floor\(scrollTop \/ rowHeight\)/);
    },
  );

  it.each([["CommitTable.svelte"]])(
    "%s clamps its anchor so a shrinking list does not paint an empty frame",
    (file) => {
      expect(read(file)).toContain("clampScrollTop(");
      expect(read(file)).toContain("ensureNonEmptyWindow(");
    },
  );

  it("no list escapes both owners", () => {
    // Derived rather than hand-listed: every component that maintains its own
    // scrollTop and renders a windowed slice has to name one of the two
    // windowing modules. A third, hand-rolled implementation would show up
    // here as a component with the state but neither import.
    const dir = new URL("../components/", import.meta.url);
    const windowed = readdirSync(dir)
      .filter((name) => name.endsWith(".svelte"))
      .map((name) => ({ name, source: readFileSync(new URL(name, dir), "utf8") }))
      .filter(({ source }) => /\blet (?:scrollTop|viewportHeight)\b/.test(source))
      .filter(({ source }) => /\b(?:visibleRows|visibleItems|win\.start)\b/.test(source));

    expect(windowed.length).toBeGreaterThan(0);
    for (const { name, source } of windowed) {
      const fixed = source.includes("computeWindow(");
      const variable = source.includes("windowFromOffsets(");
      expect(
        fixed || variable,
        `${name} windows a slice but imports neither windowing owner`,
      ).toBe(true);
      expect(fixed && variable, `${name} mixes both windowing owners`).toBe(false);
    }
  });
});

describe("VariableHeightIndex", () => {
  it("tracks measured row heights, cumulative offsets, and binary-search windowing", () => {
    const idx = new VariableHeightIndex(10, 20);
    expect(idx.totalHeight()).toBe(200);
    expect(idx.offsetOf(0)).toBe(0);
    expect(idx.offsetOf(5)).toBe(100);
    expect(idx.findStartIndex(0)).toBe(0);
    expect(idx.findStartIndex(55)).toBe(2);

    // Expand row 1 from 20px to 60px (+40px) and row 3 from 20px to 80px (+60px).
    expect(idx.setHeight(1, 60)).toBe(40);
    expect(idx.setHeight(3, 80)).toBe(60);
    expect(idx.totalHeight()).toBe(300);
    expect(idx.offsetOf(0)).toBe(0);
    expect(idx.offsetOf(1)).toBe(20);
    expect(idx.offsetOf(2)).toBe(80);
    expect(idx.offsetOf(3)).toBe(100);
    expect(idx.offsetOf(4)).toBe(180);

    // Jitter within 0.5px is ignored.
    expect(idx.setHeight(1, 60.2)).toBe(0);

    // Binary search finds the exact visible row across variable heights.
    expect(idx.findStartIndex(19)).toBe(0);
    expect(idx.findStartIndex(20)).toBe(1);
    expect(idx.findStartIndex(79)).toBe(1);
    expect(idx.findStartIndex(80)).toBe(2);
    expect(idx.findStartIndex(150)).toBe(3);
    expect(idx.findStartIndex(300)).toBe(10);

    const win = idx.computeWindow(80, 100, 1);
    // Visible rows at [80, 180) are rows 2 (80..100) and 3 (100..180); overscan 1 => [1, 5).
    expect(win).toEqual({ start: 1, end: 5 });
  });

  it("handles degenerate inputs and clamps scrollTop safely", () => {
    const empty = new VariableHeightIndex(0, 20);
    expect(empty.totalHeight()).toBe(0);
    expect(empty.computeWindow(0, 600, 5)).toEqual({ start: 0, end: 0 });
    expect(empty.clampScrollTop(500, 600)).toBe(0);

    const idx = new VariableHeightIndex(5, 20);
    expect(idx.setHeight(-1, 40)).toBe(0);
    expect(idx.setHeight(5, 40)).toBe(0);
    expect(idx.setHeight(2, Number.NaN)).toBe(0);
    expect(idx.setHeight(2, 0)).toBe(0);
    expect(idx.clampScrollTop(Number.NaN, 50)).toBe(0);
    expect(idx.clampScrollTop(500, 40)).toBe(60);
    expect(idx.computeWindow(Number.NaN, 40, 2)).toEqual({ start: 0, end: 0 });
  });
});

describe("variable-height windowing", () => {
  it("builds monotonically non-decreasing prefix-sum offsets and clamps bad heights to 0", () => {
    const offsets = buildOffsets([40, -10, Number.NaN, 120, Number.POSITIVE_INFINITY, 60]);
    expect(Array.from(offsets)).toEqual([0, 40, 40, 40, 160, 160, 220]);
    expect(Array.from(buildOffsets([]))).toEqual([0]);
  });

  it("binary-searches the first row whose bottom exceeds offset", () => {
    const offsets = buildOffsets([20, 30, 50]); // [0, 20, 50, 100]
    expect(findRowAtOffset(offsets, -5)).toBe(0);
    expect(findRowAtOffset(offsets, 0)).toBe(0);
    expect(findRowAtOffset(offsets, 19.9)).toBe(0);
    expect(findRowAtOffset(offsets, 20)).toBe(1);
    expect(findRowAtOffset(offsets, 49.9)).toBe(1);
    expect(findRowAtOffset(offsets, 50)).toBe(2);
    expect(findRowAtOffset(offsets, 99.9)).toBe(2);
    expect(findRowAtOffset(offsets, 100)).toBe(3);
    expect(findRowAtOffset(offsets, 500)).toBe(3);
  });

  it("computes variable-height windows with overscan and fail-closed guards", () => {
    // 6 rows with heights [50, 100, 30, 200, 40, 80] -> offsets [0, 50, 150, 180, 380, 420, 500]
    const offsets = buildOffsets([50, 100, 30, 200, 40, 80]);
    expect(computeVariableWindow(offsets, 0, 150, 0)).toEqual({ start: 0, end: 2 });
    expect(computeVariableWindow(offsets, 0, 151, 0)).toEqual({ start: 0, end: 3 });
    expect(computeVariableWindow(offsets, 150, 100, 1)).toEqual({ start: 1, end: 5 });
    expect(computeVariableWindow(offsets, 0, 0, 8)).toEqual({ start: 0, end: 6 });
    expect(computeVariableWindow(offsets, Number.NaN, 200, 4)).toEqual({ start: 0, end: 0 });
    expect(computeVariableWindow(buildOffsets([]), 0, 200, 4)).toEqual({ start: 0, end: 0 });
  });

  it("clamps variable scrollTop and guarantees a non-empty tail window", () => {
    expect(clampVariableScrollTop(900, 500, 200)).toBe(300);
    expect(clampVariableScrollTop(120, 500, 200)).toBe(120);
    expect(clampVariableScrollTop(Number.NaN, 500, 200)).toBe(0);
    expect(clampVariableScrollTop(100, 0, 200)).toBe(0);
    expect(ensureNonEmptyVariableWindow({ start: 6, end: 6 }, 6, 500, 200)).toEqual({ start: 5, end: 6 });
    expect(ensureNonEmptyVariableWindow({ start: 0, end: 3 }, 6, 500, 200)).toEqual({ start: 0, end: 3 });
  });

  it("computes scroll anchor delta only for rows above scrollTop", () => {
    // Rows at offsets [0, 50, 150, 250, 400]
    const prevOffsets = buildOffsets([50, 100, 100, 150]);
    // Viewport starts at scrollTop = 160 (inside row 2: 150..250).
    // Row 0 (top 0 < 160) grows +30, Row 2 (top 150 < 160) shrinks -10, Row 3 (top 250 >= 160) grows +80 (ignored).
    const delta = computeAnchorDelta(
      prevOffsets,
      [
        { index: 0, oldHeight: 50, newHeight: 80 },
        { index: 2, oldHeight: 100, newHeight: 90 },
        { index: 3, oldHeight: 150, newHeight: 230 },
      ],
      160
    );
    expect(delta).toBe(20);
    expect(computeAnchorDelta(prevOffsets, [{ index: 0, oldHeight: 50, newHeight: 80 }], 0)).toBe(0);
    expect(computeAnchorDelta(prevOffsets, [{ index: 0, oldHeight: 50, newHeight: 80 }], Number.NaN)).toBe(0);
  });
});
