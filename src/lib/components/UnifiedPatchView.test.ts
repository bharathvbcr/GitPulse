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

  it("renders diff-anchored CI annotations inline on matching lines without mixing into review comments", () => {
    const patch = [
      "diff --git a/src/auth.ts b/src/auth.ts",
      "index 1111111..2222222 100644",
      "--- a/src/auth.ts",
      "+++ b/src/auth.ts",
      "@@ -10,2 +10,3 @@ export function check() {",
      "   const ok = true;",
      "+  if (!ok) throw new Error('bad');",
      "   return ok;",
      "}",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        annotations: [
          {
            check_run_id: 9001,
            path: "src/auth.ts",
            start_line: 11,
            end_line: 11,
            start_column: null,
            end_column: null,
            annotation_level: "failure",
            title: "TypeScript error TS2322",
            message: "Type 'string' is not assignable to type 'number'",
            raw_details: "",
          },
          {
            check_run_id: 9002,
            path: "src/other.ts",
            start_line: 5,
            end_line: 5,
            start_column: null,
            end_column: null,
            annotation_level: "warning",
            title: "Unrelated file",
            message: "Should not render in src/auth.ts",
            raw_details: "",
          },
        ],
      },
    });

    expect(body).toContain('data-testid="unified-file-annotation-count"');
    expect(body).toContain("1 CI annotation");
    expect(body).toContain('data-testid="unified-ci-annotation"');
    expect(body).toContain('data-annotation-level="failure"');
    expect(body).toContain("TypeScript error TS2322");
    expect(body).toContain("Type 'string' is not assignable to type 'number'");
    expect(body).not.toContain("Should not render in src/auth.ts");
    expect(body).not.toContain('data-testid="unified-inline-comment"');
  });
});
