import { describe, expect, it } from "vitest";
import type { CodeintelStatus } from "../codeintel/types";
import type { SecretsReport } from "../secrets/types";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import { AGENT_PROMPT_MAX_BYTES } from "../terminal/agentPromptText";
import { healthAgentPrompt } from "./agentPrompts";
import {
  formatFullHealthReport,
  formatManviHealthReport,
  type FullHealthReportInput,
} from "./fullReport";
import { formatHealthReport } from "./report";
import type { TerminalIncidentsState } from "./terminalIncidents";
import type {
  CodeScanningReport,
  DeadCodeReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";

function cleanDepsReport(): DepsHealthReport {
  return {
    node_version: "22.1.0",
    npm_version: "10.8.0",
    npm_cli_present: true,
    cargo_audit_present: false,
    manifests: [],
    ecosystems: [],
    issues: [],
    vulnerabilities: [],
    audit: { info: 0, low: 0, moderate: 0, high: 0, critical: 0, total: 0 },
    outdated: [],
    truncated: false,
    scanners_ran: ["npm"],
    audit_complete: true,
    limit_notices: [],
  };
}

function cleanDependabot(): DependabotReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "acme/repo",
    alerts: [],
    truncated: false,
    error: null,
  };
}

function cleanCodeScanning(): CodeScanningReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "acme/repo",
    alerts: [],
    truncated: false,
    error: null,
  };
}

function availableCodegraph(): CodeintelStatus {
  return {
    available: true,
    reason: null,
  } as CodeintelStatus;
}

function cleanDeadCode(): DeadCodeReport {
  return {
    available: true,
    reason: null,
    items: [],
    total: 0,
    truncated: false,
    walk_incomplete: null,
  };
}

function cleanSecrets(): SecretsReport {
  return {
    ok: true,
    engine: "leak-scan 0.1.0",
    error: null,
    diagnostic: null,
    kingfisher_present: true,
    kingfisher_version: "1.2.3",
    kingfisher_version_rejected: false,
    nested_repos_scanned: true,
    excluded_paths: [],
    completeness: "complete",
    findings: [],
    findings_total: 0,
    findings_unreadable: 0,
    findings_truncated: false,
    git_status_known: true,
    max_file_size_mb: 10,
    scanned_at_ms: 1_700_000_000_000,
    duration_ms: 42,
    skipped_total: 0,
    skipped: [],
    second_opinion: {
      state: "ran",
      completeness: "complete",
      version: "1.2.3",
      findings_total: 0,
      confirmed: 0,
      added: 0,
    },
  };
}

function cleanIncidents(): TerminalIncidentsState {
  return {
    incidents: [],
    loadError: null,
    loaded: true,
  };
}

function cleanHostLoad(overrides: Partial<HostLoadStatus> = {}): HostLoadStatus {
  return {
    platform: "governed",
    role: "writer",
    sensor: {
      state: "fresh",
      level: "normal",
      age_ms: 500,
      enabled: true,
      reason: null,
    },
    pressure: "normal",
    governor: {
      verdict: {
        admit: true,
        shed: { background: false, reactive: false, cause: null },
        reason: "healthy",
        tier: "clear",
        binding: null,
        sensor: "fresh",
        age_ms: 500,
        message: "host readings are within limits",
        warnings: [],
      },
      exec_latency: { median_ms: 24, n: 5, slow: false },
      disk_fill: null,
      refusing_for_s: null,
      notice: false,
      largest_foreign: null,
      override_remaining_s: null,
      advisory: null,
    },
    profile: {
      tier: "standard",
      basis: "memory",
      memory_bytes: 16 * 1024 * 1024 * 1024,
      logical_cores: 8,
      budgets: {} as HostLoadStatus["profile"]["budgets"],
    },
    snapshot_path: "/tmp/snapshot.bin",
    writer: null,
    writer_is_self: true,
    snapshot: {
      compressor_thrash: false,
      disk_fill_rate: { status: "value", value: 0 },
      disk_fill_sustained: { status: "value", value: 0 },
    } as HostLoadStatus["snapshot"],
    procs: {
      ok: true,
      error: null,
      processes: 100,
      other_users: 0,
      unreadable: 0,
      claude: { launched: 0, observed: 0 },
      codex: { launched: 0, observed: 0 },
      other: { launched: 0, observed: 0 },
      sessions: [],
      sessions_truncated: false,
      trees: [],
      launched_footprint: { status: "value", value: 0 },
      observed_footprint: { status: "value", value: 0 },
      foreign_top: [],
      largest_foreign: { status: "value", value: 0 },
      launched_write_rate: { status: "value", value: 0 },
      max_tree_write_rate: { status: "value", value: 0 },
      orphans: [],
      memguard: {
        present: true,
        pid: 4242,
        start_us: 100,
        exec: "/usr/local/bin/memguard",
        flags: [],
        log_path: { status: "value", value: "/tmp/memguard.log" },
        heartbeat_age_s: { status: "value", value: 5 },
        heartbeat_interval_s: 10,
        warn: false,
        warnings: [],
      },
    },
    tick: {
      ticks: 10,
      overruns: 0,
      missed: 0,
      last_us: 4000,
      max_us: 12000,
      cpu_ns: 5000,
    },
    problems: [],
    previous_boot: null,
    ...overrides,
  };
}

