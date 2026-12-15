import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invokeMock = vi.fn();

vi.mock("../../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import DoctorDiagnosticsCard from "./DoctorDiagnosticsCard.svelte";
import {
  getDoctorReport,
  proposedDoctorFixes,
  runDoctorFix,
  type DoctorReport,
} from "../../settings/doctor";

const cardSource = readFileSync(new URL("./DoctorDiagnosticsCard.svelte", import.meta.url), "utf8");

function sampleReport(overrides: Partial<DoctorReport> = {}): DoctorReport {
  return {
    ok: false,
    fix_requested: false,
    binaries: [
      { id: "devmap", installed: true, path: "/usr/local/bin/devmap", version: "0.3.0", mtime_epoch_secs: 100, reason: null },
      { id: "manvi", installed: false, path: null, version: null, mtime_epoch_secs: null, reason: "not found" },
    ],
    stale_processes: [
      {
        pid: 4242,
        binary_id: "waylode-mcp",
        binary_path: "/usr/local/bin/waylode-mcp",
        command: "/usr/local/bin/waylode-mcp",
        started_epoch_secs: 50,
        binary_mtime_epoch_secs: 100,
        killed: false,
        fix_detail: null,
      },
    ],
    mcp_duplicates: [
      {
        host: "cursor",
        config_path: "/home/dev/.cursor/mcp.json",
        status: "missing_env",
        detail: "missing WAYLODE_MCP_NO_DEVMAP=1",
      },
    ],
    sandbox: {
      available: true,
      backend: "bubblewrap",
      executable: "/usr/bin/bwrap",
      detail: "bwrap available",
    },
    fixes_applied: [],
    warnings: ["missing binary `manvi`"],
    ...overrides,
  };
}

afterEach(() => {
  invokeMock.mockReset();
});

describe("DoctorDiagnosticsCard & doctor IPC client", () => {
  it("renders DoctorDiagnosticsCard in full and compact modes", () => {
    const full = render(DoctorDiagnosticsCard, { props: { compact: false } }).body;
    expect(full).toContain('data-testid="doctor-diagnostics-card"');
    expect(full).toContain('data-testid="run-doctor-btn"');
    expect(full).toContain("Environment Doctor");

    const compact = render(DoctorDiagnosticsCard, {
      props: { compact: true, onOpenSettings: () => {} },
    }).body;
    expect(compact).toContain('data-testid="doctor-diagnostics-card"');
    expect(compact).toContain('data-testid="open-doctor-settings-btn"');
  });

  it("invokes cmd_doctor_report and cmd_doctor_fix with explicit confirmed flag", async () => {
    const report = sampleReport();
    invokeMock.mockResolvedValueOnce(report);
    const got = await getDoctorReport();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_doctor_report");
    expect(got).toEqual(report);

    const fixed = sampleReport({ ok: true, fix_requested: true, fixes_applied: ["stopped PID 4242"] });
    invokeMock.mockResolvedValueOnce(fixed);
    const afterFix = await runDoctorFix(true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_doctor_fix", { confirmed: true });
    expect(afterFix.fix_requested).toBe(true);
  });

  it("summarizes proposed safe fixes and requires explicit confirmation UI before calling runDoctorFix(true)", () => {
    expect(proposedDoctorFixes(null)).toEqual([]);
    const actions = proposedDoctorFixes(sampleReport());
    expect(actions).toHaveLength(2);
    expect(actions[0]).toContain("PID 4242");
    expect(actions[1]).toContain("WAYLODE_MCP_NO_DEVMAP=1");

    // Verify two-step confirmation UI in DoctorDiagnosticsCard.svelte.
    expect(cardSource).toContain('data-testid="doctor-review-fixes-btn"');
    expect(cardSource).toContain('data-testid="doctor-confirm-panel"');
    expect(cardSource).toContain('data-testid="doctor-confirm-fix-btn"');
    expect(cardSource).toContain("runDoctorFix(true)");
  });
});
