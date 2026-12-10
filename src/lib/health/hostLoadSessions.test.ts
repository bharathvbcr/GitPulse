import { describe, expect, it } from "vitest";
import {
  hostLoadStatusFixture,
  idleReportFixture,
  leaseStatusFixture,
  previousBootFixture,
  procViewFixture,
} from "../../../harness/hostLoadFixture";
import type { IdleSession, LaunchedTree, Reading } from "../stores/hostLoadStore";
import type { ReliefOutcome } from "./hostRelief";
import {
  computeHostLoadIndicators,
  countParkableSessions,
  governorBadge,
  mergeHostLoadSessions,
} from "./hostLoadSessions";

const val = <T>(v: T): Reading<T> => ({ status: "value", value: v });

function idleSessionFixture(overrides: Partial<IdleSession> = {}): IdleSession {
  return {
    terminal_session: "term-1",
    kind: "claude",
    pid: 1201,
    start_us: 1_760_000_000_001_201,
    cwd: "/Users/fixture/code/alpha",
    footprint: val(600 << 20),
    activity: { state: "idle", since_ms: 4_000_000, why: "terminal quiet" },
    park_blocked: null,
    ...overrides,
  };
}

function treeFixture(overrides: Partial<LaunchedTree> = {}): LaunchedTree {
  return {
    tree: "session:term-1",
    run_id: null,
    session_id: "term-1",
    members: 7,
    unreadable_members: 1,
    footprint: val(900 << 20),
    write_rate: val(4 * 2 ** 20),
    cpu_rate: val(0),
    ...overrides,
  };
}

describe("mergeHostLoadSessions", () => {
  it("merges procs.sessions, idle.sessions (by pid:start_us), and procs.trees (by session.tree)", () => {
    const procs = procViewFixture([val(2 * 2 ** 20), val(0), val(0)]);
    procs.trees = [
      treeFixture({ tree: "session:term-1", members: 7, unreadable_members: 1 }),
      treeFixture({ tree: "run:orphan-tree", run_id: "run-9", session_id: null, members: 2, unreadable_members: 0 }),
    ];
    const idle = {
      ...idleReportFixture(),
      idle: 1,
      sessions: [
        idleSessionFixture({ pid: 1201, start_us: procs.sessions[0].start_us }),
        // A session that only exists in idle.sessions (e.g. truncated in procs)
        idleSessionFixture({
          pid: 9999,
          start_us: 1_760_000_000_009_999,
          terminal_session: "term-9",
          cwd: "/Users/fixture/code/idle-only",
        }),
      ],
    };

    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions).toHaveLength(4);
    expect(merged.unmatchedTrees).toHaveLength(1);
    expect(merged.unmatchedTrees[0].tree).toBe("run:orphan-tree");

    // Row 0: merged from all three sources
    const first = merged.sessions[0];
    expect(first.key).toBe(`1201:${procs.sessions[0].start_us}`);
    expect(first.startedBy).toBe("Waylode terminal");
    expect(first.members).toBe(7);
    expect(first.unreadableMembers).toBe(1);
    expect(first.tree?.tree).toBe("session:term-1");
    expect(first.idle?.terminal_session).toBe("term-1");
    expect(first.canPark).toBe(true);
    expect(first.writeRate).toEqual(val(2 * 2 ** 20));

    // Row 1: procs.sessions only
    const second = merged.sessions[1];
    expect(second.startedBy).toBe("elsewhere");
    expect(second.tree).toBeNull();
    expect(second.idle).toBeNull();
    expect(second.canPark).toBe(false);

    // Row 3: idle-only session is preserved so Park remains available
    const idleOnly = merged.sessions[3];
    expect(idleOnly.pid).toBe(9999);
    expect(idleOnly.startedBy).toBe("Waylode terminal");
    expect(idleOnly.writeRate).toBeNull();
    expect(idleOnly.canPark).toBe(true);
  });

  it("returns idle sessions even when procs is null (reader instance)", () => {
    const idle = {
      ...idleReportFixture(),
      idle: 1,
      sessions: [idleSessionFixture()],
    };
    const merged = mergeHostLoadSessions(null, idle);
    expect(merged.sessions).toHaveLength(1);
    expect(merged.sessions[0].canPark).toBe(true);
    expect(merged.unmatchedTrees).toEqual([]);
  });

  it("does not join sessions with the same pid but different start_us", () => {
    const procs = procViewFixture([val(0), val(0), val(0)]);
    const idle = {
      ...idleReportFixture(),
      idle: 1,
      sessions: [idleSessionFixture({ pid: 1201, start_us: 999 })],
    };
    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions).toHaveLength(4);
    expect(merged.sessions[0].idle).toBeNull();
    expect(merged.sessions[3].key).toBe("1201:999");
  });
});

