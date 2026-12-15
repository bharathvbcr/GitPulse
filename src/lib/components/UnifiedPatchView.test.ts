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

  it("renders GitHub viewed checkboxes, VIEWED/DISMISSED badges, counter, sync status, and auto-collapses viewed files", () => {
    const patch = [
      "diff --git a/src/already-viewed.ts b/src/already-viewed.ts",
      "--- a/src/already-viewed.ts",
      "+++ b/src/already-viewed.ts",
      "@@ -1,1 +1,2 @@",
      " const a = 1;",
      "+const hiddenBecauseViewed = 2;",
      "diff --git a/src/dismissed.ts b/src/dismissed.ts",
      "--- a/src/dismissed.ts",
      "+++ b/src/dismissed.ts",
      "@@ -1,1 +1,2 @@",
      " const b = 1;",
      "+const visibleBecauseDismissed = 2;",
      "diff --git a/src/unviewed.ts b/src/unviewed.ts",
      "--- a/src/unviewed.ts",
      "+++ b/src/unviewed.ts",
      "@@ -1,1 +1,2 @@",
      " const c = 1;",
      "+const visibleBecauseUnviewed = 2;",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        viewedStates: {
          "src/already-viewed.ts": "VIEWED",
          "src/dismissed.ts": "DISMISSED",
          "src/unviewed.ts": "UNVIEWED",
        },
        viewedSyncStatus: "synced",
        onToggleViewed: () => {},
        onRefreshViewed: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-viewed-counter"');
    expect(body).toContain("1 / 3 viewed");
    expect(body).toContain('data-testid="unified-viewed-sync-status"');
    expect(body).toContain("Synced");
    expect(body).toContain('data-testid="unified-file-viewed-badge"');
    expect(body).toContain('data-testid="unified-file-dismissed-badge"');
    expect(body).toContain('data-testid="unified-file-viewed-checkbox"');
    // Viewed file is collapsed automatically, while dismissed and unviewed files stay open.
    expect(body).not.toContain("hiddenBecauseViewed");
    expect(body).toContain("visibleBecauseDismissed");
    expect(body).toContain("visibleBecauseUnviewed");
  });

  it("renders inline viewed sync error without blocking diff content", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,1 +1,2 @@",
      " const x = 1;",
      "+const stillReadable = true;",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        viewedStates: {},
        viewedSyncStatus: "error",
        viewedSyncError: "GitHub API rate limit reached.",
        onToggleViewed: () => {},
        onRefreshViewed: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-viewed-error"');
    expect(body).toContain("GitHub API rate limit reached.");
    expect(body).toContain("stillReadable");
  });
});
