import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { renderedText } from "../testing/markup";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import { splitUnifiedPatch, unifiedPatchFileFromPrEntry } from "../diff/unifiedPatch";
import {
  buildCommentIndexes,
  flattenPatchDisplayRows,
  LINE_CHUNK_SIZE,
  SOFT_LINE_LIMIT,
} from "../diff/unifiedPatchRows";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

function buildMultiFilePatch(fileCount: number, linesPerFile: number): string {
  const sections: string[] = [];
  for (let f = 0; f < fileCount; f += 1) {
    const header = `diff --git a/src/file${f}.ts b/src/file${f}.ts\n--- a/src/file${f}.ts\n+++ b/src/file${f}.ts\n@@ -1,1 +1,${linesPerFile} @@\n`;
    const body = Array.from(
      { length: linesPerFile },
      (_, i) => `+export const v_${f}_${i + 1} = ${i + 1};`,
    ).join("\n");
    sections.push(`${header}${body}`);
  }
  return sections.join("\n");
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
  it("virtualizes patch rows via VirtualList and removes the permanent 2,000-line cutoff", () => {
    expect(source).not.toContain("Number.MAX_SAFE_INTEGER");
    expect(source).not.toContain("MAX_RENDERED_LINES_PER_FILE");
    expect(source).toContain("<VirtualList");
    expect(source).toContain("virtualize={true}");
    expect(source).toContain("variableHeight={true}");

    // On a 100-file, 20,000-line patch, initial render mounts far fewer than 150 row DOM nodes.
    const huge = buildMultiFilePatch(100, 200);
    const { body } = render(UnifiedPatchView, {
      props: { patch: huge, defaultExpandLimit: 100 },
    });
    const renderedDiffLines = (body.match(/data-testid="unified-diff-line"/g) ?? []).length;
    const renderedHeaders = (body.match(/data-testid="unified-file-header"/g) ?? []).length;
    expect(renderedDiffLines + renderedHeaders).toBeLessThan(150);
    expect(renderedDiffLines + renderedHeaders).toBeGreaterThan(0);
  });

  it("soft-collapses files past 400 lines and allows revealing all lines past 2,000 without permanent cutoff", () => {
    const files = splitUnifiedPatch(buildLargePatch(2_500));
    expect(files).toHaveLength(1);
    expect(files[0].totalLines).toBe(2_500);

    const indexedFiles = files.map((file, i) => ({ file, key: `${i}:${file.path}` }));
    const commentIndexes = buildCommentIndexes([]);

    // Initially soft-capped at SOFT_LINE_LIMIT (400).
    const initialRows = flattenPatchDisplayRows({
      indexedFiles,
      isExpanded: () => true,
      lineLimits: {},
      commentIndexes,
      draftAnchor: null,
    });
    const expandRow = initialRows.find((r) => r.kind === "file-expand-lines");
    expect(expandRow).toBeDefined();
    if (expandRow?.kind === "file-expand-lines") {
      expect(expandRow.shownLines).toBe(SOFT_LINE_LIMIT);
      expect(expandRow.totalLines).toBe(2_500);
      expect(expandRow.remaining).toBe(2_100);
      expect(expandRow.nextStep).toBe(LINE_CHUNK_SIZE);
    }

    // Expanding to full totalLines reveals all 2,500 lines with no 2,000-line cap.
    const fullRows = flattenPatchDisplayRows({
      indexedFiles,
      isExpanded: () => true,
      lineLimits: { "0:big.ts": 2_500 },
      commentIndexes,
      draftAnchor: null,
    });
    const diffLineRows = fullRows.filter((r) => r.kind === "diff-line");
    expect(diffLineRows).toHaveLength(2_500);
    expect(fullRows.some((r) => r.kind === "file-expand-lines")).toBe(false);
  });

  it("renders structured paginated PR files with lazy patch prompt and pagination footer", () => {
    const files = [
      unifiedPatchFileFromPrEntry({
        filename: "src/huge.ts",
        previous_filename: null,
        status: "modified",
        additions: 1500,
        deletions: 20,
        changes: 1520,
        patch: null,
      }),
    ];
    const { body } = render(UnifiedPatchView, {
      props: {
        files,
        totalFileCount: 150,
        hasMoreFiles: true,
        onLoadMoreFiles: () => {},
        onLoadFilePatch: () => {},
        maxFilesNotice: "GitHub's REST API lists at most 3,000 files per pull request.",
      },
    });
    expect(body).toContain("src/huge.ts");
    expect(body).toContain("Load patch");
    expect(body).toContain("Load more files");
    expect(body).toContain("3,000 files");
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

    const withoutLoader = render(UnifiedPatchView, { props: { patch } });
    expect(withoutLoader.body).not.toContain('data-testid="unified-expand-above"');
    expect(withoutLoader.body).not.toContain('data-testid="unified-expand-below"');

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
    // Viewed file starts collapsed while unviewed file starts expanded.
    // Rows are syntax-highlighted, so a line is spread over token spans:
    // compare the text a reader sees, not the markup.
    const text = renderedText(body);
    expect(text).not.toContain("const b = 3;");
    expect(text).toContain("return 42;");
  });

  it("omits viewed controls when optional viewed props are not passed (TurnCheckpointsPanel compatibility)", () => {
    const { body } = render(UnifiedPatchView, {
      props: { patch: MULTI_FILE_PATCH },
    });

    expect(body).not.toContain('data-testid="unified-viewed-summary"');
    expect(body).not.toContain('data-testid="unified-next-unviewed-btn"');
    expect(body).not.toContain('data-testid="unified-file-viewed-checkbox"');
  });
});
