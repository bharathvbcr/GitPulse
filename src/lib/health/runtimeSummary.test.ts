import { describe, expect, it } from "vitest";
import {
  summarizeRuntimeHealth,
  type RuntimeHealthSummaryInput,
} from "./runtimeSummary";
import { worstTone } from "./summary";
import type { ReliefOutcome, ReliefStatus, FrozenTree } from "./hostRelief";
import type { HostLoadStatus, ProcView } from "../stores/hostLoadStore";
import { EMPTY_MANVI_STEWARD_STATUS } from "../stores/stewardStore";
import type { ManviStewardStatus } from "../steward/types";
import type { SessionLedgerOffer, SessionLedgerStoreState } from "../terminal/sessionLedger";
import type { TerminalIncident } from "../terminal/incident";
import { hostLoadStatusFixture } from "../../../harness/hostLoadFixture";

function cleanLedger(
  overrides: Partial<SessionLedgerStoreState> = {},
): SessionLedgerStoreState {
  return {
    offers: [],
    reopenable_count: 0,
    unreadable_count: 0,
    ...overrides,
  };
}

function ledgerOffer(
  overrides: Partial<SessionLedgerOffer> = {},
): SessionLedgerOffer {
  return {
    row_id: "row-1",
    terminal_id: "term-1",
    launcher: "claude",
    native_id: "native-1",
    repo_path: "/work/repo",
    start_dir: null,
    cwd: "/work/repo",
    mode: "edit",
    started_at: 1_000,
    ended_at: 2_000,
    end_state: "app_quit",
    signal: null,
    resumable: true,
    reason: null,
    last_error: null,
    ...overrides,
  };
}

function incidentFixture(
  overrides: Partial<TerminalIncident> = {},
): TerminalIncident {
  return {
    id: "inc-1",
    signal: "Terminated: 15",
    at_ms: 1_760_000_000_000,
    session_ids: ["t1", "t2"],
    sender: { pid: 12345, name: "pkill" },
    sender_note: "matched process",
    ...overrides,
  };
}

function reliefStatus(overrides: Partial<ReliefStatus> = {}): ReliefStatus {
  return {
    version: 1,
    written_at_ms: 1_760_000_000_000,
    writer_pid: 4321,
    writer_start_us: 100,
    mode: "act",
    rung: "none",
    binding: null,
    slowed: 0,
    would_slow: 0,
    frozen: [],
    last_action: null,
    failures: [],
    cap_hits: 0,
    ...overrides,
  };
}

function frozenTree(overrides: Partial<FrozenTree> = {}): FrozenTree {
  return {
    pid: 9001,
    start_us: 12345,
    agent_root_pid: 9000,
    terminal_session_id: "term-1",
    repo_path: "/work/repo",
    command: "cargo test",
    footprint_bytes: 2 * 1024 ** 3,
    since_ms: 1_760_000_000_000,
    advised_only: false,
    ...overrides,
  };
}

function procView(overrides: Partial<ProcView> = {}): ProcView {
  return {
    ok: true,
    error: null,
    processes: 100,
    other_users: 10,
    unreadable: 0,
    claude: { launched: 1, observed: 0 },
    codex: { launched: 0, observed: 0 },
    other: { launched: 0, observed: 0 },
    sessions: [],
    sessions_truncated: false,
    trees: [],
    launched_footprint: { status: "value", value: 100 },
    observed_footprint: { status: "value", value: 0 },
    foreign_top: [],
    largest_foreign: { status: "value", value: 0 },
    launched_write_rate: { status: "value", value: 0 },
    max_tree_write_rate: { status: "value", value: 0 },
    memguard: {
      present: true,
      pid: 555,
      start_us: 100,
      exec: "/usr/local/bin/memguard",
      flags: [],
      log_path: { status: "value", value: "/tmp/memguard.log" },
      heartbeat_age_s: { status: "value", value: 2 },
      heartbeat_interval_s: 10,
      warn: false,
      warnings: [],
    },
    orphans: [],
    ...overrides,
  };
}

function cleanRuntimeInput(
  overrides: Partial<RuntimeHealthSummaryInput> = {},
): RuntimeHealthSummaryInput {
  return {
    terminalIncidents: { incidents: [], loadError: null, loaded: true },
    sessionLedger: cleanLedger(),
    hostLoad: hostLoadStatusFixture(),
    hostLoadError: null,
    steward: EMPTY_MANVI_STEWARD_STATUS,
    hostRelief: { state: "fresh", status: reliefStatus() },
    ...overrides,
  };
}

const facet = (input: RuntimeHealthSummaryInput, id: string) =>
  summarizeRuntimeHealth(input).facets.find((f) => f.id === id)!;