function allCleanInput(overrides: Partial<FullHealthReportInput> = {}): FullHealthReportInput {
  return {
    report: cleanDepsReport(),
    repoPath: "/work/repo",
    dependabot: cleanDependabot(),
    codeScanning: cleanCodeScanning(),
    codegraph: availableCodegraph(),
    deadCode: cleanDeadCode(),
    secrets: cleanSecrets(),
    terminalIncidents: cleanIncidents(),
    hostLoad: cleanHostLoad(),
    ...overrides,
  };
}

describe("fullReport composers", () => {
  it("emits an all-clear only when every health domain is verified clear", () => {
    const full = formatFullHealthReport(allCleanInput());
    expect(full).toContain("# Health report");
    expect(full).toContain("Repository: /work/repo");
    expect(full).toContain("Verdict: Every scan completed with no findings.");
    expect(full).toContain("## Working-tree secrets");
    expect(full).toContain("## Terminal incidents");
    expect(full).toContain("## Host load");
    expect(full).toContain("Memory pressure: normal · sensor: live");
    expect(full).toContain("Governor: Nothing is shed.");
    expect(full).toContain("Admission: Agent launches are admitted.");
    expect(full).toContain("Process start-up time: median 24 ms over 5 probes.");
    expect(full).toContain("Fill rate: not falling");
    expect(full).toContain("Memguard: memguard running (pid 4242)");
    expect(full).toContain("All checked health domains completed with no findings.");
    // Must not duplicate the dependency-only all-clear sentence inside the composite report.
    expect(full).not.toContain("No issues, vulnerabilities or outdated packages were reported.");

    const manvi = formatManviHealthReport(allCleanInput());
    expect(manvi).toContain("Verdict: Every scan completed with no findings.");
    expect(manvi).toContain("## Working-tree secrets");
    expect(manvi).toContain("Host & terminal status: host load normal (sensor live); 0 terminal incidents.");
    expect(manvi).toContain("All checked health domains completed with no findings.");
    expect(manvi).not.toContain("## Host load");
    expect(manvi).not.toContain("## Terminal incidents");
    expect(manvi).not.toContain("Memguard:");
  });

  it("suppresses all-clear and emits an explicit unmeasured note when secretsReport is null", () => {
    const input = allCleanInput({ secrets: null });
    for (const text of [formatFullHealthReport(input), formatManviHealthReport(input)]) {
      expect(text).toContain("## Working-tree secrets");
      expect(text).toContain("Working-tree secrets have not been scanned yet; this is not an all-clear.");
      expect(text).not.toContain("Every scan completed with no findings.");
      expect(text).not.toContain("All checked health domains completed with no findings.");
      expect(text).not.toContain("No issues, vulnerabilities or outdated packages were reported.");
    }
  });

  it("includes metadata-only working-tree secrets without raw values and suppresses all-clear", () => {
    const secrets: SecretsReport = {
      ...cleanSecrets(),
      findings_total: 1,
      findings: [
        {
          rule_id: "aws-access-key",
          rule_name: "AWS Access Key",
          path: "config/.env.local",
          line: 12,
          confidence: "high",
          location: "untracked",
          secret_group: 1,
        },
      ],
    };
    const input = allCleanInput({ secrets });
    for (const text of [formatFullHealthReport(input), formatManviHealthReport(input)]) {
      expect(text).toContain("## Working-tree secrets");
      expect(text).toContain("config/.env.local:12");
      expect(text).toContain("AWS Access Key (aws-access-key)");
      expect(text).toContain("high confidence");
      expect(text).not.toContain("Every scan completed with no findings.");
      expect(text).not.toContain("All checked health domains completed with no findings.");
      expect(text).not.toContain("No issues, vulnerabilities or outdated packages were reported.");
    }
  });

  it("suppresses all-clear when terminal incidents are recorded or failed to load", () => {
    const withIncident = allCleanInput({
      terminalIncidents: {
        loaded: true,
        loadError: null,
        incidents: [
          {
            id: "inc-1",
            signal: "Terminated: 15",
            at_ms: Date.UTC(2026, 4, 1, 12, 0, 0),
            session_ids: ["s1", "s2"],
            sender: { pid: 89829, name: "pkill" },
            sender_note: "matched launchd audit record",
          },
        ],
      },
    });
    const full = formatFullHealthReport(withIncident);
    expect(full).toContain("## Terminal incidents");
    expect(full).toContain("2 session(s) ended by Terminated: 15");
    expect(full).toContain("pkill[89829]");
    expect(full).not.toContain("Every scan completed with no findings.");
    expect(full).not.toContain("All checked health domains completed with no findings.");

    const manvi = formatManviHealthReport(withIncident);
    expect(manvi).toContain("Host & terminal status: host load normal (sensor live); 1 terminal incident(s) recorded.");
    expect(manvi).not.toContain("Every scan completed with no findings.");
    expect(manvi).not.toContain("All checked health domains completed with no findings.");

    const withError = allCleanInput({
      terminalIncidents: {
        loaded: true,
        loadError: "Couldn't read terminal incidents. IPC timeout",
        incidents: [],
      },
    });
    const fullErr = formatFullHealthReport(withError);
    expect(fullErr).toContain("Error: Couldn't read terminal incidents. IPC timeout");
    expect(fullErr).not.toContain("All checked health domains completed with no findings.");

    const manviErr = formatManviHealthReport(withError);
    expect(manviErr).toContain("terminal incidents unavailable (Couldn't read terminal incidents. IPC timeout)");
    expect(manviErr).not.toContain("All checked health domains completed with no findings.");
  });

  it("suppresses all-clear when host load has pressure, refusal, or sensor/process failures", () => {
    const busyHost = cleanHostLoad({
      sensor: {
        state: "fresh",
        level: "critical",
        age_ms: 400,
        enabled: true,
        reason: "kernel pressure critical",
      },
      governor: {
        ...cleanHostLoad().governor,
        verdict: {
          admit: false,
          shed: { background: true, reactive: true, cause: "memory_pressure" },
          reason: "pressure",
          tier: "severe",
          binding: "memory_pressure",
          sensor: "fresh",
          age_ms: 400,
          message: "memory pressure is critical",
          warnings: [],
        },
        refusing_for_s: 120,
      },
      problems: ["swap nearly exhausted"],
    });
    const input = allCleanInput({ hostLoad: busyHost });
    const full = formatFullHealthReport(input);
    expect(full).toContain("Memory pressure: critical · sensor: live");
    expect(full).toContain("Agent launches are refused");
    expect(full).toContain("- Problem: swap nearly exhausted");
    expect(full).not.toContain("Every scan completed with no findings.");
    expect(full).not.toContain("All checked health domains completed with no findings.");

    const manvi = formatManviHealthReport(input);
    expect(manvi).toContain("Host & terminal status: host load critical (launches refused: memory pressure is critical; 1 host problem(s)); 0 terminal incidents.");
    expect(manvi).not.toContain("Process start-up time:");
    expect(manvi).not.toContain("Memguard:");
    expect(manvi).not.toContain("Every scan completed with no findings.");
    expect(manvi).not.toContain("All checked health domains completed with no findings.");
  });

  it("sanitizes untrusted paths, rules, errors, and sender labels through safeText", () => {
    const input = allCleanInput({
      repoPath: "/work/repo\n# Injected",
      secrets: {
        ...cleanSecrets(),
        findings_total: 1,
        findings: [
          {
            rule_id: "rule\nid",
            rule_name: "Bad\rRule",
            path: "dir/file\n## Fake.ts",
            line: 7,
            confidence: "high",
            location: "tracked",
            secret_group: 1,
          },
        ],
      },
      terminalIncidents: {
        loaded: true,
        loadError: "boom\n## FakeError",
        incidents: [
          {
            id: "inc-2",
            signal: "SIGKILL\n9",
            at_ms: Date.UTC(2026, 4, 1, 12, 0, 0),
            session_ids: ["s1"],
            sender: { pid: 123, name: "evil\nproc" },
            sender_note: "note\nline",
          },
        ],
      },
      hostLoad: cleanHostLoad({
        sensor: {
          state: "fresh",
          level: "warn",
          age_ms: 500,
          enabled: true,
          reason: "reason\ninjected",
        },
        problems: ["problem\ninjected"],
      }),
    });

    const full = formatFullHealthReport(input);
    expect(full).not.toContain("\n# Injected");
    expect(full).not.toContain("\n## Fake.ts");
    expect(full).not.toContain("\n## FakeError");
    expect(full).toContain("/work/repo\\n# Injected");
    expect(full).toContain("evil\\nproc[123]");
    expect(full).toContain("problem\\ninjected");
  });

  it("keeps Fix dependencies coding-agent payload strictly dependency-scoped and under AGENT_PROMPT_MAX_BYTES", () => {
    const depsText = formatHealthReport(cleanDepsReport(), "/work/repo");
    const prompt = healthAgentPrompt("deps", "/work/repo", depsText, null);
    expect(new TextEncoder().encode(prompt).byteLength).toBeLessThanOrEqual(AGENT_PROMPT_MAX_BYTES);
    expect(prompt).toContain("# Dependency health report");
    expect(prompt).not.toContain("## Working-tree secrets");
    expect(prompt).not.toContain("## Terminal incidents");
    expect(prompt).not.toContain("## Host load");
  });
});
