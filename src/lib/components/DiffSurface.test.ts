import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import DiffSurface from "./DiffSurface.svelte";
import type { DiffSurfaceFile } from "../diff/prFiles";

const source = readFileSync(new URL("./DiffSurface.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

describe("DiffSurface", () => {
  it("is store-agnostic, compiles cleanly, computes split rows lazily, and caps wrap override", () => {
    expect(source).not.toContain("repoStore");
    expect(source).toContain('viewMode === "split" ? buildSplitRows(lines) : EMPTY_SPLIT_MODEL');
    expect(source).toContain("SURFACE_WRAP_OVERRIDE_MAX_LINES = 12_000");
    expect(source).toContain("buildReviewCommentIndex(comments)");

    const { warnings } = compile(source, { generate: "client", filename: "DiffSurface.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("virtualizes large diffs without a 2,000-line cap", () => {
    const { body } = render(DiffSurface, {
      props: { patch: buildLargePatch(3_500) },
    });
    expect(body).toContain('data-testid="diff-surface"');
    expect(body).toContain("big.ts");
    expect(body).not.toContain("capped at 2000 lines");
    expect(body).toContain('data-testid="diff-surface-mode-split"');
  });

  it("renders paginated PR files, omitted patch loaders, and 3,000-file API limit notice", () => {
    const files: DiffSurfaceFile[] = [
      {
        path: "src/a.ts",
        oldPath: null,
        status: "modified",
        additions: 2,
        deletions: 1,
        patch: "@@ -1,2 +1,3 @@\n const a = 1;\n+const b = 2;\n return a;",
        patchOmitted: false,
      },
      {
        path: "assets/huge.json",
        oldPath: null,
        status: "modified",
        additions: 5000,
        deletions: 0,
        patch: null,
        patchOmitted: true,
      },
    ];
    const { body } = render(DiffSurface, {
      props: {
        files,
        hasMoreFiles: true,
        apiLimitReached: true,
        totalFilesHint: 3200,
        onLoadMoreFiles: () => {},
        onLoadFilePatch: () => {},
      },
    });
    expect(body).toContain("src/a.ts");
    expect(body).toContain("assets/huge.json");
    expect(body).toContain('data-testid="pr-load-file-patch-btn"');
    expect(body).toContain('data-testid="pr-load-more-files-btn"');
    expect(body).toContain('data-testid="pr-api-limit-notice"');
  });
});
