import { describe, expect, it } from "vitest";
import {
  formatSemanticConflictLines,
  summarizeMergePreflight,
  type MergePreflightData,
} from "./mergePreflight";
import type { ParallelAgentRadarReport, SemanticLaneConflict } from "./types";

function baseRadar(overrides: Partial<ParallelAgentRadarReport> = {}): ParallelAgentRadarReport {
  return {
    worktrees_scanned: 2,
    worktrees_unscanned: 0,
    lanes_registered: 2,
    csr_graph_available: true,
    csr_generation: 1,
    claim_conflicts: [],
    semantic_conflicts: [],
    odb_merge_conflicts: [],
    truncated: false,
    scan_errors: [],
    ...overrides,
  };
}

describe("summarizeMergePreflight", () => {
  it("reports degraded CSR notice without blocking when CSR graph is absent", () => {
    const data: MergePreflightData = {
      radar: baseRadar({ csr_graph_available: false, csr_generation: null }),
      mergeConflicts: null,
      radarError: null,
      mergeConflictsError: null,
    };
    const summary = summarizeMergePreflight(data, ["feat/a"], ["/repo-a"]);
    expect(summary.csrDegraded).toBe(true);
    expect(summary.degradedReason).toContain("Code map index unavailable");
    expect(summary.hasConflicts).toBe(false);
    expect(summary.semanticConflicts).toEqual([]);
  });

  it("filters semantic and pairwise ODB conflicts to the requested branch and worktree", () => {
    const relevantConflict: SemanticLaneConflict = {
      worktree_a: "/repo-a",
      branch_a: "feat/a",
      worktree_b: "/repo-b",
      branch_b: "feat/b",
      direct_dirty_node_overlap: 0,
      caller_callee_linked_nodes: 1,
      relation: "caller_callee_1hop",
      direct_symbols: [],
      caller_callee_links: [
        {
          caller_file: "src/caller.rs",
          caller_symbol: "entry",
          callee_file: "src/callee.rs",
          callee_symbol: "helper",
        },
      ],
      diagnostics_truncated: false,
    };
    const unrelatedConflict: SemanticLaneConflict = {
      ...relevantConflict,
      worktree_a: "/repo-c",
      branch_a: "feat/c",
      worktree_b: "/repo-d",
      branch_b: "feat/d",
    };

    const data: MergePreflightData = {
      radar: baseRadar({
        semantic_conflicts: [relevantConflict, unrelatedConflict],
        odb_merge_conflicts: [
          {
            worktree_a: "/repo-a",
            branch_a: "feat/a",
            worktree_b: "/repo-b",
            branch_b: "feat/b",
            state: "conflict",
            paths: ["src/shared.rs"],
            paths_total: 1,
            reason: null,
          },
          {
            worktree_a: "/repo-c",
            branch_a: "feat/c",
            worktree_b: "/repo-d",
            branch_b: "feat/d",
            state: "conflict",
            paths: ["src/other.rs"],
            paths_total: 1,
            reason: null,
          },
        ],
      }),
      mergeConflicts: null,
      radarError: null,
      mergeConflictsError: null,
    };

    const summary = summarizeMergePreflight(data, ["feat/a"], ["/repo-a"]);
    expect(summary.csrDegraded).toBe(false);
    expect(summary.hasConflicts).toBe(true);
    expect(summary.semanticConflicts).toEqual([relevantConflict]);
    expect(summary.odbConflicts).toEqual([
      { other: "feat/b", paths: ["src/shared.rs"], pathsTotal: 1 },
    ]);
  });
});

describe("formatSemanticConflictLines", () => {
  it("formats direct symbols and caller/callee links", () => {
    const conflict: SemanticLaneConflict = {
      worktree_a: "/repo-a",
      branch_a: "feat/a",
      worktree_b: "/repo-b",
      branch_b: "feat/b",
      direct_dirty_node_overlap: 1,
      caller_callee_linked_nodes: 1,
      relation: "same_csr_node",
      direct_symbols: [{ file_path: "src/shared.rs", qualified_name: "alpha" }],
      caller_callee_links: [
        {
          caller_file: "src/caller.rs",
          caller_symbol: "entry",
          callee_file: "src/callee.rs",
          callee_symbol: "helper",
        },
      ],
      diagnostics_truncated: false,
    };
    expect(formatSemanticConflictLines(conflict)).toEqual([
      "alpha (src/shared.rs)",
      "entry [src/caller.rs] -> helper [src/callee.rs]",
    ]);
  });
});
