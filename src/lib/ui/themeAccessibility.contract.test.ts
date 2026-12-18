import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "svelte/compiler";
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

const INTERACTIVE_TAGS = new Set(["input", "textarea", "select", "button", "a", "summary"]);
const INTERACTIVE_ROLES = /\brole=["'](?:button|tab|menuitem|option|switch|checkbox|radio|combobox|textbox|searchbox|listbox|treeitem)["']/;
const TABBABLE_ATTR = /\btabindex=(?:["']0["']|\{\s*0\s*\})/;
const FOCUS_OUTLINE_NONE = /(?<![\w-])focus:outline-none(?![\w-])/;
const ALLOWED_FOCUS_GUARD = /\bgp-field(?:-multi)?\b|\bgp-select\b|forced-colors:focus-visible:/;

/** Walks `dir` and returns all `.svelte` file paths in deterministic order. */
function listSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...listSvelteFiles(full));
    } else if (entry.name.endsWith(".svelte")) {
      out.push(full);
    }
  }
  return out.sort();
}

interface SvelteElementNode {
  type: "RegularElement";
  name: string;
  start: number;
  end: number;
  attributes: Array<{ start: number; end: number }>;
}

/** Recursively collects all `RegularElement` nodes inside a parsed Svelte template fragment. */
function collectRegularElements(node: unknown, out: SvelteElementNode[]): void {
  if (!node || typeof node !== "object") return;
  if (Array.isArray(node)) {
    for (const item of node) collectRegularElements(item, out);
    return;
  }
  const record = node as Record<string, unknown>;
  if (
    record.type === "RegularElement" &&
    typeof record.name === "string" &&
    typeof record.start === "number" &&
    typeof record.end === "number" &&
    Array.isArray(record.attributes)
  ) {
    out.push(record as unknown as SvelteElementNode);
  }
  for (const [key, value] of Object.entries(record)) {
    if (key === "type" || key === "start" || key === "end" || key === "name") continue;
    collectRegularElements(value, out);
  }
}

/**
 * Parses Svelte template markup with `svelte/compiler` and checks for Tailwind
 * `focus:outline-none` on interactive controls that neither wear a shared field
 * utility (`gp-field` / `gp-select`) nor declare an explicit
 * `forced-colors:focus-visible:` outline override.
 * Programmatic focus targets (`tabindex="-1"`) and `focus-visible:outline-none`
 * containers with forced-colors overrides are excluded to avoid false positives.
 */
function findUnwrappedFocusOutlineNoneViolations(source: string, fileLabel: string): string[] {
  // Fast pre-filter: avoid invoking svelte/compiler on templates that never
  // mention `focus:outline-none` so scanning the full src tree stays well
  // within Vitest's default timeout even under v8 coverage instrumentation.
  if (!source.includes("focus:outline-none")) return [];
  const ast = parse(source, { modern: true, filename: fileLabel });
  const elements: SvelteElementNode[] = [];
  collectRegularElements(ast.fragment, elements);

  const violations: string[] = [];
  for (const element of elements) {
    const attrsText = element.attributes
      .map((attr) => source.slice(attr.start, attr.end))
      .join(" ");
    if (!FOCUS_OUTLINE_NONE.test(attrsText)) continue;
    if (ALLOWED_FOCUS_GUARD.test(attrsText)) continue;

    const tagName = element.name.toLowerCase();
    const isInteractive =
      INTERACTIVE_TAGS.has(tagName) ||
      INTERACTIVE_ROLES.test(attrsText) ||
      TABBABLE_ATTR.test(attrsText);
    if (!isInteractive) continue;

    const line = source.slice(0, element.start).split("\n").length;
    violations.push(
      `${fileLabel}:${line} <${tagName}> uses focus:outline-none without gp-field or forced-colors:focus-visible outline`,
    );
  }
  return violations;
}

describe("templates do not strip forced-colours outlines with Tailwind focus:outline-none", () => {
  it("flags unwrapped controls using focus:outline-none while allowing guarded or programmatic targets", () => {
    expect(
      findUnwrappedFocusOutlineNoneViolations(
        '<input type="text" class="w-full focus:outline-none focus:border-accent" />',
        "Fixture.svelte",
      ),
    ).toEqual([
      "Fixture.svelte:1 <input> uses focus:outline-none without gp-field or forced-colors:focus-visible outline",
    ]);

    expect(
      findUnwrappedFocusOutlineNoneViolations(
        '<button type="button" class="focus:outline-none">Save</button>',
        "Fixture.svelte",
      ),
    ).toHaveLength(1);

    expect(
      findUnwrappedFocusOutlineNoneViolations(
        [
          '<script>const example = \'<button class="focus:outline-none">ignored</button>\';</script >',
          '<!-- <button class="focus:outline-none">commented</button> -->',
          '<input type="text" class="gp-field focus:outline-none" />',
          '<input type="text" class="focus:outline-none forced-colors:focus-visible:[outline:2px_solid_Highlight]" />',
          '<div tabindex="-1" class="focus:outline-none">stage</div>',
          '<div tabindex="0" class="focus-visible:outline-none forced-colors:focus-visible:[outline:2px_solid_Highlight]">viewer</div>',
        ].join("\n"),
        "Fixture.svelte",
      ),
    ).toEqual([]);
  });

  it("has zero unwrapped focus:outline-none controls across Svelte templates", () => {
    const srcRoot = fileURLToPath(new URL("../..", import.meta.url));
    const violations = listSvelteFiles(srcRoot).flatMap((filePath) =>
      findUnwrappedFocusOutlineNoneViolations(
        readFileSync(filePath, "utf8"),
        relative(srcRoot, filePath),
      ),
    );
    expect(violations).toEqual([]);
  });
});
