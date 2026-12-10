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
    const more = block("@media (prefers-contrast: more)");
    expect(more).toContain("--ring-focus");
    expect(more).toContain(".gp-field-shell:focus-within");
  });

  it("places @media (forced-colors: active) outside @layer utilities so it beats unlayered component styles", () => {
    const forcedStart = css.indexOf("@media (forced-colors: active)");
    expect(forcedStart).toBeGreaterThan(-1);
    // Verify forced-colors is at top-level (brace depth 0, not nested inside any @layer).
    let depth = 0;
    for (let i = 0; i < forcedStart; i += 1) {
      if (css[i] === "{") depth += 1;
      else if (css[i] === "}") depth -= 1;
    }
    expect(depth).toBe(0);
    const forced = block("@media (forced-colors: active)");
    expect(forced).toContain(".gp-field-shell");
  });

  it("keeps a visible :focus-visible indicator on bare unwrapped text inputs while field primitives use a transparent outline", () => {
    const bareStart = css.indexOf('input:not([type="checkbox"], [type="radio"], [type="range"], [type="color"], [type="file"]):focus-visible');
    expect(bareStart).toBeGreaterThan(-1);
    const bareRule = css.slice(bareStart, css.indexOf("}", bareStart) + 1);
    expect(bareRule).toContain("outline: 2px solid rgb(var(--c-accent))");

    const wrappedStart = css.indexOf("input:is(.gp-field, .gp-field-multi)");
    expect(wrappedStart).toBeGreaterThan(bareStart);
    const wrappedRule = css.slice(wrappedStart, css.indexOf("}", wrappedStart) + 1);
    expect(wrappedRule).toContain(":is(.gp-field, .gp-field-multi, .gp-field-shell)");
    expect(wrappedRule).toContain("outline: 2px solid transparent");
  });

  it("defines @utility gp-field-shell with focus border, focus-visible ring, and transparent inner input outline", () => {
    const shell = block("@utility gp-field-shell {").replace(/\/\*[\s\S]*?\*\//g, "");
    expect(shell).toContain("border-color: var(--field-focus-edge);");
    expect(shell).toContain("&:has(:is(input, textarea):focus-visible)");
    expect(shell).toContain("box-shadow: var(--ring-focus);");
    expect(shell).toContain("outline: 2px solid transparent;");
    expect(shell).not.toMatch(/outline:\s*none/);
  });

  it("meets WCAG 2.2 SC 1.4.11 (3:1 non-text contrast) for --field-focus-edge in both dark and light themes", () => {
    const srgbToLin = (c: number) => {
      const s = c / 255;
      return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    const luminance = ([r, g, b]: [number, number, number]) =>
      0.2126 * srgbToLin(r) + 0.7152 * srgbToLin(g) + 0.0722 * srgbToLin(b);
    const blend = (
      fg: [number, number, number],
      bg: [number, number, number],
      alpha: number,
    ): [number, number, number] => [
      Math.round(fg[0] * alpha + bg[0] * (1 - alpha)),
      Math.round(fg[1] * alpha + bg[1] * (1 - alpha)),
      Math.round(fg[2] * alpha + bg[2] * (1 - alpha)),
    ];
    const contrast = (c1: [number, number, number], c2: [number, number, number]) => {
      const l1 = luminance(c1);
      const l2 = luminance(c2);
      return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    };
    const parseTriplet = (src: string, token: string): [number, number, number] => {
      const m = new RegExp(`${token}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+);`).exec(src);
      expect(m, `${token} missing`).not.toBeNull();
      return [Number(m![1]), Number(m![2]), Number(m![3])];
    };

    for (const themeHeader of ["html.dark {", "html.light {"]) {
      const theme = block(themeHeader);
      const accent = parseTriplet(theme, "--c-accent");
      const alphaMatch = /--field-focus-edge:\s*rgb\(var\(--c-accent\)\s*\/\s*(0?\.\d+|1)\);/.exec(theme);
      expect(alphaMatch, `${themeHeader} --field-focus-edge missing`).not.toBeNull();
      const alpha = Number(alphaMatch![1]);
      for (const surfaceToken of ["--c-bg", "--c-surface", "--c-surface-hover"]) {
        const bg = parseTriplet(theme, surfaceToken);
        const ratio = contrast(blend(accent, bg, alpha), bg);
        expect(ratio, `${themeHeader} --field-focus-edge vs ${surfaceToken}`).toBeGreaterThanOrEqual(3);
      }
    }
  });

  it("adopts gp-field-shell and removes outline-none / outline: none across all six affected composite inputs", () => {
    const cases: Array<{ rel: string; marker: string; styleCheck?: RegExp }> = [
      { rel: "../components/UnifiedPatchView.svelte", marker: 'aria-label="Filter changed files"' },
      { rel: "../components/BrowserElementPicker.svelte", marker: 'data-testid="browser-pick-search"' },
      { rel: "../components/TurnCheckpointsPanel.svelte", marker: 'aria-label="Filter turn checkpoints"' },
      { rel: "../components/TerminalSession.svelte", marker: 'aria-label="Find in terminal"' },
      {
        rel: "../components/TaskDuePicker.svelte",
        marker: 'data-testid="task-due-phrase"',
        styleCheck: /\.phrase\s*\{[^}]*outline\s*:\s*none/,
      },
      {
        rel: "../components/mavi/MaviNewThread.svelte",
        marker: 'class="mavi-hero ',
        styleCheck: /\.mavi-hero-input\s*\{[^}]*outline\s*:\s*none/,
      },
    ];

    for (const { rel, marker, styleCheck } of cases) {
      const src = readFileSync(new URL(rel, import.meta.url), "utf8");
      const at = src.indexOf(marker);
      expect(at, `${rel} missing ${marker}`).toBeGreaterThan(-1);
      const windowStart = Math.max(0, at - 600);
      const windowEnd = Math.min(src.length, at + 1000);
      const snippet = src.slice(windowStart, windowEnd);
      expect(snippet, `${rel} should adopt gp-field-shell`).toContain("gp-field-shell");
      expect(snippet, `${rel} should not suppress input focus with outline-none`).not.toContain("outline-none");
      if (styleCheck) {
        expect(src, `${rel} should not suppress input focus with outline: none`).not.toMatch(styleCheck);
      }
    }
  });

  it("moves the gp-field edge to --field-focus-edge when a wrapped input takes focus", () => {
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
