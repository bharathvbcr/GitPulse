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

  it("renders backend-pretokenized syntax spans without client-side highlighting", () => {
    const patch = [
      "diff --git a/src/lib.rs b/src/lib.rs",
      "--- a/src/lib.rs",
      "+++ b/src/lib.rs",
      "@@ -1,1 +1,1 @@",
      "+pub fn answer() -> u32 { 42 }",
    ].join("\n");
    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        highlightedFiles: [
          {
            path: "src/lib.rs",
            language: "rust",
            highlight_skipped: false,
            hunks: [
              {
                header: "@@ -1,1 +1,1 @@",
                lines: [
                  {
                    kind: "add",
                    old_line: null,
                    new_line: 1,
                    text: "pub fn answer() -> u32 { 42 }",
                    spans: [
                      { start: 0, end: 3, kind: "keyword" },
                      { start: 4, end: 6, kind: "keyword" },
                      { start: 7, end: 13, kind: "function" },
                      { start: 25, end: 27, kind: "number" },
                    ],
                  },
                ],
              },
            ],
          },
        ],
      },
    });
    expect(body).toContain('data-highlighted="true"');
    expect(body).toContain("text-syntax-keyword");
    expect(body).toContain("text-syntax-function");
    expect(body).toContain("text-syntax-number");
  });

  it("falls back cleanly to plain text when highlight_skipped is true and renders stale forge drafts inline", () => {
    const patch = [
      "diff --git a/huge.rs b/huge.rs",
      "--- a/huge.rs",
      "+++ b/huge.rs",
      "@@ -1,1 +1,1 @@",
      "+let x = 1;",
    ].join("\n");
    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        highlightedFiles: [
          {
            path: "huge.rs",
            language: "rust",
            highlight_skipped: true,
            hunks: [],
          },
        ],
        forgeDrafts: [
          {
            id: 42,
            repo_path: "/repo",
            forge_kind: "git_hub",
            pr_number: 7,
            head_oid: "oldsha",
            file_path: "huge.rs",
            start_line: null,
            end_line: 1,
            side: "right",
            body: "Split this file into smaller modules.",
            created_at: "2026-12-01T00:00:00Z",
            updated_at: "2026-12-01T00:00:00Z",
            is_stale: true,
          },
        ],
        forgeThreads: [
          {
            id: "thread-1",
            file_path: "huge.rs",
            line: 1,
            original_line: 1,
            side: "right",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "c1",
                author: "reviewer",
                body: "Looks good overall.",
                created_at: "2026-12-01T00:00:00Z",
                url: null,
              },
            ],
          },
        ],
      },
    });
    expect(body).toContain('data-highlighted="false"');
    expect(body).toContain("unified-highlight-skipped");
    expect(body).toContain("unified-inline-forge-draft");
    expect(body).toContain("unified-draft-stale-badge");
    expect(body).toContain("Split this file into smaller modules.");
    expect(body).toContain("unified-inline-forge-thread");
    expect(body).toContain("Looks good overall.");
  });
});
