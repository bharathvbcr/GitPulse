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

  it("batches expanded files over syntaxHighlightBatch with createAsyncGuard and preserves inline review comments", () => {
    expect(source).toContain("syntaxHighlightBatch(entries)");
    expect(source).toContain("createAsyncGuard()");
    expect(source).toContain("if (!guard.isLive()) return;");
    expect(source).toContain("return () => guard.cancel();");
    expect(source).toContain("tokenClass(tok.type)");

    const patch = [
      "diff --git a/src/a.ts b/src/a.ts",
      "--- a/src/a.ts",
      "+++ b/src/a.ts",
      "@@ -1,1 +1,2 @@",
      " const keep = 1;",
      "+const added = 2;",
      "diff --git a/src/b.rs b/src/b.rs",
      "--- a/src/b.rs",
      "+++ b/src/b.rs",
      "@@ -1,1 +1,1 @@",
      "+pub fn greet() {}",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        comments: [
          {
            id: "c1",
            scopeKey: "pr:1",
            filePath: "src/a.ts",
            startLine: 2,
            endLine: 2,
            side: "new",
            snippet: "+ const added = 2;",
            note: "Looks good",
            createdAt: 1700000000000,
          },
        ],
      },
    });
    // Fallback tokenizeLine() renders syntax token classes immediately while IPC is in flight,
    // and inline review comments remain intact.
    expect(body).toContain("text-syntax-keyword");
    expect(body).toContain("Looks good");
    expect(body).toContain('data-testid="unified-inline-comment"');
  });
});
