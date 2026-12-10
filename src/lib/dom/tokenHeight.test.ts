import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_ROW_HEIGHT_BOUNDS,
  ROW_HEIGHT_TOKENS,
  clampFallbackHeight,
  clampTokenHeight,
  normalizeBounds,
  observeTokenHeight,
  parseCssPixelValue,
  readProbeHeight,
  type TokenHeightBounds,
} from "./tokenHeight";
import { GraphRenderer, GRAPH_DENSITY_CONFIGS } from "../canvas/GraphRenderer";

const readAppCss = () =>
  readFileSync(new URL("../../app.css", import.meta.url), "utf8");

const readComponent = (rel: string) =>
  readFileSync(new URL(`../components/${rel}`, import.meta.url), "utf8");

function extractCssBlock(css: string, selector: string): Map<string, string> {
  const idx = css.indexOf(selector);
  if (idx < 0) throw new Error(`Missing CSS selector: ${selector}`);
  const open = css.indexOf("{", idx);
  let depth = 0;
  let end = -1;
  for (let i = open; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}") {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  const body = css.slice(open + 1, end);
  const map = new Map<string, string>();
  for (const match of body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
    map.set(match[1], match[2].trim());
  }
  return map;
}

describe("tokenHeight clamping and parsing guardrails", () => {
  it("normalizes inverted, negative, and non-finite bounds safely", () => {
    expect(normalizeBounds()).toEqual(DEFAULT_ROW_HEIGHT_BOUNDS);
    expect(normalizeBounds({ min: 16, max: 64 })).toEqual({ min: 16, max: 64 });
    expect(normalizeBounds({ min: 0, max: 50 })).toEqual({
      min: DEFAULT_ROW_HEIGHT_BOUNDS.min,
      max: 50,
    });
    expect(normalizeBounds({ min: 80, max: 20 })).toEqual({
      min: 80,
      max: DEFAULT_ROW_HEIGHT_BOUNDS.max,
    });
    expect(normalizeBounds({ min: 120, max: 50 })).toEqual({
      min: 120,
      max: 120,
    });
    expect(
      normalizeBounds({ min: Number.NaN, max: Number.POSITIVE_INFINITY }),
    ).toEqual(DEFAULT_ROW_HEIGHT_BOUNDS);
  });

  it("clamps fallback heights cleanly", () => {
    expect(clampFallbackHeight(24)).toBe(24);
    expect(clampFallbackHeight(24.6)).toBe(25);
    expect(clampFallbackHeight(0)).toBe(DEFAULT_ROW_HEIGHT_BOUNDS.min);
    expect(clampFallbackHeight(-10)).toBe(DEFAULT_ROW_HEIGHT_BOUNDS.min);
    expect(clampFallbackHeight(Number.NaN)).toBe(DEFAULT_ROW_HEIGHT_BOUNDS.min);
    expect(clampFallbackHeight(9999)).toBe(DEFAULT_ROW_HEIGHT_BOUNDS.max);
  });

  it("clamps hostile measured values (0px, -10px, 9999px, NaN) to per-surface bounds", () => {
    const bounds: TokenHeightBounds = { min: 16, max: 80 };
    expect(clampTokenHeight(0, 24, bounds)).toBe(16);
    expect(clampTokenHeight(-10, 24, bounds)).toBe(16);
    expect(clampTokenHeight(9999, 24, bounds)).toBe(80);
    expect(clampTokenHeight(25.4, 24, bounds)).toBe(25);
    expect(clampTokenHeight(Number.NaN, 24, bounds)).toBe(24);
    expect(clampTokenHeight(Number.POSITIVE_INFINITY, 24, bounds)).toBe(24);
  });

  it("parses CSS pixel strings accurately and rejects non-pixel strings", () => {
    expect(parseCssPixelValue("24px")).toBe(24);
    expect(parseCssPixelValue(" 26.5px ")).toBe(26.5);
    expect(parseCssPixelValue("0px")).toBe(0);
    expect(parseCssPixelValue("0")).toBe(0);
    expect(parseCssPixelValue("-10px")).toBe(-10);
    expect(parseCssPixelValue("auto")).toBeNull();
    expect(parseCssPixelValue("2rem")).toBeNull();
    expect(parseCssPixelValue("")).toBeNull();
    expect(parseCssPixelValue(null)).toBeNull();
  });
});

