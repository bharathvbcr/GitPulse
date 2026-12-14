import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  applyDiffHighlightBatch,
  composeLineSpans,
  composeSpans,
  highlightDiffBatch,
  highlightDocument,
  exceedsUtf8Bytes,
  MAX_HIGHLIGHT_BATCH_BYTES,
  MAX_HIGHLIGHT_DOCUMENT_BYTES,
  lineTokensFromSpans,
  MAX_HIGHLIGHT_CHARS,
  normalizeRanges,
  prepareDiffHighlightBatch,
  resolveLineTokens,
  runDiffHighlightBatch,
  segmentRanges,
  shiftMatches,
  tokenTypeFromKind,
  tokensFromSpans,
  TREE_SITTER_LANGUAGES,
  usesBackendHighlight,
  usesTreeSitter,
  type TreeSitterSpan,
} from "./highlight";
import { createAsyncGuard } from "../async/guard";
import { computeWordDiff, type DiffSegment } from "./wordDiff";

vi.mock("../syntax/client", () => ({
  syntaxHighlight: vi.fn(),
  syntaxHighlightBatch: vi.fn(),
}));

import { syntaxHighlight, syntaxHighlightBatch } from "../syntax/client";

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

  it("routes raw file paths for Swift, Java, Kotlin, Ruby, PHP, and C# without gating on plaintext", async () => {
    for (const path of [
      "Sources/App.swift",
      "src/Service.java",
      "app/Main.kt",
      "lib/worker.rb",
      "public/index.php",
      "src/Program.cs",
      "Dockerfile",
      "path/to/Makefile",
    ]) {
      expect(usesBackendHighlight(path), path).toBe(true);
      expect(usesTreeSitter(path), path).toBe(true);
    }
    expect(usesBackendHighlight("notes.txt")).toBe(false);
    expect(usesBackendHighlight("changes.diff")).toBe(false);

    vi.mocked(syntaxHighlight).mockResolvedValueOnce([
      { start: 0, end: 6, kind: "keyword" },
    ] satisfies TreeSitterSpan[]);
    const lines = await highlightDocument("src/Service.java", "public class Service {}");
    expect(syntaxHighlight).toHaveBeenCalledWith("src/Service.java", "public class Service {}");
    expect(lines?.[0]?.[0]).toEqual({ text: "public", type: "keyword" });
  });

  it("resolveLineTokens applies backend documentTokens even when sync language is plaintext", () => {
    const javaTokens = [
      { text: "public", type: "keyword" as const },
      { text: " class Service {}", type: "text" as const },
    ];
    expect(resolveLineTokens("public class Service {}", "plaintext", { documentTokens: javaTokens })).toEqual(
      javaTokens,
    );
    expect(
      resolveLineTokens("public class Service {}", "plaintext", { syntax: false, documentTokens: javaTokens }),
    ).toEqual([{ text: "public class Service {}", type: "text" }]);
  });
});

