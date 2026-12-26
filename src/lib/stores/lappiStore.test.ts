// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../platform", () => ({ isTauri: vi.fn() }));

const { invoke } = await import("../ipc/invoke");
const { isTauri } = await import("../platform");
const {
  cachePrTriageBatch,
  cachePrTriageReport,
  clearPrTriageCache,
  DEFAULT_LAPPI_SETTINGS,
  extractPatchPaths,
  lappi,
  prTriageCache,
  prTriageCacheKey,
  refreshLappi,
  runPrTriage,
  runPrTriageBatch,
  saveLappi,
  triageRiskRank,
  triageRiskTone,
} = await import("./lappiStore");

const invokeMock = vi.mocked(invoke);
const isTauriMock = vi.mocked(isTauri);

const ON = {
  ask_on_ambiguous_commit_type: true,
  ask_on_pr_triage: true,
  record_caller_data: true,
};

beforeEach(() => {
  invokeMock.mockReset();
  isTauriMock.mockReset();
});

describe("Lappi switches in a browser preview", () => {
  it("reads the defaults without asking a backend that is not there", async () => {
    isTauriMock.mockReturnValue(false);
    const view = await refreshLappi();
    expect(view.settings).toEqual(DEFAULT_LAPPI_SETTINGS);
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("keeps a saved choice in the store for the session, and sends nothing", async () => {
    isTauriMock.mockReturnValue(false);
    const view = await saveLappi(ON);
    expect(view.settings).toEqual(ON);
    expect(get(lappi).settings).toEqual(ON);
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("starts with all switches off", () => {
    expect(DEFAULT_LAPPI_SETTINGS).toEqual({
      ask_on_ambiguous_commit_type: false,
      ask_on_pr_triage: false,
      record_caller_data: false,
    });
  });
});

describe("Lappi switches in the app", () => {
  it("publishes what the backend reports", async () => {
    isTauriMock.mockReturnValue(true);
    const reported = {
      settings: ON,
      collect_forced_off: true,
      socket: "/tmp/lappi.sock",
      socket_available: true,
      store: null,
      transport_supported: true,
    };
    invokeMock.mockResolvedValue(reported);
    await expect(refreshLappi()).resolves.toEqual(reported);
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_settings");
    expect(get(lappi)).toEqual(reported);
  });

  it("saves through the backend and shows the backend's answer, not the request", async () => {
    isTauriMock.mockReturnValue(true);
    const answer = {
      settings: {
        ask_on_ambiguous_commit_type: true,
        ask_on_pr_triage: true,
        record_caller_data: false,
      },
      collect_forced_off: true,
      socket: null,
      socket_available: false,
      store: null,
      transport_supported: true,
    };
    invokeMock.mockResolvedValue(answer);
    const before = get(lappi).settings;
    await expect(saveLappi(ON)).resolves.toEqual(answer);
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_settings_save", { settings: ON, base: before });
    expect(get(lappi).settings.record_caller_data).toBe(false);
  });

  it("lets a failed save reach the caller and leaves the store as it was", async () => {
    isTauriMock.mockReturnValue(true);
    const before = get(lappi);
    invokeMock.mockImplementation(() => Promise.reject(new Error("save refused")));
    await expect(saveLappi(ON)).rejects.toThrow("save refused");
    expect(get(lappi)).toEqual(before);
  });
});

describe("Local PR triage IPC helper", () => {
  it("invokes cmd_lappi_pr_triage with local refs and optional paths", async () => {
    const fakeReport = {
      deterministic_risk: "low",
      reasons: ["No worktree collisions or high-impact blast radius detected locally."],
      diff: {
        source: "branch_diff",
        base_ref: "main",
        head_ref: "feat/demo",
        file_count: 1,
        additions: 5,
        deletions: 2,
        truncated: false,
        files: [{ path: "src/app.ts", additions: 5, deletions: 2 }],
      },
      collisions: {
        scan_ok: true,
        scan_error: null,
        overlapping_pr_files: 0,
        repo_overlapping_files: 0,
        worktrees_involved: 0,
        scanned_worktrees: 1,
        truncated: false,
        items: [],
      },
      impact: {
        available: false,
        reason: "no index",
        checked_files: 0,
        skipped_files: 1,
        total_impacted_edges: 0,
        total_impacted_files: 0,
        items: [],
      },
      advisor: {
        enabled: false,
        status: "disabled",
        reason: "disabled",
        advisory_label: null,
        backend: null,
        latency_ms: null,
      },
      generated_at: "2026-12-19T00:00:00Z",
    };
    invokeMock.mockResolvedValue(fakeReport);
    await expect(
      runPrTriage({
        repoPath: "/tmp/demo",
        prNumber: 42,
        baseRef: "main",
        headRef: "feat/demo",
        headOid: "0123456789abcdef",
        paths: ["src/app.ts"],
      }),
    ).resolves.toEqual(fakeReport);
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_pr_triage", {
      repoPath: "/tmp/demo",
      prNumber: 42,
      baseRef: "main",
      headRef: "feat/demo",
      headOid: "0123456789abcdef",
      paths: ["src/app.ts"],
    });
  });

  it("defaults optional prNumber and headOid to null when omitted", async () => {
    invokeMock.mockResolvedValue({ deterministic_risk: "unknown" });
    await runPrTriage({
      repoPath: "/tmp/demo",
      baseRef: "main",
      headRef: "feat/unfetched",
    });
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_pr_triage", {
      repoPath: "/tmp/demo",
      prNumber: null,
      baseRef: "main",
      headRef: "feat/unfetched",
      headOid: null,
      paths: null,
    });
  });

  it("extracts unique paths from unified diff headers", () => {
    const patch = [
      "diff --git a/src/a.ts b/src/a.ts",
      "--- a/src/a.ts",
      "+++ b/src/a.ts",
      "diff --git a/src/b.ts b/src/b.ts",
      "diff --git a/src/a.ts b/src/a.ts",
    ].join("\n");
    expect(extractPatchPaths(patch)).toEqual(["src/a.ts", "src/b.ts"]);
  });

  it("forwards prNumber and headOid to cmd_lappi_pr_triage when provided", async () => {
    invokeMock.mockResolvedValue({ deterministic_risk: "unknown" });
    await runPrTriage({
      repoPath: "/tmp/demo",
      prNumber: 42,
      headOid: "deadbeef",
      baseRef: "main",
      headRef: "feat/x",
    });
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_pr_triage", {
      repoPath: "/tmp/demo",
      prNumber: 42,
      headOid: "deadbeef",
      baseRef: "main",
      headRef: "feat/x",
      paths: null,
    });
  });

  it("maps unknown risk to unknown tone (never ok) and ranks high > medium > low > unknown", () => {
    expect(triageRiskTone("high")).toBe("danger");
    expect(triageRiskTone("medium")).toBe("warn");
    expect(triageRiskTone("low")).toBe("ok");
    expect(triageRiskTone("unknown")).toBe("unknown");
    expect(triageRiskTone("something_else")).toBe("unknown");

    expect(triageRiskRank("high")).toBeLessThan(triageRiskRank("medium"));
    expect(triageRiskRank("medium")).toBeLessThan(triageRiskRank("low"));
    expect(triageRiskRank("low")).toBeLessThan(triageRiskRank("unknown"));
  });

  it("invokes cmd_lappi_pr_triage_batch and caches entries keyed by (repoPath, prNumber, headOid)", async () => {
    clearPrTriageCache();
    const batchResponse = {
      items: [
        {
          number: 10,
          head_oid: "abc123",
          deterministic_risk: "high",
          diff_source: "branch_diff",
          file_count: 3,
          additions: 10,
          deletions: 4,
          overlapping_pr_files: 1,
          stack_conflict_prs: 1,
          stack_conflict_files: 2,
          impact_available: true,
          total_impacted_files: 2,
          total_impacted_edges: 5,
          reasons: ["Worktree collision"],
          budget_exhausted: false,
          advisor_status: "disabled",
          advisory_label: null,
        },
        {
          number: 11,
          head_oid: "def456",
          deterministic_risk: "unknown",
          diff_source: "empty",
          file_count: 0,
          additions: 0,
          deletions: 0,
          overlapping_pr_files: 0,
          stack_conflict_prs: 0,
          stack_conflict_files: 0,
          impact_available: false,
          total_impacted_files: 0,
          total_impacted_edges: 0,
          reasons: ["Batch triage budget reached before inspecting this PR."],
          budget_exhausted: true,
          advisor_status: "skipped",
          advisory_label: null,
        },
      ],
      triaged_count: 1,
      budget_exhausted: true,
      truncated: false,
      elapsed_ms: 12,
      generated_at: "2026-12-20T00:00:00Z",
    };
    invokeMock.mockResolvedValue(batchResponse);

    const items = [
      { number: 10, base_ref: "main", head_ref: "feat/10", head_oid: "abc123" },
      { number: 11, base_ref: "main", head_ref: "feat/11", head_oid: "def456" },
    ];
    const report = await runPrTriageBatch("/tmp/repo", items);
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_pr_triage_batch", {
      repoPath: "/tmp/repo",
      prs: items,
    });
    expect(report).toEqual(batchResponse);

    cachePrTriageBatch("/tmp/repo", report.items);
    const cache = get(prTriageCache);
    const k10 = prTriageCacheKey("/tmp/repo", 10, "abc123");
    const k11 = prTriageCacheKey("/tmp/repo", 11, "def456");
    expect(cache[k10]?.deterministic_risk).toBe("high");
    expect(cache[k10]?.stack_conflict_prs).toBe(1);
    expect(cache[k11]?.deterministic_risk).toBe("unknown");
    expect(cache[k11]?.budget_exhausted).toBe(true);

    // Updating from a detailed single-PR report refreshes the same cache key.
    cachePrTriageReport("/tmp/repo", 11, "def456", {
      deterministic_risk: "low",
      reasons: ["Clean local diff"],
      diff: {
        source: "branch_diff",
        base_ref: "main",
        head_ref: "feat/11",
        file_count: 1,
        additions: 2,
        deletions: 0,
        truncated: false,
        files: [{ path: "README.md", additions: 2, deletions: 0 }],
      },
      collisions: {
        scan_ok: true,
        scan_error: null,
        overlapping_pr_files: 0,
        repo_overlapping_files: 0,
        worktrees_involved: 0,
        scanned_worktrees: 1,
        truncated: false,
        items: [],
      },
      stack_conflicts: {
        scanned_prs: 0,
        conflicting_prs: 0,
        overlapping_files: 0,
        truncated: false,
        items: [],
      },
      impact: {
        available: false,
        reason: null,
        checked_files: 0,
        skipped_files: 0,
        total_impacted_edges: 0,
        total_impacted_files: 0,
        items: [],
      },
      advisor: {
        enabled: false,
        status: "disabled",
        reason: null,
        advisory_label: null,
        stack_conflict_label: null,
        reviewer_route_label: null,
        backend: null,
        latency_ms: null,
      },
      generated_at: "2026-12-20T00:01:00Z",
    });
    expect(get(prTriageCache)[k11]?.deterministic_risk).toBe("low");
    expect(get(prTriageCache)[k11]?.budget_exhausted).toBe(false);
  });
});
