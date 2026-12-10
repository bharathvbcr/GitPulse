import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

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
   * Keyboard focus uses a real CSS outline in @layer utilities so utility
   * box-shadow declarations never override it, and forced-colours mode swaps
   * the colour to Highlight so Windows High Contrast stays visible.
   */
  it("restores a real outline under forced colours", () => {
    const forced = block("@media (forced-colors: active)");
    expect(forced).toMatch(/outline:\s*2px solid Highlight/);
  });

  it("outlines every focusable control, including links, tabindex, options, and text inputs", () => {
    const focusRule = block("  button:focus-visible");
    const forced = block("@media (forced-colors: active)");
    expect(focusRule).toMatch(/outline:\s*2px solid rgb\(var\(--c-accent\)\);/);
    expect(focusRule).toContain("outline-offset: 2px;");
    expect(focusRule).not.toContain("box-shadow");
    for (const role of [
      "button:focus-visible",
      '[role="button"]:focus-visible',
      '[role="tab"]:focus-visible',
      '[role="option"]:focus-visible',
      "a:focus-visible",
      "[tabindex]:focus-visible",
      "input:focus-visible",
      "textarea:focus-visible",
      "select:focus-visible",
    ]) {
      expect(focusRule).toContain(role);
      expect(forced).toContain(role);
    }
  });

  it("keeps accessible :focus-visible outlines on gp-field and gp-select", () => {
    const field = block("@utility gp-field {");
    const select = block("@utility gp-select {");
    expect(field).toMatch(/&:focus-visible\s*\{[^}]*outline:\s*2px solid rgb\(var\(--c-accent\)\);[^}]*outline-offset:\s*2px;/);
    expect(select).toMatch(/&:focus-visible\s*\{[^}]*outline:\s*2px solid rgb\(var\(--c-accent\)\);[^}]*outline-offset:\s*2px;/);
    expect(select).not.toContain("box-shadow: var(--ring-focus)");
  });

  it("uses system colour keywords rather than theme tokens", () => {
    // In forced-colours mode the palette belongs to the user; a token would
    // be overridden and the rule would draw nothing.
    const forced = block("@media (forced-colors: active)");
    expect(forced).not.toContain("var(--c-accent)");
    expect(forced).toContain("CanvasText");
  });

  it("thickens the focus outline to 3px for a stated contrast preference", () => {
    const more = block("@media (prefers-contrast: more)");
    expect(more).toContain("--ring-focus");
    expect(more).toMatch(/outline:\s*3px solid rgb\(var\(--c-accent\)\);/);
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