describe("readProbeHeight and observeTokenHeight", () => {
  it("falls back deterministically in headless Node environments without document", () => {
    const seen: number[] = [];
    const handle = observeTokenHeight("--gp-row-h-diff", 20, { min: 14, max: 96 }, (px) => {
      seen.push(px);
    });
    expect(handle.get()).toBe(20);
    expect(seen).toEqual([20]);
    handle.disconnect();
  });

  it("returns null when probe is inside a display:none subtree (zero client rects)", () => {
    const probe = {
      getBoundingClientRect: () => ({ height: 0 }),
      getClientRects: () => ({ length: 0 }),
    } as unknown as Element;
    const host = {} as Element;
    expect(readProbeHeight(probe, host, "--gp-row-h-fleet", 44)).toBeNull();
  });

  it("handles explicit 0px, negative (-10px), extreme (9999px), and garbage CSS overrides", () => {
    const makeProbe = (rectHeight: number) =>
      ({
        getBoundingClientRect: () => ({ height: rectHeight }),
        getClientRects: () => ({ length: 1 }),
      }) as unknown as Element;
    const host = {} as Element;
    const bounds = { min: 14, max: 96 };

    // Positive layout height
    expect(readProbeHeight(makeProbe(32.2), host, "--gp-row-h-diff", 20, bounds)).toBe(32);
    // Extreme layout height
    expect(readProbeHeight(makeProbe(9999), host, "--gp-row-h-diff", 20, bounds)).toBe(96);

    // Explicit -10px token override -> clamps to min
    const negStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "-10px" }
        : { height: "0px" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, negStyle)).toBe(14);

    // Explicit -2rem token override -> clamps to min
    const negRemStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "-2rem" }
        : { height: "0px" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, negRemStyle)).toBe(14);

    // Explicit 0px token override -> clamps to min
    const zeroStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "0px" }
        : { height: "0px" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, zeroStyle)).toBe(14);

    // Computed probe height in style when rect is 0 (e.g. jsdom)
    const jsdomStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "calc(20px * 1.25)" }
        : { height: "25px" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, jsdomStyle)).toBe(25);

    // Explicit non-numeric token with 0px probe -> clamps to min
    const zeroCalcStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "calc(0px * 1)" }
        : { height: "0px" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, zeroCalcStyle)).toBe(14);

    // Explicit "0" (unitless) token override -> clamps to min
    const bareZeroStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "0" }
        : { height: "auto" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, bareZeroStyle)).toBe(14);

    // Unparseable garbage token with non-px probe -> falls back cleanly
    const garbageStyle = ((el: Element) =>
      el === host
        ? { getPropertyValue: () => "not-a-length" }
        : { height: "auto" }) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, garbageStyle)).toBe(20);

    // Empty token and 0 rect (headless no-layout fallback) -> fallbackPx
    const emptyStyle = (() => ({
      getPropertyValue: () => "",
      height: "",
    })) as unknown as typeof window.getComputedStyle;
    expect(readProbeHeight(makeProbe(0), host, "--gp-row-h-diff", 20, bounds, emptyStyle)).toBe(20);

    // Probe without layout methods (minimal DOM mock) -> fallbackPx
    expect(readProbeHeight({} as Element, host, "--gp-row-h-diff", 20, bounds)).toBe(20);
  });

  it("reacts to ResizeObserver and MutationObserver updates and cleans up on disconnect", () => {
    let resizeCb: ResizeObserverCallback | null = null;
    let mutationCb: MutationCallback | null = null;
    let probeRectHeight = 20;
    let tokenValue = "20px";
    let removed = false;
    let roDisconnected = false;
    let moDisconnected = false;

    const fakeProbe = {
      style: {} as Record<string, string>,
      attrs: new Map<string, string>(),
      setAttribute(k: string, v: string) {
        this.attrs.set(k, v);
      },
      getBoundingClientRect: () => ({ height: probeRectHeight }),
      getClientRects: () => ({ length: 1 }),
      remove: () => {
        removed = true;
      },
    };

    const fakeDoc = {
      documentElement: {},
      head: {},
      body: null,
      createElement: () => fakeProbe,
    };

    const fakeHost = {
      ownerDocument: fakeDoc,
      appendChild: vi.fn(),
    } as unknown as Element;

    class FakeResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCb = cb;
      }
      observe() {}
      unobserve() {}
      disconnect() {
        roDisconnected = true;
      }
    }

    class FakeMutationObserver {
      constructor(cb: MutationCallback) {
        mutationCb = cb;
      }
      observe() {}
      disconnect() {
        moDisconnected = true;
      }
    }

    const fakeGetStyle = ((el: Element) =>
      el === fakeHost
        ? { getPropertyValue: () => tokenValue }
        : { height: `${probeRectHeight}px` }) as unknown as typeof window.getComputedStyle;

    const origDocument = globalThis.document;
    (globalThis as unknown as { document: unknown }).document = fakeDoc;
    try {
      const seen: number[] = [];
      const handle = observeTokenHeight(
        "--gp-row-h-diff",
        20,
        { min: 14, max: 96 },
        (px) => seen.push(px),
        {
          target: fakeHost,
          ResizeObserver: FakeResizeObserver as unknown as typeof ResizeObserver,
          MutationObserver: FakeMutationObserver as unknown as typeof MutationObserver,
          getComputedStyle: fakeGetStyle,
          raf: (cb) => {
            cb(0);
            return 1;
          },
          caf: () => {},
        },
      );

      expect(seen).toEqual([20]);
      expect(handle.get()).toBe(20);
      expect(fakeProbe.attrs.get("aria-hidden")).toBe("true");
      expect(fakeProbe.style.height).toBe("var(--gp-row-h-diff, 20px)");

      // Simulate density change -> spacious (23px) via ResizeObserver
      probeRectHeight = 23;
      tokenValue = "23px";
      resizeCb!(
        [{ target: fakeProbe, contentRect: { height: 23 } } as unknown as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      expect(handle.get()).toBe(23);
      expect(seen).toEqual([20, 23]);

      // Simulate hostile mod override (-10px) via MutationObserver
      probeRectHeight = 0;
      tokenValue = "-10px";
      mutationCb!([], {} as MutationObserver);
      expect(handle.get()).toBe(14);
      expect(seen).toEqual([20, 23, 14]);

      // Simulate ResizeObserver reporting 0 -> falls back to measure()
      probeRectHeight = 9999;
      tokenValue = "9999px";
      resizeCb!(
        [{ target: fakeProbe, contentRect: { height: 0 } } as unknown as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      expect(handle.get()).toBe(96);
      expect(seen).toEqual([20, 23, 14, 96]);

      handle.disconnect();
      // Calling disconnect twice is a safe no-op
      handle.disconnect();
      expect(removed).toBe(true);
      expect(roDisconnected).toBe(true);
      expect(moDisconnected).toBe(true);
    } finally {
      (globalThis as unknown as { document: unknown }).document = origDocument;
    }
  });

  it("shares one document MutationObserver across multiple probes and disconnects when the last unsubscribes", () => {
    let createdObservers = 0;
    let disconnectedObservers = 0;
    let sharedCb: MutationCallback | null = null;
    let rectH = 20;

    class GlobalFakeMO {
      constructor(cb: MutationCallback) {
        createdObservers++;
        sharedCb = cb;
      }
      observe() {}
      disconnect() {
        disconnectedObservers++;
      }
    }

    const fakeDoc = {
      documentElement: {},
      head: {},
      body: {
        ownerDocument: null as unknown,
        appendChild: vi.fn(),
      },
      createElement: () => ({
        style: {} as Record<string, string>,
        setAttribute() {},
        getBoundingClientRect: () => ({ height: rectH }),
        getClientRects: () => ({ length: 1 }),
        remove: vi.fn(),
      }),
    };
    fakeDoc.body.ownerDocument = fakeDoc;

    const origDoc = globalThis.document;
    const origMO = globalThis.MutationObserver;
    (globalThis as unknown as { document: unknown }).document = fakeDoc;
    (globalThis as unknown as { MutationObserver: unknown }).MutationObserver = GlobalFakeMO;
    try {
      const seenA: number[] = [];
      const seenB: number[] = [];
      const hA = observeTokenHeight("--gp-row-h-diff", 20, { min: 14, max: 96 }, (px) => seenA.push(px));
      const hB = observeTokenHeight("--gp-row-h-tree", 26, { min: 16, max: 96 }, (px) => seenB.push(px));

      expect(createdObservers).toBe(1);

      rectH = 28;
      sharedCb!([], {} as MutationObserver);
      expect(seenA).toEqual([20, 28]);
      expect(seenB).toEqual([20, 28]);

      hA.disconnect();
      expect(disconnectedObservers).toBe(0);
      hB.disconnect();
      expect(disconnectedObservers).toBe(1);
    } finally {
      (globalThis as unknown as { document: unknown }).document = origDoc;
      (globalThis as unknown as { MutationObserver: unknown }).MutationObserver = origMO;
    }
  });

  it("falls back cleanly when document has no host element or createElement", () => {
    const origDoc = globalThis.document;
    (globalThis as unknown as { document: unknown }).document = {
      body: null,
      documentElement: null,
    };
    try {
      const seen: number[] = [];
      const handle = observeTokenHeight("--gp-row-h-diff", 20, { min: 14, max: 96 }, (px) =>
        seen.push(px),
      );
      expect(handle.get()).toBe(20);
      expect(seen).toEqual([20]);
      handle.disconnect();
    } finally {
      (globalThis as unknown as { document: unknown }).document = origDoc;
    }
  });

  it("handles missing MutationObserver and ignores callbacks fired after disconnect", () => {
    let resizeCb: ResizeObserverCallback | null = null;
    class DeferredRO {
      constructor(cb: ResizeObserverCallback) {
        resizeCb = cb;
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }

    const fakeProbe = {
      style: {} as Record<string, string>,
      setAttribute() {},
      getBoundingClientRect: () => ({ height: 0 }),
      getClientRects: () => ({ length: 0 }),
      remove: vi.fn(),
    };

    const fakeDoc = {
      documentElement: {
        appendChild: vi.fn(),
      },
      body: null,
      head: null,
      createElement: () => fakeProbe,
    };

    const origDoc = globalThis.document;
    const origMO = globalThis.MutationObserver;
    (globalThis as unknown as { document: unknown }).document = fakeDoc;
    (globalThis as unknown as { MutationObserver: unknown }).MutationObserver = undefined;
    try {
      // Uses default bounds, no onChange, falls back to documentElement
      const handle = observeTokenHeight("--gp-row-h-diff", 20, undefined, undefined, {
        ResizeObserver: DeferredRO as unknown as typeof ResizeObserver,
        raf: (cb) => {
          cb(0);
          return 1;
        },
        caf: () => {},
      });
      expect(handle.get()).toBe(20);
      handle.disconnect();
      // Callback after disconnect is ignored
      resizeCb!(
        [{ target: fakeProbe, contentRect: { height: 40 } } as unknown as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      expect(handle.get()).toBe(20);
    } finally {
      (globalThis as unknown as { document: unknown }).document = origDoc;
      (globalThis as unknown as { MutationObserver: unknown }).MutationObserver = origMO;
    }
  });
});

describe("CSS token contract in src/app.css", () => {
  const css = readAppCss();
  const root = extractCssBlock(css, "\n  :root {\n    /* The three border-opacity");
  const compact = extractCssBlock(css, 'html[data-density="compact"]');
  const comfortable = extractCssBlock(css, 'html[data-density="comfortable"]');
  const spacious = extractCssBlock(css, 'html[data-density="spacious"]');

  const parseCalcBasePx = (expr: string | undefined): number => {
    expect(expr).toBeDefined();
    const match = /^calc\((\d+)px \* var\(--ui-font-scale, 1\)\)$/.exec(expr!);
    expect(match, `Expected calc(<N>px * var(--ui-font-scale, 1)), got ${expr}`).not.toBeNull();
    return Number(match![1]);
  };

  it("declares every ROW_HEIGHT_TOKENS entry in :root and all three density steps with --ui-font-scale", () => {
    for (const [surface, spec] of Object.entries(ROW_HEIGHT_TOKENS)) {
      const rootPx = parseCalcBasePx(root.get(spec.token));
      const compactPx = parseCalcBasePx(compact.get(spec.token));
      const comfortablePx = parseCalcBasePx(comfortable.get(spec.token));
      const spaciousPx = parseCalcBasePx(spacious.get(spec.token));

      expect(rootPx, `${surface} :root matches fallback`).toBe(spec.fallback);
      expect(comfortablePx, `${surface} comfortable matches :root`).toBe(rootPx);
      expect(compactPx, `${surface} compact < comfortable`).toBeLessThan(comfortablePx);
      expect(comfortablePx, `${surface} comfortable < spacious`).toBeLessThan(spaciousPx);
      expect(compactPx, `${surface} compact >= min bound`).toBeGreaterThanOrEqual(spec.bounds.min);
      expect(spaciousPx, `${surface} spacious <= max bound`).toBeLessThanOrEqual(spec.bounds.max);
    }
  });
});

describe("VirtualList scroll-path performance guardrail", () => {
  it("never calls getComputedStyle, getBoundingClientRect, or observeTokenHeight inside handleScroll", () => {
    const source = readComponent("VirtualList.svelte");
    const match = /function handleScroll\([^)]*\)\s*\{([^}]*)\}/.exec(source);
    expect(match).not.toBeNull();
    const body = match![1];
    expect(body).not.toContain("getComputedStyle");
    expect(body).not.toContain("getBoundingClientRect");
    expect(body).not.toContain("observeTokenHeight");
    expect(body).not.toContain("readProbeHeight");
  });
});

describe("GraphRenderer.setRowHeight", () => {
  it("updates rowHeight pitch while preserving laneWidth and ignores invalid heights", () => {
    const renderer = new GraphRenderer(GRAPH_DENSITY_CONFIGS.comfortable);
    const originalLaneWidth = renderer.getConfig().laneWidth;
    renderer.setRowHeight(45);
    expect(renderer.getConfig().rowHeight).toBe(45);
    expect(renderer.getConfig().laneWidth).toBe(originalLaneWidth);

    renderer.setRowHeight(0);
    renderer.setRowHeight(-12);
    renderer.setRowHeight(Number.NaN);
    expect(renderer.getConfig().rowHeight).toBe(45);
  });
});
