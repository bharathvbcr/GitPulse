import { describe, expect, it } from "vitest";
import {
  TERMINAL_DOCK_COMPACT_WIDTH,
  TERMINAL_DOCK_DEFAULT_HEIGHT,
  TERMINAL_DOCK_DEFAULT_WIDTH,
  TERMINAL_DOCK_MAX_HEIGHT,
  TERMINAL_DOCK_MAX_WIDTH,
  TERMINAL_DOCK_MAX_WIDTH_RATIO,
  TERMINAL_DOCK_MIN_HEIGHT,
  TERMINAL_DOCK_MIN_VIEW_WIDTH,
  TERMINAL_DOCK_MIN_WIDTH,
  TERMINAL_DOCK_MIN_WIDTH_RATIO,
  TERMINAL_DOCK_SPLIT_WIDTH,
  activeTerminalDockPreset,
  clampTerminalDockHeight,
  clampTerminalDockWidth,
  clampTerminalDockWidthRatio,
  fitTerminalDockHeight,
  fitTerminalDockWidth,
  nudgedTerminalDockWidth,
  renderedTerminalDockCssHeight,
  renderedTerminalDockCssWidth,
  resolveTerminalDockWidth,
  snapTerminalDockWidth,
  terminalDockCssHeight,
  terminalDockCssWidth,
  terminalDockPresetWidth,
  terminalDockWidthRatioFor,
} from "./dockMetrics";

describe("clampTerminalDockHeight", () => {
  it("reserves room for the toolbar, search, status and at least two terminal rows", () => {
    expect(clampTerminalDockHeight(120)).toBeGreaterThanOrEqual(200);
  });
  it("keeps a sensible height unchanged", () => {
    expect(clampTerminalDockHeight(300)).toBe(300);
  });

  it("holds the dock inside its range", () => {
    expect(clampTerminalDockHeight(10)).toBe(TERMINAL_DOCK_MIN_HEIGHT);
    expect(clampTerminalDockHeight(10_000)).toBe(TERMINAL_DOCK_MAX_HEIGHT);
  });

  it("falls back to the default on a non-finite height", () => {
    // A persisted NaN would otherwise render a zero-pixel dock: present in
    // the DOM, invisible on screen, and with no separator left to grab.
    expect(clampTerminalDockHeight(Number.NaN)).toBe(TERMINAL_DOCK_DEFAULT_HEIGHT);
    expect(clampTerminalDockHeight(Number.POSITIVE_INFINITY)).toBe(
      TERMINAL_DOCK_DEFAULT_HEIGHT,
    );
  });

  it("snaps to whole pixels so sub-pixel drags cannot shimmer the layout", () => {
    expect(clampTerminalDockHeight(300.4)).toBe(300);
    expect(clampTerminalDockHeight(300.6)).toBe(301);
  });
});

describe("fitTerminalDockHeight", () => {
  it("honours the request when the window has room for it", () => {
    expect(fitTerminalDockHeight(300, 900)).toBe(300);
  });

  it("never lets the dock take the whole column", () => {
    // A height stored on a large display must not swallow the view when the
    // same preference is restored on a small one.
    expect(fitTerminalDockHeight(800, 600, 160)).toBe(440);
  });

  it("keeps the dock grabbable even in a window too short for both", () => {
    // Below the point where view and dock both fit, the minimum wins: a dock
    // shrunk to nothing is one the user cannot drag back.
    expect(fitTerminalDockHeight(400, 200, 160)).toBe(TERMINAL_DOCK_MIN_HEIGHT);
  });

  it("returns the clamped request before the container has been measured", () => {
    // ResizeObserver reports nothing until the first frame; a zero height
    // there means "unknown", not "no room", and must not collapse the dock.
    expect(fitTerminalDockHeight(300, 0)).toBe(300);
    expect(fitTerminalDockHeight(10_000, 0)).toBe(TERMINAL_DOCK_MAX_HEIGHT);
  });

  it("lets Expand fill a window taller than the old 900px cap", () => {
    expect(TERMINAL_DOCK_MAX_HEIGHT).toBeGreaterThan(900);
    expect(fitTerminalDockHeight(TERMINAL_DOCK_MAX_HEIGHT, 1400, 0)).toBe(1400);
    expect(fitTerminalDockHeight(TERMINAL_DOCK_MAX_HEIGHT, 2000, 0)).toBe(2000);
    expect(fitTerminalDockHeight(10_000, 3000, 0)).toBe(TERMINAL_DOCK_MAX_HEIGHT);
  });
});

