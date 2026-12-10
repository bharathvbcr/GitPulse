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
    expect(body).not.toContain('data-testid="unified-expand-above"');
    expect(body).not.toContain('data-testid="unified-expand-below"');
  });

  it("renders hunk expand controls when loadFileLines is provided and hides them when truncated", () => {
    const patch = [
      "diff --git a/src/demo.ts b/src/demo.ts",
      "--- a/src/demo.ts",
      "+++ b/src/demo.ts",
      "@@ -10,2 +10,2 @@ function demo()",
      " line10",
      "+line11",
    ].join("\n");
    const loader = async () => null;

    const enabled = render(UnifiedPatchView, {
      props: { patch, loadFileLines: loader },
    });
    expect(enabled.body).toContain('data-testid="unified-expand-above"');
    expect(enabled.body).toContain("↑ +9");
    expect(enabled.body).toContain('data-testid="unified-expand-below"');
    expect(enabled.body).toContain("↓ +20");

    const truncatedView = render(UnifiedPatchView, {
      props: { patch, truncated: true, loadFileLines: loader },
    });
    expect(truncatedView.body).not.toContain('data-testid="unified-expand-above"');
    expect(truncatedView.body).not.toContain('data-testid="unified-expand-below"');
  });
});
