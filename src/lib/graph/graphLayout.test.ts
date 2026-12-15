import { describe, expect, it } from "vitest";
import {
  MAX_GRAPH_CONTENT_WIDTH,
  clampGraphScrollLeft,
  graphClipNotice,
  graphContentBoxStyle,
  graphViewportBoxStyle,
  resolveGraphLayout,
  resolveGraphOverflow,
} from "./graphLayout";

describe("resolveGraphLayout", () => {
  it("caps a repository-wide graph before it can starve commit rows", () => {
    const layout = resolveGraphLayout({
      measuredLaneWidth: 1_900,
      avatarSlotWidth: 28,
      availableWidth: 1_840,
      widthMode: "balanced",
    });

    expect(layout.contentWidth).toBe(1_928);
    expect(layout.viewportWidth).toBe(440);
    expect(layout.remainingWidth).toBe(1_400);
    expect(layout.isHorizontallyScrollable).toBe(true);
  });

  it("keeps a hard commit-row reserve even in the Full graph-width mode", () => {
    const layout = resolveGraphLayout({
      measuredLaneWidth: 2_400,
      avatarSlotWidth: 0,
      availableWidth: 1_840,
      widthMode: "full",
    });

    expect(layout.viewportWidth).toBe(1_360);
    expect(layout.remainingWidth).toBe(480);
  });

  it("uses the packed lane width for ordinary repositories instead of a 220px pad", () => {
    const tight = resolveGraphLayout({
      measuredLaneWidth: 72,
      avatarSlotWidth: 24,
      availableWidth: 1_200,
      widthMode: "wide",
    });
    expect(tight).toMatchObject({
      contentWidth: 96,
      viewportWidth: 96,
      remainingWidth: 1_104,
      isHorizontallyScrollable: false,
    });

    const wider = resolveGraphLayout({
      measuredLaneWidth: 260,
      avatarSlotWidth: 24,
      availableWidth: 1_200,
      widthMode: "wide",
    });
    expect(wider).toMatchObject({
      contentWidth: 284,
      viewportWidth: 284,
      remainingWidth: 916,
      isHorizontallyScrollable: false,
    });
  });

  it("stays finite and bounded for corrupt or extreme measurements", () => {
    const nonFinite = resolveGraphLayout({
      measuredLaneWidth: Number.POSITIVE_INFINITY,
      avatarSlotWidth: Number.NaN,
      availableWidth: 1_000,
      widthMode: "balanced",
    });
    const extreme = resolveGraphLayout({
      measuredLaneWidth: Number.MAX_VALUE,
      avatarSlotWidth: 50,
      availableWidth: 1_000,
      widthMode: "full",
    });

    expect(nonFinite.contentWidth).toBe(220);
    expect(Number.isFinite(nonFinite.viewportWidth)).toBe(true);
    expect(Number.isFinite(extreme.contentWidth)).toBe(true);
    expect(extreme.clippedWidth).toBe(0);
    expect(extreme.viewportWidth).toBeLessThan(extreme.availableWidth);

    const invalidMode = resolveGraphLayout({
      measuredLaneWidth: 900,
      avatarSlotWidth: 0,
      availableWidth: 1_000,
      widthMode: "unexpected" as never,
    });
    expect(invalidMode.viewportWidth).toBe(440);
  });

  it("degrades proportionally in a narrow pane without overflowing it", () => {
    const layout = resolveGraphLayout({
      measuredLaneWidth: 900,
      avatarSlotWidth: 0,
      availableWidth: 320,
      widthMode: "full",
    });

    expect(layout.viewportWidth).toBe(144);
    expect(layout.remainingWidth).toBe(176);
    expect(layout.viewportWidth + layout.remainingWidth).toBe(320);
  });
});

describe("graph viewport overflow geometry", () => {
  it("locks the flex item so content width cannot inflate the gutter", () => {
    expect(graphViewportBoxStyle(440)).toBe(
      "width:440px;max-width:440px;min-width:0px;flex-basis:440px;",
    );
    expect(graphContentBoxStyle(1_928)).toBe(
      "width:1928px;min-width:1928px;height:100%;",
    );
  });

  it("stays finite for corrupt measurements", () => {
    expect(graphViewportBoxStyle(Number.NaN)).toContain("width:0px");
    expect(graphContentBoxStyle(Number.POSITIVE_INFINITY)).toContain("width:0px");
  });

  it("cues only the side that still has hidden lanes", () => {
    expect(resolveGraphOverflow(0, 440, 1_200)).toEqual({
      canScroll: true,
      showStart: false,
      showEnd: true,
    });
    expect(resolveGraphOverflow(400, 440, 1_200)).toEqual({
      canScroll: true,
      showStart: true,
      showEnd: true,
    });
    expect(resolveGraphOverflow(760, 440, 1_200)).toEqual({
      canScroll: true,
      showStart: true,
      showEnd: false,
    });
    expect(resolveGraphOverflow(0, 440, 440)).toEqual({
      canScroll: false,
      showStart: false,
      showEnd: false,
    });
  });

  it("clamps a stale pan when the graph shrinks", () => {
    expect(clampGraphScrollLeft(900, 440, 1_200)).toBe(760);
    expect(clampGraphScrollLeft(-12, 440, 1_200)).toBe(0);
    expect(clampGraphScrollLeft(Number.NaN, 440, 200)).toBe(0);
  });
});

describe("lanes past the canvas ceiling", () => {
  it("keeps full logical contentWidth past 4,096px with zero clippedWidth via horizontal canvas virtualization", () => {
    const wide = resolveGraphLayout({
      measuredLaneWidth: MAX_GRAPH_CONTENT_WIDTH + 600,
      avatarSlotWidth: 0,
      availableWidth: 1_840,
      widthMode: "full",
    });
    expect(wide.contentWidth).toBe(MAX_GRAPH_CONTENT_WIDTH + 600);
    expect(wide.clippedWidth).toBe(0);
    expect(wide.isHorizontallyScrollable).toBe(true);

    const fits = resolveGraphLayout({
      measuredLaneWidth: 300,
      avatarSlotWidth: 28,
      availableWidth: 1_840,
      widthMode: "balanced",
    });
    expect(fits.clippedWidth).toBe(0);
    expect(
      resolveGraphLayout({
        measuredLaneWidth: 9_000,
        avatarSlotWidth: 0,
        availableWidth: 0,
        widthMode: "full",
      }),
    ).toMatchObject({
      contentWidth: 9_000,
      clippedWidth: 0,
    });
  });

  it("words the cut in lanes, and says nothing when nothing is cut", () => {
    expect(graphClipNotice(0, 30)).toBeNull();
    expect(graphClipNotice(Number.NaN, 30)).toBeNull();
    expect(graphClipNotice(600, 30)).toContain("20 branch columns extend past the 4,096 px");
    expect(graphClipNotice(10, 30)).toContain("1 branch column extends");
    expect(graphClipNotice(600, 0)).toContain("Some branch columns extend");
  });
});
