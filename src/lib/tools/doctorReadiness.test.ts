import { describe, expect, it, vi, beforeEach } from "vitest";
import { get } from "svelte/store";
import {
  computeReadinessSummary,
  doctorReadinessStore,
  formatRedactedDoctorReport,
  redactReadinessText,
  refreshDoctorReport,
  resetDoctorReadinessStore,
  watchWindowFocusForReadiness,
  type DoctorReport,
} from "./doctorReadiness";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const invalidateMock = vi.fn();
vi.mock("../ipc/githubContext", () => ({
  invalidateGitHubContext: (...args: unknown[]) => invalidateMock(...args),
}));

function sampleReport(overrides: Partial<DoctorReport> = {}): DoctorReport {
  return {
    ok: false,
    fix_requested: false,
    core_tools: [
      {
        id: "git",
        installed: true,
        path: "/usr/bin/git",
        version: "git version 2.47.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
      {
        id: "gh",
        installed: true,
        path: "/opt/homebrew/bin/gh",
        version: "gh version 2.65.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
    ],
    credentials: [
      {
        id: "git_credential_helper",
        label: "Git credential helper",
        category: "core",
        status: "ready",
        detail: "Configured (osxkeychain)",
        fix_command: null,
      },
      {
        id: "gh_auth_status",
        label: "GitHub CLI auth",
        category: "core",
        status: "warning",
        detail: "Not authenticated with GitHub CLI",
        fix_command: "gh auth login",
      },
    ],
    binaries: [
      {
        id: "devmap",
        installed: true,
        path: "/Users/alice/.local/bin/devmap",
        version: "devmap 0.3.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
      {
        id: "manvi",
        installed: false,
        path: null,
        version: null,
        mtime_epoch_secs: null,
        reason: "not found on PATH",
      },
      {
        id: "dcstore",
        installed: true,
        path: "/Users/alice/.local/bin/dcstore",
        version: "0.3.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
      {
        id: "dcverify",
        installed: true,
        path: "/Users/alice/.local/bin/dcverify",
        version: "0.3.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
      {
        id: "dcgrep",
        installed: false,
        path: null,
        version: null,
        mtime_epoch_secs: null,
        reason: "not found on PATH",
      },
      {
        id: "waylode-mcp",
        installed: true,
        path: "/Users/alice/.local/bin/waylode-mcp",
        version: "0.1.0",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
    ],
    agent_clis: [
      {
        host: "claude",
        label: "Claude Code",
        program: "claude",
        installed: true,
        path: "/Users/alice/.nvm/versions/node/v22.14.0/bin/claude",
        config_present: true,
        config_path: "/Users/alice/.claude",
        status: "ready",
        detail: "CLI detected and local configuration present",
      },
      {
        host: "cursor",
        label: "Cursor",
        program: "cursor",
        installed: false,
        path: null,
        config_present: false,
        config_path: null,
        status: "missing",
        detail: "Not detected on PATH",
      },
    ],
    stale_processes: [
      {
        pid: 4242,
        binary_id: "waylode-mcp",
        binary_path: "/Users/alice/.local/bin/waylode-mcp",
        command: "waylode-mcp",
        started_epoch_secs: 1699999000,
        binary_mtime_epoch_secs: 1700000000,
        killed: false,
        fix_detail: null,
      },
    ],
    mcp_duplicates: [
      {
        host: "claude",
        config_path: "/Users/alice/.claude.json",
        status: "missing_env",
        detail: "Duplicate waylode entry",
      },
    ],
    sandbox: {
      backend: "seatbelt",
      available: true,
      reason: null,
    },
    fixes_applied: [],
    warnings: ["token ghp_1234567890abcdefghijklmnopqrstuvwxyz leaked in test"],
    ...overrides,
  };
}

describe("doctorReadiness", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invalidateMock.mockReset();
    resetDoctorReadinessStore();
  });

  it("computes category readiness summaries and safe fix counts", () => {
    const summary = computeReadinessSummary(sampleReport());
    expect(summary.categories.core).toEqual({ id: "core", passed: 3, total: 4, issues: 1 });
    expect(summary.categories.tools).toEqual({ id: "tools", passed: 3, total: 5, issues: 2 });
    expect(summary.categories.agents).toEqual({ id: "agents", passed: 1, total: 2, issues: 1 });
    expect(summary.categories.fixes.issues).toBe(2);
    expect(summary.safeFixCount).toBe(2);
    expect(summary.passed).toBe(7);
    expect(summary.total).toBe(11);
  });

  it("invokes cmd_doctor_report and updates the store for scan and fix runs", async () => {
    const initial = sampleReport();
    invokeMock.mockResolvedValueOnce(initial);

    const result = await refreshDoctorReport();
    expect(invokeMock).toHaveBeenCalledWith("cmd_doctor_report", { fix: false });
    expect(result).toEqual(initial);
    expect(get(doctorReadinessStore).report).toEqual(initial);
    expect(get(doctorReadinessStore).loading).toBe(false);
    expect(get(doctorReadinessStore).error).toBeNull();

    const fixed = sampleReport({
      ok: true,
      fix_requested: true,
      stale_processes: [],
      mcp_duplicates: [],
      fixes_applied: ["restarted stale waylode-mcp (pid 4242)"],
    });
    invokeMock.mockResolvedValueOnce(fixed);

    const fixResult = await refreshDoctorReport({ fix: true });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_doctor_report", { fix: true });
    expect(fixResult?.fixes_applied).toEqual(["restarted stale waylode-mcp (pid 4242)"]);
  });

  it("redacts home directory paths and secret tokens in formatted reports", () => {
    const formatted = formatRedactedDoctorReport(sampleReport());
    expect(formatted).not.toContain("/Users/alice");
    expect(formatted).not.toContain("ghp_1234567890abcdefghijklmnopqrstuvwxyz");
    expect(formatted).toContain("~/.local/bin/devmap");
    expect(formatted).toContain("Core Git & GitHub:");
    expect(formatted).toContain("Optional Analysis & Companion Tools:");
    expect(formatted).toContain("Agent CLIs & MCP:");
    expect(formatted).toContain("Safe Fixes & Health:");

    expect(redactReadinessText("C:\\Users\\bob\\AppData\\Roaming\\npm")).toBe(
      "~\\AppData\\Roaming\\npm",
    );
  });

  it("invalidates GitHub context and refreshes readiness when the window regains focus", () => {
    const listeners = new Map<string, EventListener>();
    const fakeTarget = {
      addEventListener: (type: string, fn: EventListener) => listeners.set(type, fn),
      removeEventListener: (type: string) => listeners.delete(type),
    };
    const onRefresh = vi.fn();

    const stop = watchWindowFocusForReadiness(onRefresh, fakeTarget);
    expect(listeners.has("focus")).toBe(true);

    listeners.get("focus")?.(new Event("focus"));
    expect(invalidateMock).toHaveBeenCalledTimes(1);
    expect(onRefresh).toHaveBeenCalledTimes(1);

    stop();
    expect(listeners.has("focus")).toBe(false);
  });
});
