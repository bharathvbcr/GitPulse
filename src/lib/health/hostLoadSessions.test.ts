import { describe, expect, it } from "vitest";
import {
  agentSessionsSummary,
  mergeHostLoadSessions,
} from "./hostLoadSessions";
import type {
  AgentSession,
  IdleReport,
  IdleSession,
  LaunchedTree,
  ProcView,
  Reading,
} from "../stores/hostLoadStore";
import { hostLoadStatusFixture, procViewFixture } from "../../../harness/hostLoadFixture";

const val = <T>(value: T): Reading<T> => ({ status: "value", value });

function makeTree(overrides: Partial<LaunchedTree> = {}): LaunchedTree {
  return {
    tree: "session:term-1",
    run_id: null,
    session_id: "term-1",
    members: 4,
    unreadable_members: 0,
    footprint: val(600 << 20),
    write_rate: val(2 << 20),
    cpu_rate: val(0),
    ...overrides,
  };
}

function makeIdleSession(overrides: Partial<IdleSession> = {}): IdleSession {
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

function makeIdleReport(overrides: Partial<IdleReport> = {}): IdleReport {
  return {
    sessions: [],
    idle: 0,
    unknown: 0,
    idle_after_s: 900,
    park_after_s: 3600,
    error: null,
    ...overrides,
  };
}

describe("mergeHostLoadSessions", () => {
  it("returns empty lists when both procs and idle are null or empty", () => {
    expect(mergeHostLoadSessions(null, null)).toEqual({
      sessions: [],
      unmatchedTrees: [],
    });
    expect(mergeHostLoadSessions(null, makeIdleReport())).toEqual({
      sessions: [],
      unmatchedTrees: [],
    });
  });

  it("joins procs.sessions, idle.sessions by pid:start_us, and procs.trees by session.tree", () => {
    const procs = procViewFixture([val(2 << 20), val(0), val(0)]);
    const matchedTree = makeTree({ tree: "session:term-1", members: 5 });
    const unmatchedTree = makeTree({
      tree: "run:task-9",
      run_id: "task-9",
      session_id: null,
      members: 2,
    });
    procs.trees = [matchedTree, unmatchedTree];

    const idle = makeIdleReport({
      idle: 1,
      sessions: [
        makeIdleSession({
          pid: 1201,
          start_us: 1_760_000_000_001_201,
          terminal_session: "term-1",
          activity: { state: "idle", since_ms: 3_700_000, why: "waiting for input" },
          park_blocked: null,
        }),
        makeIdleSession({
          pid: 1202,
          start_us: 1_760_000_000_001_202,
          terminal_session: null,
          cwd: "/Users/fixture/code/beta",
          activity: { state: "busy", why: "CPU active" },
        }),
      ],
    });

    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions).toHaveLength(3);

    // Row 0: matched both tree and idle, eligible for Park
    expect(merged.sessions[0]).toMatchObject({
      key: "1201:1760000000001201",
      kind: "claude",
      pid: 1201,
      cwd: "/Users/fixture/code/alpha",
      startedBy: "Waylode terminal",
      canPark: true,
      terminalSession: "term-1",
      parkBlocked: null,
    });
    expect(merged.sessions[0].tree).toBe(matchedTree);
    expect(merged.sessions[0].stateText).toContain("Idle for");

    // Row 1: matched busy idle record, not parkable
    expect(merged.sessions[1]).toMatchObject({
      key: "1202:1760000000001202",
      startedBy: "elsewhere",
      canPark: false,
      stateText: "Not idle: CPU active.",
    });

    // Row 2: no idle record yet (mismatched poll timestamps)
    expect(merged.sessions[2]).toMatchObject({
      key: "1203:1760000000001203",
      cwd: null,
      canPark: false,
      stateText: "Checking idle state",
    });

    // Unmatched tree preserved separately
    expect(merged.unmatchedTrees).toEqual([unmatchedTree]);
  });

  it("shows 'Checking idle state' when idle report has not arrived yet", () => {
    const procs = procViewFixture([val(0), val(0), val(0)]);
    const merged = mergeHostLoadSessions(procs, null);
    expect(merged.sessions.every((s) => s.stateText === "Checking idle state")).toBe(true);
    expect(merged.sessions.every((s) => s.canPark === false)).toBe(true);
  });

  it("shows 'Idle state unavailable' when idle report failed with an error", () => {
    const procs = procViewFixture([val(0), val(0), val(0)]);
    const idle = makeIdleReport({ error: "permission denied" });
    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions.every((s) => s.stateText === "Idle state unavailable")).toBe(true);
  });

  it("does not cross-match sessions with the same pid but different start_us", () => {
    const procs = procViewFixture([val(0), val(0), val(0)]);
    const idle = makeIdleReport({
      sessions: [
        makeIdleSession({
          pid: 1201,
          start_us: 9_999_999,
          terminal_session: "term-new",
        }),
      ],
    });
    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions).toHaveLength(4);
    expect(merged.sessions[0].key).toBe("1201:1760000000001201");
    expect(merged.sessions[0].stateText).toBe("Checking idle state");
    expect(merged.sessions[3].key).toBe("1201:9999999");
    expect(merged.sessions[3].canPark).toBe(true);
  });

  it("surfaces idle-only sessions when procs is null (reader role) or truncated", () => {
    const idle = makeIdleReport({
      idle: 1,
      sessions: [
        makeIdleSession({
          pid: 5500,
          start_us: 1000,
          terminal_session: "term-reader",
          activity: { state: "idle", since_ms: 4_000_000, why: "waiting" },
          park_blocked: null,
        }),
      ],
    });
    const merged = mergeHostLoadSessions(null, idle);
    expect(merged.sessions).toHaveLength(1);
    expect(merged.sessions[0]).toMatchObject({
      key: "5500:1000",
      startedBy: "Waylode terminal",
      writeRate: null,
      canPark: true,
      terminalSession: "term-reader",
    });
  });

  it("preserves park_blocked reason when an idle session cannot be parked", () => {
    const procs = procViewFixture([val(0), val(0), val(0)]);
    const idle = makeIdleReport({
      idle: 1,
      sessions: [
        makeIdleSession({
          pid: 1201,
          start_us: 1_760_000_000_001_201,
          park_blocked: "dirty worktree",
        }),
      ],
    });
    const merged = mergeHostLoadSessions(procs, idle);
    expect(merged.sessions[0].canPark).toBe(false);
    expect(merged.sessions[0].parkBlocked).toBe("dirty worktree");
  });

  it("formats task origin when session.run_id is present", () => {
    const procs: ProcView = {
      ...procViewFixture([val(0), val(0), val(0)]),
      sessions: [
        {
          kind: "codex",
          pid: 2001,
          start_us: 42,
          cwd: "/repo/a",
          tree: "run:r-7",
          run_id: "r-7",
          parent_pid: null,
          cpu_rate: val(0),
          footprint: val(100 << 20),
          write_rate: val(0),
          members: 2,
          unreadable_members: 1,
        } satisfies AgentSession,
      ],
    };
    const merged = mergeHostLoadSessions(procs, null);
    expect(merged.sessions[0].startedBy).toBe("task r-7");
    expect(merged.sessions[0].unreadableMembers).toBe(1);
  });
});

describe("agentSessionsSummary", () => {
  it("formats writer counts, truncated counts, reader snapshot counts, and unreadable states", () => {
    const base = hostLoadStatusFixture();
    expect(agentSessionsSummary(base)).toBe("3 (1 started here · 2 other)");

    const withProcs = { ...base, procs: procViewFixture([val(0), val(0), val(0)], false) };
    expect(agentSessionsSummary(withProcs)).toBe("3 (1 started here · 2 other)");

    const truncated = { ...base, procs: procViewFixture([val(0), val(0), val(0)], true) };
    expect(agentSessionsSummary(truncated)).toBe("3+ (1 started here · 2 other)");

    const emptyProcs = {
      ...base,
      procs: {
        ...procViewFixture([val(0), val(0), val(0)]),
        sessions: [],
        claude: { launched: 0, observed: 0 },
      },
    };
    expect(agentSessionsSummary(emptyProcs)).toBe("0 running");

    const failedProcs = {
      ...base,
      procs: { ...procViewFixture([val(0), val(0), val(0)]), ok: false },
    };
    expect(agentSessionsSummary(failedProcs)).toBe("unknown");
  });
});
