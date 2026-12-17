import { describe, expect, it } from "vitest";
import { composeHunkImpactPayloads, unattributedCalloutText } from "./hunkImpact";
import type { CodeintelHunkImpactItem, CodeintelHunkImpactPayload } from "./types";

function makeItem(over: Partial<CodeintelHunkImpactItem> = {}): CodeintelHunkImpactItem {
  return {
    file_path: "src/lib/codeintel/blast.rs",
    start_line: 42,
    end_line: 55,
    complete: true,
    basis_mode: "exact",
    seeds: [
      {
        qualified_name: "src/lib/codeintel/blast.rs::resolve_repo",
        file_path: "src/lib/codeintel/blast.rs",
        start_line: 40,
        end_line: 60,
        changed_lines: 5,
        deletion_only: false,
      },
    ],
    direct_callers: 2,
    impacted_count: 2,
    impacted: [
      {
        qualified_name: "src/api/client.rs::load_repo",
        file_path: "src/api/client.rs",
        distance: 1,
      },
      {
        qualified_name: "src/ui/diff.rs::open_diff",
        file_path: "src/ui/diff.rs",
        distance: 2,
      },
    ],
    affected_tests: [{ path: "tests/delta_test.rs", distance: 1 }],
    test_signal: "changed",
    modules: [
      {
        path: "src/lib/codeintel",
        files: 1,
        symbols: 2,
        nearest_distance: 0,
        changed: true,
        test_signal: "changed",
      },
    ],
    unattributed: [],
    refusals: [],
    ...over,
  };
}

function makePayload(
  hunks: CodeintelHunkImpactItem[],
  over: Partial<CodeintelHunkImpactPayload> = {},
): CodeintelHunkImpactPayload {
  return {
    response: {
      source_freshness: { fresh: true },
      available: true,
      reason: null,
      items: hunks,
      total: hunks.length,
      shown: hunks.length,
      truncated: false,
    },
    complete: hunks.every((h) => h.complete),
    hunks,
    impacted: hunks.flatMap((h) => h.impacted),
    affected_tests: hunks.flatMap((h) => h.affected_tests),
    modules: hunks.flatMap((h) => h.modules),
    unattributed: hunks.flatMap((h) => h.unattributed),
    scope: {
      indexed_head: "8f3a1c2d9e",
      change: `${hunks.length} hunk(s)`,
      changed_files_count: 1,
      seed_count: hunks.reduce((sum, h) => sum + h.seeds.length, 0),
      unattributed_count: hunks.reduce((sum, h) => sum + h.unattributed.length, 0),
      refusals: [],
    },
    ...over,
  };
}

describe("composeHunkImpactPayloads", () => {
  it("excludes file_fallback symbols from lower-bound total_impacted and tracks file_fallback_hunks separately", () => {
    const exactHunk = makeItem();
    const fallbackHunk = makeItem({
      start_line: 118,
      end_line: 130,
      complete: false,
      basis_mode: "file_fallback",
      seeds: [],
      direct_callers: 4,
      impacted_count: 4,
      impacted: [
        { qualified_name: "src/indexer.rs::index_workspace", file_path: "src/indexer.rs", distance: 1 },
        { qualified_name: "src/graph.rs::build_blast_graph", file_path: "src/graph.rs", distance: 1 },
        { qualified_name: "src/pr.rs::handle_pr_diff", file_path: "src/pr.rs", distance: 2 },
        { qualified_name: "src/ui.rs::render_impact", file_path: "src/ui.rs", distance: 2 },
      ],
      affected_tests: [{ path: "tests/blast_integration.rs", distance: 2 }],
      unattributed: [
        {
          path: "src/lib/codeintel/blast.rs",
          start_line: 118,
          end_line: 130,
          reason_kind: "basis_mismatch",
          reason: "Index built at 8f3a1c2 while diff head is deadbeef",
        },
      ],
    });

    const composed = composeHunkImpactPayloads(
      [makePayload([exactHunk, fallbackHunk])],
      ["src/lib/codeintel/blast.rs"],
    );

    expect(composed.available).toBe(true);
    // Only the 2 exact-hunk impacted symbols count toward lower-bound total_impacted.
    expect(composed.total_impacted).toBe(2);
    expect(composed.layers.reduce((sum, l) => sum + l.node_count, 0)).toBe(2);
    expect(composed.file_fallback_hunks).toBe(1);
    expect(composed.indexed_head).toBe("8f3a1c2d9e");
    // Unattributed basis_mismatch entry is preserved so the panel discloses the gap.
    expect((composed.unattributed ?? []).some((u) => u.reason_kind === "basis_mismatch")).toBe(true);
  });

  it("sets layers_truncated and records a forge-truncation caveat when diffTruncated is true", () => {
    const composed = composeHunkImpactPayloads(
      [makePayload([makeItem()])],
      ["src/lib/codeintel/blast.rs"],
      { diffTruncated: true, skippedFiles: 3 },
    );

    expect(composed.available).toBe(true);
    expect(composed.layers_truncated).toBe(true);
    expect(composed.forge_truncated).toBe(true);
    expect(composed.skipped_files).toBe(3);
    expect(composed.walk_incomplete).toContain("Patch truncated by forge");
    expect(composed.walk_incomplete).toContain("3 files omitted");
  });

  it("records an unverified-basis caveat when patchBasisUnverified is true", () => {
    const composed = composeHunkImpactPayloads(
      [makePayload([makeItem()])],
      ["src/lib/codeintel/blast.rs"],
      { patchBasisUnverified: true },
    );

    expect(composed.walk_incomplete).toContain("fetched separately from PR metadata");
  });

  it("phrases basis_mismatch callout as a file-level estimate instead of a hunk lower bound", () => {
    const text = unattributedCalloutText({
      path: "src/lib/codeintel/blast.rs",
      start_line: 118,
      end_line: 130,
      reason_kind: "basis_mismatch",
      reason: "Index built at 8f3a1c2 while diff head is deadbeef",
    });

    expect(text).toContain("file-level estimate at indexed HEAD");
    expect(text).toContain("rather than a hunk lower bound");
  });
});
