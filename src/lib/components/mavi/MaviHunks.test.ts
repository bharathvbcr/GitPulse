import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviHunks from "./MaviHunks.svelte";
import {
  annotateMaviLines,
  composeMaviLineSpans,
  hunksToAnnotatedLines,
  windowSplitRows,
  windowUnifiedLines,
} from "../../mavi/hunksModel";
import { buildSplitRows } from "../../diff/rowModel";
import { expandDiffLinesWithContext } from "../DiffViewer.svelte";
import type { MaviHunk } from "../../mavi/types";

describe("MaviHunks model & rendering", () => {
  it("detects language from filePath and renders syntax-highlighted + word-diff spans", () => {
    const hunks: MaviHunk[] = [
      {
        oldStart: 10,
        oldLines: 2,
        newStart: 10,
        newLines: 2,
        lines: [
          "-const count = 1;",
          "+const total = 1;",
          " return total;",
        ],
      },
    ];
    const html = render(MaviHunks, {
      props: { hunks, filePath: "src/app.ts", numbered: true },
    }).body;

    // Language label and syntax token classes from detectLanguageFromPath + tokenClass
    expect(html).toContain("typescript");
    expect(html).toContain("text-syntax-keyword");
    // Word-diff emphasis marks only the changed identifier ("count" -> "total")
    expect(html).toContain("mavi-word-del");
    expect(html).toContain("mavi-word-add");
    // Unified/Split toggle controls are present
    expect(html).toContain('data-testid="mavi-hunks-mode-unified"');
    expect(html).toContain('data-testid="mavi-hunks-mode-split"');

    // Direct span composition check
    const annotated = annotateMaviLines(hunksToAnnotatedLines(hunks, true));
    const delLine = annotated.find((l) => l.type === "del")!;
    const addLine = annotated.find((l) => l.type === "add")!;
    const delSpans = composeMaviLineSpans(delLine, "typescript");
    const addSpans = composeMaviLineSpans(addLine, "typescript");

    expect(delSpans.some((s) => s.text === "const" && s.token === "keyword" && !s.changed)).toBe(true);
    expect(delSpans.some((s) => s.text === "count" && s.changed)).toBe(true);
    expect(addSpans.some((s) => s.text === "total" && s.changed)).toBe(true);
  });

  it("pairs adjacent deletion and addition blocks identically to buildSplitRows", () => {
    const hunks: MaviHunk[] = [
      {
        oldStart: 1,
        oldLines: 3,
        newStart: 1,
        newLines: 2,
        lines: ["-let a = 1;", "-let b = 2;", "-let c = 3;", "+let a = 10;", "+let b = 20;"],
      },
    ];
    const annotated = annotateMaviLines(hunksToAnnotatedLines(hunks, true));
    const split = buildSplitRows(annotated);

    expect(split.rows[0].kind).toBe("span"); // @@ header
    const codeRows = split.rows.slice(1);
    expect(codeRows).toHaveLength(3);
    expect(codeRows[0].kind === "code" && codeRows[0].left?.content).toBe("-let a = 1;");
    expect(codeRows[0].kind === "code" && codeRows[0].right?.content).toBe("+let a = 10;");
    expect(codeRows[1].kind === "code" && codeRows[1].left?.content).toBe("-let b = 2;");
    expect(codeRows[1].kind === "code" && codeRows[1].right?.content).toBe("+let b = 20;");
    // 3rd deletion spills with empty right side
    expect(codeRows[2].kind === "code" && codeRows[2].left?.content).toBe("-let c = 3;");
    expect(codeRows[2].kind === "code" && codeRows[2].right).toBeNull();
  });

  it("windows lines non-destructively and renders interactive expand controls when exceeding maxLines", () => {
    const lines = Array.from({ length: 500 }, (_, i) => `+line ${i + 1}`);
    const hunks: MaviHunk[] = [
      { oldStart: 1, oldLines: 0, newStart: 1, newLines: 500, lines },
    ];
    const html = render(MaviHunks, {
      props: { hunks, filePath: "big.txt", maxLines: 50 },
    }).body;

    expect(html).toContain("450 more lines hidden");
    expect(html).toContain('data-testid="mavi-hunks-expand-batch"');
    expect(html).toContain('data-testid="mavi-hunks-expand-all"');

    // Expanding the window reveals all remaining lines without losing line numbers
    const annotated = annotateMaviLines(hunksToAnnotatedLines(hunks, true));
    const initial = windowUnifiedLines(annotated, 50);
    expect(initial.hidden).toBe(450);
    const expanded = windowUnifiedLines(annotated, 500);
    expect(expanded.hidden).toBe(0);
    expect(expanded.visible[expanded.visible.length - 1]?.newNo).toBe(500);

    const split = buildSplitRows(annotated);
    const splitInitial = windowSplitRows(split.rows, 50);
    expect(splitInitial.hidden).toBe(450);
    const splitFull = windowSplitRows(split.rows, 500);
    expect(splitFull.hidden).toBe(0);
  });

  it("splices 20 surrounding context lines via expandDiffLinesWithContext for numbered hunks", () => {
    const fileLines = Array.from({ length: 80 }, (_, i) => `const line${i + 1} = ${i + 1};`);
    const hunks: MaviHunk[] = [
      {
        oldStart: 30,
        oldLines: 1,
        newStart: 30,
        newLines: 1,
        lines: ["-const line30 = 0;", "+const line30 = 30;"],
      },
    ];
    const baseLines = hunksToAnnotatedLines(hunks, true);
    const fileMap = new Map<string, readonly string[]>([["src/demo.ts", fileLines]]);
    const initial = expandDiffLinesWithContext(baseLines, "src/demo.ts", fileMap, new Map(), new Map());
    const headerMeta = initial.hunkMetaByHeaderLine.get(baseLines[0]);
    expect(headerMeta).toBeDefined();
    expect(headerMeta?.canExpandAbove).toBe(29);
    expect(headerMeta?.canExpandBelow).toBe(true);

    const above = new Map([[headerMeta!.key, 20]]);
    const below = new Map([[headerMeta!.key, 20]]);
    const expanded = expandDiffLinesWithContext(baseLines, "src/demo.ts", fileMap, above, below);
    const ctxRows = expanded.lines.filter((l) => l.type === "ctx");
    expect(ctxRows).toHaveLength(40);
    expect(ctxRows[0]?.newNo).toBe(10);
    expect(ctxRows[0]?.content).toBe(" const line10 = 10;");
    expect(ctxRows[39]?.newNo).toBe(50);
    expect(ctxRows[39]?.content).toBe(" const line50 = 50;");

    // When loadFileLines is provided to MaviHunks, expand buttons render on the hunk header
    const html = render(MaviHunks, {
      props: {
        hunks,
        filePath: "src/demo.ts",
        numbered: true,
        loadFileLines: async () => fileLines,
      },
    }).body;
    expect(html).toContain('data-testid="mavi-expand-above"');
    expect(html).toContain('data-testid="mavi-expand-below"');
  });
});
