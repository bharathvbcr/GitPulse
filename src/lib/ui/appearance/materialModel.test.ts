import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  SHIPPED_BLOB_ALPHAS,
  SHIPPED_STACK,
  grounds,
  inks,
  materialIntensityFloor,
  measureFloor,
  measureTierFloors,
  over,
  thicken,
  worstContrast,
} from "./materialModel";
import { MATERIAL_FLOOR, MATERIAL_TIER_FLOORS } from "./apply";
import { TEXT_MIN } from "../color/guard";

const css = readFileSync(new URL("../../../app.css", import.meta.url), "utf8");

/** The text of one theme's `html.macos` material block. */
function block(selector: "html.macos" | "html.macos.light"): string {
  const start = css.indexOf(`\n${selector} {\n  /* The hue field`);
  const lightStart = css.indexOf(`\n${selector} {\n  /* Light surfaces invert`);
  const at = selector === "html.macos" ? start : lightStart;
  expect(at, `${selector} material block missing`).toBeGreaterThan(-1);
  return css.slice(at, css.indexOf("\n}", at));
}

describe("the model is the stylesheet", () => {
  it("transcribes the shipped veil and the shipped alphas of every layer", () => {
    const dark = block("html.macos");
    const light = block("html.macos.light");
    expect(dark).toMatch(/--mac-shell-veil:\s*0\.55/);
    expect(light).toMatch(/--mac-shell-veil:\s*0\.62/);
    // Per-tier hooks fall back to `--gp-material`; chrome composites `--c-bg` from alpha 0.
    expect(dark).toContain("--mac-chrome-fill: rgb(var(--c-bg) / var(--gp-material-chrome, var(--gp-material, 0)));");
    expect(dark).toContain("calc(0.4 + 0.6 * var(--gp-material-glass, var(--gp-material, 0)))"); // dark glass
    expect(light).toContain("calc(0.58 + 0.42 * var(--gp-material-glass, var(--gp-material, 0)))"); // light glass
    expect(dark).toContain("calc(0.46 + 0.54 * var(--gp-material-plate, var(--gp-material, 0)))"); // dark plate
    expect(light).toContain("calc(0.6 + 0.4 * var(--gp-material-plate, var(--gp-material, 0)))"); // light plate
    expect(css).toContain("calc(0.6 + 0.4 * var(--gp-material-sidebar, var(--gp-material, 0)))"); // light sidebar
    expect(css).toContain("calc(0.42 + 0.58 * var(--gp-material, 0))"); // dark --mac-fill-bg
    expect(css).toContain("calc(0.5 + 0.5 * var(--gp-material, 0))"); // dark --mac-fill-surface
    expect(css).toContain("calc(0.78 + 0.22 * var(--gp-material, 0))"); // dark hover
    expect(css).toContain("calc(0.52 + 0.48 * var(--gp-material, 0))"); // light fill-bg
    expect(css).toContain("calc(0.6 + 0.4 * var(--gp-material, 0))"); // light surface
    expect(css).toContain("calc(0.82 + 0.18 * var(--gp-material, 0))"); // light hover
    // Per-blob CSS alphas for --mac-hue-a (0.5), b (0.38), c (0.42), d (0.3).
    expect(css).toContain("rgb(var(--mac-hue-a) / calc(0.5 * var(--mac-hue-gain)))");
    expect(css).toContain("rgb(var(--mac-hue-b) / calc(0.38 * var(--mac-hue-gain)))");
    expect(css).toContain("rgb(var(--mac-hue-c) / calc(0.42 * var(--mac-hue-gain)))");
    expect(css).toContain("rgb(var(--mac-hue-d) / calc(0.3 * var(--mac-hue-gain)))");
    const dk = SHIPPED_STACK.dark;
    const lt = SHIPPED_STACK.light;
    expect([dk.chrome.alpha, dk.sidebar.alpha, dk.glass.alpha, dk.plate.alpha, dk.surface.alpha, dk.fillBg.alpha, dk.hover.alpha]).toEqual([
      0, 0.4, 0.4, 0.46, 0.5, 0.42, 0.78,
    ]);
    expect([lt.chrome.alpha, lt.sidebar.alpha, lt.glass.alpha, lt.plate.alpha, lt.surface.alpha, lt.fillBg.alpha, lt.hover.alpha]).toEqual([
      0, 0.6, 0.58, 0.6, 0.6, 0.52, 0.82,
    ]);
    expect(dk.blobAlphas).toEqual(SHIPPED_BLOB_ALPHAS);
    expect(lt.blobAlphas).toEqual(SHIPPED_BLOB_ALPHAS);
  });

  it("thickening keeps the alpha at intensity 0 and reaches opaque at 1", () => {
    for (const a of [0.42, 0.46, 0.5, 0.6, 0.78, 0.82]) {
      expect(thicken(a, 0)).toBe(a);
      expect(thicken(a, 1)).toBe(1);
    }
  });

  it("composites source-over", () => {
    expect(over([255, 255, 255], 0.5, [0, 0, 0])).toEqual([127.5, 127.5, 127.5]);
    expect(over([10, 20, 30], 1, [200, 200, 200])).toEqual([10, 20, 30]);
  });
});

