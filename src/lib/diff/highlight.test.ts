// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  composeLineSpans,
  composeSpans,
  highlightDocument,
  exceedsUtf8Bytes,
  MAX_HIGHLIGHT_DOCUMENT_BYTES,
  lineTokensFromSpans,
  MAX_HIGHLIGHT_CHARS,
  normalizeRanges,
  resolveLineTokens,
  segmentRanges,
  shiftMatches,
  tokenTypeFromKind,
  tokensFromSpans,
  TREE_SITTER_LANGUAGES,
  usesBackendHighlight,
  usesTreeSitter,
  type TreeSitterSpan,
} from "./highlight";
import { computeWordDiff, type DiffSegment } from "./wordDiff";

vi.mock("../syntax/client", () => ({
  syntaxHighlight: vi.fn(),
}));

import { syntaxHighlight } from "../syntax/client";

const text = (spans: ReturnType<typeof composeSpans>) => spans.map((span) => span.text).join("");

describe("segmentRanges", () => {
  it("maps the changed side of a word diff to character ranges", () => {
    const diff = computeWordDiff("const a = 1;", "const b = 1;");
    const ranges = segmentRanges("const b = 1;", diff.modified_segments, "Added");
    expect(ranges).toEqual([{ start: 6, end: 7 }]);
  });

  it("maps the removed side against the old text", () => {
    const diff = computeWordDiff("const a = 1;", "const b = 1;");
    expect(segmentRanges("const a = 1;", diff.original_segments, "Removed")).toEqual([
      { start: 6, end: 7 },
    ]);
  });

  it("refuses segments that do not reconstruct the line", () => {
    // Painting a "changed" background over offsets belonging to other
    // characters is a confidently wrong highlight; none is better.
    const wrong: DiffSegment[] = [{ kind: "Added", text: "mismatch" }];
    expect(segmentRanges("actual text here", wrong, "Added")).toEqual([]);
  });

  it("is empty for a line with no segments at all", () => {
    expect(segmentRanges("plain", undefined, "Added")).toEqual([]);
    expect(segmentRanges("plain", [], "Added")).toEqual([]);
  });

  it("skips zero-length segments rather than emitting empty ranges", () => {
    expect(
      segmentRanges("ab", [{ kind: "Added", text: "" }, { kind: "Added", text: "ab" }], "Added"),
    ).toEqual([{ start: 0, end: 2 }]);
  });
});

describe("normalizeRanges", () => {
  it("merges overlapping and touching ranges", () => {
    expect(normalizeRanges([{ start: 5, end: 9 }, { start: 0, end: 5 }, { start: 7, end: 12 }]))
      .toEqual([{ start: 0, end: 12 }]);
  });

  it("drops empty and inverted ranges", () => {
    expect(normalizeRanges([{ start: 3, end: 3 }, { start: 8, end: 2 }])).toEqual([]);
  });

  it("drops non-finite ranges instead of producing NaN boundaries", () => {
    expect(normalizeRanges([{ start: Number.NaN, end: 4 }, { start: 0, end: Infinity }])).toEqual([]);
  });

  it("keeps disjoint ranges apart", () => {
    expect(normalizeRanges([{ start: 0, end: 2 }, { start: 5, end: 7 }])).toEqual([
      { start: 0, end: 2 },
      { start: 5, end: 7 },
    ]);
  });
});

