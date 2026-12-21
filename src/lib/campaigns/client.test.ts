// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  applyBestOfNRaceUpdate,
  BEST_OF_N_UPDATED_EVENT,
  cancelBestOfNRace,
  compareBestOfNRace,
  computeCampaignDagLayers,
  createCampaign,
  exportCampaignReplayBundle,
  formatDurationMs,
  formatPromotionNotice,
  getBestOfNCandidateCompareDiff,
  getBestOfNCandidateCompareFiles,
  listBestOfNRaces,
  listCampaigns,
  MAX_RACE_CANDIDATES,
  MIN_RACE_CANDIDATES,
  normalizeCandidateSpecs,
  promoteBestOfNWinner,
  recordBestOfNCandidateRun,
  startBestOfNRace,
  syncMatrixWithRaceUpdate,
  verifyBestOfNCandidate,
  type BestOfNRaceView,
  type ComparisonMatrix,
} from "./client";

describe("campaigns/client — Campaign DAGs & Best-of-N IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("computes topological DAG layers and catches cycles/missing deps", () => {
    const clean = computeCampaignDagLayers([
      { id: "a", title: "A", task_id: null, depends_on: [], launcher: "claude", role: "author", status: "passed", error: null },
      { id: "b", title: "B", task_id: null, depends_on: ["a"], launcher: "codex", role: "verifier", status: "running", error: null },
    ]);
    expect(clean.hasCycle).toBe(false);
    expect(clean.missingDeps).toEqual([]);
    expect(clean.layers.map((l) => l.map((n) => n.id))).toEqual([["a"], ["b"]]);

    const cyclic = computeCampaignDagLayers([
      { id: "x", title: "X", task_id: null, depends_on: ["y", "missing"], launcher: "claude", role: "author", status: "failed", error: null },
      { id: "y", title: "Y", task_id: null, depends_on: ["x"], launcher: "claude", role: "verifier", status: "pending", error: null },
    ]);
    expect(cyclic.hasCycle).toBe(true);
    expect(cyclic.missingDeps).toEqual(["x->missing"]);
    expect(formatDurationMs(1500)).toBe("1.5s");
  });

  it("invokes all 6 campaign and best-of-n commands with exact payloads", async () => {
    invokeMock.mockResolvedValue([]);
    await listCampaigns("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_list", { repoPath: "/repo" });

    const nodes = [
      { id: "n1", title: "Build", task_id: null, depends_on: [], launcher: "claude", role: "author" as const },
    ];
    invokeMock.mockResolvedValueOnce({ id: "c-1", nodes });
    await createCampaign("/repo", "Ship", 2, nodes);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_create", {
      repoPath: "/repo",
      title: "Ship",
      maxParallel: 2,
      nodes,
    });

    invokeMock.mockResolvedValueOnce({ bundle_id: "b-1", redacted_secrets_count: 1 });
    await exportCampaignReplayBundle("/repo", "c-1", "n1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_export_replay", {
      repoPath: "/repo",
      campaignId: "c-1",
      nodeId: "n1",
    });

    invokeMock.mockResolvedValueOnce([]);
    await listBestOfNRaces("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_list", { repoPath: "/repo" });

    const candidates = [{ label: "A", provider: "claude", model: "sonnet" }];
    invokeMock.mockResolvedValueOnce({ id: "race-1" });
    await startBestOfNRace("/repo", "Fix bug", "Fix it cleanly", candidates);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_start", {
      repoPath: "/repo",
      title: "Fix bug",
      prompt: "Fix it cleanly",
      candidates,
    });

    const promotionResponse = {
      race: { id: "race-1", winner_id: "cand-1", title: "Fix bug" },
      report: {
        race_id: "race-1",
        winner_id: "cand-1",
        winner_branch: "race/race-1/cand-1",
        target_branch: "main",
        merge: {
          merged: true,
          merged_branch: "race/race-1/cand-1",
          target_branch: "main",
          commits_merged: 2,
          before_oid: "11111111",
          after_oid: "22222222deadbeef",
          base_oid: "11111111",
          worktree_removed: false,
          removal_error: "Winner worktree has uncommitted changes, so it was kept.",
          branch_deleted: false,
          branch_error: null,
        },
        retired: [],
      },
    };
    invokeMock.mockResolvedValueOnce(promotionResponse);
    const promoted = await promoteBestOfNWinner("/repo", "race-1", "cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_promote", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
    });
    expect(promoted.report.merge.commits_merged).toBe(2);
    expect(promoted.report.merge.removal_error).toContain("uncommitted changes");

    invokeMock.mockResolvedValueOnce({ race_id: "race-1", rows: [] });
    await verifyBestOfNCandidate("/repo", "race-1", "cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_verify", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
    });

    invokeMock.mockResolvedValueOnce({ race_id: "race-1", rows: [] });
    await compareBestOfNRace("/repo", "race-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_compare", {
      repoPath: "/repo",
      raceId: "race-1",
    });

    invokeMock.mockResolvedValueOnce({ id: "race-1", status: "cancelled" });
    await cancelBestOfNRace("/repo", "race-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_cancel", {
      repoPath: "/repo",
      raceId: "race-1",
    });

    invokeMock.mockResolvedValueOnce({ id: "race-1", status: "ready_for_selection" });
    await recordBestOfNCandidateRun("/repo", "race-1", "cand-1", 4200, 0.05, null);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_record_run", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
      durationMs: 4200,
      costUsd: 0.05,
      error: null,
    });

    invokeMock.mockResolvedValueOnce({ files: [] });
    await getBestOfNCandidateCompareFiles("/repo", "abc123", "race/r1/cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_compare_files", {
      repoPath: "/repo",
      from: "abc123",
      to: "race/r1/cand-1",
    });

    invokeMock.mockResolvedValueOnce({ text: "+ok", truncated: false, truncation_reason: null });
    await getBestOfNCandidateCompareDiff("/repo", "abc123", "race/r1/cand-1", "src/lib.rs");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_compare_diff", {
      repoPath: "/repo",
      from: "abc123",
      to: "race/r1/cand-1",
      filePath: "src/lib.rs",
    });
  });

  it("normalizes blank candidate models to null and enforces Rust candidate limits", () => {
    expect(MIN_RACE_CANDIDATES).toBe(2);
    expect(MAX_RACE_CANDIDATES).toBe(8);
    expect(BEST_OF_N_UPDATED_EVENT).toBe("best-of-n-updated");

    expect(
      normalizeCandidateSpecs([
        { label: " Claude ", provider: " claude ", model: "  sonnet  " },
        { label: " Codex ", provider: " codex ", model: "   " },
        { label: "Grok", provider: "grok", model: null },
      ]),
    ).toEqual([
      { label: "Claude", provider: "claude", model: "sonnet" },
      { label: "Codex", provider: "codex", model: null },
      { label: "Grok", provider: "grok", model: null },
    ]);
  });

  it("updates matching races in place and syncs cached matrix rows on push events", () => {
    const runningRace: BestOfNRaceView = {
      id: "race-1",
      repo_path: "/repo",
      base_oid: "abc1234",
      title: "Fix bug",
      prompt: "Fix it",
      status: "running",
      winner_id: null,
      created_at: "100",
      candidates: [
        {
          id: "cand-1",
          label: "Claude",
          provider: "claude",
          model: "sonnet",
          branch: "race/race-1/cand-1",
          worktree_path: "/repo/.gitpulse/races/race-1/cand-1",
          status: "running",
          ci_passed: null,
          files_changed: 0,
          insertions: 0,
          deletions: 0,
          duration_ms: 0,
          cost_usd: 0,
          score: 200,
        },
      ],
    };
    const readyRace: BestOfNRaceView = {
      ...runningRace,
      status: "ready_for_selection",
      candidates: [
        {
          ...runningRace.candidates[0]!,
          status: "completed",
          files_changed: 2,
          insertions: 12,
          deletions: 3,
          duration_ms: 1500,
          score: 210,
        },
      ],
    };

    expect(applyBestOfNRaceUpdate([runningRace], readyRace)).toEqual([readyRace]);
    expect(applyBestOfNRaceUpdate([], readyRace)).toEqual([readyRace]);

    const matrices: Record<string, ComparisonMatrix> = {
      "race-1": {
        race_id: "race-1",
        title: "Fix bug",
        prompt: "Fix it",
        recommended_winner_id: null,
        tie_break_rule: "CI > diff > cost > duration",
        rows: [
          {
            rank: 1,
            candidate_id: "cand-1",
            label: "Claude",
            provider: "claude",
            model: "sonnet",
            branch: "race/race-1/cand-1",
            status: "running",
            ci_passed: null,
            ci_summary: "not verified",
            files_changed: 0,
            insertions: 0,
            deletions: 0,
            duration_ms: 0,
            cost_usd: 0,
            score: 200,
            rationale: "pending",
          },
        ],
      },
    };
    const synced = syncMatrixWithRaceUpdate(matrices, readyRace);
    expect(synced["race-1"]?.rows[0]?.status).toBe("completed");
    expect(synced["race-1"]?.rows[0]?.files_changed).toBe(2);
    expect(syncMatrixWithRaceUpdate({}, readyRace)).toEqual({});
  });

  it("formats PromotionReport notices with commits_merged, target OID, and teardown warnings", () => {
    const clean = formatPromotionNotice("Fix bug", {
      race_id: "race-1",
      winner_id: "cand-1",
      winner_branch: "race/race-1/cand-1",
      target_branch: "main",
      merge: {
        merged: true,
        merged_branch: "race/race-1/cand-1",
        target_branch: "main",
        commits_merged: 1,
        before_oid: "11111111",
        after_oid: "abcdef1234567890",
        base_oid: "11111111",
        worktree_removed: true,
        removal_error: null,
        branch_deleted: true,
        branch_error: null,
      },
      retired: [],
    });
    expect(clean.hasWarnings).toBe(false);
    expect(clean.message).toContain("landed 1 commit into main (abcdef12)");

    const withWarnings = formatPromotionNotice("Fix bug", {
      race_id: "race-1",
      winner_id: "cand-1",
      winner_branch: "race/race-1/cand-1",
      target_branch: "main",
      merge: {
        merged: true,
        merged_branch: "race/race-1/cand-1",
        target_branch: "main",
        commits_merged: 3,
        before_oid: "11111111",
        after_oid: "deadbeef00000000",
        base_oid: "11111111",
        worktree_removed: false,
        removal_error: "Worktree locked by another process.",
        branch_deleted: false,
        branch_error: "Branch could not be deleted.",
      },
      retired: [],
    });
    expect(withWarnings.hasWarnings).toBe(true);
    expect(withWarnings.message).toContain("landed 3 commits into main (deadbeef)");
    expect(withWarnings.message).toContain("Worktree locked by another process.");
    expect(withWarnings.message).toContain("Branch could not be deleted.");
  });
});
