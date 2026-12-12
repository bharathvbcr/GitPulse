import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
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

  it("renders anchored review comments via MarkdownBody with escaped plain-text SSR fallback", () => {
    expect(source).toContain('import MarkdownBody from "./MarkdownBody.svelte";');
    expect(source).toContain(
      '<MarkdownBody source={c.note} class="mt-0.5 text-micro text-textPrimary break-words select-text" />',
    );
    expect(source).not.toContain("{c.note}</p>");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: buildLargePatch(5),
        comments: [
          {
            id: "c1",
            scopeKey: "pr:/repo#1",
            filePath: "big.ts",
            startLine: 2,
            endLine: 2,
            side: "new",
            snippet: "+const line2 = 2;",
            note: "Use `DomainError` & <b>validate</b> input",
            createdAt: 1,
          },
        ],
      },
    });

    expect(body).toContain('data-testid="unified-inline-comment"');
    expect(body).toContain("whitespace-pre-wrap");
    expect(body).toContain("Use `DomainError` &amp; &lt;b>validate&lt;/b> input");
    expect(body).not.toContain("<b>validate</b>");
  });
});
