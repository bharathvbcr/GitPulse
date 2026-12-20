// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { WorktreeInfo } from "../branches/types";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  buildPlanSignature,
  landQueueStore,
  planWorktreeMergeQueue,
  type MergeQueuePlanReport,
} from "./landQueueStore";

function makeWorktree(overrides: Partial<WorktreeInfo> & { path: string; branch: string }): WorktreeInfo {
  return {
    name: overrides.branch,
    head: "1111111111111111111111111111111111111111",
    is_main: false,
    is_bare: false,
    is_detached: false,
    is_locked: false,
    lock_reason: null,
    is_prunable: false,
    is_current: false,
    dirty_files: 0,
    ahead: 1,
    behind: 0,
    ...overrides,
  } as WorktreeInfo;
}

function makePlan(overrides?: Partial<MergeQueuePlanReport>): MergeQueuePlanReport {
  return {
    status: "conflicts",
    verified: true,
    csr_graph_available: true,
    csr_generation: 4,
    base_head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    degraded_reason: null,
    has_conflicts: true,
    targets_requested: 2,
    targets_analyzed: 2,
    targets: [
      {
        target: "feat/a",
        risk_score: 12,
        risk_tier: "low",
        blast_radius: 2,
        conflict_degree: 0,
        touched_symbols: 3,
        hot_file_overlap: 0,
        batch_index: 0,
        rank: 1,
      },
      {
        target: "feat/b",
        risk_score: 85,
        risk_tier: "high",
        blast_radius: 14,
        conflict_degree: 1,
        touched_symbols: 9,
        hot_file_overlap: 1,
        batch_index: 1,
        rank: 2,
      },
    ],
    recommended_order: ["feat/a", "feat/b"],
    conflict_matrix: [
      {
        target_a: "feat/a",
        target_b: "feat/b",
        relation: "same_csr_node",
        direct_symbol_overlap: 2,
        path_add_add_collisions: 0,
        caller_callee_links: 0,
        git_merge_tree_conflict: false,
      },
    ],
    compatible_batches: [
      { batch_index: 0, targets: ["feat/a"], max_risk_score: 12, total_risk_score: 12 },
      { batch_index: 1, targets: ["feat/b"], max_risk_score: 85, total_risk_score: 85 },
    ],
    ...overrides,
  };
}