describe("the measured floor", () => {
  it("covers the extremes: both desktops, every blob, all seven surface kinds", () => {
    const all = grounds("dark", 0);
    expect(new Set(all.map((ground) => ground.desktop))).toEqual(new Set(["white", "black"]));
    expect(new Set(all.map((ground) => ground.kind))).toEqual(
      new Set(["chrome", "sidebar", "glass", "plate", "panel", "field", "hover"]),
    );
    expect(new Set(all.map((ground) => ground.blob)).size).toBe(5);
  });

  it("finds shallow chrome under AA at intensity 0 over contrasting desktops in both modes", () => {
    const darkShipped = measureFloor("dark").atShipped.textMuted;
    expect(darkShipped.ground.kind).toBe("chrome");
    expect(darkShipped.ground.desktop).toBe("white");
    expect(darkShipped.ratio).toBeLessThan(TEXT_MIN);

    const lightShipped = measureFloor("light").atShipped.textMuted;
    expect(lightShipped.ground.kind).toBe("chrome");
    expect(lightShipped.ground.desktop).toBe("black");
    expect(lightShipped.ratio).toBeLessThan(TEXT_MIN);
  });

  it("measures independent per-tier floors that reach 4.5:1 while keeping workspace panels translucent", () => {
    for (const appearance of ["dark", "light"] as const) {
      const measured = measureTierFloors(appearance);
      expect(measured.atFloors.text.ratio).toBeGreaterThanOrEqual(TEXT_MIN);
      expect(measured.atFloors.textMuted.ratio).toBeGreaterThanOrEqual(TEXT_MIN);
      // Workspace panels stay translucent (< 1) at default settings even when shallow tiers hold a higher floor.
      expect(measured.floors.workspace).toBe(0);
      expect(measured.floors.chrome).toBeGreaterThan(0);
      expect(measured.floors.plate).toBeGreaterThan(0);
      expect(measured.floors.plate).toBeLessThan(1);

      // One step below each non-zero shallow tier floor fails AA.
      for (const tier of ["chrome", "sidebar", "glass", "plate"] as const) {
        const floor = measured.floors[tier];
        if (floor <= 0) continue;
        const below = Math.round((floor - 0.05) * 100) / 100;
        const worstText = worstContrast(appearance, below, inks(appearance).text, undefined, [tier]).ratio;
        const worstMuted = worstContrast(appearance, below, inks(appearance).textMuted, undefined, [tier]).ratio;
        expect(Math.min(worstText, worstMuted), `${appearance} ${tier} at ${below}`).toBeLessThan(TEXT_MIN);
      }
    }
  });

  it("clamps the uniform measureFloor to the intensity at which every ground passes", () => {
    for (const appearance of ["dark", "light"] as const) {
      const measured = measureFloor(appearance);
      expect(measured.atFloor.text.ratio).toBeGreaterThanOrEqual(TEXT_MIN);
      expect(measured.atFloor.textMuted.ratio).toBeGreaterThanOrEqual(TEXT_MIN);
      const below = worstContrast(appearance, Math.round((measured.floor - 0.05) * 100) / 100, inks(appearance).textMuted);
      expect(below.ratio).toBeLessThan(TEXT_MIN);
    }
  });

  it("is monotone: more opaque never costs contrast", () => {
    for (const appearance of ["dark", "light"] as const) {
      let previous = 0;
      for (let t = 0; t <= 1.0001; t += 0.05) {
        const { ratio } = worstContrast(appearance, t, inks(appearance).textMuted);
        // Rounding of the last step aside, the worst case only improves.
        expect(ratio).toBeGreaterThanOrEqual(previous - 0.15);
        previous = Math.max(previous, ratio);
      }
    }
  });

  it("is what the applier clamps to", () => {
    expect(MATERIAL_TIER_FLOORS).toEqual({
      dark: measureTierFloors("dark").floors,
      light: measureTierFloors("light").floors,
    });
    expect(MATERIAL_FLOOR).toEqual({
      dark: MATERIAL_TIER_FLOORS.dark.workspace,
      light: MATERIAL_TIER_FLOORS.light.workspace,
    });
    expect(materialIntensityFloor()).toBe(Math.max(MATERIAL_FLOOR.dark, MATERIAL_FLOOR.light));
  });
});

