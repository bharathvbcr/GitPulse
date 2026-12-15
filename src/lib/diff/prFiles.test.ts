import { describe, expect, it } from "vitest";
import { buildUnifiedDiffFromFiles, normalizePullRequestFiles } from "./prFiles";
import { parseUnifiedDiff } from "./wordDiff";
import { buildOutline } from "./outline";
import type { PullRequestFile, PullRequestFilePatch } from "../github/types";

describe("prFiles normalization and unified diff synthesis", () => {
  it("merges paginated PR files with on-demand loaded patches and parses cleanly", () => {
    const prFiles: PullRequestFile[] = [
      {
        filename: "src/auth.ts",
        previous_filename: null,
        status: "modified",
        additions: 1,
        deletions: 0,
        changes: 1,
        patch: "@@ -10,2 +10,3 @@ export function check() {\n   const ok = true;\n+  if (!ok) throw new Error('bad');\n   return ok;",
        patch_omitted: false,
      },
      {
        filename: "assets/large.json",
        previous_filename: null,
        status: "modified",
        additions: 4000,
        deletions: 0,
        changes: 4000,
        patch: null,
        patch_omitted: true,
      },
      {
        filename: "src/renamed.ts",
        previous_filename: "src/old.ts",
        status: "renamed",
        additions: 0,
        deletions: 0,
        changes: 0,
        patch: null,
        patch_omitted: false,
      },
    ];

    const initial = normalizePullRequestFiles(prFiles);
    expect(initial[0].patchOmitted).toBe(false);
    expect(initial[1].patchOmitted).toBe(true);
    expect(initial[2].patchOmitted).toBe(false);

    const diffText = buildUnifiedDiffFromFiles(initial);
    const lines = parseUnifiedDiff(diffText);
    const outline = buildOutline(lines);
    expect(outline.files.map((f) => f.path)).toEqual([
      "src/auth.ts",
      "assets/large.json",
      "src/renamed.ts",
    ]);
    expect(diffText).toContain("Patch omitted by GitHub");

    // Now supply an on-demand patch for assets/large.json
    const loaded = new Map<string, PullRequestFilePatch>([
      [
        "assets/large.json",
        {
          number: 1880,
          filename: "assets/large.json",
          patch: "diff --git a/assets/large.json b/assets/large.json\n--- a/assets/large.json\n+++ b/assets/large.json\n@@ -1,1 +1,2 @@\n {}\n+{\"ok\":true}",
          truncated: false,
          total_bytes: 120,
          unavailable_reason: null,
        },
      ],
    ]);

    const merged = normalizePullRequestFiles(prFiles, loaded);
    expect(merged[1].patchOmitted).toBe(false);
    expect(merged[1].patch).toContain("{\"ok\":true}");
    const mergedDiff = buildUnifiedDiffFromFiles(merged);
    expect(mergedDiff).toContain("{\"ok\":true}");
    expect(mergedDiff).not.toContain("Patch omitted by GitHub");
  });
});
