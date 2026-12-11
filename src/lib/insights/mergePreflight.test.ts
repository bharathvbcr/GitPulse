import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import path from "node:path";
import {
  formatSemanticConflictLine,
  formatSemanticSymbol,
  summarizeBranchMergePreflight,
  summarizeWorktreeSelectionPreflight,
} from "./mergePreflight";
import { buildBatchMergeLanes } from "../worktrees/reviewQueue";
import type { MergeConflicts, ParallelAgentRadarReport, SemanticLaneConflict } from "./types";
import type { WorktreeInfo } from "../branches/types";

function sampleRadar(overrides: Partial<ParallelAgentRadarReport> = {}): ParallelAgentRadarReport {
  return {
    worktrees_scanned: 2,
    worktrees_unscanned: 0,
    lanes_registered: 2,
    csr_graph_available: true,
    csr_generation: 3,
    claim_conflicts: [],
    semantic_conflicts: [
      {
        worktree_a: "/repo/.wt/caller",
        branch_a: "feat/caller",
        worktree_b: "/repo/.wt/callee",
        branch_b: "feat/callee",
        relation: "caller_callee_1hop",
        direct_dirty_node_overlap: 0,
        caller_callee_linked_nodes: 1,
        symbols: [
          {
            file_path: "src/caller.rs",
            symbol: "probe_caller",
            related_file_path: "src/callee.rs",
            related_symbol: "probe_callee",
            relation: "caller_callee_1hop",
          },
        ],
        files: ["src/callee.rs", "src/caller.rs"],
      },
    ],
    odb_merge_conflicts: [
      {
        worktree_a: "/repo/.wt/caller",
        branch_a: "feat/caller",
        worktree_b: "/repo",
        branch_b: "main",
        state: "conflict",
        paths: ["src/shared.rs"],
        paths_total: 1,
        reason: null,
      },
    ],
    truncated: false,
    scan_errors: [],
    ...overrides,
  };
}

function sampleMergeConflicts(overrides: Partial<MergeConflicts> = {}): MergeConflicts {
  return {
    ok: true,
    error: "",
    worktrees: 2,
    pairs_total: 1,
    pairs_checked: 1,
    same_head_pairs: 0,
    clean: 0,
    conflict: 1,
    unknown: 0,
    truncated: false,
    items: [
      {
        a_path: "/repo/.wt/caller",
        b_path: "/repo",
        a_head: "aaaa1111",
        b_head: "bbbb2222",
        verdict: {
          state: "conflict",
          paths: ["src/shared.rs"],
          paths_total: 1,
        },
      },
    ],
    ...overrides,
  };
}

describe("mergePreflight", () => {
  it("formats 1-hop and direct semantic conflict symbols", () => {
    expect(
      formatSemanticSymbol({
        file_path: "src/caller.rs",
        symbol: "probe_caller",
        related_file_path: "src/callee.rs",
        related_symbol: "probe_callee",
        relation: "caller_callee_1hop",
      }),
    ).toBe("src/caller.rs::probe_caller -> src/callee.rs::probe_callee");

    const conflict: SemanticLaneConflict = sampleRadar().semantic_conflicts[0];
    expect(formatSemanticConflictLine(conflict)).toContain("feat/caller ↔ feat/callee");
    expect(formatSemanticConflictLine(conflict)).toContain(
      "src/caller.rs::probe_caller -> src/callee.rs::probe_callee",
    );
  });

  it("summarizes branch merge preflight with deduplicated merge-tree and semantic conflicts", () => {
    const summary = summarizeBranchMergePreflight(
      sampleRadar(),
      sampleMergeConflicts(),
      "feat/caller",
      "main",
      "aaaa1111",
    );
    expect(summary.hasWarnings).toBe(true);
    expect(summary.semanticConflicts).toHaveLength(1);
    expect(summary.mergeTreeConflicts).toHaveLength(1);
    expect(summary.mergeTreeConflicts[0].paths).toEqual(["src/shared.rs"]);
    expect(summary.csrDegraded).toBe(false);
    expect(summary.csrDegradedNotice).toBeNull();
  });

  it("surfaces a clear degraded CSR notice while preserving merge-tree conflicts", () => {
    const summary = summarizeBranchMergePreflight(
      sampleRadar({ csr_graph_available: false, csr_generation: null, semantic_conflicts: [] }),
      sampleMergeConflicts(),
      "feat/caller",
      "main",
      "aaaa1111",
    );
    expect(summary.hasWarnings).toBe(true);
    expect(summary.csrDegraded).toBe(true);
    expect(summary.csrDegradedNotice).toContain("CSR sidecar");
    expect(summary.mergeTreeConflicts).toHaveLength(1);
  });

  it("filters worktree selection preflight to only selected worktrees", () => {
    const selected = summarizeWorktreeSelectionPreflight(
      sampleRadar(),
      sampleMergeConflicts(),
      new Set(["/repo/.wt/callee"]),
      new Set(["feat/callee"]),
    );
    expect(selected.semanticConflicts).toHaveLength(1);
    expect(selected.mergeTreeConflicts).toHaveLength(0);

    const unrelated = summarizeWorktreeSelectionPreflight(
      sampleRadar(),
      sampleMergeConflicts(),
      new Set(["/repo/.wt/other"]),
      new Set(["feat/other"]),
    );
    expect(unrelated.semanticConflicts).toHaveLength(0);
    expect(unrelated.mergeTreeConflicts).toHaveLength(0);
    expect(unrelated.hasWarnings).toBe(false);
  });

  it("forwards overrideSemanticConflicts in buildBatchMergeLanes only when enabled", () => {
    const wt = {
      path: "/repo/.wt/caller",
      name: "caller",
      branch: "feat/caller",
      head: "aaaa1111",
      is_main: false,
      is_bare: false,
      is_locked: false,
      is_prunable: false,
      dirty_files: 0,
    } as WorktreeInfo;

    const defaultLanes = buildBatchMergeLanes([wt], new Set([wt.path]));
    expect(defaultLanes[0].override_semantic_conflicts).toBeUndefined();

    const overrideLanes = buildBatchMergeLanes([wt], new Set([wt.path]), {
      overrideSemanticConflicts: true,
    });
    expect(overrideLanes[0].override_semantic_conflicts).toBe(true);
  });

  it("wires getWorktreeRadar and getMergeConflicts into MergeBranchDialog and WorktreesPanel", () => {
    const mergeDialogSrc = readFileSync(
      path.resolve("src/lib/components/MergeBranchDialog.svelte"),
      "utf8",
    );
    expect(mergeDialogSrc).toContain("getWorktreeRadar");
    expect(mergeDialogSrc).toContain("getMergeConflicts");
    expect(mergeDialogSrc).toContain("merge-preflight-warnings");

    const worktreesPanelSrc = readFileSync(
      path.resolve("src/lib/components/WorktreesPanel.svelte"),
      "utf8",
    );
    expect(worktreesPanelSrc).toContain("getWorktreeRadar");
    expect(worktreesPanelSrc).toContain("getMergeConflicts");
    expect(worktreesPanelSrc).toContain("Override semantic conflict hold");
  });
});