describe("a derived palette", () => {
  it("reproduces the shipped tier floors when it is the shipped palette (parity with the stylesheet model)", async () => {
    const { deriveTokens, SHIPPED_BASE_HEX, SHIPPED_CONTRAST } = await import("../color/derive");
    const { derivedPalette } = await import("./materialModel");
    const { ACCENTS } = await import("../accents");
    const { formatHex } = await import("../color/oklch");
    for (const appearance of ["dark", "light"] as const) {
      const derived = deriveTokens(
        { base: SHIPPED_BASE_HEX[appearance], accent: formatHex(ACCENTS[0].rgb[appearance]), contrast: SHIPPED_CONTRAST },
        appearance,
      );
      if (!derived.ok) throw new Error("shipped palette refused");
      const stack = SHIPPED_STACK[appearance];
      const palette = derivedPalette(appearance, derived.tokens, { blobs: stack.blobs, gain: stack.gain });
      expect(measureTierFloors(appearance, palette).floors).toEqual(measureTierFloors(appearance).floors);
      expect(worstContrast(appearance, 0, palette.textMuted, palette).ratio).toBeCloseTo(
        worstContrast(appearance, 0, inks(appearance).textMuted).ratio,
        1,
      );
    }
  });

  it("measures a palette with weaker muted text to higher tier floors than the shipped one", async () => {
    const { derivedPalette } = await import("./materialModel");
    const stack = SHIPPED_STACK.dark;
    // The shipped dark ladder with its muted ink pulled toward the ground: a
    // theme like that cannot be held to the shipped tier floors.
    const tokens = {
      "--c-bg": "11 14 23",
      "--c-surface": "20 26 41",
      "--c-surface-hover": "31 39 58",
      "--c-text": "233 237 248",
      "--c-text-muted": "128 140 168",
    };
    const palette = derivedPalette("dark", tokens, { blobs: stack.blobs, gain: stack.gain });
    const measured = measureTierFloors("dark", palette).floors;
    const shipped = measureTierFloors("dark").floors;
    expect(measured.chrome).toBeGreaterThan(shipped.chrome);
    expect(measured.sidebar).toBeGreaterThan(shipped.sidebar);
    expect(measured.glass).toBeGreaterThan(shipped.glass);
    expect(measured.plate).toBeGreaterThan(shipped.plate);
  });
});
