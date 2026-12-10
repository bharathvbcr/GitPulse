import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import type { PrDiffManifest } from "../github/types";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

describe("UnifiedPatchView", () => {
  it("renders through VirtualizedDiffBody with no 2,000-line per-file cap and bounded DOM mount", () => {
    expect(source).toContain("VirtualizedDiffBody");
    expect(source).not.toContain("MAX_RENDERED_LINES_PER_FILE");
    expect(source).not.toContain("comments.filter(");

    const { body } = render(UnifiedPatchView, {
      props: { patch: buildLargePatch(3_500) },
    });
    expect(body).toContain("big.ts");
    expect(body).toContain("+3,500");
    // Virtualization bounds the rendered window instead of mounting all 3,500 lines at once.
    expect(body).toContain("const line1 = 1;");
    expect(body).not.toContain("const line3000 = 3000;");
  });

  it("renders a full streaming PR manifest with chunk sentinels for large PRs", () => {
    const manifest: PrDiffManifest = {
      number: 9001,
      head_oid: "deadbeef",
      total_bytes: 6 * 1024 * 1024,
      total_files: 3_100,
      total_additions: 62_000,
      total_deletions: 1_000,
      files: Array.from({ length: 3_100 }, (_, i) => ({
        path: `pkg/file_${String(i).padStart(4, "0")}.ts`,
        old_path: null,
        status: "modified",
        additions: 20,
        deletions: 0,
        line_count: 24,
        byte_len: 2_000,
        binary: false,
      })),
    };

    const { body } = render(UnifiedPatchView, {
      props: {
        manifest,
        loadFileChunk: async () => {
          throw new Error("not called during SSR");
        },
      },
    });
    expect(body).toContain("3,100 files");
    expect(body).toContain("pkg/file_0000.ts");
    expect(body).toContain('data-testid="diff-chunk-sentinel"');
    // Only the virtualized window is mounted, never all 3,100 rows.
    expect(body).not.toContain("pkg/file_3099.ts");
  });
});