describe("terminalDockCssHeight", () => {
  // The CSS length is what the dock renders, resolved by layout against the column;
  // evaluating its three terms here must agree with the arithmetic it replaced.
  const evaluate = (css: string, column: number): number => {
    const m = /^max\((\d+)px, min\((\d+)px, calc\(100% - (\d+)px\)\)\)$/.exec(css);
    if (!m) throw new Error(`unexpected shape: ${css}`);
    return Math.max(Number(m[1]), Math.min(Number(m[2]), column - Number(m[3])));
  };

  it("is a pure CSS length with no script-measured number in it", () => {
    expect(terminalDockCssHeight(300)).toBe("max(200px, min(300px, calc(100% - 160px)))");
    expect(terminalDockCssHeight(TERMINAL_DOCK_MAX_HEIGHT, 0)).toBe(
      `max(200px, min(${TERMINAL_DOCK_MAX_HEIGHT}px, calc(100% - 0px)))`,
    );
  });

  it("clamps the request before it reaches CSS", () => {
    expect(terminalDockCssHeight(10)).toContain("min(200px,");
    expect(terminalDockCssHeight(1e9)).toContain(`min(${TERMINAL_DOCK_MAX_HEIGHT}px,`);
    expect(terminalDockCssHeight(Number.NaN)).toContain("min(280px,");
  });

  it("agrees with fitTerminalDockHeight wherever the column is known", () => {
    for (const requested of [120, 280, 600, 5000]) {
      for (const column of [300, 360, 399, 400, 440, 600, 900, 2000]) {
        for (const reserve of [0, 160]) {
          expect(evaluate(terminalDockCssHeight(requested, reserve), column)).toBe(
            fitTerminalDockHeight(requested, column, reserve),
          );
        }
      }
    }
  });
});

describe("renderedTerminalDockCssHeight", () => {
  it("renders the drag value while a drag is in flight, and the stored value once it ends", () => {
    expect(renderedTerminalDockCssHeight(false, 520, 300)).toBe(terminalDockCssHeight(520));
    expect(renderedTerminalDockCssHeight(false, 520, 300)).not.toBe(terminalDockCssHeight(300));
    // Released: the drag is null and the store holds what the drag committed.
    expect(renderedTerminalDockCssHeight(false, null, 520)).toBe(terminalDockCssHeight(520));
  });

  it("gives an expanded dock the whole column: the largest request with no reserve", () => {
    const expanded = renderedTerminalDockCssHeight(true, null, 300);
    expect(expanded).toBe(terminalDockCssHeight(TERMINAL_DOCK_MAX_HEIGHT, 0));
    expect(expanded).not.toBe(terminalDockCssHeight(TERMINAL_DOCK_MAX_HEIGHT));
    // A drag started from the expanded state is not what an expanded dock renders.
    expect(renderedTerminalDockCssHeight(true, 520, 300)).toBe(expanded);
  });
});

