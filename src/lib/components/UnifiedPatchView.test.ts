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

  it("renders manifest files with truncated and GitHub-only badges without requiring full patch upfront", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        manifestFiles: [
          {
            path: "Cargo.lock",
            status: "modified",
            additions: 15000,
            deletions: 200,
            bytes: 1_500_000,
            binary: false,
            available: true,
            truncated: true,
          },
          {
            path: "src/app.rs",
            status: "modified",
            additions: 12,
            deletions: 3,
            bytes: 820,
            binary: false,
            available: true,
            truncated: false,
          },
          {
            path: "docs/overflow.md",
            status: "modified",
            additions: 40,
            deletions: 0,
            bytes: 0,
            binary: false,
            available: false,
            truncated: false,
          },
        ],
        githubUrl: "https://github.com/acme/repo/pull/42",
        truncated: true,
        truncationReason: "Pull request diff exceeded the 16 MiB inline intake cap.",
      },
    });

    expect(body).toContain("Cargo.lock");
    expect(body).toContain("src/app.rs");
    expect(body).toContain("docs/overflow.md");
    expect(body).toContain('data-testid="unified-file-truncated-chip"');
    expect(body).toContain('data-testid="unified-file-unavailable-chip"');
    expect(body).toContain('data-testid="unified-diff-github-link"');
    expect(body).toContain("https://github.com/acme/repo/pull/42");
  });
});