describe("batch diff highlighting", () => {
  it("assembles old-side and new-side hunk buffers across multiple files in one batch", () => {
    const prepared = prepareDiffHighlightBatch([
      {
        id: "0:src/Service.java",
        filePath: "src/Service.java",
        lines: [
          { key: "ctx1", kind: "ctx", text: "class Service {" },
          { key: "del1", kind: "del", text: "  int oldVal = 1;" },
          { key: "add1", kind: "add", text: "  int newVal = 2;" },
          { key: "ctx2", kind: "ctx", text: "}" },
        ],
      },
      {
        id: "1:src/New.kt",
        filePath: "src/New.kt",
        lines: [{ key: "kt1", kind: "add", text: "val x = 42" }],
      },
      {
        id: "2:notes.txt",
        filePath: "notes.txt",
        lines: [{ key: "txt1", kind: "add", text: "plain note" }],
      },
    ]);

    // Java file produces :old and :new; Kotlin add-only file produces only :new; .txt is skipped.
    expect(prepared.items.map((item) => item.id)).toEqual([
      "0:src/Service.java:old",
      "0:src/Service.java:new",
      "1:src/New.kt:new",
    ]);
    expect(prepared.items[0].code).toBe("class Service {\n  int oldVal = 1;\n}");
    expect(prepared.items[1].code).toBe("class Service {\n  int newVal = 2;\n}");
    expect(prepared.items[2].code).toBe("val x = 42");
  });

  it("skips oversized items and enforces the 4 MiB total batch byte cap", () => {
    const halfMb = "x".repeat(600 * 1024);
    const overOneMb = "y".repeat(MAX_HIGHLIGHT_DOCUMENT_BYTES + 10);
    const files = [
      { id: "oversized", filePath: "big.rs", lines: [{ key: 0, kind: "add" as const, text: overOneMb }] },
      ...Array.from({ length: 10 }, (_, idx) => ({
        id: `f${idx}`,
        filePath: `file${idx}.rs`,
        lines: [{ key: idx + 1, kind: "add" as const, text: halfMb }],
      })),
    ];
    const prepared = prepareDiffHighlightBatch(files);
    expect(prepared.items.some((item) => item.id.startsWith("oversized"))).toBe(false);
    const totalBytes = prepared.items.reduce((acc, item) => acc + item.code.length, 0);
    expect(totalBytes).toBeLessThanOrEqual(MAX_HIGHLIGHT_BATCH_BYTES);
    expect(prepared.items.length).toBeGreaterThan(0);
    expect(prepared.items.length).toBeLessThan(10);
  });

  it("invokes cmd_syntax_highlight_batch once and maps spans back to row keys", async () => {
    vi.mocked(syntaxHighlightBatch).mockReset();
    vi.mocked(syntaxHighlightBatch).mockResolvedValueOnce([
      {
        id: "0:a.rs:old",
        spans: [{ start: 0, end: 3, kind: "keyword" }],
      },
      {
        id: "0:a.rs:new",
        spans: [{ start: 0, end: 3, kind: "keyword" }],
      },
    ]);

    const tokens = await highlightDiffBatch([
      {
        id: "0:a.rs",
        filePath: "a.rs",
        lines: [
          { key: 1, kind: "del", text: "let a = 1;" },
          { key: 2, kind: "add", text: "let b = 2;" },
        ],
      },
    ]);

    expect(syntaxHighlightBatch).toHaveBeenCalledTimes(1);
    expect(tokens.get(1)?.[0]).toEqual({ text: "let", type: "keyword" });
    expect(tokens.get(2)?.[0]).toEqual({ text: "let", type: "keyword" });
  });

  it("falls back cleanly to empty map on batch IPC error and ignores stale responses", async () => {
    vi.mocked(syntaxHighlightBatch).mockRejectedValueOnce(new Error("ipc timeout"));
    const onErr = await highlightDiffBatch([
      { id: "0:a.go", filePath: "a.go", lines: [{ key: 0, kind: "add", text: "package main" }] },
    ]);
    expect(onErr.size).toBe(0);

    // Exercise the production stale-response guard in runDiffHighlightBatch.
    let resolveFirst!: (val: { id: string; spans: TreeSitterSpan[] }[]) => void;
    const firstPromise = new Promise<{ id: string; spans: TreeSitterSpan[] }>((r) => {
      resolveFirst = r as never;
    });
    vi.mocked(syntaxHighlightBatch).mockReturnValueOnce(firstPromise as never);

    const guard1 = createAsyncGuard();
    let applied: Map<number, unknown> | null = null;
    const pending = runDiffHighlightBatch(
      [{ id: "0:a.go", filePath: "a.go", lines: [{ key: 0, kind: "add", text: "package main" }] }],
      guard1,
      ({ tokens }) => {
        applied = tokens;
      },
    );

    // Cancel before the first IPC resolves — production helper must drop stale result.
    guard1.cancel();
    resolveFirst([{ id: "0:a.go:new", spans: [{ start: 0, end: 7, kind: "keyword" }] }]);
    expect(await pending).toBeNull();
    expect(applied).toBeNull();

    // Verify applyDiffHighlightBatch lets new-side tokens win on shared ctx lines
    const prepared = prepareDiffHighlightBatch([
      {
        id: "0:a.go",
        filePath: "a.go",
        lines: [
          { key: "ctx", kind: "ctx", text: "func main()" },
          { key: "del", kind: "del", text: "var old = 1" },
          { key: "add", kind: "add", text: "var next = 2" },
        ],
      },
    ]);
    const mapped = applyDiffHighlightBatch(prepared, [
      { id: "0:a.go:old", spans: [{ start: 0, end: 4, kind: "comment" }, { start: 12, end: 15, kind: "keyword" }] },
      { id: "0:a.go:new", spans: [{ start: 0, end: 4, kind: "keyword" }, { start: 12, end: 15, kind: "keyword" }] },
    ]);
    expect(mapped.get("ctx")?.[0]).toEqual({ text: "func", type: "keyword" });
    expect(mapped.get("del")?.[0]).toEqual({ text: "var", type: "keyword" });
    expect(mapped.get("add")?.[0]).toEqual({ text: "var", type: "keyword" });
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
