import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

const MULTI_FILE_PATCH = [
  "diff --git a/src/alpha.ts b/src/alpha.ts",
  "--- a/src/alpha.ts",
  "+++ b/src/alpha.ts",
  "@@ -1,3 +1,3 @@",
  " const a = 1;",
  "-const b = 2;",
  "+const b = 3;",
  " export { a, b };",
  "diff --git a/src/beta.ts b/src/beta.ts",
  "--- a/src/beta.ts",
  "+++ b/src/beta.ts",
  "@@ -1,2 +1,3 @@",
  " export function beta() {",
  "+  return 42;",
  " }",
].join("\n");

describe("UnifiedPatchView", () => {
  it("caps initial rendered lines and uses chunked expansion instead of unbounded rendering", () => {
    expect(source).not.toContain("Number.MAX_SAFE_INTEGER");
    expect(source).toContain("LINE_CHUNK_SIZE = 400");
    expect(source).toContain("MAX_RENDERED_LINES_PER_FILE = 2000");

    const { body } = render(UnifiedPatchView, {
      props: { patch: buildLargePatch(900) },
    });
    expect(body).toContain("Showing first 400 of 900 lines in big.ts");
    expect(body).toContain("Show 400 more");
    expect(body).not.toContain("const line401");
  });

  it("renders viewed controls, collapses viewed files by default, and renders horizontal file-jump strip for multi-file patches", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: MULTI_FILE_PATCH,
        viewedPaths: new Set(["src/alpha.ts"]),
        onToggleViewed: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-viewed-summary"');
    expect(body).toContain("1/2 viewed");
    expect(body).toContain("1 unviewed");
    expect(body).toContain('data-testid="unified-next-unviewed-btn"');
    expect(body).toContain('data-testid="unified-file-jump-strip"');
    expect(body).toContain("alpha.ts");
    expect(body).toContain("beta.ts");
    expect(body).toContain('data-testid="unified-file-viewed-checkbox"');
    // Verify the checkbox for src/alpha.ts is checked while src/beta.ts is unchecked.
    const alphaCheckbox = body.match(/<input[^>]*aria-label="Mark src\/alpha\.ts as viewed"[^>]*>/);
    const betaCheckbox = body.match(/<input[^>]*aria-label="Mark src\/beta\.ts as viewed"[^>]*>/);
    expect(alphaCheckbox?.[0]).toMatch(/\bchecked\b/);
    expect(betaCheckbox?.[0]).toBeDefined();
    expect(betaCheckbox?.[0]).not.toMatch(/\bchecked\b/);
    // Viewed file starts collapsed while unviewed file starts expanded.
    expect(body).not.toContain("const b = 3;");
    expect(body).toContain("return 42;");
  });

  it("omits viewed controls when optional viewed props are not passed (TurnCheckpointsPanel compatibility)", () => {
    const { body } = render(UnifiedPatchView, {
      props: { patch: MULTI_FILE_PATCH },
    });

    expect(body).not.toContain('data-testid="unified-viewed-summary"');
    expect(body).not.toContain('data-testid="unified-next-unviewed-btn"');
    expect(body).not.toContain('data-testid="unified-file-viewed-checkbox"');
    expect(body).toContain('data-testid="unified-layout-unified"');
    expect(body).toContain('data-testid="unified-layout-split"');
  });

  it("renders paired split rows using buildSplitRows while honoring line caps and inline comment buttons", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: MULTI_FILE_PATCH,
        layoutMode: "split",
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-split-view"');
    expect(body).toContain('data-testid="unified-split-row"');
    // Both replacement lines must appear inside the same unified-split-row element.
    const splitRowSegments = body.split('data-testid="unified-split-row"').slice(1);
    const pairedRow = splitRowSegments.find(
      (segment) => segment.includes("const b = 2;") && segment.includes("const b = 3;"),
    );
    expect(pairedRow).toBeDefined();
    expect(body).toContain('data-testid="unified-line-comment-btn"');

    const capped = render(UnifiedPatchView, {
      props: {
        patch: buildLargePatch(900),
        layoutMode: "split",
      },
    });
    expect(capped.body).toContain('data-testid="unified-split-view"');
    expect(capped.body).toContain("Showing first 400 of 900 lines in big.ts");
    expect(capped.body).not.toContain("const line401");
  });
});