describe("composeSpans / composeLineSpans", () => {
  it("reproduces the line exactly, whatever the layers say", () => {
    const line = 'const greeting = "hello, world"; // note';
    const diff = computeWordDiff('const greeting = "hi"; // note', line);
    const spans = composeLineSpans(line, "typescript", diff.modified_segments, "Added", [
      { start: 6, end: 14 },
    ]);
    expect(text(spans)).toBe(line);
  });

  it("keeps syntax, change and match answers on the same span", () => {
    const spans = composeLineSpans("let x = 1;", "typescript", undefined, "Added", [
      { start: 0, end: 3 },
    ]);
    const keyword = spans.find((span) => span.text.startsWith("let"));
    expect(keyword?.token).toBe("keyword");
    expect(keyword?.match).toBe(true);
  });

  it("marks only the characters the commit changed", () => {
    const before = "const a = 1;";
    const after = "const b = 1;";
    const diff = computeWordDiff(before, after);
    const spans = composeLineSpans(after, "typescript", diff.modified_segments, "Added");
    const changed = spans.filter((span) => span.changed).map((span) => span.text);
    expect(changed).toEqual(["b"]);
  });

  it("splits one token where a change starts inside it", () => {
    const diff = computeWordDiff("callOldName()", "callNewName()");
    const spans = composeLineSpans("callNewName()", "typescript", diff.modified_segments, "Added");
    expect(text(spans)).toBe("callNewName()");
    expect(spans.some((span) => span.changed)).toBe(true);
    expect(spans.some((span) => !span.changed)).toBe(true);
  });

  it("merges neighbours that agree on all three answers", () => {
    const spans = composeLineSpans("aaaa", "plaintext", undefined, "Added");
    expect(spans).toHaveLength(1);
  });

  it("skips tokenizing a line too long to read", () => {
    const long = `const x = "${"a".repeat(MAX_HIGHLIGHT_CHARS)}";`;
    const spans = composeLineSpans(long, "typescript", undefined, "Added");
    expect(text(spans)).toBe(long);
    expect(spans.every((span) => span.token === "text")).toBe(true);
  });

  it("still marks changes and matches on a line too long to tokenize", () => {
    const long = "b".repeat(MAX_HIGHLIGHT_CHARS + 10);
    const spans = composeLineSpans(long, "typescript", undefined, "Added", [{ start: 0, end: 5 }]);
    expect(spans[0].match).toBe(true);
    expect(spans[0].text).toHaveLength(5);
    expect(text(spans)).toBe(long);
  });

  it("honours an explicit request for no syntax highlighting", () => {
    const spans = composeLineSpans("let x = 1;", "typescript", undefined, "Added", [], {
      syntax: false,
    });
    expect(spans.every((span) => span.token === "text")).toBe(true);
  });

  it("returns nothing for an empty line", () => {
    expect(composeLineSpans("", "typescript", undefined, "Added")).toEqual([]);
  });

  it("accepts pre-resolved tokens instead of tokenizing", () => {
    const tokens = resolveLineTokens("let x = 1;", "typescript");
    const spans = composeSpans("let x = 1;", tokens, undefined, "Added");
    expect(text(spans)).toBe("let x = 1;");
    expect(spans.some((s) => s.token === "keyword")).toBe(true);
  });

  it("prefers documentTokens over the sync tokenizer", () => {
    const documentTokens = [
      { text: "let", type: "keyword" as const },
      { text: " x", type: "text" as const },
    ];
    const tokens = resolveLineTokens("let x", "go", { documentTokens });
    expect(tokens).toEqual(documentTokens);
  });

  it("reproduces the line for every language it claims to support", () => {
    const samples: Array<[string, string]> = [
      ["typescript", "export const x: number = 1; // c"],
      ["rust", 'fn main() { let s = "hi"; }'],
      ["python", "def f(x):  # comment\n"],
      ["go", 'func main() { fmt.Println("hi") }'],
      ["json", '{"a": [1, 2, null]}'],
      ["yaml", "key: value # note"],
      ["markdown", "# Title *bold* `code`"],
      ["css", ".cls { color: #fff; }"],
      ["html", '<div class="a">text</div>'],
      ["shell", "echo \"$HOME\" | grep -q x"],
      ["sql", "SELECT * FROM t WHERE a = 1;"],
      ["toml", "[section]\nkey = 1"],
      ["svelte", "{#if ok}<p>{value}</p>{/if}"],
      ["xml", "<a b='c'>d</a>"],
      ["c", "int main(void) { return 0; }"],
      ["cpp", "auto x = std::vector<int>{1};"],
      ["javascript", "const re = /ab+c/g;"],
      ["diff", "+added line"],
      ["plaintext", "just words"],
    ];
    for (const [language, line] of samples) {
      const spans = composeLineSpans(line, language as never, undefined, "Added");
      expect(text(spans), language).toBe(line);
    }
  });

  it("reproduces hostile lines exactly", () => {
    const hostile = [
      "\t\tindented\twith\ttabs",
      "unterminated \"string",
      "emoji 🚀 and é and 中文",
      "'''",
      "/* unclosed comment",
      "\\",
      "   ",
    ];
    for (const line of hostile) {
      expect(text(composeLineSpans(line, "typescript", undefined, "Added")), line).toBe(line);
      expect(text(composeLineSpans(line, "rust", undefined, "Removed")), line).toBe(line);
    }
  });

  it("composes syntax, a real word diff and a search hit on one line", () => {
    const before = "  const total = countOf(items);";
    const after = "  const total = countOf(rows) + 1;";
    const diff = computeWordDiff(before, after);
    const spans = composeLineSpans(after, "typescript", diff.modified_segments, "Added", [
      { start: 8, end: 13 },
    ]);
    expect(text(spans)).toBe(after);
    expect(spans.some((span) => span.changed && span.match)).toBe(false);
    expect(spans.some((span) => span.match)).toBe(true);
    expect(spans.some((span) => span.changed)).toBe(true);
  });
});