describe("landQueueStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    landQueueStore.resetAll();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("calls cmd_worktree_merge_queue_plan and caches identical signatures until HEAD or contentRevision changes", async () => {
    const wtA = makeWorktree({ path: "/repo-wt-a", branch: "feat/a", head: "aaaa1111" });
    const wtB = makeWorktree({ path: "/repo-wt-b", branch: "feat/b", head: "bbbb2222" });
    const plan = makePlan();
    invoke.mockResolvedValue(plan);

    landQueueStore.openDrawer("/repo", { initialSelectedPaths: [wtA.path, wtB.path] });
    const first = await landQueueStore.refreshPlan("/repo", [wtA, wtB], "rev-1");
    expect(first).toEqual(plan);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_worktree_merge_queue_plan", {
      repoPath: "/repo",
      targets: ["feat/a", "feat/b"],
      targetBranch: null,
      budgetMs: null,
    });

    // Same signature hits cache without re-invoking IPC.
    await landQueueStore.refreshPlan("/repo", [wtA, wtB], "rev-1");
    expect(invoke).toHaveBeenCalledTimes(1);

    // Content revision change invalidates cache and re-fetches.
    await landQueueStore.refreshPlan("/repo", [wtA, wtB], "rev-2");
    expect(invoke).toHaveBeenCalledTimes(2);

    // Worktree HEAD OID change invalidates cache and re-fetches.
    const wtBMoved = makeWorktree({ path: "/repo-wt-b", branch: "feat/b", head: "cccc3333" });
    await landQueueStore.refreshPlan("/repo", [wtA, wtBMoved], "rev-2");
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it("debounces interactive lane toggles via schedulePlanRefresh and isolates state per repository", async () => {
    vi.useFakeTimers();
    const wtA = makeWorktree({ path: "/repoA-wt-a", branch: "feat/a" });
    const wtB = makeWorktree({ path: "/repoA-wt-b", branch: "feat/b" });
    const cleanPlan = makePlan({ status: "clean", has_conflicts: false, conflict_matrix: [] });
    invoke.mockResolvedValue(cleanPlan);

    landQueueStore.openDrawer("/repoA", { initialSelectedPaths: [wtA.path, wtB.path] });
    landQueueStore.deselectBranch("/repoA", [wtA, wtB], "feat/b");
    expect(landQueueStore.getRepoState("/repoA").selectedPaths).toEqual([wtA.path]);

    landQueueStore.schedulePlanRefresh("/repoA", [wtA, wtB], "rev-1", { delayMs: 120 });
    landQueueStore.schedulePlanRefresh("/repoA", [wtA, wtB], "rev-1", { delayMs: 120 });
    expect(invoke).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(120);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_worktree_merge_queue_plan", {
      repoPath: "/repoA",
      targets: ["feat/a"],
      targetBranch: null,
      budgetMs: null,
    });

    // Switching to another repository never leaks repoA's plan or selections.
    landQueueStore.openDrawer("/repoB", { initialSelectedPaths: [] });
    expect(landQueueStore.getRepoState("/repoB").plan).toBeNull();
    expect(landQueueStore.getRepoState("/repoB").selectedPaths).toEqual([]);
    expect(landQueueStore.getRepoState("/repoA").plan).toEqual(cleanPlan);
  });

  it("lists all proposals untruncated beyond 10 refs via cmd_list_conflict_proposals", async () => {
    const proposals = Array.from({ length: 14 }, (_, idx) => ({
      ref_name: `refs/gitpulse/proposals/0123456789abcdef/${String(idx).padStart(40, "0")}`,
      branch_hash: "0123456789abcdef",
      source_commit_oid: String(idx).padStart(40, "0"),
      proposal_commit_oid: String(idx + 100).padStart(40, "a"),
      tree_oid: String(idx + 200).padStart(40, "b"),
      tip_oid: "f".repeat(40),
      committer_unix: 1700000000 + idx,
      resolver: "land-queue",
      requested_by: `feat/p-${idx}`,
    }));
    invoke.mockResolvedValueOnce({ proposals, skipped: 0 });

    const loaded = await landQueueStore.refreshProposals("/repo");
    expect(loaded).toHaveLength(14);
    expect(landQueueStore.getRepoState("/repo").proposals).toHaveLength(14);
    expect(invoke).toHaveBeenCalledWith("cmd_list_conflict_proposals", {
      repoPath: "/repo",
      branch: null,
    });
  });

  it("executes a batch, records plan metadata and proposal_ref, clears landed lanes, and refreshes proposals", async () => {
    const wtA = makeWorktree({ path: "/repo-wt-a", branch: "feat/a" });
    const wtB = makeWorktree({ path: "/repo-wt-b", branch: "feat/b" });
    const parkedRef = "refs/gitpulse/proposals/0123456789abcdef/2222222222222222222222222222222222222222";

    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_worktree_merge_batch") {
        return {
          target_branch: "main",
          before_oid: "0000",
          after_oid: "1111",
          policy: { decision: "allow", rule: null, reason: null },
          plan_applied: true,
          plan_degraded_reason: null,
          outcomes: [
            {
              branch: "feat/a",
              worktree_path: wtA.path,
              ok: true,
              already_landed: false,
              source_oid: wtA.head,
              landed_oid: "1111",
              before_oid: "0000",
              batch_tip: "1111",
              checkout_advanced: true,
              checkout_note: null,
              green_ref_note: null,
              worktree_removed: true,
              removal_error: null,
              branch_deleted: true,
              branch_error: null,
              error_code: null,
              error: null,
              conflict_paths: [],
              held_reason: null,
              plan_batch_index: 0,
              plan_degraded_reason: null,
              proposal_ref: null,
            },
            {
              branch: "feat/b",
              worktree_path: wtB.path,
              ok: false,
              already_landed: false,
              source_oid: wtB.head,
              landed_oid: null,
              before_oid: "0000",
              batch_tip: null,
              checkout_advanced: false,
              checkout_note: null,
              green_ref_note: null,
              worktree_removed: false,
              removal_error: null,
              branch_deleted: false,
              branch_error: null,
              error_code: "conflict",
              error: "conflict on shared.ts",
              conflict_paths: ["shared.ts"],
              held_reason: null,
              plan_batch_index: 1,
              plan_degraded_reason: null,
              proposal_ref: parkedRef,
            },
          ],
        };
      }
      if (cmd === "cmd_list_conflict_proposals") {
        return {
          proposals: [
            {
              ref_name: parkedRef,
              branch_hash: "0123456789abcdef",
              source_commit_oid: "2".repeat(40),
              proposal_commit_oid: "3".repeat(40),
              tree_oid: "4".repeat(40),
              tip_oid: "5".repeat(40),
              committer_unix: 1700000000,
              resolver: "land-queue",
              requested_by: "feat/b",
            },
          ],
          skipped: 0,
        };
      }
      return {};
    });

    landQueueStore.openDrawer("/repo", { initialSelectedPaths: [wtA.path, wtB.path] });
    const closedTabs: string[] = [];
    const onAfterLand = vi.fn().mockResolvedValue(undefined);
    const result = await landQueueStore.executeBatch("/repo", [wtA, wtB], {
      trustRepo: async () => true,
      isRepoActive: () => true,
      closeStrandedTab: async (p) => {
        closedTabs.push(p);
      },
      onAfterLand,
    });

    expect(result?.plan_applied).toBe(true);
    expect(result?.outcomes[1]?.proposal_ref).toBe(parkedRef);
    expect(closedTabs).toEqual([wtA.path]);
    expect(onAfterLand).toHaveBeenCalledTimes(1);

    const state = landQueueStore.getRepoState("/repo");
    expect(state.selectedPaths).toEqual([wtB.path]);
    expect(state.batchResult?.outcomes[1]?.plan_batch_index).toBe(1);
    expect(state.batchResult?.outcomes[1]?.proposal_ref).toBe(parkedRef);
    expect(state.proposals).toHaveLength(1);
    expect(state.proposals[0]?.ref_name).toBe(parkedRef);
    expect(get(landQueueStore).drawerOpen).toBe(true);
  });

  it("exports planWorktreeMergeQueue and buildPlanSignature helpers", async () => {
    const wt = makeWorktree({ path: "/repo-wt", branch: "feat/x", head: "deadbeef" });
    const sig = buildPlanSignature("/repo", [wt], [wt.path], "rev-9", "main");
    expect(sig.targets).toEqual(["feat/x"]);
    expect(sig.signature).toContain("deadbeef");

    invoke.mockResolvedValueOnce(makePlan({ status: "degraded", degraded_reason: "missing db" }));
    const res = await planWorktreeMergeQueue("/repo", ["feat/x"], "main", 500);
    expect(res.status).toBe("degraded");
    expect(invoke).toHaveBeenCalledWith("cmd_worktree_merge_queue_plan", {
      repoPath: "/repo",
      targets: ["feat/x"],
      targetBranch: "main",
      budgetMs: 500,
    });
  });
});
