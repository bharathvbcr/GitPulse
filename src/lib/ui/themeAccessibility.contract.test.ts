import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const srcDir = fileURLToPath(new URL("../../", import.meta.url));
const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");

function collectSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectSvelteFiles(full));
    else if (entry.isFile() && entry.name.endsWith(".svelte")) out.push(full);
  }
  return out;
}

/**
 * Removes `@layer ... { ... }` blocks from a stylesheet so remaining rules are
 * guaranteed to be unlayered (which outrank `@layer utilities` forced-colors).
 */
function stripLayeredBlocks(stylesheet: string): string {
  let out = "";
  let i = 0;
  while (i < stylesheet.length) {
    const layerIdx = stylesheet.indexOf("@layer", i);
    if (layerIdx === -1) {
      out += stylesheet.slice(i);
      break;
    }
    out += stylesheet.slice(i, layerIdx);
    const braceIdx = stylesheet.indexOf("{", layerIdx);
    const semiIdx = stylesheet.indexOf(";", layerIdx);
    if (braceIdx === -1 || (semiIdx !== -1 && semiIdx < braceIdx)) {
      i = semiIdx === -1 ? stylesheet.length : semiIdx + 1;
      continue;
    }
    let depth = 0;
    let j = braceIdx;
    for (; j < stylesheet.length; j += 1) {
      if (stylesheet[j] === "{") depth += 1;
      else if (stylesheet[j] === "}") {
        depth -= 1;
        if (depth === 0) {
          j += 1;
          break;
        }
      }
    }
    i = j;
  }
  return out;
}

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

  it("scopes text-input focus-visible outline suppression to gp-field wrappers so unwrapped inputs keep native outlines", () => {
    // No unscoped `input:not(...):focus-visible` or bare `textarea:focus-visible`
    // rule may suppress outlines globally in app.css.
    const focusBaseStart = css.lastIndexOf("@layer base {", css.indexOf("button:focus-visible"));
    expect(focusBaseStart, "@layer base containing focus rules missing").toBeGreaterThan(-1);
    let depth = 0;
    let focusBaseEnd = focusBaseStart;
    for (let i = focusBaseStart; i < css.length; i += 1) {
      if (css[i] === "{") depth += 1;
      else if (css[i] === "}") {
        depth -= 1;
        if (depth === 0) {
          focusBaseEnd = i + 1;
          break;
        }
      }
    }
    const baseLayer = css.slice(focusBaseStart, focusBaseEnd);
    expect(baseLayer).not.toMatch(/^\s*input:not\(/m);
    expect(baseLayer).not.toMatch(/^\s*textarea:focus-visible/m);

    const fieldSuppressionStart = baseLayer.indexOf("input.gp-field:not(");
    expect(fieldSuppressionStart, "scoped .gp-field outline suppression rule missing").toBeGreaterThan(-1);
    const fieldSuppressionRule = baseLayer.slice(
      fieldSuppressionStart,
      baseLayer.indexOf("}", fieldSuppressionStart) + 1,
    );
    expect(fieldSuppressionRule).toContain("textarea.gp-field-multi:focus-visible");
    expect(fieldSuppressionRule).toContain(".gp-field input:not(");
    expect(fieldSuppressionRule).toContain("outline: none;");

    const fieldUtility = block("@utility gp-field {");
    expect(fieldUtility).toMatch(/&:focus-within\s*\{[^}]*border-color:\s*var\(--field-focus-edge\)/);
  });

  it("forbids unlayered :focus outline suppression in Svelte component stylesheets", () => {
    // Unlayered component CSS outranks `@layer utilities`, so an unlayered
    // `:focus { outline: none }` would erase the forced-colors Highlight outline.
    const violations: string[] = [];
    const styleTagRe = /<style\b[^>]*>([\s\S]*?)<\/style>/gi;
    const focusOutlineNoneRe = /([^{};]*:focus(?:-(?:visible|within))?[^{};]*)\{([^}]*)\}/gi;
    for (const file of collectSvelteFiles(srcDir)) {
      const source = readFileSync(file, "utf8");
      for (const styleMatch of source.matchAll(styleTagRe)) {
        const stripped = stripLayeredBlocks(styleMatch[1].replace(/\/\*[\s\S]*?\*\//g, ""));
        for (const ruleMatch of stripped.matchAll(focusOutlineNoneRe)) {
          const body = ruleMatch[2];
          if (/\boutline(?:-style)?\s*:\s*(?:none|0)(?:\s|;|$)/i.test(body)) {
            violations.push(`${file.slice(srcDir.length)}: ${ruleMatch[1].trim()} { ${body.trim()} }`);
          }
        }
      }
    }
    expect(violations).toEqual([]);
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
