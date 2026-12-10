import { readFileSync, readdirSync } from "node:fs";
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

describe("muted text elements use opaque tokens rather than fractional opacity", () => {
  function walkSvelteFiles(dir: URL): URL[] {
    const files: URL[] = [];
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const child = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
      if (entry.isDirectory()) files.push(...walkSvelteFiles(child));
      else if (entry.name.endsWith(".svelte")) files.push(child);
    }
    return files;
  }

  it("applies no fractional opacity to muted text rules in Svelte component stylesheets", () => {
    // Dimming muted text with CSS opacity drops it below 4.5:1 and causes
    // double-dimming in forced-colors / prefers-contrast modes. Quieter text
    // must use the opaque --c-text-faint token instead.
    const offenders: string[] = [];
    const componentsRoot = new URL("../components/", import.meta.url);
    for (const file of walkSvelteFiles(componentsRoot)) {
      const source = readFileSync(file, "utf8");
      const styleMatch = source.match(/<style\b[^>]*>([\s\S]*?)<\/style>/);
      if (!styleMatch) continue;
      // Strip comments and @keyframes blocks before inspecting declaration rules.
      const style = styleMatch[1]
        .replace(/\/\*[\s\S]*?\*\//g, "")
        .replace(/@keyframes\s+[^{]+\{[\s\S]*?\}\s*\}/g, "");
      const hasMutedSummary = /(?:^|[}\s])summary\s*\{[^}]*(?:--c-text-muted|--color-textMuted)[^}]*\}/.test(style);
      const ruleRe = /([^{}@]+)\{([^{}]+)\}/g;
      for (const match of style.matchAll(ruleRe)) {
        const selector = match[1].trim();
        const body = match[2];
        if (!/\bopacity\s*:\s*0?\.\d+\b/.test(body)) continue;
        // Skip disabled/state dimming and hover-revealed icon buttons.
        if (/:disabled\b|\.disabled\b|\.dragging\b|\.dimmed\b|\.dismissed\b/.test(selector)) continue;
        const primaryClass = selector.match(/\.[\w-]+$/)?.[0];
        if (
          primaryClass &&
          new RegExp(`(?::hover|:focus-visible)[^{]*\\${primaryClass}[^{]*\\{[^}]*opacity\\s*:\\s*1\\b|\\${primaryClass}(?::hover|:focus-visible)[^{]*\\{[^}]*opacity\\s*:\\s*1\\b`).test(style)
        ) {
          continue;
        }
        const setsMutedColor = /\bcolor\s*:[^;]*(?:--c-text-muted|--color-textMuted)/.test(body);
        const dimsMutedSummaryDescendant = hasMutedSummary && /\bsummary\s+[\w.#:-]+/.test(selector);
        if (setsMutedColor || dimsMutedSummaryDescendant) {
          const rel = file.pathname.slice(componentsRoot.pathname.length);
          offenders.push(`${rel}: ${selector}`);
        }
      }
    }
    expect(offenders).toEqual([]);
  });
});
