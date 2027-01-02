// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  applyBestOfNRaceUpdate,
  BEST_OF_N_PROVIDERS,
  applyCampaignUpdate,
  BEST_OF_N_UPDATED_EVENT,
  CAMPAIGN_UPDATED_EVENT,
  cancelBestOfNRace,
  cancelCampaign,
  compareBestOfNRace,
  computeCampaignDagLayers,
  createCampaign,
  exportCampaignReplayBundle,
  formatDurationMs,
  formatPromotionOutcome,
  getBestOfNCandidateCompareDiff,
  getBestOfNCandidateCompareFiles,
  getCandidatePromotionState,
  landCampaign,
  listBestOfNRaces,
  listCampaigns,
  MAX_RACE_CANDIDATES,
  MIN_RACE_CANDIDATES,
  normalizeCandidateSpecs,
  promoteBestOfNWinner,
  startBestOfNRace,
  startCampaign,
  candidateCiChip,
  syncMatrixWithRaceUpdate,
  uncommittedLabel,
  verifyBestOfNCandidate,
  type BestOfNCandidateSpec,
  type BestOfNPromoteResponse,
  type BestOfNRaceView,
  type CampaignDagView,
  type ComparisonMatrix,
  type PromotionReport,
} from "./client";

describe("campaigns/client — Campaign DAGs & Best-of-N IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("never shows a lane that could not be checked as clean", () => {
    expect(uncommittedLabel({ dirty_files: 0, dirty_unknown: false })).toBeNull();
    expect(uncommittedLabel({})).toBeNull();
    expect(uncommittedLabel({ dirty_files: 3 })).toBe("3 uncommitted");
    expect(uncommittedLabel({ dirty_files: 0, dirty_unknown: true })).toBe("Couldn't check for uncommitted files");
    expect(uncommittedLabel({ dirty_files: 2048, dirty_unknown: true })).toBe(
      "At least 2048 uncommitted, not all files could be checked",
    );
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

    invokeMock.mockResolvedValueOnce({ id: "c-1", status: "running", nodes });
    const agreed = {
      title: "Ship",
      target_branch: "main",
      nodes: [{ id: "n1", title: "Do it", launcher: "claude", role: "author" as const }],
    };
    await startCampaign("/repo", "c-1", agreed, true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_start", {
      repoPath: "/repo",
      campaignId: "c-1",
      agreed,
      acknowledged: true,
    });
    await startCampaign("/repo", "c-1", agreed, false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_start", {
      repoPath: "/repo",
      campaignId: "c-1",
      agreed,
      acknowledged: false,
    });

    invokeMock.mockResolvedValueOnce({ id: "c-1", status: "pending", nodes });
    await cancelCampaign("/repo", "c-1", "n1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_cancel", {
      repoPath: "/repo",
      campaignId: "c-1",
      nodeId: "n1",
    });

    invokeMock.mockResolvedValueOnce({ id: "c-1", status: "landed", nodes });
    await landCampaign("/repo", "c-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_campaign_land", {
      repoPath: "/repo",
      campaignId: "c-1",
    });

    expect(CAMPAIGN_UPDATED_EVENT).toBe("campaign-updated");
    const baseCamp: CampaignDagView = {
      id: "c-1",
      repo_path: "/repo",
      title: "Ship",
      status: "pending",
      max_parallel: 2,
      created_at: "2026-01-01T00:00:00Z",
      nodes: [],
    };
    const updatedCamp: CampaignDagView = { ...baseCamp, status: "running" };
    expect(applyCampaignUpdate([baseCamp], updatedCamp)).toEqual([updatedCamp]);
    expect(applyCampaignUpdate([], updatedCamp)).toEqual([updatedCamp]);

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

    const candidates: BestOfNCandidateSpec[] = [{ label: "A", provider: "claude", model: "sonnet" }];
    invokeMock.mockResolvedValueOnce({ id: "race-1" });
    await startBestOfNRace("/repo", "Fix bug", "Fix it cleanly", candidates, true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_start", {
      repoPath: "/repo",
      title: "Fix bug",
      prompt: "Fix it cleanly",
      candidates,
      acknowledged: true,
    });
    // The consent is passed through as given, never defaulted to true.
    await startBestOfNRace("/repo", "Fix bug", "Fix it cleanly", candidates, false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_start", {
      repoPath: "/repo",
      title: "Fix bug",
      prompt: "Fix it cleanly",
      candidates,
      acknowledged: false,
    });

    const promoteResponse: BestOfNPromoteResponse = {
      race: {
        id: "race-1",
        repo_path: "/repo",
        base_oid: "abc123",
        title: "Fix bug",
        prompt: "Fix it cleanly",
        status: "promoted",
        winner_id: "cand-1",
        created_at: "100",
        candidates: [],
      },
      report: {
        race_id: "race-1",
        winner_id: "cand-1",
        winner_branch: "race/race-1/cand-1",
        target_branch: "main",
        merge: {
          merged: true,
          merged_branch: "race/race-1/cand-1",
          target_branch: "main",
          commits_merged: 1,
          before_oid: "abc123",
          after_oid: "def456",
          base_oid: "abc123",
          worktree_removed: false,
          removal_error: "Winner worktree has uncommitted changes.",
          branch_deleted: false,
          branch_error: null,
        },
        retired: [],
      },
    };
    invokeMock.mockResolvedValueOnce(promoteResponse);
    const promoted = await promoteBestOfNWinner("/repo", "race-1", "cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_promote", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
    });

    invokeMock.mockResolvedValueOnce(promoteResponse);
    await promoteBestOfNWinner("/repo", "race-1", "cand-1", false);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_promote", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
      requireCiPass: false,
    });
    expect(promoted.race.winner_id).toBe("cand-1");
    expect(promoted.report.merge.commits_merged).toBe(1);
    expect(promoted.report.merge.removal_error).toBe("Winner worktree has uncommitted changes.");

    const formattedWithWarn = formatPromotionOutcome("Fix bug", promoted.report);
    expect(formattedWithWarn.notice).toContain("1 commit merged into main");
    expect(formattedWithWarn.warning).toContain("Winner worktree has uncommitted changes.");

    const cleanReport: PromotionReport = {
      ...promoted.report,
      merge: { ...promoted.report.merge, commits_merged: 3, worktree_removed: true, removal_error: null },
    };
    const formattedClean = formatPromotionOutcome("Fix bug", cleanReport);
    expect(formattedClean.notice).toContain("3 commits merged into main");
    expect(formattedClean.warning).toBeNull();

    expect(formattedClean.settled).toEqual([]);

    const files = Array.from({ length: 12 }, (_, i) => ({ path: `f${i}.rs`, tier: "Tier1Imports" as const }));
    const note = "Conflicts were settled by rule, so look these over: f0.rs (added imports), x\u202e.rs (added imports).";
    const settled = formatPromotionOutcome("Fix bug", {
      ...cleanReport,
      merge: { ...cleanReport.merge, checkout_note: note, auto_resolved: files },
    });
    expect(settled.warning).toBe(note.replace("\u202e", "\\u{202e}"));
    expect(settled.settled).toEqual(files);

    const said = "This landing was not scanned for secrets: git could not list the commits.";
    const unscanned = formatPromotionOutcome("Fix bug", {
      ...cleanReport,
      merge: { ...cleanReport.merge, scan_note: said },
    });
    expect(unscanned.warning).toBe(said);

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

  it("normalizes blank candidate models to null, validates providers, and enforces Rust candidate limits", () => {
    expect(MIN_RACE_CANDIDATES).toBe(2);
    expect(MAX_RACE_CANDIDATES).toBe(8);
    expect(BEST_OF_N_UPDATED_EVENT).toBe("best-of-n-updated");
    expect(BEST_OF_N_PROVIDERS).toEqual(["claude", "codex"]);

    expect(
      normalizeCandidateSpecs([
        { label: " Claude ", provider: " CLAUDE ", model: "  sonnet  " },
        { label: " Codex ", provider: " codex ", model: "   " },
      ]),
    ).toEqual([
      { label: "Claude", provider: "claude", model: "sonnet" },
      { label: "Codex", provider: "codex", model: null },
    ]);

    expect(() =>
      normalizeCandidateSpecs([{ label: "Grok", provider: "grok", model: null }]),
    ).toThrow(/Unsupported Best-of-N provider "grok"/);

    expect(() =>
      normalizeCandidateSpecs([{ label: "Empty", provider: "   ", model: null }]),
    ).toThrow(/Unsupported Best-of-N provider "\(empty\)"/);
  });

  it("computes candidate promotion readiness and CI-override eligibility across all statuses", () => {
    expect(getCandidatePromotionState({ status: "completed", ci_passed: true })).toEqual({
      canPromote: true,
      canOverrideCi: false,
      reason: null,
    });

    const unverified = getCandidatePromotionState({ status: "completed", ci_passed: null });
    expect(unverified.canPromote).toBe(false);
    expect(unverified.canOverrideCi).toBe(true);
    expect(unverified.reason).toContain("Verify CI");

    const ciFailed = getCandidatePromotionState({ status: "completed", ci_passed: false });
    expect(ciFailed.canPromote).toBe(false);
    expect(ciFailed.canOverrideCi).toBe(true);
    expect(ciFailed.reason).toContain("CI failed");

    for (const status of ["provisioned", "running", "verifying", "failed", "promoted", "retired"] as const) {
      const state = getCandidatePromotionState({ status, ci_passed: null });
      expect(state.canPromote, `${status} cannot be promoted`).toBe(false);
      expect(state.canOverrideCi, `${status} cannot override CI`).toBe(false);
      expect(state.reason, `${status} must explain why`).toBeTruthy();
    }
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
    const narrowedRace = {
      ...readyRace,
      candidates: [{ ...readyRace.candidates[0]!, ci_passed: true, ci_narrowed: true }],
    };
    expect(syncMatrixWithRaceUpdate(matrices, narrowedRace)["race-1"]?.rows[0]?.ci_narrowed).toBe(true);
    const synced = syncMatrixWithRaceUpdate(matrices, readyRace);
    expect(synced["race-1"]?.rows[0]?.status).toBe("completed");
    expect(synced["race-1"]?.rows[0]?.files_changed).toBe(2);
    expect(syncMatrixWithRaceUpdate({}, readyRace)).toEqual({});
  });

  it("never shows a pass of the affected tests as a pass of the whole suite", () => {
    const passed = { status: "completed", ci_passed: true } as const;
    expect(candidateCiChip(passed)).toEqual({ label: "CI passed", tone: "ok" });
    expect(candidateCiChip({ ...passed, ci_narrowed: true })).toEqual({
      label: "Affected tests passed",
      tone: "warn",
    });
    expect(candidateCiChip({ ...passed, ci_passed: false, ci_narrowed: true })).toEqual({ label: "CI failed", tone: "danger" });
    expect(candidateCiChip({ ...passed, ci_passed: null })).toEqual({ label: "completed", tone: "neutral" });
    expect(candidateCiChip({ ...passed, ci_narrowed: true, own_checks: "it changes its checks" }).label).toBe("Not verified");
  });

  it("formats PromotionReport outcomes with commits_merged, removal_error, and branch_error", () => {
    const withBoth = formatPromotionOutcome("Fix bug", {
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
    expect(withBoth.notice).toContain("3 commits merged into main");
    expect(withBoth.warning).toContain("Worktree locked by another process.");
    expect(withBoth.warning).toContain("Branch could not be deleted.");
  });

  it("forwards optional worktreePath to compare IPCs", async () => {
    invokeMock.mockResolvedValueOnce({ files: [] });
    await getBestOfNCandidateCompareFiles("/repo", "abc123", "race/r1/cand-1", "/repo/.wt/cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_compare_files", {
      repoPath: "/repo",
      from: "abc123",
      to: "race/r1/cand-1",
      worktreePath: "/repo/.wt/cand-1",
    });

    invokeMock.mockResolvedValueOnce({ text: "+dirty", truncated: false, truncation_reason: null });
    await getBestOfNCandidateCompareDiff("/repo", "abc123", "race/r1/cand-1", "src/a.rs", "/repo/.wt/cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_compare_diff", {
      repoPath: "/repo",
      from: "abc123",
      to: "race/r1/cand-1",
      filePath: "src/a.rs",
      worktreePath: "/repo/.wt/cand-1",
    });
  });
});

describe("a candidate that changes its own checks", () => {
  it("is refused Promote and the override, and says why", () => {
    const why = "Not verified: it changes what its check runs (.waylode/ci.toml).";
    for (const status of ["completed", "failed"] as const) {
      expect(getCandidatePromotionState({ status, ci_passed: null, own_checks: why })).toEqual({
        canPromote: false,
        canOverrideCi: false,
        reason: why,
      });
    }
  });
});
