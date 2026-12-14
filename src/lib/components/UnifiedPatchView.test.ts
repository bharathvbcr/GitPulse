import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import { createAsyncGuard } from "../async/guard";
import {
  resolveLineTokens,
  runDiffHighlightBatch,
  type DiffBufferFile,
} from "../diff/highlight";
import { splitUnifiedPatch } from "../diff/unifiedPatch";

vi.mock("../syntax/client", () => ({
  syntaxHighlight: vi.fn(),
  syntaxHighlightBatch: vi.fn(),
}));

import { syntaxHighlightBatch } from "../syntax/client";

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

  it("renders syntax-highlighted spans and applies per-hunk batch results with retry on failure", async () => {
    expect(source).toContain("runDiffHighlightBatch");
    expect(source).toContain("createAsyncGuard");
    expect(source).toContain("tokenClass(token.type)");

    const { body } = render(UnifiedPatchView, {
      props: { patch: buildLargePatch(3) },
    });
    expect(body).toContain("text-syntax-keyword");
    expect(body).toContain("const");
    expect(body).toContain("text-syntax-number");

    // Exercise the production per-hunk batch request and response application.
    const multiHunkPatch = [
      "diff --git a/app/Main.kt b/app/Main.kt",
      "--- a/app/Main.kt",
      "+++ b/app/Main.kt",
      "@@ -1,1 +1,1 @@",
      "+data class Item(val id: Int)",
      "@@ -20,1 +20,1 @@",
      "+fun run() = 42",
    ].join("\n");
    const parsed = splitUnifiedPatch(multiHunkPatch);
    const batchFiles: DiffBufferFile<string>[] = parsed.flatMap((file, i) =>
      file.hunks.map((hunk, hunkIdx) => ({
        id: `${i}:${file.path}:h${hunkIdx}`,
        filePath: file.path,
        lines: hunk.lines
          .filter((l): l is typeof l & { kind: "add" | "del" | "ctx" } => l.kind !== "meta")
          .map((l, lineIdx) => ({
            key: `${i}:${file.path}:${hunkIdx}:${lineIdx}`,
            kind: l.kind,
            text: l.text,
          })),
      })),
    );

    // 1. Transient IPC failure returns ok: false so files remain eligible for retry.
    vi.mocked(syntaxHighlightBatch).mockRejectedValueOnce(new Error("transient ipc error"));
    const highlightedKeys = new Set<string>();
    const guard1 = createAsyncGuard();
    await runDiffHighlightBatch(batchFiles, guard1, ({ ok }) => {
      if (ok) highlightedKeys.add("0:app/Main.kt");
    });
    expect(highlightedKeys.size).toBe(0);

    // 2. Subsequent retry succeeds and applies backend tokens to plaintext fallback language.
    vi.mocked(syntaxHighlightBatch).mockResolvedValueOnce([
      {
        id: "0:app/Main.kt:h0:new",
        spans: [{ start: 0, end: 4, kind: "keyword" }],
      },
      {
        id: "0:app/Main.kt:h1:new",
        spans: [{ start: 0, end: 3, kind: "keyword" }],
      },
    ]);
    const guard2 = createAsyncGuard();
    let appliedTokens = new Map<string, ReturnType<typeof resolveLineTokens>>();
    await runDiffHighlightBatch(batchFiles, guard2, ({ tokens, ok }) => {
      if (ok) {
        highlightedKeys.add("0:app/Main.kt");
        appliedTokens = tokens;
      }
    });
    expect(highlightedKeys.has("0:app/Main.kt")).toBe(true);
    expect(syntaxHighlightBatch).toHaveBeenLastCalledWith(
      expect.arrayContaining([
        expect.objectContaining({ id: "0:app/Main.kt:h0:new", filePath: "app/Main.kt" }),
        expect.objectContaining({ id: "0:app/Main.kt:h1:new", filePath: "app/Main.kt" }),
      ]),
    );
    const resolved = resolveLineTokens("data class Item(val id: Int)", "plaintext", {
      documentTokens: appliedTokens.get("0:app/Main.kt:0:0"),
    });
    expect(resolved[0]).toEqual({ text: "data", type: "keyword" });
  });
});