describe("tree-sitter and syntect backend highlight owner", () => {
  it("names the six MarkDev tree-sitter languages and routes all non-plaintext languages through backend highlight", () => {
    expect([...TREE_SITTER_LANGUAGES].sort()).toEqual([
      "javascript",
      "json",
      "python",
      "rust",
      "shell",
      "typescript",
    ]);
    for (const lang of ["rust", "go", "svelte", "html", "css", "yaml", "markdown", "c", "cpp", "sql", "toml", "xml"] as const) {
      expect(usesBackendHighlight(lang), lang).toBe(true);
      expect(usesTreeSitter(lang), lang).toBe(true);
    }
    expect(usesBackendHighlight("plaintext")).toBe(false);
    expect(usesTreeSitter("plaintext")).toBe(false);
  });

  it("maps highlight kinds onto the shared palette", () => {
    expect(tokenTypeFromKind("keyword")).toBe("keyword");
    expect(tokenTypeFromKind("attribute")).toBe("attribute");
    expect(tokenTypeFromKind("mystery")).toBe("text");
  });

  it("fills gaps between spans so tokens reproduce the source", () => {
    const code = "fn main()";
    const spans: TreeSitterSpan[] = [
      { start: 0, end: 2, kind: "keyword" },
      { start: 3, end: 7, kind: "function" },
    ];
    const tokens = tokensFromSpans(code, spans);
    expect(tokens.map((t) => t.text).join("")).toBe(code);
    expect(tokens.map((t) => t.type)).toEqual(["keyword", "text", "function", "text"]);
  });

  it("slices document spans onto lines without losing characters", () => {
    const code = "fn a() {\n  let x = 1;\n}";
    const spans: TreeSitterSpan[] = [
      { start: 0, end: 2, kind: "keyword" },
      { start: 11, end: 14, kind: "keyword" },
      { start: 19, end: 20, kind: "number" },
    ];
    const lines = lineTokensFromSpans(code, spans);
    expect(lines).toHaveLength(3);
    expect(lines.map((line) => line.map((t) => t.text).join(""))).toEqual([
      "fn a() {",
      "  let x = 1;",
      "}",
    ]);
    expect(lines[0].some((t) => t.type === "keyword")).toBe(true);
    expect(lines[1].some((t) => t.type === "keyword")).toBe(true);
    expect(lines[1].some((t) => t.type === "number")).toBe(true);
  });

  it("handles empty documents and consecutive empty lines", () => {
    expect(lineTokensFromSpans("", [])).toEqual([[]]);
    expect(lineTokensFromSpans("", [{ start: 0, end: 5, kind: "comment" }])).toEqual([[]]);
    expect(lineTokensFromSpans("", [{ start: -2, end: 5, kind: "comment" }])).toEqual([[]]);

    const code = "/*\n\n\n*/";
    const lines = lineTokensFromSpans(code, [{ start: 0, end: code.length, kind: "comment" }]);
    expect(lines).toEqual([[{ text: "/*", type: "comment" }], [], [], [{ text: "*/", type: "comment" }]]);
  });

  it("handles spans starting on newline characters", () => {
    const code = "abc\ndef\nghi";
    const lines = lineTokensFromSpans(code, [
      // Starts on the `\n` after "abc" and covers "de".
      { start: 3, end: 6, kind: "string" },
      // Covers only the `\n` after "def".
      { start: 7, end: 8, kind: "comment" },
      // Starts on the `\n` after "def" and covers "gh".
      { start: 7, end: 10, kind: "keyword" },
    ]);
    expect(lines).toEqual([
      [{ text: "abc", type: "text" }],
      [
        { text: "de", type: "string" },
        { text: "f", type: "text" },
      ],
      [
        { text: "gh", type: "keyword" },
        { text: "i", type: "text" },
      ],
    ]);
  });

  it("handles spans at or past EOF, and zero-length, inverted, negative, and NaN spans", () => {
    const code = "ab\ncd";
    const lines = lineTokensFromSpans(code, [
      { start: 5, end: 10, kind: "comment" }, // at EOF: moves the cursor past the last line
      { start: 20, end: 30, kind: "comment" }, // past EOF
      { start: 1, end: 1, kind: "keyword" }, // zero-length
      { start: 4, end: 2, kind: "keyword" }, // inverted
      { start: Number.NaN, end: 2, kind: "keyword" },
      { start: 0, end: Number.NaN, kind: "keyword" },
      { start: -3, end: 1, kind: "keyword" }, // before the cursor: binary search
      { start: 3, end: 5, kind: "number" },
    ]);
    expect(lines).toEqual([
      [
        { text: "a", type: "keyword" },
        { text: "b", type: "text" },
      ],
      [{ text: "cd", type: "number" }],
    ]);
  });

  it("handles unsorted and overlapping multi-line spans", () => {
    const code = "fn a()\nlet x = 1\nreturn x";
    const spans: TreeSitterSpan[] = [
      { start: 17, end: 23, kind: "keyword" }, // "return" on line 2
      { start: 0, end: 2, kind: "keyword" }, // "fn" on line 0, out of order
      { start: 7, end: 16, kind: "string" }, // all of line 1
      { start: 7, end: 10, kind: "keyword" }, // overlaps the start of line 1
      { start: 3, end: 16, kind: "comment" }, // crosses lines 0..1
      { start: 15, end: 16, kind: "number" }, // "1" on line 1
    ];
    const lines = lineTokensFromSpans(code, spans);
    expect(lines).toEqual([
      [
        { text: "fn", type: "keyword" },
        { text: " ", type: "text" },
        { text: "a()", type: "comment" },
      ],
      [
        { text: "let", type: "keyword" },
        { text: " x = ", type: "text" },
        { text: "1", type: "number" },
      ],
      [
        { text: "return", type: "keyword" },
        { text: " x", type: "text" },
      ],
    ]);
  });

  it("matches the per-span line rescan it replaced for arbitrary span lists", () => {
    /** The previous implementation: restarts the line scan at line 0 for every span. */
    function naiveLineTokensFromSpans(code: string, spans: readonly TreeSitterSpan[]) {
      const lines = code.split("\n");
      const lineEnds: number[] = [];
      let offset = 0;
      for (let i = 0; i < lines.length; i += 1) {
        offset += lines[i].length;
        lineEnds.push(offset);
        if (i < lines.length - 1) offset += 1;
      }
      const perLine: TreeSitterSpan[][] = lines.map(() => []);
      for (const span of spans) {
        if (span.end <= span.start) continue;
        let lineIndex = 0;
        let lineStart = 0;
        for (; lineIndex < lines.length; lineIndex += 1) {
          const lineEnd = lineEnds[lineIndex];
          if (span.start < lineEnd || (span.start === lineEnd && span.start === span.end)) break;
          lineStart = lineEnd + (lineIndex < lines.length - 1 ? 1 : 0);
        }
        if (lineIndex >= lines.length) continue;
        let start = span.start;
        while (lineIndex < lines.length && start < span.end) {
          const lineEnd = lineEnds[lineIndex];
          const localStart = Math.max(0, start - lineStart);
          const localEnd = Math.min(lines[lineIndex].length, span.end - lineStart);
          if (localEnd > localStart) {
            perLine[lineIndex].push({ start: localStart, end: localEnd, kind: span.kind });
          }
          if (span.end <= lineEnd) break;
          lineIndex += 1;
          lineStart = lineEnd + 1;
          start = lineStart;
        }
      }
      return lines.map((line, index) => tokensFromSpans(line, perLine[index]));
    }

    // Deterministic LCG so a failure reproduces.
    let seed = 0x2f6e2b1;
    const next = (bound: number) => {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      return seed % bound;
    };
    const kinds = ["keyword", "string", "comment", "number", "function"];
    const oddOffsets = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 0.5, 2.5];

    for (let round = 0; round < 400; round += 1) {
      const lineCount = next(7);
      const parts: string[] = [];
      for (let i = 0; i <= lineCount; i += 1) {
        parts.push("abcdefgh".slice(0, next(9)));
      }
      const code = parts.join("\n");
      const offset = () => (next(25) === 0 ? oddOffsets[next(oddOffsets.length)] : next(code.length + 8) - 3);
      const spans: TreeSitterSpan[] = [];
      const spanCount = next(14);
      for (let i = 0; i < spanCount; i += 1) {
        const start = offset();
        // Mostly forward spans, some zero-length or inverted.
        const end = next(6) === 0 ? offset() : start + next(12);
        spans.push({ start, end, kind: kinds[next(kinds.length)] });
      }
      // Every third round is in document order, the rest stay unsorted.
      if (round % 3 === 0) spans.sort((a, b) => a.start - b.start || a.end - b.end);

      expect(lineTokensFromSpans(code, spans)).toEqual(naiveLineTokensFromSpans(code, spans));
    }
  });

  it("maps 20,000 lines and 160,000 ordered spans onto the right lines", () => {
    const lineCount = 20_000;
    const sampleLine = "const value = compute(alpha, beta) + 42;";
    const templateSpans: ReadonlyArray<[number, number, string]> = [
      [0, 5, "keyword"],
      [6, 11, "variable"],
      [12, 13, "operator"],
      [14, 21, "function"],
      [22, 27, "variable"],
      [29, 33, "variable"],
      [35, 36, "operator"],
      [37, 39, "number"],
    ];
    const spans: TreeSitterSpan[] = [];
    for (let i = 0; i < lineCount; i += 1) {
      const lineOffset = i * (sampleLine.length + 1);
      for (const [start, end, kind] of templateSpans) {
        spans.push({ start: lineOffset + start, end: lineOffset + end, kind });
      }
    }
    const code = new Array<string>(lineCount).fill(sampleLine).join("\n");

    const result = lineTokensFromSpans(code, spans);

    expect(spans).toHaveLength(160_000);
    expect(result).toHaveLength(lineCount);
    const expectedLineTokens = tokensFromSpans(
      sampleLine,
      templateSpans.map(([start, end, kind]) => ({ start, end, kind })),
    );
    expect(expectedLineTokens).toHaveLength(16);
    for (const index of [0, 1, 10_000, lineCount - 1]) {
      expect(result[index]).toEqual(expectedLineTokens);
    }
  });

  it("highlightDocument returns null for plaintext and routes syntect languages through cmd_syntax_highlight", async () => {
    vi.mocked(syntaxHighlight).mockClear();
    await expect(highlightDocument("plaintext", "hello")).resolves.toBeNull();
    expect(syntaxHighlight).not.toHaveBeenCalled();

    vi.mocked(syntaxHighlight).mockResolvedValueOnce([
      { start: 0, end: 7, kind: "keyword" },
    ] satisfies TreeSitterSpan[]);
    const goLines = await highlightDocument("go", "package main");
    expect(syntaxHighlight).toHaveBeenCalledWith("go", "package main");
    expect(goLines?.[0]?.[0]).toEqual({ text: "package", type: "keyword" });

    // A language only the backend has a grammar for is sent on by name.
    vi.mocked(syntaxHighlight).mockResolvedValueOnce([
      { start: 0, end: 6, kind: "keyword" },
    ] satisfies TreeSitterSpan[]);
    const swiftLines = await highlightDocument("swift", "struct App {}");
    expect(syntaxHighlight).toHaveBeenCalledWith("swift", "struct App {}");
    expect(swiftLines?.[0]?.[0]).toEqual({ text: "struct", type: "keyword" });

    // Empty span list falls back cleanly to regex tokenizer (`null`) rather than plain text.
    vi.mocked(syntaxHighlight).mockResolvedValueOnce([]);
    await expect(highlightDocument("svelte", "<div />")).resolves.toBeNull();
  });

  it("highlightDocument slices a successful IPC answer", async () => {
    vi.mocked(syntaxHighlight).mockResolvedValueOnce([
      { start: 0, end: 2, kind: "keyword" },
      { start: 3, end: 7, kind: "function" },
    ] satisfies TreeSitterSpan[]);
    const lines = await highlightDocument("rust", "fn main");
    expect(syntaxHighlight).toHaveBeenCalledWith("rust", "fn main");
    expect(lines).not.toBeNull();
    expect(lines![0].map((t) => t.text).join("")).toBe("fn main");
    expect(lines![0].some((t) => t.type === "keyword")).toBe(true);
  });

  it("highlightDocument does not send a document over the backend's 1 MiB limit", async () => {
    // ft-0ff882a6: the viewer shipped multi-megabyte files across IPC only for
    // the backend to refuse them. The limit is in UTF-8 bytes, as Rust counts.
    vi.mocked(syntaxHighlight).mockClear();
    await expect(highlightDocument("rust", "a".repeat(MAX_HIGHLIGHT_DOCUMENT_BYTES + 1))).resolves.toBeNull();
    // 400k three-byte characters: under the limit in UTF-16 units, over it in bytes.
    await expect(highlightDocument("rust", "€".repeat(400_000))).resolves.toBeNull();
    expect(syntaxHighlight).not.toHaveBeenCalled();
    vi.mocked(syntaxHighlight).mockResolvedValueOnce([]);
    await highlightDocument("rust", "a".repeat(MAX_HIGHLIGHT_DOCUMENT_BYTES));
    expect(syntaxHighlight).toHaveBeenCalledTimes(1);
  });

  it("mirrors the backend's MAX_HIGHLIGHT_CODE_BYTES", () => {
    const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
    const rust = readFileSync(join(repoRoot, "src-tauri", "vendored", "markdev-highlight", "src", "lib.rs"), "utf8");
    const match = rust.match(/pub const MAX_HIGHLIGHT_CODE_BYTES: usize = ([\d_ *]+);/);
    expect(match, "MAX_HIGHLIGHT_CODE_BYTES not found in markdev-highlight/src/lib.rs").not.toBeNull();
    // The declaration is a product of integer literals, e.g. `1024 * 1024`.
    const bytes = match![1]
      .split("*")
      .map((factor) => Number(factor.trim().replaceAll("_", "")))
      .reduce((product, factor) => product * factor, 1);
    expect(Number.isSafeInteger(bytes)).toBe(true);
    expect(MAX_HIGHLIGHT_DOCUMENT_BYTES).toBe(bytes);
  });

  it("exceedsUtf8Bytes counts bytes the way the backend does", () => {
    expect(exceedsUtf8Bytes("abc", 3)).toBe(false);
    expect(exceedsUtf8Bytes("abcd", 3)).toBe(true);
    expect(exceedsUtf8Bytes("é", 1)).toBe(true);
    expect(exceedsUtf8Bytes("é", 2)).toBe(false);
    expect(exceedsUtf8Bytes("€€", 5)).toBe(true);
    expect(exceedsUtf8Bytes("€€", 6)).toBe(false);
    // A surrogate pair is four bytes, not six.
    expect(exceedsUtf8Bytes("😀", 4)).toBe(false);
    expect(exceedsUtf8Bytes("😀", 3)).toBe(true);
    const sample = "a€é😀\uD800z".repeat(1000);
    const bytes = new TextEncoder().encode(sample).length;
    expect(exceedsUtf8Bytes(sample, bytes)).toBe(false);
    expect(exceedsUtf8Bytes(sample, bytes - 1)).toBe(true);
  });

  it("highlightDocument returns null when IPC fails rather than inventing tokens", async () => {
    vi.mocked(syntaxHighlight).mockRejectedValueOnce(new Error("backend down"));
    await expect(highlightDocument("rust", "fn main() {}")).resolves.toBeNull();
  });
});

