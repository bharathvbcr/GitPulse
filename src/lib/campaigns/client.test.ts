// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  cancelBestOfNRace,
  compareBestOfNRace,
  computeCampaignDagLayers,
  createCampaign,
  exportCampaignReplayBundle,
  formatDurationMs,
  getBestOfNCandidateCompareDiff,
  getBestOfNCandidateCompareFiles,
  listBestOfNRaces,
  listCampaigns,
  promoteBestOfNWinner,
  recordBestOfNCandidateRun,
  startBestOfNRace,
  verifyBestOfNCandidate,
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

    invokeMock.mockResolvedValueOnce({ id: "race-1", winner_id: "cand-1" });
    await promoteBestOfNWinner("/repo", "race-1", "cand-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_best_of_n_promote", {
      repoPath: "/repo",
      raceId: "race-1",
      candidateId: "cand-1",
    });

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
});
