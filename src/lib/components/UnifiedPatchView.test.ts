// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import { splitUnifiedPatch, type UnifiedPatchFile } from "../diff/unifiedPatch";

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

  it("folds the files marked viewed, counts them, and marks one that changed since", () => {
    const patch = ["a", "b", "c"]
      .map((name) => `diff --git a/${name}.ts b/${name}.ts\n--- a/${name}.ts\n+++ b/${name}.ts\n@@ -1,1 +1,2 @@\n const one = 1;\n+const in_${name} = 2;`)
      .join("\n");
    const { body } = render(UnifiedPatchView, {
      props: { patch, viewedPaths: new Set(["a.ts"]), changedSinceViewed: new Set(["c.ts"]), onToggleViewed: () => {} },
    });
    expect(body).toContain("1/3 viewed");
    expect(body).toContain('aria-label="Viewed: b.ts"');
    expect(body).not.toContain("const in_a");
    expect(body).toContain("const in_b");
    expect(body.match(/data-testid="unified-file-changed-since"/g)).toHaveLength(1);
    // The checkpoint panel passes none of these and draws none of it.
    const plain = render(UnifiedPatchView, { props: { patch } }).body;
    expect(plain).not.toContain("unified-file-viewed");
    expect(plain).not.toContain("unified-viewed-count");
    expect(plain).toContain("const in_a");
  });

  it("shows a file list with lines not loaded, a failed load and a cut file", () => {
    const file = (path: string, hunks: UnifiedPatchFile["hunks"] = []): UnifiedPatchFile => ({
      path, oldPath: null, status: "modified", additions: 3200, deletions: 0, binary: false, hunks,
    });
    const props = {
      patch: "",
      fileList: [
        file("waiting.ts"),
        file("failed.ts"),
        file("cut.ts", splitUnifiedPatch("@@ -0,0 +7 @@\n+const seen = 1;")[0].hunks),
      ],
      fileStates: {
        "waiting.ts": { missing: true },
        "failed.ts": { missing: true, error: "Couldn't load failed.ts." },
        "cut.ts": { truncated: true, totalBytes: 3 * 1024 * 1024 },
      },
      onLoadFile: () => {},
      onAddComment: () => {},
    };
    const { body } = render(UnifiedPatchView, { props });
    expect(body).toContain("This file's diff is not loaded yet.");
    expect(body).toContain("Load diff");
    expect(body).toContain("Couldn't load failed.ts.");
    expect(body).toContain("Try again");
    expect(body).toContain("total size 3.0 MB");
    // The anchor a review comment gets is the file's own path and line.
    expect(body).toContain('aria-label="Comment on cut.ts:7"');
    expect(body).not.toContain("No line hunks");
  });
});
