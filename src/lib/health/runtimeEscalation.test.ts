import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RuntimeEscalationBanner from "../components/health/RuntimeEscalationBanner.svelte";
import { buildRuntimeEscalation } from "./runtimeEscalation";
import { summarizeHealth, type HealthSummaryInput } from "./summary";
import { resetHostReliefActionForTests, type ReliefOutcome } from "./hostRelief";
import { resetTerminalIncidentsForTests, setTerminalIncidentsForTest } from "./terminalIncidents";
import type { SessionLedgerOffer } from "../terminal/sessionLedger";
import type { TerminalIncident } from "../terminal/incident";
import { hostLoadStatusFixture } from "../../../harness/hostLoadFixture";

afterEach(() => {
  resetHostReliefActionForTests();
  resetTerminalIncidentsForTests();
});

function cleanInput(overrides: Partial<HealthSummaryInput> = {}): HealthSummaryInput {
  return {
    report: {
      node_version: "22.0.0",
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
    },
    dependabot: {
      available: true,
      cli_present: true,
      is_github_remote: true,
      slug: "owner/repo",
      alerts: [],
      truncated: false,
    },
    codeScanning: {
      available: true,
      cli_present: true,
      is_github_remote: true,
      slug: "owner/repo",
      alerts: [],
      truncated: false,
    },
    codegraph: {
      available: true,
      db_path: "/fixture/devmap.sqlite",
      total_files: 10,
      total_symbols: 20,
      total_edges: 30,
    },
    deadCode: {
      available: true,
      reason: null,
      total: 0,
      shown: 0,
      truncated: false,
      walkIncomplete: null,
    },
    secrets: {
      ok: true,
      error: null,
      diagnostic: null,
      kingfisher_present: true,
      kingfisher_version: "2.7.0",
      kingfisher_version_rejected: false,
      nested_repos_scanned: true,
      excluded_paths: [],
      completeness: "complete",
      findings: [],
      findings_total: 0,
      findings_unreadable: 0,
      findings_truncated: false,
      git_status_known: true,
      max_file_size_mb: 256,
      scanned_at_ms: 1_000_000,
      duration_ms: 10,
      engine: "dc-redact 0.2.5",
      second_opinion: {
        state: "ran",
        completeness: "complete",
        version: "2.7.0",
        findings_total: 0,
        confirmed: 0,
        added: 0,
      },
      skipped_total: 0,
      skipped: [],
    },
    terminalIncidents: {
      incidents: [],
      ledgerOffers: [],
      ledgerUnreconciled: false,
      loadError: null,
      ledgerError: null,
      loaded: true,
    },
    hostLoad: {
      status: hostLoadStatusFixture(),
      relief: { state: "absent" },
      steward: null,
    },
    ...overrides,
  };
}

const sampleOffer = (over: Partial<SessionLedgerOffer> = {}): SessionLedgerOffer => ({
  row_id: "row-1",
  terminal_id: "term-1",
  launcher: "claude",
  native_id: "native-1",
  repo_path: "/work/repo",
  start_dir: null,
  cwd: "/work/repo",
  mode: "edit",
  started_at: 1000,
  ended_at: 2000,
  end_state: "exited_signal",
  signal: "SIGKILL",
  resumable: true,
  reason: null,
  last_error: null,
  ...over,
});

const sampleIncident = (over: Partial<TerminalIncident> = {}): TerminalIncident => ({
  id: "inc-1",
  signal: "SIGKILL",
  at_ms: 1_000_000,
  session_ids: ["t1", "t2"],
  sender: null,
  sender_note: "unknown",
  ...over,
});

