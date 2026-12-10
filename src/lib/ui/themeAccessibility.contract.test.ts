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

describe("focus is visible on every interactive control and when the system paints the colours", () => {
  it("defines @utility gp-focus-ring as a two-color dual-ring indicator (WCAG Techniques C40 & G195)", () => {
    const ring = block("@utility gp-focus-ring {");
    expect(ring).toContain("outline: 2px solid rgb(var(--c-accent));");
    expect(ring).toContain("outline-offset: 2px;");
    expect(ring).toContain("box-shadow: 0 0 0 2px rgb(var(--c-bg));");
  });

  it("applies the dual-ring focus rule in @layer utilities across all interactive controls, links, and text inputs", () => {
    const focusRule = block("  button:focus-visible,");
    expect(focusRule).toContain("@apply gp-focus-ring;");
    for (const selector of [
      "button:focus-visible",
      "a:focus-visible",
      '[role="button"]:focus-visible',
      '[role="tab"]:focus-visible',
      '[role="option"]:focus-visible',
      '[tabindex]:not([tabindex="-1"]):focus-visible',
      "input:focus-visible",
      "textarea:focus-visible",
      "select:focus-visible",
      ".gp-btn:focus-visible",
      ".gp-btn-primary:focus-visible",
      ".gp-btn-danger:focus-visible",
      ".gp-seg-btn:focus-visible",
      ".gp-scroll-cue-pill:focus-visible",
      ".gp-field:focus-visible",
      ".gp-field-multi:focus-visible",
      ".gp-select:focus-visible",
    ]) {
      expect(focusRule).toContain(selector);
    }
    // The overridden @layer base focus block must not return.
    const baseLayer = block("@layer base {\n  /* UI scale");
    expect(baseLayer).not.toContain(":focus-visible");
  });

  it("retains elevation shadows on primary buttons and active segmented tabs and uses inset offsets in tight containers", () => {
    const primaryFocus = block('  .gp-btn[data-variant="primary"]:focus-visible,');
    expect(primaryFocus).toContain("0 0 0 2px rgb(var(--c-bg)), var(--shadow-glow)");
    const activeSegFocus = block('  .gp-seg-btn[data-active="true"]:focus-visible,');
    expect(activeSegFocus).toContain("outline-offset: -2px;");
    expect(activeSegFocus).toContain("inset 0 0 0 4px rgb(var(--c-bg)), var(--shadow-bubble)");
    const tightFocus = block("  .gp-seg-btn:focus-visible,\n  .gp-segmented .gp-seg-btn:focus-visible,");
    expect(tightFocus).toContain("outline-offset: -2px;");
    expect(tightFocus).toContain("box-shadow: inset 0 0 0 4px rgb(var(--c-bg));");
  });

  it("restores a real outline under forced colours and strips the decorative inner shadow ring", () => {
    const forced = block("@media (forced-colors: active)");
    expect(forced).toMatch(/outline:\s*2px solid Highlight/);
    expect(forced).toContain("box-shadow: none;");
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
