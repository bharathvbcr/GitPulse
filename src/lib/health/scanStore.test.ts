import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import {
  healthScanStore,
  resetHealthScanStoreForTests,
} from "./scanStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../codeintel/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../codeintel/client")>();
  return {
    ...actual,
    getCodeintelStatus: vi.fn(),
    getDeadSymbols: vi.fn(),
  };
});
vi.mock("./githubAlerts", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./githubAlerts")>();
  return {
    ...actual,
    loadGithubAlerts: vi.fn(async () => ({
      checkedAt: Date.now(),
      dependabot: {
        available: true,
        cli_present: true,
        is_github_remote: true,
        slug: "o/r",
        alerts: [],
        truncated: false,
        partial_tiers: [],
        error: null,
      },
      dependabotRequestFailed: false,
      codeScanning: {
        available: true,
        cli_present: true,
        is_github_remote: true,
        slug: "o/r",
        alerts: [],
        truncated: false,
        partial_tiers: [],
        error: null,
      },
      codeScanningRequestFailed: false,
    })),
  };
});

import { getCodeintelStatus, getDeadSymbols } from "../codeintel/client";

const sampleDepsReport = {
  npm_cli_present: true,
  cargo_audit_present: false,
  manifests: [],
  ecosystems: [],
  issues: [],
  vulnerabilities: [],
  audit: {
    info: 0,
    low: 0,
    moderate: 0,
    high: 0,
    critical: 0,
    total: 0,
  },
  outdated: [],
  truncated: false,
};

afterEach(() => {
  vi.clearAllMocks();
  resetHealthScanStoreForTests();
});

describe("healthScanStore caching and IPC deduplication", () => {
  it("reuses a cached dependency scan across Security and Dependencies without duplicate IPC calls", async () => {
    vi.mocked(invoke).mockResolvedValue(sampleDepsReport);

    // First panel (Security) runs a dependency scan
    await healthScanStore.scanDeps("/repo/a");
    expect(get(healthScanStore).report?.npm_cli_present).toBe(true);
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("cmd_scan_deps_health", {
      repoPath: "/repo/a",
    });

    // Switching to Dependencies calls ensureDepsScan — cache is fresh so no second IPC call
    healthScanStore.ensureDepsScan("/repo/a");
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);
    expect(get(healthScanStore).reportPath).toBe("/repo/a");
  });

  it("coalesces concurrent dependency scan requests for the same repo into one IPC call", async () => {
    let resolveScan!: (value: unknown) => void;
    vi.mocked(invoke).mockReturnValueOnce(
      new Promise((resolve) => {
        resolveScan = resolve;
      }),
    );

    const p1 = healthScanStore.scanDeps("/repo/a");
    const p2 = healthScanStore.scanDeps("/repo/a");
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);

    resolveScan(sampleDepsReport);
    await Promise.all([p1, p2]);
    expect(get(healthScanStore).reportPath).toBe("/repo/a");
  });

  it("caches code-graph and dead-code queries so revisiting Code Quality avoids duplicate IPC calls", async () => {
    vi.mocked(getCodeintelStatus).mockResolvedValue({
      available: true,
      db_path: "/repo/a/.git/codeintel.db",
      total_files: 10,
      total_symbols: 50,
      total_edges: 20,
    });
    vi.mocked(getDeadSymbols).mockResolvedValue({
      available: true,
      items: [],
      total: 0,
      truncated: false,
    });

    await healthScanStore.scanCodeQuality("/repo/a");
    expect(vi.mocked(getCodeintelStatus)).toHaveBeenCalledTimes(1);
    expect(vi.mocked(getDeadSymbols)).toHaveBeenCalledTimes(1);

    // Subsequent ensureCodeQualityScan reuses cached entry without firing new IPC
    healthScanStore.ensureCodeQualityScan("/repo/a");
    expect(vi.mocked(getCodeintelStatus)).toHaveBeenCalledTimes(1);
    expect(vi.mocked(getDeadSymbols)).toHaveBeenCalledTimes(1);
    expect(get(healthScanStore).codegraph?.available).toBe(true);
  });
});
