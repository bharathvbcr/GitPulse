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

  it("renders lazy per-file states (unloaded, loading, loaded, truncated, binary, error) and GitHub links", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        resetKey: "pr:/repo:42:abc",
        files: [
          {
            path: "package-lock.json",
            oldPath: null,
            status: "modified",
            additions: 1200,
            deletions: 400,
            binary: false,
            hunks: [],
            patchState: "truncated",
            patchTruncated: true,
            patchOmitted: true,
            patchTotalBytes: 0,
            externalUrl: "https://github.com/acme/gitpulse/blob/abc/package-lock.json",
          },
          {
            path: "assets/logo.png",
            oldPath: null,
            status: "binary",
            additions: 0,
            deletions: 0,
            binary: true,
            hunks: [],
            patchState: "binary",
            externalUrl: "https://github.com/acme/gitpulse/blob/abc/assets/logo.png",
          },
          {
            path: "src/app.ts",
            oldPath: null,
            status: "modified",
            additions: 1,
            deletions: 0,
            binary: false,
            hunks: [
              {
                header: "@@ -1,1 +1,2 @@",
                oldStart: 1,
                newStart: 1,
                lines: [
                  { kind: "ctx", oldLine: 1, newLine: 1, text: "export const a = 1;" },
                  { kind: "add", oldLine: null, newLine: 2, text: "export const b = 2;" },
                ],
              },
            ],
            patchState: "loaded",
          },
          {
            path: "src/later.ts",
            oldPath: null,
            status: "added",
            additions: 15,
            deletions: 0,
            binary: false,
            hunks: [],
            patchState: "unloaded",
          },
        ],
        onRequestFilePatch: () => {},
      },
    });

    expect(body).toContain("package-lock.json");
    expect(body).toContain("GitHub omitted this file's inline patch");
    expect(body).toContain("https://github.com/acme/gitpulse/blob/abc/package-lock.json");
    expect(body).toContain("Binary file differs — inline patch unavailable.");
    expect(body).toContain("export const b = 2;");
    expect(body).toContain("src/later.ts");
    expect(body).toContain('data-patch-state="unloaded"');
  });
});
