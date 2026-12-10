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
