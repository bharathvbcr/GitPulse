import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import { splitUnifiedPatch } from "../diff/unifiedPatch";
import {
  MAX_CONTEXT_EXPAND_LINES,
  expandUnifiedPatchFileWithContext,
  mergeContextSlice,
} from "../diff/contextExpand";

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

  it("renders upward, downward, and expand-all controls when onReadContextLines is provided", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -10,2 +10,2 @@ function demo()",
      " const a = 1;",
      "+const b = 2;",
      "@@ -40,1 +40,1 @@",
      " const z = 26;",
    ].join("\n");

    const withoutHandler = render(UnifiedPatchView, { props: { patch } });
    expect(withoutHandler.body).not.toContain('data-testid="unified-expand-above"');
    expect(withoutHandler.body).not.toContain('data-testid="unified-expand-below"');
    expect(withoutHandler.body).not.toContain('data-testid="unified-expand-all"');

    const withHandler = render(UnifiedPatchView, {
      props: {
        patch,
        onReadContextLines: async (filePath, startLine, endLine) => ({
          filePath,
          startLine,
          endLine,
          totalLines: 60,
          lines: [],
          truncated: false,
        }),
        comments: [
          {
            id: "c1",
            scopeKey: "pr:1",
            filePath: "src/app.ts",
            startLine: 11,
            endLine: 11,
            side: "new",
            snippet: "+ const b = 2;",
            note: "Check this constant",
            createdAt: 1,
          },
        ],
      },
    });
    expect(withHandler.body).toContain('data-testid="unified-expand-above"');
    expect(withHandler.body).toContain('data-testid="unified-expand-below"');
    expect(withHandler.body).toContain('data-testid="unified-expand-all"');
    expect(withHandler.body).toContain("Check this constant");
  });

  it("clamps overlapping adjacent gaps and preserves inline comment line numbers after splicing", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -4,2 +4,2 @@",
      " line4",
      "+line5",
      "@@ -10,1 +10,1 @@",
      " line10",
    ].join("\n");
    const [file] = splitUnifiedPatch(patch);
    const cache = mergeContextSlice(undefined, {
      filePath: "src/app.ts",
      startLine: 1,
      endLine: 12,
      totalLines: 12,
      truncated: false,
      lines: Array.from({ length: 12 }, (_, idx) => ({
        lineNumber: idx + 1,
        text: `line${idx + 1}`,
      })),
    });

    const expanded = expandUnifiedPatchFileWithContext(
      file,
      "0:src/app.ts",
      cache,
      new Map([
        ["0:src/app.ts\u00000", 2],
        ["0:src/app.ts\u00001", 10], // overlaps with hunk 0 below expansion
      ]),
      new Map([["0:src/app.ts\u00000", 2]]), // lines 6, 7 below hunk 0; lines 8, 9 left for hunk 1 above
    );

    const hunk0Lines = expanded[0].hunk.lines;
    const hunk1Lines = expanded[1].hunk.lines;
    expect(hunk0Lines.map((l) => l.newLine)).toEqual([2, 3, 4, 5, 6, 7]);
    expect(hunk1Lines.map((l) => l.newLine)).toEqual([8, 9, 10]);

    // Original added line stays at newLine === 5, so inline comments anchored at line 5 stay aligned.
    const addedLine = hunk0Lines.find((l) => l.kind === "add");
    expect(addedLine?.newLine).toBe(5);
    expect(addedLine?.text).toBe("line5");

    // Both adjacent hunks agree the gap between them is now exhausted.
    expect(expanded[0].meta.canExpandBelow).toBe(false);
    expect(expanded[0].meta.canExpandBelowCount).toBe(0);
    expect(expanded[1].meta.canExpandAbove).toBe(0);
    expect(MAX_CONTEXT_EXPAND_LINES).toBe(500);
  });
});
