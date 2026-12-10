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
  });

  it("renders syntax-highlighted spans for add, del, and ctx lines while keeping meta lines plain italic", () => {
    const patch = [
      "diff --git a/src/example.ts b/src/example.ts",
      "--- a/src/example.ts",
      "+++ b/src/example.ts",
      "@@ -1,3 +1,3 @@",
      " export function greet() {",
      "-  const count: number = 1;",
      "+  const count: number = 2;",
      "\\ No newline at end of file",
    ].join("\n");

    const { body } = render(UnifiedPatchView, { props: { patch } });
    expect(body).toContain('class="text-syntax-keyword font-medium">export</span>');
    expect(body).toContain('class="text-syntax-keyword font-medium">const</span>');
    expect(body).toContain('class="text-syntax-type">number</span>');
    expect(body).toContain('class="text-syntax-number">1</span>');
    expect(body).toContain('class="text-syntax-number">2</span>');
    // Meta line stays plain italic without nested syntax spans.
    expect(body).toContain("No newline at end of file");
    expect(body).not.toContain('class="text-syntax-keyword font-medium">No</span>');
  });

  it("gates lazy backend highlighting on expanded non-binary files", () => {
    expect(source).toContain("detectBackendLanguageFromPath(file.path)");
    expect(source).toContain("if (!isExpanded(key) || file.binary || file.hunks.length === 0) continue;");
    expect(source).toContain("highlightDiffSides(backendLang, fileLines)");
    expect(source).toContain("resolveLineTokens(line.text, detectLanguageFromPath(filePath), { documentTokens })");
  });

  it("wires Cmd/Ctrl+click symbol jump via shared pointer-coordinate extractor", () => {
    expect(source).toContain("extractIdentifierFromPointerEvent");
    expect(source).toContain("onSymbolClick");
    expect(source).toContain("data-diff-line-text");
    expect(source).toContain("handlePatchLineClick");
  });

  it("wires Cmd/Ctrl+Click pointer identifier extraction and SymbolPeekPopover", () => {
    expect(source).toContain("extractIdentifierFromPointerEvent");
    expect(source).toContain("resolveSymbolDefinitionDetailed");
    expect(source).toContain("SymbolPeekPopover");
    expect(source).toContain("handlePatchLineClick");
  });
});
