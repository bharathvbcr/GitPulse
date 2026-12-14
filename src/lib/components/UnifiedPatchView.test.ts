import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import { buildCommentIndex } from "../diff/commentIndex";
import { flattenUnifiedPatchRows } from "../diff/unifiedPatchRows";
import { splitUnifiedPatch } from "../diff/unifiedPatch";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

describe("UnifiedPatchView", () => {
  it("virtualizes large files through VirtualList without a 2,000-line truncation cap", () => {
    expect(source).toContain("VirtualList");
    expect(source).not.toContain("MAX_RENDERED_LINES_PER_FILE");
    expect(source).not.toContain("priorLines");
    expect(source).not.toContain("comments.filter(");

    const largePatch = buildLargePatch(3_500);
    const parsed = splitUnifiedPatch(largePatch);
    const flattened = flattenUnifiedPatchRows(
      parsed.map((file, idx) => ({ file, key: `${idx}:${file.path}` })),
      () => true,
      buildCommentIndex([]),
    );
    // 1 file header + 1 hunk header + 3,500 diff lines — no 2,000-line cap.
    expect(flattened).toHaveLength(3_502);

    const { body } = render(UnifiedPatchView, {
      props: { patch: largePatch },
    });
    const mountedDiffLines = (body.match(/data-testid="unified-diff-line"/g) ?? []).length;
    expect(mountedDiffLines).toBeGreaterThan(0);
    expect(mountedDiffLines).toBeLessThan(150);
    expect(body).toContain('data-testid="unified-patch-virtual-container"');
  });

  it("preserves truncation and redaction banners for TurnCheckpointsPanel callers", () => {
    const { body } = render(UnifiedPatchView, {
      props: {
        patch: buildLargePatch(5),
        truncated: true,
        redacted: true,
        totalBytes: 600 * 1024,
      },
    });
    expect(body).toContain("Potential secrets/env values were redacted");
    expect(body).toContain("Diff preview truncated");
  });
});
