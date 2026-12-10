import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { TAB_COLORS, TAB_COLOR_INK, TAB_COLOR_ON_INK } from "../repos/tabColors";
import { TEXT_MIN } from "./color/guard";
import { contrastRatio, parseHex, type Rgb } from "./color/oklch";

const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");

function block(header: string): string {
  const start = css.indexOf(header);
  expect(start, `${header} missing`).toBeGreaterThan(-1);
  let depth = 0;
  for (let i = start; i < css.length; i += 1) {
    if (css[i] === "{") depth += 1;
    if (css[i] === "}") {
      depth -= 1;
      if (depth === 0) return css.slice(start, i + 1);
    }
  }
  throw new Error(`unterminated block for ${header}`);
}

describe("focus is visible when the system paints the colours", () => {
  /**
   * The base rule is `outline: none` plus a box-shadow ring. Forced-colours
   * mode suppresses box-shadow and does not restore the outline, which left
   * keyboard focus with no indicator at all on Windows High Contrast.
   */
  it("restores a real outline under forced colours", () => {
    const forced = block("@media (forced-colors: active)");
    expect(forced).toMatch(/outline:\s*2px solid Highlight/);
  });

  it("rings every operated control, and forced colours outline those plus every text field", () => {
    const base = block("  button:focus-visible");
    const forced = block("@media (forced-colors: active)");
    for (const role of [
      "button:focus-visible",
      '[role="button"]:focus-visible',
      '[role="tab"]:focus-visible',
      'input[type="checkbox"]:focus-visible',
      'input[type="radio"]:focus-visible',
      'input[type="range"]:focus-visible',
      'input[type="color"]:focus-visible',
      'input[type="file"]:focus-visible',
      "select:focus-visible",
    ]) {
      expect(base).toContain(role);
    }
    for (const role of [
      "button:focus-visible",
      '[role="button"]:focus-visible',
      '[role="tab"]:focus-visible',
      "input:focus-visible",
      "textarea:focus-visible",
      "select:focus-visible",
    ]) {
      expect(forced).toContain(role);
    }
  });

  it("draws no ring on a text box being typed in (owner decision 2026-11-11)", () => {
    // A focused text box always matches :focus-visible, so the base ring drew
    // a box inside every search pill while typing. The caret marks it; the
    // forced-colours outline above still applies.
    const base = block("  button:focus-visible");
    expect(base).not.toMatch(/^\s*input:focus-visible,?$/m);
    expect(base).not.toMatch(/^\s*textarea:focus-visible,?$/m);
  });

  it("uses system colour keywords rather than theme tokens", () => {
    // In forced-colours mode the palette belongs to the user; a token would
    // be overridden and the rule would draw nothing.
    const forced = block("@media (forced-colors: active)");
    expect(forced).not.toContain("var(--c-accent)");
    expect(forced).toContain("CanvasText");
  });

  it("thickens the ring for a stated contrast preference", () => {
    expect(block("@media (prefers-contrast: more)")).toContain("--ring-focus");
  });

  it("defers inline repository badge colors to system CanvasText in forced-colors mode", () => {
    const forced = block("@media (forced-colors: active)");
    expect(forced).toContain(".repo-logo-tile:not([data-has-image])");
    expect(forced).toContain("color: CanvasText !important;");
  });
});

describe("adaptive badge ink and muted-on-tint token meet WCAG AA contrast", () => {
  const darkStart = css.indexOf("html.dark {");
  const darkCss = css.slice(darkStart, css.indexOf("\n  }", darkStart));
  const lightCss = css.match(/html\.light\s*\{([\s\S]*?)\n  \}/)?.[1] ?? "";
  const blocks = { dark: darkCss, light: lightCss } as const;

  function triplet(theme: "dark" | "light", name: string): Rgb {
    const match = blocks[theme].match(new RegExp(`--${name}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+)`));
    if (!match) throw new Error(`missing --${name} in ${theme}`);
    return [Number(match[1]), Number(match[2]), Number(match[3])];
  }

  function over(fg: Rgb, bg: Rgb, alpha: number): Rgb {
    return [
      fg[0] * alpha + bg[0] * (1 - alpha),
      fg[1] * alpha + bg[1] * (1 - alpha),
      fg[2] * alpha + bg[2] * (1 - alpha),
    ];
  }

  it.each(TAB_COLORS)("pairs TAB_COLOR_INK[%s] with >= 4.5:1 TAB_COLOR_ON_INK", (color) => {
    const fill = parseHex(TAB_COLOR_INK[color]);
    const ink = parseHex(TAB_COLOR_ON_INK[color]);
    expect(fill).not.toBeNull();
    expect(ink).not.toBeNull();
    expect(contrastRatio(ink!, fill!)).toBeGreaterThanOrEqual(TEXT_MIN);
  });

  it.each(["dark", "light"] as const)("keeps --c-text-muted-on-tint >= 4.5:1 on 10% and 12% accent tints (%s)", (theme) => {
    const ink = triplet(theme, "c-text-muted-on-tint");
    const accent = triplet(theme, "c-accent");
    for (const surfaceName of ["c-bg", "c-surface", "c-surface-hover"]) {
      const surface = triplet(theme, surfaceName);
      for (const alpha of [0.1, 0.12] as const) {
        expect(
          contrastRatio(ink, over(accent, surface, alpha)),
          `${theme} ${surfaceName} @ ${alpha}`,
        ).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    }
  });
});

describe("native fields keep theme ink in WKWebView", () => {
  it("sets -webkit-text-fill-color on shared field chrome so transparent glass cannot revert to black", () => {
    // `color` is ignored by WebKit form controls when the page background is
    // transparent (macOSPrivateApi). The fill colour is what actually paints.
    const field = block("@utility gp-field {");
    expect(field).toContain("-webkit-text-fill-color: rgb(var(--c-text))");
    expect(field).toMatch(/::placeholder[\s\S]*-webkit-text-fill-color:\s*rgb\(var\(--c-text-faint\)\);/);
    // An opaque role, not the muted colour at 60% alpha: faint is held to 4.5:1 on every surface.
    expect(field).not.toMatch(/--c-text-muted\) \/ 0\.6|placeholder:text-textMuted\/60/);
    const select = block("@utility gp-select {");
    expect(select).toContain("-webkit-text-fill-color: rgb(var(--c-text))");
  });
});

describe("stylesheet carries no rules the shipped webviews cannot reach", () => {
  it("has no Gecko-only pseudo-elements", () => {
    // Every GitPulse target is WebKit (macOS, Linux) or Chromium (Windows).
    // The dead block also disagreed with the live one on thumb size, which is
    // how a stale copy misleads the next person to touch it.
    expect(css).not.toContain("-moz-range-track");
    expect(css).not.toContain("-moz-range-thumb");
  });
});