describe("computeHostLoadIndicators", () => {
  it("reports zero warnings on a calm host", () => {
    const indicators = computeHostLoadIndicators({
      status: hostLoadStatusFixture(),
      leases: leaseStatusFixture(),
      leasesError: false,
      idle: idleReportFixture(),
      relief: { state: "absent" },
      steward: { critical_throttle_active: false },
    });
    expect(indicators.paused).toBe(0);
    expect(indicators.orphans).toBe(0);
    expect(indicators.idleCount).toBe(0);
    expect(indicators.parkableIdle).toBe(0);
    expect(indicators.warnings).toBe(0);
    expect(indicators.tabWarnings).toEqual({ controls: 0, sessions: 0, diagnostics: 0 });
  });

  it("flags each inactive tab when its respective warnings exist", () => {
    const status = hostLoadStatusFixture();
    status.procs = procViewFixture([val(0), val(0), val(0)]);
    status.procs.memguard.warn = true;
    status.procs.memguard.warnings = ["memguard heartbeat is stale"];
    status.procs.orphans = [
      {
        pid: 4444,
        start_us: 100,
        name: "cargo",
        exec: "/usr/bin/cargo",
        cwd: "/tmp/repo",
        checkout: "/tmp/repo",
        age_s: 600,
        cpu_ratio: 0.95,
        footprint: val(200 << 20),
      },
    ];
    status.problems = ["trace: 2 reading(s) dropped"];
    status.previous_boot = previousBootFixture(3);

    const leases = { ...leaseStatusFixture(), error: "permission denied", misses: 2 };
    const idle = {
      ...idleReportFixture(),
      idle: 1,
      sessions: [idleSessionFixture()],
    };
    const relief: ReliefOutcome = {
      state: "fresh",
      status: {
        version: 1,
        written_at_ms: 1000,
        writer_pid: 1,
        writer_start_us: 1,
        mode: "act",
        rung: "freeze",
        binding: "swap",
        slowed: 0,
        would_slow: 0,
        frozen: [
          {
            pid: 5555,
            start_us: 200,
            agent_root_pid: 1201,
            terminal_session_id: "term-1",
            repo_path: "/tmp/repo",
            command: "cargo test",
            footprint_bytes: 500 << 20,
            since_ms: 900,
            advised_only: false,
          },
        ],
        last_action: null,
        failures: [],
        cap_hits: 0,
      },
    };

    const indicators = computeHostLoadIndicators({
      status,
      leases,
      leasesError: false,
      idle,
      relief,
      steward: { critical_throttle_active: true },
    });

    expect(countParkableSessions(idle)).toBe(1);
    expect(indicators.paused).toBe(1);
    expect(indicators.orphans).toBe(1);
    expect(indicators.idleCount).toBe(1);
    expect(indicators.parkableIdle).toBe(1);
    expect(indicators.tabWarnings.controls).toBeGreaterThan(0);
    expect(indicators.tabWarnings.sessions).toBe(1);
    expect(indicators.tabWarnings.diagnostics).toBeGreaterThanOrEqual(4);
    expect(indicators.warnings).toBeGreaterThan(0);
  });
});

describe("governorBadge", () => {
  it("maps governor verdicts to compact tone and label", () => {
    const clear = hostLoadStatusFixture();
    expect(governorBadge(clear)).toEqual({ label: "Governor: clear", tone: "ok" });

    const refusing = hostLoadStatusFixture();
    refusing.governor.verdict.admit = false;
    expect(governorBadge(refusing)).toEqual({ label: "Governor: refusing launches", tone: "danger" });

    const override = hostLoadStatusFixture();
    override.governor.verdict.admit = false;
    override.governor.override_remaining_s = 90;
    expect(governorBadge(override)).toEqual({ label: "Governor: override (90 s)", tone: "warn" });
  });
});
