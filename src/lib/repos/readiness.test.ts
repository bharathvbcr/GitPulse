import { describe, expect, it } from "vitest";
import {
  hasRemediableDoctorIssues,
  readinessSummary,
  type ReadinessReport,
  type SystemDoctorReport,
} from "./readiness";

function makeDoctor(overrides: Partial<SystemDoctorReport> = {}): SystemDoctorReport {
  return {
    ok: true,
    fix_requested: false,
    binaries: [
      {
        id: "devmap",
        installed: true,
        path: "/usr/local/bin/devmap",
        version: "0.2.5",
        mtime_epoch_secs: 1700000000,
        reason: null,
      },
    ],
    stale_processes: [],
    mcp_duplicates: [],
    sandbox: {
      available: true,
      backend: "bubblewrap",
      executable: "/usr/bin/bwrap",
      detail: "available",
    },
    fixes_applied: [],
    warnings: [],
    ...overrides,
  };
}

function makeReport(overrides: Partial<ReadinessReport> = {}): ReadinessReport {
  return {
    git: {
      status: "ok",
      version: "git version 2.50.1",
      message: null,
      clone_ready: true,
      clone_warning: null,
      submodule_ready: true,
      submodule_warning: null,
    },
    identity: {
      status: "ok",
      scope: "global",
      name: "Ada Lovelace",
      email: "ada@example.org",
      message: null,
      remediation: null,
    },
    github_cli: {
      status: "warning",
      installed: false,
      authenticated: false,
      detail: "gh not installed",
      remediation: "Install gh",
    },
    ssh: {
      status: "warning",
      agent_available: false,
      agent_identities_count: 0,
      key_files_present: [],
      detail: "No SSH keys",
      remediation: "Optional for HTTPS",
    },
    claude: {
      status: "warning",
      key_saved: false,
      account_name: null,
      account_error: null,
      detail: "No Claude key",
      remediation: "Optional",
    },
    doctor: makeDoctor(),
    ...overrides,
  };
}

describe("readiness helpers", () => {
  it("marks coreReady when Git and identity pass even with optional credential warnings", () => {
    const summary = readinessSummary(makeReport());
    expect(summary.coreReady).toBe(true);
    expect(summary.gitReady).toBe(true);
    expect(summary.identityReady).toBe(true);
    expect(summary.warningCount).toBe(3);
    expect(summary.uncheckedCount).toBe(0);
  });

  it("counts unchecked and missing identity properly", () => {
    const report = makeReport({
      git: {
        status: "unchecked",
        version: null,
        message: "deferred",
        clone_ready: false,
        clone_warning: null,
        submodule_ready: false,
        submodule_warning: null,
      },
      identity: {
        status: "warning",
        scope: "global",
        name: null,
        email: null,
        message: "missing",
        remediation: "set identity",
      },
    });
    const summary = readinessSummary(report);
    expect(summary.coreReady).toBe(false);
    expect(summary.uncheckedCount).toBe(1);
  });

  it("identifies remediable stale processes and duplicate MCP configs", () => {
    expect(hasRemediableDoctorIssues(makeDoctor())).toBe(false);
    expect(
      hasRemediableDoctorIssues(
        makeDoctor({
          stale_processes: [
            {
              pid: 4242,
              binary_id: "waylode-mcp",
              binary_path: "/usr/local/bin/waylode-mcp",
              command: "waylode-mcp",
              started_epoch_secs: 100,
              binary_mtime_epoch_secs: 200,
              killed: false,
              fix_detail: null,
            },
          ],
        }),
      ),
    ).toBe(true);
    expect(
      hasRemediableDoctorIssues(
        makeDoctor({
          mcp_duplicates: [
            {
              host: "cursor",
              config_path: "/home/dev/.cursor/mcp.json",
              status: "missing_env",
              detail: "missing WAYLODE_MCP_NO_DEVMAP=1",
            },
          ],
        }),
      ),
    ).toBe(true);
  });
});
