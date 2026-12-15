import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  doctorStore,
  findAgentCheck,
  isAgentCliId,
  openEnvironmentDiagnostics,
  splitPathEntries,
  type EnvironmentDoctorReport,
} from "./doctor";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const SAMPLE_REPORT: EnvironmentDoctorReport = {
  ok: true,
  fix_requested: false,
  binaries: [
    {
      id: "devmap",
      installed: true,
      path: "/usr/local/bin/devmap",
      version: "devmap 0.9.0",
      mtime_epoch_secs: 1700000000,
      reason: null,
    },
  ],
  agent_clis: [
    {
      id: "claude",
      installed: true,
      path: "/opt/corp/bin/claude",
      version: "claude 1.2.3",
      mtime_epoch_secs: 1700000000,
      reason: null,
    },
    {
      id: "codex",
      installed: false,
      path: null,
      version: null,
      mtime_epoch_secs: null,
      reason: "`codex` was not found on the effective GUI PATH",
    },
  ],
  effective_path: "/usr/local/bin:/opt/homebrew/bin:/Users/dev/.volta/bin",
  agent_binary_paths: {
    claude: "/opt/corp/bin/claude",
  },
  stale_processes: [],
  mcp_duplicates: [],
  sandbox: {
    backend: "seatbelt",
    available: true,
    detail: "sandbox-exec available",
  },
  fixes_applied: [],
  warnings: ["optional agent CLI `codex` not found"],
};

describe("doctor frontend store & helpers", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    doctorStore.reset();
  });

  it("splits Unix and Windows PATH strings cleanly", () => {
    expect(splitPathEntries("/usr/bin:/opt/homebrew/bin:")).toEqual([
      "/usr/bin",
      "/opt/homebrew/bin",
    ]);
    expect(splitPathEntries("C:\\Windows\\System32;C:\\Users\\dev\\AppData\\Roaming\\npm;")).toEqual([
      "C:\\Windows\\System32",
      "C:\\Users\\dev\\AppData\\Roaming\\npm",
    ]);
    expect(splitPathEntries("")).toEqual([]);
  });

  it("recognizes built-in agent CLI ids", () => {
    expect(isAgentCliId("claude")).toBe(true);
    expect(isAgentCliId("manvi")).toBe(true);
    expect(isAgentCliId("codex")).toBe(true);
    expect(isAgentCliId("grok")).toBe(true);
    expect(isAgentCliId("agy")).toBe(true);
    expect(isAgentCliId("shell")).toBe(false);
    expect(isAgentCliId("browser")).toBe(false);
  });

  it("loads DoctorReport via cmd_doctor_report and finds agent checks", async () => {
    invokeMock.mockResolvedValueOnce(SAMPLE_REPORT);
    const report = await doctorStore.load(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_doctor_report", { refreshPath: true });
    expect(report).toEqual(SAMPLE_REPORT);
    expect(get(doctorStore).report).toEqual(SAMPLE_REPORT);
    expect(findAgentCheck(report, "claude")?.installed).toBe(true);
    expect(findAgentCheck(report, "codex")?.installed).toBe(false);
    expect(findAgentCheck(report, "unknown")).toBeNull();
  });

  it("saves per-agent binary path override via cmd_set_agent_binary_path", async () => {
    invokeMock.mockResolvedValueOnce(SAMPLE_REPORT);
    const updated = await doctorStore.setAgentBinaryPath("claude", "  /opt/corp/bin/claude  ");
    expect(invokeMock).toHaveBeenCalledWith("cmd_set_agent_binary_path", {
      agent: "claude",
      path: "/opt/corp/bin/claude",
    });
    expect(updated).toEqual(SAMPLE_REPORT);
    expect(get(doctorStore).report?.agent_binary_paths.claude).toBe("/opt/corp/bin/claude");
  });

  it("dispatches gitpulse:diagnostics custom event targeting the environment tab", () => {
    const events: CustomEvent[] = [];
    const origWindow = globalThis.window;
    const fakeWindow = {
      dispatchEvent: (event: Event) => {
        events.push(event as CustomEvent);
        return true;
      },
    };
    Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });
    try {
      openEnvironmentDiagnostics();
      expect(events).toHaveLength(1);
      expect(events[0].type).toBe("gitpulse:diagnostics");
      expect(events[0].detail).toEqual({ tab: "environment" });
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });
});
