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

  it("renders anchored remote review threads and surfaces outdated or unanchored threads separately", () => {
    const patch = [
      "diff --git a/src/auth.ts b/src/auth.ts",
      "--- a/src/auth.ts",
      "+++ b/src/auth.ts",
      "@@ -10,2 +10,3 @@ export function check() {",
      "   const ok = true;",
      "+  if (!ok) throw new Error('bad');",
      "   return ok;",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        truncated: true,
        remoteThreads: [
          {
            id: "PRRT_anchored",
            path: "src/auth.ts",
            line: 11,
            original_line: 11,
            diff_side: "RIGHT",
            is_resolved: true,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_1",
                author: "reviewer-a",
                body: "Consider a typed error.",
                body_truncated: false,
                created_at: "2026-10-01T10:00:00Z",
                url: "",
              },
            ],
            comments_truncated: false,
          },
          {
            id: "PRRT_outdated",
            path: "src/legacy.ts",
            line: null,
            original_line: 77,
            diff_side: "RIGHT",
            is_resolved: false,
            is_outdated: true,
            comments: [
              {
                id: "PRRC_2",
                author: "reviewer-b",
                body: "Old line feedback.",
                body_truncated: false,
                created_at: "2026-10-01T09:00:00Z",
                url: "",
              },
            ],
            comments_truncated: false,
          },
        ],
      },
    });

    expect(body).toContain('data-testid="unified-remote-thread"');
    expect(body).toContain('data-testid="unified-file-remote-thread-count"');
    expect(body).toContain("reviewer-a");
    expect(body).toContain("Resolved");
    expect(body).toContain('data-testid="unified-unanchored-threads"');
    expect(body).toContain("src/legacy.ts:77");
    expect(body).toContain("Outdated");
    expect(body).toContain("Diff was truncated");
  });
});
