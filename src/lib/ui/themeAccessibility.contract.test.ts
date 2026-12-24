// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/** The operated-control ring rule: one `:where(...)` list, then `:focus-visible`. */
const RING_RULE = "  :where(\n      button,";

/** The hosts the ring rule names, one per entry of its `:where(...)` list. */
function ringHosts(): string[] {
  const rule = block(RING_RULE);
  const list = /^\s*:where\(([^{]*)\):focus-visible \{/.exec(rule);
  expect(list, "ring rule is not `:where(...):focus-visible`").not.toBeNull();
  return list![1].split(",").map((host) => host.trim());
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
    const forced = block("@media (forced-colors: active)");
    expect(ringHosts()).toEqual([
      "button",
      '[role="button"]',
      '[role="tab"]',
      'input[type="checkbox"]',
      'input[type="radio"]',
      'input[type="range"]',
      'input[type="color"]',
      'input[type="file"]',
      "select",
    ]);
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
    const hosts = ringHosts();
    expect(hosts).not.toContain("input");
    expect(hosts).not.toContain("textarea");
  });

  it("keeps the operated-control ring in the utilities layer, drawn over the resting shadow", () => {
    // Every `@utility` lands in the utilities layer, which outranks base
    // whatever the specificity: from base, the resting box-shadow of these
    // five replaced the ring on a focused button.
    const ring = block(RING_RULE);
    expect(ring).toContain("box-shadow: var(--ring-focus), var(--gp-shadow-base, 0 0 transparent);");
    const ringAt = css.indexOf(RING_RULE);
    const layerAt = css.lastIndexOf("\n@layer ", ringAt);
    expect(css.slice(layerAt + 1, css.indexOf("{", layerAt))).toBe("@layer utilities ");

    for (const utility of [
      "@utility gp-btn {",
      "@utility gp-btn-primary {",
      "@utility gp-btn-danger {",
      "@utility gp-scroll-cue-pill {",
      "@utility gp-seg-btn {",
    ]) {
      const body = block(utility);
      expect(body, utility).toContain("--gp-shadow-base:");
      // One box-shadow, at the utility's own level, reading the variable. A
      // variant or state that set box-shadow itself would outrank the ring.
      expect(body.match(/box-shadow:[^;]*;/g), utility).toEqual([
        expect.stringMatching(/^box-shadow: var\(--gp-shadow-base(?:, 0 0 transparent)?\);$/),
      ]);
    }
  });

  it("keeps the ring at one class of specificity so a call site's focus-visible utility wins on any host", () => {
    // Later in the layer, `[role="tab"]:focus-visible` (two classes) tied with
    // `focus-visible:ring-1` and won, so a role="tab" div lost the ring its
    // call site asked for while a real <button> kept it. `:where()` counts
    // for nothing, leaving `:focus-visible` alone: one class on every host.
    const rule = block(RING_RULE);
    const selector = rule.slice(0, rule.indexOf("{")).trim();
    expect(selector).toMatch(/^:where\([^()]*\):focus-visible$/);
    expect(ringHosts().every((host) => !host.includes(":"))).toBe(true);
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
