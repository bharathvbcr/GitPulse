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

  it("renders full manifest entries with lazy per-file patches, loading, error, and truncation states", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        manifestFiles: [
          { path: "src/loaded.ts", oldPath: null, status: "modified", additions: 2, deletions: 1, binary: false },
          { path: "src/loading.ts", oldPath: null, status: "added", additions: 10, deletions: 0, binary: false },
          { path: "src/failed.ts", oldPath: null, status: "modified", additions: 1, deletions: 1, binary: false },
          { path: "assets/logo.png", oldPath: null, status: "binary", additions: 0, deletions: 0, binary: true },
        ],
        filePatches: {
          "src/loaded.ts": {
            loading: false,
            patch:
              "diff --git a/src/loaded.ts b/src/loaded.ts\n--- a/src/loaded.ts\n+++ b/src/loaded.ts\n@@ -1,1 +1,2 @@\n-old\n+new line\n+extra line\n",
            truncated: true,
            totalBytes: 600_000,
          },
          "src/loading.ts": { loading: true },
          "src/failed.ts": { loading: false, error: "Could not read file patch" },
        },
        onRequestFilePatch: () => {},
      },
    });

    expect(body).toContain("4 files");
    expect(body).toContain("src/loaded.ts");
    expect(body).toContain("new line");
    expect(body).toContain('data-testid="unified-file-truncated"');
    expect(body).toContain('data-testid="unified-file-loading"');
    expect(body).toContain('data-testid="unified-file-error"');
    expect(body).toContain("Could not read file patch");
    expect(body).toContain("Binary file differs.");
  });
});
