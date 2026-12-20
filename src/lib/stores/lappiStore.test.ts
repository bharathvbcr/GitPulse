// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../platform", () => ({ isTauri: vi.fn() }));

const { invoke } = await import("../ipc/invoke");
const { isTauri } = await import("../platform");
const {
  DEFAULT_LAPPI_SETTINGS,
  extractPatchPaths,
  lappi,
  refreshLappi,
  runPrTriage,
  saveLappi,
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
    await expect(saveLappi(ON)).resolves.toEqual(answer);
    expect(invokeMock).toHaveBeenCalledWith("cmd_lappi_settings_save", { settings: ON });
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
});
