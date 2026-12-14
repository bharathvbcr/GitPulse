import { describe, expect, it, vi } from "vitest";
import { createAsyncGuard } from "../async/guard";
import type { SyntaxToken } from "../files/syntaxHighlight";
import {
  buildDiffSideBuffers,
  createDiffHighlightCoordinator,
  mapSideTokensToDiffLines,
  type DiffHighlightInputLine,
} from "./diffHighlight";
import {
  lineTokensFromSpans,
  MAX_HIGHLIGHT_CHARS,
  MAX_HIGHLIGHT_DOCUMENT_BYTES,
  type TreeSitterSpan,
} from "./highlight";

describe("diffHighlight — buffer reconstruction and line mapping", () => {
  it("splits hunk lines into contiguous old-side (del+ctx) and new-side (add+ctx) buffers", () => {
    const lines: DiffHighlightInputLine[] = [
      { kind: "other", text: "@@ -1,3 +1,3 @@" },
      { kind: "ctx", text: "/* multi-line" },
      { kind: "del", text: "   old comment */" },
      { kind: "add", text: "   new comment */" },
      { kind: "ctx", text: "const x = 1;" },
    ];

    const buffers = buildDiffSideBuffers(lines);
    expect(buffers.oldCode).toBe("/* multi-line\n   old comment */\nconst x = 1;");
    expect(buffers.newCode).toBe("/* multi-line\n   new comment */\nconst x = 1;");
    expect(buffers.oldIndices).toEqual([1, 2, 4]);
    expect(buffers.newIndices).toEqual([1, 3, 4]);
  });

  it("preserves multi-line block comment highlighting across consecutive hunk lines", () => {
    const lines: DiffHighlightInputLine[] = [
      { kind: "ctx", text: "/* start" },
      { kind: "del", text: "   removed body" },
      { kind: "add", text: "   added body" },
      { kind: "ctx", text: "   end */" },
    ];
    const buffers = buildDiffSideBuffers(lines);

    // Whole-buffer comment span on both sides covers all 3 lines of each side.
    const oldSpans: TreeSitterSpan[] = [{ start: 0, end: buffers.oldCode.length, kind: "comment" }];
    const newSpans: TreeSitterSpan[] = [{ start: 0, end: buffers.newCode.length, kind: "comment" }];
    const oldTokens = lineTokensFromSpans(buffers.oldCode, oldSpans);
    const newTokens = lineTokensFromSpans(buffers.newCode, newSpans);

    const mapped = mapSideTokensToDiffLines(lines, buffers, oldTokens, newTokens);
    expect(mapped).not.toBeNull();
    expect(mapped![0]).toEqual([{ text: "/* start", type: "comment" }]);
    expect(mapped![1]).toEqual([{ text: "   removed body", type: "comment" }]);
    expect(mapped![2]).toEqual([{ text: "   added body", type: "comment" }]);
    expect(mapped![3]).toEqual([{ text: "   end */", type: "comment" }]);
  });

  it("falls back to old-side tokens for ctx lines when new-side highlighting returns null", () => {
    const lines: DiffHighlightInputLine[] = [
      { kind: "ctx", text: "class App {}" },
      { kind: "del", text: "int oldVal = 1;" },
      { kind: "add", text: "int newVal = 2;" },
    ];
    const buffers = buildDiffSideBuffers(lines);
    const oldTokens: SyntaxToken[][] = [
      [
        { text: "class", type: "keyword" },
        { text: " App {}", type: "text" },
      ],
      [
        { text: "int", type: "type" },
        { text: " oldVal = 1;", type: "text" },
      ],
    ];

    const mapped = mapSideTokensToDiffLines(lines, buffers, oldTokens, null);
    expect(mapped).not.toBeNull();
    expect(mapped![0]).toEqual(oldTokens[0]);
    expect(mapped![1]).toEqual(oldTokens[1]);
    expect(mapped![2]).toBeUndefined();
  });

  it("omits lines exceeding MAX_HIGHLIGHT_CHARS from highlight buffers and mapped results", () => {
    const oversized = `const blob = "${"x".repeat(MAX_HIGHLIGHT_CHARS)}";`;
    const lines: DiffHighlightInputLine[] = [
      { kind: "add", text: "const a = 1;" },
      { kind: "add", text: oversized },
    ];
    const buffers = buildDiffSideBuffers(lines);
    expect(buffers.newCode).toBe("const a = 1;\n");

    const newTokens: SyntaxToken[][] = [
      [
        { text: "const", type: "keyword" },
        { text: " a = 1;", type: "text" },
      ],
      [],
    ];
    const mapped = mapSideTokensToDiffLines(lines, buffers, null, newTokens);
    expect(mapped![0]).toEqual(newTokens[0]);
    expect(mapped![1]).toBeUndefined();
  });
});