describe("right-dock width metrics", () => {
  it("clamps width within bounds and falls back to 440px on non-finite values", () => {
    expect(clampTerminalDockWidth(100)).toBe(TERMINAL_DOCK_MIN_WIDTH);
    expect(clampTerminalDockWidth(5000)).toBe(TERMINAL_DOCK_MAX_WIDTH);
    expect(clampTerminalDockWidth(Number.NaN)).toBe(TERMINAL_DOCK_DEFAULT_WIDTH);
    expect(clampTerminalDockWidth(440.4)).toBe(440);
    expect(clampTerminalDockWidth(440.6)).toBe(441);
  });

  it("clamps and computes proportional workspace ratios", () => {
    expect(clampTerminalDockWidthRatio(null)).toBeNull();
    expect(clampTerminalDockWidthRatio(0)).toBeNull();
    expect(clampTerminalDockWidthRatio(Number.NaN)).toBeNull();
    expect(clampTerminalDockWidthRatio(0.05)).toBe(TERMINAL_DOCK_MIN_WIDTH_RATIO);
    expect(clampTerminalDockWidthRatio(0.95)).toBe(TERMINAL_DOCK_MAX_WIDTH_RATIO);
    expect(terminalDockWidthRatioFor(720, 1280)).toBe(0.5625);
    expect(terminalDockWidthRatioFor(720, 0)).toBeNull();
  });

  it("scales proportionally across displays without overflowing the workspace", () => {
    const ratio = terminalDockWidthRatioFor(720, 1280);
    expect(ratio).toBe(0.5625);
    // Moving to a 2560px monitor scales proportionally.
    expect(resolveTerminalDockWidth(720, ratio, 2560)).toBe(1440);
    // Moving to a compact 800px workspace preserves at least TERMINAL_DOCK_MIN_VIEW_WIDTH.
    const onLaptop = resolveTerminalDockWidth(720, ratio, 800);
    expect(onLaptop).toBe(450);
    expect(800 - onLaptop).toBeGreaterThanOrEqual(TERMINAL_DOCK_MIN_VIEW_WIDTH);
    // Without a stored ratio, falls back to the stored pixel width fitted to the container.
    expect(resolveTerminalDockWidth(440, null, 1000)).toBe(440);
  });

  it("snaps softly within 10px of 440px and 720px, and bypasses snapping when Alt is held", () => {
    expect(snapTerminalDockWidth(448)).toEqual({ width: 440, snappedTo: 440 });
    expect(snapTerminalDockWidth(430)).toEqual({ width: 440, snappedTo: 440 });
    expect(snapTerminalDockWidth(429)).toEqual({ width: 429, snappedTo: null });
    expect(snapTerminalDockWidth(712)).toEqual({ width: 720, snappedTo: 720 });
    expect(snapTerminalDockWidth(730)).toEqual({ width: 720, snappedTo: 720 });
    expect(snapTerminalDockWidth(731)).toEqual({ width: 731, snappedTo: null });
    expect(snapTerminalDockWidth(715, { bypass: true })).toEqual({ width: 715, snappedTo: null });
  });

  it("nudges right-dock width on ArrowLeft (grow) and ArrowRight (shrink)", () => {
    expect(nudgedTerminalDockWidth("ArrowLeft", 440)).toBe(464);
    expect(nudgedTerminalDockWidth("ArrowRight", 440)).toBe(416);
    expect(nudgedTerminalDockWidth("ArrowUp", 440)).toBeNull();
  });

  it("computes Compact (360px), Split (720px), and Wide (60%) presets and reaches 720px on a 1280px window", () => {
    // 1280px window minus 360px default sidebar = 920px workspace row.
    const workspaceOn1280 = 920;
    expect(terminalDockPresetWidth("compact", workspaceOn1280)).toBe(TERMINAL_DOCK_COMPACT_WIDTH);
    const splitWidth = fitTerminalDockWidth(terminalDockPresetWidth("split", workspaceOn1280), workspaceOn1280);
    expect(splitWidth).toBe(TERMINAL_DOCK_SPLIT_WIDTH);
    expect(splitWidth).toBeGreaterThanOrEqual(720);
    expect(terminalDockPresetWidth("wide", 1000)).toBe(600);
    expect(activeTerminalDockPreset(360, 1000)).toBe("compact");
    expect(activeTerminalDockPreset(720, 1000)).toBe("split");
    expect(activeTerminalDockPreset(600, 1000)).toBe("wide");
    expect(activeTerminalDockPreset(500, 1000)).toBeNull();
  });

  it("renders CSS width from expanded, drag, ratio, and stored width in priority order", () => {
    expect(renderedTerminalDockCssWidth(true, 500, 440, 0.5, 1000)).toBe(
      terminalDockCssWidth(TERMINAL_DOCK_MAX_WIDTH, 0),
    );
    expect(renderedTerminalDockCssWidth(false, 520, 440, 0.5, 1000)).toBe(terminalDockCssWidth(520));
    expect(renderedTerminalDockCssWidth(false, null, 440, 0.5, 1000)).toBe(terminalDockCssWidth(500));
    expect(renderedTerminalDockCssWidth(false, null, 440, null, 1000)).toBe(terminalDockCssWidth(440));
  });
});
