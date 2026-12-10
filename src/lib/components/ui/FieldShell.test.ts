import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const source = readFileSync(new URL("./FieldShell.svelte", import.meta.url), "utf8");
const appCss = readFileSync(new URL("../../../app.css", import.meta.url), "utf8");

function extractBlock(css: string, header: string): string {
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

function relativeLuminance(r: number, g: number, b: number): number {
  const channel = (v: number) => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrastRatio(a: [number, number, number], b: [number, number, number]): number {
  const la = relativeLuminance(...a);
  const lb = relativeLuminance(...b);
  const [hi, lo] = la >= lb ? [la, lb] : [lb, la];
  return (hi + 0.05) / (lo + 0.05);
}

function parseRgbToken(cssBlock: string, token: string): [number, number, number] {
  const match = cssBlock.match(new RegExp(`${token}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+)`));
  expect(match, `token ${token} missing`).not.toBeNull();
  return [Number(match![1]), Number(match![2]), Number(match![3])];
}

describe("FieldShell.svelte contract", () => {
  it("exposes Svelte 5 leading, children, and trailing snippets and shape variants", () => {
    expect(source).toContain("leading?: Snippet");
    expect(source).toContain("children: Snippet");
    expect(source).toContain("trailing?: Snippet");
    expect(source).toContain('{@render leading()}');
    expect(source).toContain('{@render children()}');
    expect(source).toContain('{@render trailing()}');
    expect(source).toContain('export type FieldShellShape = "pill" | "rect" | "card"');
    expect(source).toContain('data-shape="pill"');
    expect(source).toContain('data-shape="rect"');
    expect(source).toContain('data-shape="card"');
  });

  it("renders a two-color focus indicator on :focus-within (WCAG G195, C15, C40)", () => {
    const focusBlock = extractBlock(source, ".field-shell:focus-within");
    expect(focusBlock).toContain("border-color: rgb(var(--c-accent))");
    expect(focusBlock).toContain("outline: 2px solid transparent");
    expect(focusBlock).toContain("0 0 0 2px rgb(var(--c-bg))");
    expect(focusBlock).toContain("0 0 0 4px rgb(var(--c-accent))");
  });

  it("styles descendant inputs with transparent outline instead of outline: none", () => {
    const inputFocusStart = source.indexOf(".field-shell :global(input:focus)");
    expect(inputFocusStart).toBeGreaterThan(-1);
    const inputFocusBlock = extractBlock(source.slice(inputFocusStart), ".field-shell :global(input:focus)");
    expect(inputFocusBlock).toContain("textarea:focus-visible");
    expect(inputFocusBlock).toContain("outline: 2px solid transparent");
    expect(source).not.toMatch(/outline:\s*none/i);
    expect(source).not.toContain("outline-none");
  });

  it("thickens the two-color focus ring under prefers-contrast: more", () => {
    const contrastBlock = extractBlock(source, "@media (prefers-contrast: more)");
    expect(contrastBlock).toContain(".field-shell:focus-within");
    expect(contrastBlock).toContain("0 0 0 2px rgb(var(--c-bg))");
    expect(contrastBlock).toContain("0 0 0 5px rgb(var(--c-accent))");
  });

  it("uses system CanvasText and Highlight outlines under forced-colors: active", () => {
    const forcedBlock = extractBlock(source, "@media (forced-colors: active)");
    expect(forcedBlock).toContain("border: 1px solid CanvasText");
    expect(forcedBlock).toContain(".field-shell:focus-within");
    expect(forcedBlock).toContain("outline: 2px solid Highlight");
    expect(forcedBlock).toContain("box-shadow: none");
  });

  it("meets WCAG 2.2 SC 1.4.11 non-text contrast (>= 3:1) in dark and light themes", () => {
    const darkBlock = extractBlock(appCss, "html.dark {");
    const lightBlock = extractBlock(appCss, "html.light {");

    const darkBg = parseRgbToken(darkBlock, "--c-bg");
    const darkAccent = parseRgbToken(darkBlock, "--c-accent");
    expect(contrastRatio(darkAccent, darkBg)).toBeGreaterThanOrEqual(3);

    const lightBg = parseRgbToken(lightBlock, "--c-bg");
    const lightAccent = parseRgbToken(lightBlock, "--c-accent");
    expect(contrastRatio(lightAccent, lightBg)).toBeGreaterThanOrEqual(3);
  });

  it("keeps app.css forced-colors focus outlines outside @layer utilities", () => {
    const utilitiesIdx = appCss.indexOf("@layer utilities {");
    expect(utilitiesIdx).toBeGreaterThan(-1);
    const utilitiesBlock = extractBlock(appCss, "@layer utilities {");
    expect(utilitiesBlock).not.toContain("@media (forced-colors: active)");

    const forcedBlock = extractBlock(appCss, "@media (forced-colors: active)");
    expect(forcedBlock).toContain("input:focus-visible");
    expect(forcedBlock).toContain("textarea:focus-visible");
    expect(forcedBlock).toContain("outline: 2px solid Highlight");
    expect(forcedBlock).toContain("[data-field-shell]");
  });
});
