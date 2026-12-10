import { describe, expect, it } from "vitest";
import {
  CODE_VIEWER_WORKER_LINE_THRESHOLD,
  CodeViewerWorkerEngine,
  computeLineOffsets,
  createLineTable,
  shouldUseCodeViewerWorker,
  textOffsetForLineCol,
} from "./codeViewerEngine";
import { createCarryIndex } from "./syntaxHighlight";

describe("codeViewerEngine", () => {
  it("matches split('\\n') boundaries exactly for empty, trailing-newline, and CRLF text", () => {
    for (const sample of ["", "single", "a\n", "a\nb\nc", "a\r\nb\r\n", "\n\n\n"]) {
      const expected = sample.split("\n");
      const table = createLineTable(sample, computeLineOffsets(sample));
      expect(table.length).toBe(expected.length);
      for (let i = 0; i < expected.length; i += 1) {
        expect(table.at(i)).toBe(expected[i]);
        expect(table.lineLength(i)).toBe(expected[i].length);
      }
      expect(table.slice(0, expected.length)).toEqual(expected);
    }
  });

  it("indexes 120,000 lines without truncation and finds matches past line 80,000", () => {
    const lineCount = 120_000;
    const parts = new Array<string>(lineCount);
    for (let i = 0; i < lineCount; i += 1) {
      parts[i] = i === 115_432 ? "const NEEDLE_PAST_80K = true;" : `const line_${i} = ${i};`;
    }
    const text = parts.join("\n");

    expect(shouldUseCodeViewerWorker(text)).toBe(true);
    expect(shouldUseCodeViewerWorker("a\nb\nc")).toBe(false);

    const engine = new CodeViewerWorkerEngine();
    const indexed = engine.indexDocument(1, text);
    expect(indexed.lineCount).toBe(lineCount);

    const table = createLineTable(text, indexed.offsets);
    expect(table.length).toBe(lineCount);
    expect(table.at(115_432)).toBe("const NEEDLE_PAST_80K = true;");

    const search = engine.search(1, "NEEDLE_PAST_80K", { caseSensitive: true });
    expect(search.invalid).toBe(false);
    expect(search.matches).toHaveLength(1);
    expect(search.matches[0]).toEqual({
      lineIndex: 115_432,
      colStart: 6,
      length: "NEEDLE_PAST_80K".length,
    });
  });

  it("flags files exceeding CODE_VIEWER_WORKER_LINE_THRESHOLD even when short per line", () => {
    const manyShortLines = "x\n".repeat(CODE_VIEWER_WORKER_LINE_THRESHOLD);
    expect(shouldUseCodeViewerWorker(manyShortLines)).toBe(true);
  });

  it("works seamlessly with createCarryIndex for multiline constructs", () => {
    const text = "/* block\nstill comment\n*/\nconst x = 1;";
    const table = createLineTable(text, computeLineOffsets(text));
    const carryAt = createCarryIndex(table, "typescript");
    expect(carryAt(0)).toBeNull();
    expect(carryAt(1)).toEqual({ kind: "block", close: "*/", type: "comment" });
    expect(carryAt(3)).toBeNull();
  });

  it("computes line/column offsets directly without splitting the full string", () => {
    const text = "alpha\nbeta\ngamma";
    expect(textOffsetForLineCol(text, 1, 1)).toEqual({ offset: 0, lineLength: 5 });
    expect(textOffsetForLineCol(text, 2, 3)).toEqual({ offset: 8, lineLength: 4 });
    expect(textOffsetForLineCol(text, 3, 99)).toEqual({ offset: 16, lineLength: 5 });
  });
});
