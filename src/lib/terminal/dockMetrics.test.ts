import { describe, expect, it } from "vitest";
import {
  TERMINAL_DOCK_DEFAULT_HEIGHT,
  TERMINAL_DOCK_DEFAULT_WIDTH,
  TERMINAL_DOCK_MAX_HEIGHT,
  TERMINAL_DOCK_MAX_WIDTH,
  TERMINAL_DOCK_MIN_HEIGHT,
  TERMINAL_DOCK_MIN_VIEW_WIDTH,
  TERMINAL_DOCK_MIN_WIDTH,
  clampTerminalDockHeight,
  clampTerminalDockWidth,
  fitTerminalDockHeight,
  fitTerminalDockWidth,
  renderedTerminalDockCssHeight,
  renderedTerminalDockCssWidth,
  terminalDockCssHeight,
  terminalDockCssWidth,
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

describe("clampTerminalDockWidth", () => {
  it("keeps an in-range width and rounds to whole pixels", () => {
    expect(clampTerminalDockWidth(480)).toBe(480);
    expect(clampTerminalDockWidth(486.4)).toBe(486);
    expect(clampTerminalDockWidth(486.6)).toBe(487);
  });

  it("holds the width inside its supported bounds", () => {
    expect(clampTerminalDockWidth(100)).toBe(TERMINAL_DOCK_MIN_WIDTH);
    expect(clampTerminalDockWidth(10_000)).toBe(TERMINAL_DOCK_MAX_WIDTH);
  });

  it("falls back to the default width on non-finite input", () => {
    expect(clampTerminalDockWidth(Number.NaN)).toBe(TERMINAL_DOCK_DEFAULT_WIDTH);
    expect(clampTerminalDockWidth(Number.POSITIVE_INFINITY)).toBe(TERMINAL_DOCK_DEFAULT_WIDTH);
  });
});

describe("fitTerminalDockWidth", () => {
  it("honours the request when the workspace has room, and protects minViewWidth even in narrow workspaces", () => {
    expect(fitTerminalDockWidth(480, 1280)).toBe(480);
    expect(fitTerminalDockWidth(800, 920)).toBe(920 - TERMINAL_DOCK_MIN_VIEW_WIDTH);
    // Narrow workspace (e.g. 900px window minus 360px sidebar = 540px): view reserve wins.
    expect(fitTerminalDockWidth(480, 540)).toBe(540 - TERMINAL_DOCK_MIN_VIEW_WIDTH);
    expect(fitTerminalDockWidth(500, 400)).toBe(400 - TERMINAL_DOCK_MIN_VIEW_WIDTH);
    expect(fitTerminalDockWidth(480, 280)).toBe(0);
    // Unmeasured container falls back to the clamped request.
    expect(fitTerminalDockWidth(480, 0)).toBe(480);
  });
});

describe("terminalDockCssWidth and renderedTerminalDockCssWidth", () => {
  const evaluate = (css: string, row: number): number => {
    const m = /^max\(0px, min\((\d+)px, calc\(100% - (\d+)px\)\)\)$/.exec(css);
    if (!m) throw new Error(`unexpected shape: ${css}`);
    return Math.max(0, Math.min(Number(m[1]), row - Number(m[2])));
  };

  it("resolves width against the workspace row, agrees with fitTerminalDockWidth, and uses 100% when expanded", () => {
    expect(terminalDockCssWidth(480)).toBe(
      `max(0px, min(480px, calc(100% - ${TERMINAL_DOCK_MIN_VIEW_WIDTH}px)))`,
    );
    for (const requested of [100, 300, 480, 900, 5000]) {
      for (const row of [280, 320, 400, 540, 620, 920, 1280, 3000]) {
        expect(evaluate(terminalDockCssWidth(requested), row)).toBe(
          fitTerminalDockWidth(requested, row),
        );
      }
    }
    expect(renderedTerminalDockCssWidth(false, 620, 480)).toBe(terminalDockCssWidth(620));
    expect(renderedTerminalDockCssWidth(false, null, 480)).toBe(terminalDockCssWidth(480));
    expect(renderedTerminalDockCssWidth(true, null, 480)).toBe("100%");
    expect(renderedTerminalDockCssWidth(true, 620, 480)).toBe("100%");
  });
});