describe("shiftMatches", () => {
  it("moves a hit from the raw line to the rendered text", () => {
    // A diff row draws `content.slice(1)`; a hit at raw column 4 is at
    // rendered column 3, and getting this wrong shifts every highlight by one.
    expect(shiftMatches([{ colStart: 4, length: 3 }], 1, 20)).toEqual([{ start: 3, end: 6 }]);
  });

  it("clips a hit that starts inside the marker column", () => {
    expect(shiftMatches([{ colStart: 0, length: 3 }], 1, 20)).toEqual([{ start: 0, end: 2 }]);
  });

  it("drops a hit that lies entirely in the marker column", () => {
    expect(shiftMatches([{ colStart: 0, length: 1 }], 1, 20)).toEqual([]);
  });

  it("clips a hit running past the end of the text", () => {
    expect(shiftMatches([{ colStart: 1, length: 99 }], 1, 5)).toEqual([{ start: 0, end: 5 }]);
  });

  it("drops a hit beyond the text entirely", () => {
    expect(shiftMatches([{ colStart: 40, length: 2 }], 1, 5)).toEqual([]);
  });

  it("passes hits through untouched when there is no marker", () => {
    expect(shiftMatches([{ colStart: 2, length: 3 }], 0, 20)).toEqual([{ start: 2, end: 5 }]);
  });
});
