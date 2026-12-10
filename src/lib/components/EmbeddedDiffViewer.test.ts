import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import EmbeddedDiffViewer from "./EmbeddedDiffViewer.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "EmbeddedDiffViewer.svelte"),
  "utf8",
);

describe("EmbeddedDiffViewer", () => {
  it("compiles with zero warnings and is store-independent", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "EmbeddedDiffViewer.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).not.toContain("repoStore");
    expect(source).not.toContain("graphStore");
    expect(source).toContain("highlightDocument");
    expect(source).toContain("buildSplitRows");
    expect(source).toContain("expandDiffLinesWithContext");
    expect(source).toContain("<VirtualList");
  });

  it("renders unified diff with syntax tokens, layout toggles, search, and context expansion controls", () => {
    const diffText = [
      "diff --git a/src/demo.ts b/src/demo.ts",
      "--- a/src/demo.ts",
      "+++ b/src/demo.ts",
      "@@ -10,3 +10,3 @@ export function demo()",
      " const keep = 1;",
      "-const value = 'old';",
      "+const value = 'new';",
      " return value;",
    ].join("\n");

    const { body } = render(EmbeddedDiffViewer, {
      props: {
        diffText,
        filePath: "src/demo.ts",
        loadFileContent: async () => "line\n".repeat(30),
        readOnly: true,
      },
    });

    expect(body).toContain('data-testid="embedded-diff-viewer"');
    expect(body).toContain('data-readonly="true"');
    expect(body).toContain('data-testid="embedded-diff-unified"');
    expect(body).toContain('data-testid="embedded-diff-split"');
    expect(body).toContain('data-testid="embedded-diff-search-toggle"');
    expect(body).toContain('data-testid="diff-expand-above"');
    expect(body).toContain('data-testid="diff-expand-below"');
    expect(body).toContain("@@ -10,3 +10,3 @@ export function demo()");
    // Word diff marks changed tokens with font-semibold highlight spans
    expect(body).toContain("bg-danger/35 font-semibold");
    expect(body).toContain("bg-ok/35 font-semibold");
  });

  it("renders unnumbered proposed diffs without context expansion buttons", () => {
    const diffText = [
      "diff --git a/src/new.ts b/src/new.ts",
      "--- a/src/new.ts",
      "+++ b/src/new.ts",
      "@@ -0,1 +0,2 @@ Proposed",
      "-const a = 1;",
      "+const a = 2;",
      "+const b = 3;",
    ].join("\n");

    const { body } = render(EmbeddedDiffViewer, {
      props: {
        diffText,
        filePath: "src/new.ts",
        numbered: false,
        readOnly: true,
      },
    });

    expect(body).toContain('data-testid="embedded-diff-viewer"');
    expect(body).not.toContain('data-testid="diff-expand-above"');
    expect(body).not.toContain('data-testid="diff-expand-below"');
  });
});
