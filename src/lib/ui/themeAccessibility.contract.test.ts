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

  it("keeps the global focus ring in @layer utilities and composes it over --gp-shadow-base", () => {
    const focusRule = block("  button:focus-visible");
    expect(focusRule).toContain("box-shadow: var(--ring-focus), var(--gp-shadow-base, 0 0 transparent);");

    const baseLayer = block("@layer base {\n  /* UI scale");
    expect(baseLayer).not.toContain("button:focus-visible");

    const utilitiesWithFocus = css.slice(css.indexOf("@layer utilities {\n  /* Keyboard focus"));
    expect(utilitiesWithFocus).toContain(focusRule);

    for (const utility of [
      "@utility gp-btn {",
      "@utility gp-btn-primary {",
      "@utility gp-btn-danger {",
      "@utility gp-scroll-cue-pill {",
      "@utility gp-seg-btn {",
    ]) {
      const body = block(utility);
      expect(body, utility).toContain("--gp-shadow-base:");
      expect(body, utility).toMatch(/box-shadow:\s*var\(--gp-shadow-base(?:,\s*0 0 transparent)?\);/);
    }
  });

  it("leaves bare text inputs and textareas with the native platform focus indicator", () => {
    // Operated controls wear --ring-focus and styled .gp-field inputs wear
    // --field-focus-edge; bare inputs and textareas must not have outline: none
    // stripped without a replacement (WCAG Failure F78).
    const focusRule = block("  button:focus-visible");
    expect(focusRule).not.toMatch(/^\s*input:focus-visible,?$/m);
    expect(focusRule).not.toMatch(/^\s*textarea:focus-visible,?$/m);
    expect(css).not.toMatch(/input:not\([^)]*\):focus-visible,\s*textarea:focus-visible\s*\{\s*outline:\s*none;/);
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