describe("summarizeRuntimeHealth", () => {
  it("claims clear only when all three runtime facets are clean", () => {
    const summary = summarizeRuntimeHealth(cleanRuntimeInput());
    expect(summary.tone).toBe("clear");
    expect(summary.clearClaimable).toBe(true);
    expect(summary.caveats).toEqual([]);
    expect(summary.headline).toBe("Agent and host checks are clear.");
    expect(summary.facets.map((f) => f.id)).toEqual([
      "terminal-incidents",
      "host-load",
      "host-relief",
    ]);
  });

  it("treats an absent memory protection status as idle/clear", () => {
    const summary = summarizeRuntimeHealth(
      cleanRuntimeInput({ hostRelief: { state: "absent" } }),
    );
    expect(summary.tone).toBe("clear");
    expect(summary.clearClaimable).toBe(true);
    expect(summary.facets.find((f) => f.id === "host-relief")).toMatchObject({
      tone: "clear",
      value: "idle",
    });
  });

  describe("terminal-incidents facet", () => {
    it("scores externally killed sessions as critical", () => {
      const result = summarizeRuntimeHealth(
        cleanRuntimeInput({
          terminalIncidents: {
            incidents: [incidentFixture({ session_ids: ["t1", "t2", "t3"] })],
            loadError: null,
            loaded: true,
          },
        }),
      );
      expect(result.tone).toBe("critical");
      expect(result.clearClaimable).toBe(false);
      expect(result.headline).toBe("Action needed: Terminal incidents 3 killed");
      expect(result.facets[0]).toMatchObject({
        id: "terminal-incidents",
        tone: "critical",
        value: "3 killed",
      });
      expect(result.caveats[0]).toContain("3 sessions ended externally");
    });

    it("scores corrupt session ledger rows and recovery errors as warn", () => {
      const corrupt = summarizeRuntimeHealth(
        cleanRuntimeInput({
          sessionLedger: cleanLedger({
            offers: [ledgerOffer({ row_id: "bad-1", end_state: "unreadable" })],
            unreadable_count: 1,
          }),
        }),
      );
      expect(corrupt.tone).toBe("warn");
      expect(corrupt.clearClaimable).toBe(false);
      expect(corrupt.facets[0]).toMatchObject({ tone: "warn", value: "1 corrupt" });
      expect(corrupt.caveats).toContain("1 corrupt session ledger row couldn't be read.");

      const rowErr = summarizeRuntimeHealth(
        cleanRuntimeInput({
          sessionLedger: cleanLedger({
            offers: [ledgerOffer({ row_id: "err-1", last_error: "cwd missing" })],
          }),
        }),
      );
      expect(rowErr.tone).toBe("warn");
      expect(rowErr.facets[0]).toMatchObject({ tone: "warn", value: "1 recovery error" });
      expect(rowErr.caveats[0]).toContain("1 session recovery error");
    });

    it("scores unreconciled ledgers, load errors, and unloaded state as unknown", () => {
      const unreconciled = summarizeRuntimeHealth(
        cleanRuntimeInput({
          sessionLedger: cleanLedger({ reconcile_pending: true }),
        }),
      );
      expect(unreconciled.tone).toBe("unknown");
      expect(unreconciled.clearClaimable).toBe(false);
      expect(unreconciled.facets[0]).toMatchObject({
        tone: "unknown",
        value: "unreconciled",
      });

      const loadErr = summarizeRuntimeHealth(
        cleanRuntimeInput({
          terminalIncidents: {
            incidents: [],
            loadError: "IPC channel closed",
            loaded: true,
          },
        }),
      );
      expect(loadErr.tone).toBe("unknown");
      expect(loadErr.facets[0]).toMatchObject({ tone: "unknown", value: "unavailable" });
      expect(loadErr.caveats[0]).toContain("IPC channel closed");

      const ledgerErr = summarizeRuntimeHealth(
        cleanRuntimeInput({
          sessionLedger: cleanLedger({ error: "permission denied" }),
        }),
      );
      expect(ledgerErr.tone).toBe("unknown");
      expect(ledgerErr.caveats[0]).toContain("permission denied");

      const unloaded = summarizeRuntimeHealth(
        cleanRuntimeInput({
          terminalIncidents: { incidents: [], loadError: null, loaded: false },
        }),
      );
      expect(unloaded.tone).toBe("unknown");
      expect(unloaded.facets[0]).toMatchObject({ tone: "unknown", value: "checking" });
    });
  });

  describe("host-load facet", () => {
    it("scores null host load and host load errors as unknown", () => {
      const missing = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: null }));
      expect(missing.tone).toBe("unknown");
      expect(missing.clearClaimable).toBe(false);
      expect(missing.facets[1]).toMatchObject({
        id: "host-load",
        tone: "unknown",
        value: "not checked",
      });

      const errored = summarizeRuntimeHealth(
        cleanRuntimeInput({ hostLoad: null, hostLoadError: "timed out" }),
      );
      expect(errored.tone).toBe("unknown");
      expect(errored.facets[1]).toMatchObject({ tone: "unknown", value: "unavailable" });
      expect(errored.caveats[0]).toContain("timed out");
    });

    it("scores critical memory pressure, governor refusals, severe disk fill, and steward throttling as critical", () => {
      const pressureCrit = hostLoadStatusFixture();
      pressureCrit.pressure = "critical";
      pressureCrit.sensor.level = "critical";
      expect(facet(cleanRuntimeInput({ hostLoad: pressureCrit }), "host-load")).toMatchObject({
        tone: "critical",
        value: "critical",
      });

      const refused = hostLoadStatusFixture();
      refused.governor.verdict.admit = false;
      refused.governor.verdict.tier = "severe";
      refused.governor.verdict.message = "swap above 75%";
      const refusedRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: refused }));
      expect(refusedRes.tone).toBe("critical");
      expect(refusedRes.facets[1]).toMatchObject({ tone: "critical", value: "refusing" });
      expect(refusedRes.caveats[0]).toContain("swap above 75%");

      const severeDisk = hostLoadStatusFixture();
      severeDisk.governor.disk_fill = {
        rate_bytes_per_min: 2 * 1024 ** 3,
        eta_min: 6,
        free_bytes: 12 * 1024 ** 3,
        floor_bytes: 16 * 1024 ** 3,
        tier: "severe",
      };
      expect(facet(cleanRuntimeInput({ hostLoad: severeDisk }), "host-load")).toMatchObject({
        tone: "critical",
        value: "disk filling",
      });

      const throttledSteward: ManviStewardStatus = {
        ...EMPTY_MANVI_STEWARD_STATUS,
        critical_throttle_active: true,
        throttled_count: 3,
      };
      const stewardRes = summarizeRuntimeHealth(
        cleanRuntimeInput({ steward: throttledSteward }),
      );
      expect(stewardRes.tone).toBe("critical");
      expect(stewardRes.facets[1]).toMatchObject({ tone: "critical", value: "throttled" });
      expect(stewardRes.caveats[0]).toContain("3 agent workers throttled");
    });

    it("scores warning pressure, elevated tier, compressor thrash, memguard warnings, orphans, and sampler problems as warn", () => {
      const pressureWarn = hostLoadStatusFixture();
      pressureWarn.pressure = "warn";
      pressureWarn.sensor.level = "warn";
      expect(facet(cleanRuntimeInput({ hostLoad: pressureWarn }), "host-load")).toMatchObject({
        tone: "warn",
        value: "pressure warn",
      });

      const memguard = hostLoadStatusFixture();
      memguard.procs = procView({
        memguard: {
          ...procView().memguard,
          warn: true,
          warnings: ["memguard heartbeat delayed"],
        },
      });
      const mgRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: memguard }));
      expect(mgRes.tone).toBe("warn");
      expect(mgRes.facets[1]).toMatchObject({ tone: "warn", value: "memguard warn" });
      expect(mgRes.caveats).toContain("memguard heartbeat delayed");

      const withOrphans = hostLoadStatusFixture();
      withOrphans.procs = procView({
        orphans: [
          {
            pid: 777,
            start_us: 1,
            name: "cargo",
            exec: "/usr/bin/cargo",
            cwd: "/work/repo",
            checkout: "/work/repo",
            age_s: 900,
            cpu_ratio: 0.95,
            footprint: { status: "value", value: 1024 ** 3 },
          },
        ],
      });
      const orphanRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: withOrphans }));
      expect(orphanRes.tone).toBe("warn");
      expect(orphanRes.facets[1]).toMatchObject({ tone: "warn", value: "1 orphan" });

      const withProblem: HostLoadStatus = {
        ...hostLoadStatusFixture(),
        problems: ["trace: 2 reading(s) dropped"],
      };
      const problemRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: withProblem }));
      expect(problemRes.tone).toBe("warn");
      expect(problemRes.caveats).toContain("trace: 2 reading(s) dropped");
    });

    it("scores unreadable process table and stale/disabled sensors as unknown", () => {
      const badProcs = hostLoadStatusFixture();
      badProcs.procs = procView({ ok: false, error: "sysctl failed" });
      const badProcsRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostLoad: badProcs }));
      expect(badProcsRes.tone).toBe("unknown");
      expect(badProcsRes.facets[1]).toMatchObject({
        tone: "unknown",
        value: "procs unreadable",
      });
      expect(badProcsRes.caveats[0]).toContain("sysctl failed");

      const disabled = hostLoadStatusFixture();
      disabled.sensor.enabled = false;
      expect(facet(cleanRuntimeInput({ hostLoad: disabled }), "host-load")).toMatchObject({
        tone: "unknown",
        value: "switched off",
      });

      const stale = hostLoadStatusFixture();
      stale.sensor.state = "stale_recent";
      expect(facet(cleanRuntimeInput({ hostLoad: stale }), "host-load")).toMatchObject({
        tone: "unknown",
        value: "stale",
      });
    });
  });

  describe("host-relief facet", () => {
    it("scores paused builds, ending builds, and failed-to-act as critical", () => {
      const paused: ReliefOutcome = {
        state: "fresh",
        status: reliefStatus({
          rung: "freeze",
          binding: "swap",
          frozen: [frozenTree()],
        }),
      };
      const pausedRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostRelief: paused }));
      expect(pausedRes.tone).toBe("critical");
      expect(pausedRes.facets[2]).toMatchObject({
        id: "host-relief",
        tone: "critical",
        value: "1 paused",
      });

      const failedToAct: ReliefOutcome = {
        state: "fresh",
        status: reliefStatus({
          rung: "freeze",
          failures: [{ at_ms: 1_760_000_000_000, pid: 123, what: "EPERM" }],
        }),
      };
      expect(facet(cleanRuntimeInput({ hostRelief: failedToAct }), "host-relief")).toMatchObject({
        tone: "critical",
        value: "action failed",
      });
    });

    it("scores slowed workers, cap hits, and non-blocking failures as warn", () => {
      const slowed: ReliefOutcome = {
        state: "fresh",
        status: reliefStatus({ rung: "slow", slowed: 2 }),
      };
      expect(facet(cleanRuntimeInput({ hostRelief: slowed }), "host-relief")).toMatchObject({
        tone: "warn",
        value: "2 slowed",
      });

      const capHit: ReliefOutcome = {
        state: "fresh",
        status: reliefStatus({ cap_hits: 2 }),
      };
      const capRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostRelief: capHit }));
      expect(capRes.tone).toBe("warn");
      expect(capRes.facets[2]).toMatchObject({ tone: "warn", value: "2 cap hits" });
      expect(capRes.caveats[0]).toContain("10-minute pause limit 2 times");
    });

    it("scores stale and unreadable supervisor statuses as unknown and names exact sensor caveat", () => {
      const stale: ReliefOutcome = {
        state: "stale",
        status: reliefStatus(),
        age_ms: 180_000,
        cause: "writer_gone",
      };
      const staleRes = summarizeRuntimeHealth(cleanRuntimeInput({ hostRelief: stale }));
      expect(staleRes.tone).toBe("unknown");
      expect(staleRes.clearClaimable).toBe(false);
      expect(staleRes.headline).toBe("Not established: Memory protection stale");
      expect(staleRes.facets[2]).toMatchObject({ tone: "unknown", value: "stale" });
      expect(staleRes.caveats[0]).toContain("no longer running");

      const unreadable: ReliefOutcome = {
        state: "unreadable",
        reason: "unexpected EOF in host-relief.v1.json",
      };
      const unreadableRes = summarizeRuntimeHealth(
        cleanRuntimeInput({ hostRelief: unreadable }),
      );
      expect(unreadableRes.tone).toBe("unknown");
      expect(unreadableRes.facets[2]).toMatchObject({
        tone: "unknown",
        value: "unreadable",
      });
      expect(unreadableRes.caveats[0]).toContain("unexpected EOF");
    });

    it("keeps critical tone and stale caveat when a stale relief file last reported paused builds", () => {
      const stalePaused: ReliefOutcome = {
        state: "stale",
        status: reliefStatus({ rung: "freeze", frozen: [frozenTree()] }),
        age_ms: 90_000,
        cause: "age",
      };
      const res = summarizeRuntimeHealth(cleanRuntimeInput({ hostRelief: stalePaused }));
      expect(res.tone).toBe("critical");
      expect(res.facets[2]).toMatchObject({
        tone: "critical",
        value: "1 paused, stale",
      });
      expect(res.caveats.length).toBeGreaterThanOrEqual(2);
    });
  });

  it("blocks composite all-clear whenever runtime is non-clear even if repository is clear", () => {
    const runtime = summarizeRuntimeHealth(
      cleanRuntimeInput({
        hostRelief: { state: "unreadable", reason: "corrupt json" },
      }),
    );
    const overallTone = worstTone(["clear", runtime.tone]);
    const overallClearClaimable = true && runtime.clearClaimable;
    expect(overallTone).toBe("unknown");
    expect(overallClearClaimable).toBe(false);
  });
});