describe("diffHighlight — coordinator caching, cancellation, and fallback", () => {
  it("routes path hints outside SupportedLanguage (java, kt, swift, rb, php, cs) through highlightDocument", async () => {
    const highlight = vi.fn(async (_lang: string | null | undefined, code: string) =>
      code.split("\n").map((line) => [{ text: line, type: "keyword" as const }]),
    );
    const coordinator = createDiffHighlightCoordinator({ highlight });

    const paths = [
      ["src/Main.java", "java"],
      ["src/App.kt", "kt"],
      ["Sources/App.swift", "swift"],
      ["lib/worker.rb", "rb"],
      ["public/index.php", "php"],
      ["src/Program.cs", "cs"],
    ] as const;

    for (const [path, expectedHint] of paths) {
      const result = await coordinator.highlightFile(path, [{ kind: "add", text: "return 1;" }]);
      expect(result?.[0]).toEqual([{ text: "return 1;", type: "keyword" }]);
      expect(highlight).toHaveBeenCalledWith(expectedHint, "return 1;");
    }
  });

  it("deduplicates identical old/new buffers into a single highlight call", async () => {
    const highlight = vi.fn(async (_lang: string | null | undefined, code: string) =>
      code.split("\n").map((line) => [{ text: line, type: "comment" as const }]),
    );
    const coordinator = createDiffHighlightCoordinator({ highlight });

    const lines: DiffHighlightInputLine[] = [{ kind: "ctx", text: "// context only" }];
    const result = await coordinator.highlightFile("src/main.rs", lines);
    expect(highlight).toHaveBeenCalledTimes(1);
    expect(result?.[0]).toEqual([{ text: "// context only", type: "comment" }]);
  });

  it("evicts least-recently-used entries when cache exceeds maxEntries", async () => {
    const highlight = vi.fn(async (_lang: string | null | undefined, code: string) =>
      code.split("\n").map((line) => [{ text: line, type: "keyword" as const }]),
    );
    const coordinator = createDiffHighlightCoordinator({ maxEntries: 2, highlight });

    const fileA: DiffHighlightInputLine[] = [{ kind: "add", text: "fn a() {}" }];
    const fileB: DiffHighlightInputLine[] = [{ kind: "add", text: "fn b() {}" }];
    const fileC: DiffHighlightInputLine[] = [{ kind: "add", text: "fn c() {}" }];

    await coordinator.highlightFile("a.rs", fileA);
    await coordinator.highlightFile("b.rs", fileB);
    expect(coordinator.size()).toBe(2);
    expect(highlight).toHaveBeenCalledTimes(2);

    // Touch A so B becomes the least-recently-used entry.
    expect(coordinator.getCached("a.rs", fileA)).not.toBeNull();
    await coordinator.highlightFile("c.rs", fileC);
    expect(coordinator.size()).toBe(2);
    expect(coordinator.getCached("a.rs", fileA)).not.toBeNull();
    expect(coordinator.getCached("b.rs", fileB)).toBeNull();
    expect(coordinator.getCached("c.rs", fileC)).not.toBeNull();
  });

  it("cancels stale async updates when the AsyncGuard is invalidated before IPC resolves", async () => {
    let resolveHighlight!: (value: SyntaxToken[][] | null) => void;
    const highlight = vi.fn(
      () =>
        new Promise<SyntaxToken[][] | null>((resolve) => {
          resolveHighlight = resolve;
        }),
    );
    const coordinator = createDiffHighlightCoordinator({ highlight });
    const guard = createAsyncGuard();

    const pending = coordinator.highlightFile("src/main.swift", [{ kind: "add", text: "let x = 1" }], { guard });
    guard.cancel();
    resolveHighlight([[{ text: "let x = 1", type: "keyword" }]]);

    await expect(pending).resolves.toBeNull();
  });

  it("falls back gracefully to null when highlightDocument returns null or path is plaintext/diff", async () => {
    const highlight = vi.fn(async () => null);
    const coordinator = createDiffHighlightCoordinator({ highlight });

    await expect(
      coordinator.highlightFile("notes.txt", [{ kind: "add", text: "hello" }]),
    ).resolves.toBeNull();
    await expect(
      coordinator.highlightFile("changes.patch", [{ kind: "add", text: "+hello" }]),
    ).resolves.toBeNull();
    expect(highlight).not.toHaveBeenCalled();

    await expect(
      coordinator.highlightFile("src/app.rb", [{ kind: "add", text: "puts 'hi'" }]),
    ).resolves.toBeNull();
    expect(highlight).toHaveBeenCalledTimes(1);
    expect(coordinator.size()).toBe(0);
  });

  it("enforces MAX_HIGHLIGHT_DOCUMENT_BYTES through the default highlightDocument path", async () => {
    const oversizedLineCount = Math.ceil(MAX_HIGHLIGHT_DOCUMENT_BYTES / 1000) + 5;
    const chunk = "a".repeat(1000);
    const lines: DiffHighlightInputLine[] = Array.from({ length: oversizedLineCount }, () => ({
      kind: "add",
      text: chunk,
    }));
    const coordinator = createDiffHighlightCoordinator();
    await expect(coordinator.highlightFile("big.rs", lines)).resolves.toBeNull();
  });
});