const pausedRelief = (): ReliefOutcome => ({
  state: "fresh",
  status: {
    version: 1,
    written_at_ms: 1_000_000,
    writer_pid: 321,
    writer_start_us: 100,
    mode: "act",
    rung: "freeze",
    binding: "memory_pressure",
    slowed: 0,
    would_slow: 0,
    frozen: [
      {
        pid: 4242,
        start_us: 7,
        agent_root_pid: 4000,
        terminal_session_id: "term-4000",
        repo_path: "/work/repo",
        command: "cargo test --workspace",
        footprint_bytes: 4 * 1024 ** 3,
        since_ms: 900_000,
        advised_only: false,
      },
    ],
    last_action: null,
    failures: [],
    cap_hits: 0,
  },
});

describe("RuntimeEscalationBanner", () => {
  it("renders nothing when both runtime facets are calm", () => {
    const input = cleanInput();
    const summary = summarizeHealth(input);
    const model = buildRuntimeEscalation({
      summary,
      incidents: [],
      ledgerOffers: [],
      hostLoad: input.hostLoad!.status,
      relief: input.hostLoad!.relief,
      steward: null,
    });
    expect(model).toBeNull();
    const { body } = render(RuntimeEscalationBanner, {
      props: {
        summary,
        incidents: [],
        ledgerOffers: [],
        hostLoad: input.hostLoad!.status,
        relief: input.hostLoad!.relief,
        steward: null,
      },
    });
    expect(body).not.toContain("runtime-escalation-banner");
  });

  it("renders Resume all and Inspect Host load when memory protection paused a build", () => {
    const relief = pausedRelief();
    const input = cleanInput({
      hostLoad: { status: hostLoadStatusFixture(), relief, steward: null },
    });
    const summary = summarizeHealth(input);
    expect(summary.clearClaimable).toBe(false);

    const { body } = render(RuntimeEscalationBanner, {
      props: {
        summary,
        incidents: [],
        ledgerOffers: [],
        hostLoad: input.hostLoad!.status,
        relief,
        steward: null,
      },
    });
    expect(body).toContain('data-testid="runtime-escalation-banner"');
    expect(body).toContain("Memory protection paused 1 build");
    expect(body).toContain("1 paused");
    expect(body).toContain('data-testid="runtime-escalation-resume-all"');
    expect(body).toContain("Resume all");
    expect(body).toContain("Inspect Host load");
  });

  it("renders Reopen all and Jump to Terminal incidents when externally killed sessions have reopenable offers", () => {
    const incidents = [sampleIncident()];
    const ledgerOffers = [sampleOffer(), sampleOffer({ row_id: "row-2", native_id: "native-2" })];
    const input = cleanInput({
      terminalIncidents: {
        incidents,
        ledgerOffers,
        loaded: true,
      },
    });
    const summary = summarizeHealth(input);
    expect(summary.clearClaimable).toBe(false);

    const { body } = render(RuntimeEscalationBanner, {
      props: {
        summary,
        incidents,
        ledgerOffers,
        hostLoad: input.hostLoad!.status,
        relief: { state: "absent" },
        steward: null,
      },
    });
    expect(body).toContain('data-testid="runtime-escalation-banner"');
    expect(body).toContain("2 terminal sessions killed outside Waylode");
    expect(body).toContain("2 reopenable");
    expect(body).toContain('data-testid="runtime-escalation-reopen-all"');
    expect(body).toContain("Reopen all");
    expect(body).toContain("Jump to Terminal incidents");
  });

  it("reflects shared reopenAll error state from terminalIncidentsStore", () => {
    const ledgerOffers = [sampleOffer()];
    setTerminalIncidentsForTest({
      loaded: true,
      reopenAllError: "Couldn't reopen 1 session.",
    });
    const input = cleanInput({
      terminalIncidents: {
        incidents: [],
        ledgerOffers,
        loaded: true,
      },
    });
    const summary = summarizeHealth(input);
    const { body } = render(RuntimeEscalationBanner, {
      props: {
        summary,
        incidents: [],
        ledgerOffers,
        hostLoad: input.hostLoad!.status,
        relief: { state: "absent" },
        steward: null,
      },
    });
    expect(body).toContain('data-testid="runtime-escalation-error"');
    expect(body).toContain("Couldn't reopen 1 session.");
  });
});
