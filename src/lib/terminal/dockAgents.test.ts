import { describe, expect, it } from "vitest";
import {
  buildDockAgentTree,
  collectDockAttentionAndDone,
  dockRowSecondary,
  filterDockAgents,
  filterDockAgentsByStatus,
  gatePostureBadge,
  groupDockAgentsByRepo,
  isDockAgentRunning,
  isolationReducedBadge,
  ISOLATION_REDUCED_LABEL,
  ledgerEventToCommandEntry,
  mergeCommandEntries,
  NOT_LOCAL_AGENT_SUFFIX,
  oscAttentionLabel,
  NO_GATE_LABEL,
  oscStatusBadge,
  sessionGatePosture,
  sortDockTriageRows,
  supervisionEventToCommandEntry,
  type DockAgentRow,
} from "./dockAgents";
import { SESSION_TYPES } from "./tabs";
import type { EffectiveIsolation } from "../isolation/types";

const baseHere: DockAgentRow = {
  id: "tab-1",
  launcher: "claude",
  title: "Fix auth flow",
  detail: "feat/login",
  repoPath: "/work/gitpulse",
  repoName: "GitPulse",
  checkout: "feat/login",
  status: { label: "Running", cls: "text-accent" },
  running: true,
};

const baseElse: DockAgentRow = {
  id: "reg-1",
  launcher: "codex",
  title: "Update docs",
  detail: "Alpha · main",
  repoPath: "/work/alpha",
  repoName: "Alpha",
  checkout: "main",
  status: { label: "Idle", cls: "text-textMuted" },
  running: false,
};

describe("isDockAgentRunning", () => {
  it("respects explicit running flag and falls back to status label when not attention or done", () => {
    expect(isDockAgentRunning(baseHere)).toBe(true);
    expect(isDockAgentRunning(baseElse)).toBe(false);
    expect(isDockAgentRunning({ id: "t", launcher: "claude", title: "Work", status: { label: "Working", cls: "text-accent" } })).toBe(true);
    expect(isDockAgentRunning({ id: "t", launcher: "claude", title: "Start", status: { label: "Starting", cls: "text-accent" } })).toBe(true);
    expect(isDockAgentRunning({ ...baseHere, attention: "Waiting" })).toBe(false);
    expect(isDockAgentRunning({ ...baseHere, done: true })).toBe(false);
    expect(isDockAgentRunning({ id: "t", launcher: "claude", title: "Idle", running: false, status: { label: "Working", cls: "text-accent" } })).toBe(false);
  });
});

describe("filterDockAgents", () => {
  const rows: DockAgentRow[] = [
    baseHere,
    {
      ...baseElse,
      launcher: "agy",
      attention: "Waiting",
      attentionDetail: "Confirm migration script",
    },
    {
      id: "reg-2",
      launcher: "manvi",
      title: "Refactor parser",
      detail: "Beta · fix/ast",
      repoPath: "/work/beta",
      repoName: "Beta",
      checkout: "fix/ast",
      status: { label: "Done", cls: "text-ok" },
      done: true,
    },
  ];

  it("returns all rows for empty or whitespace queries", () => {
    expect(filterDockAgents(rows, "   ")).toHaveLength(3);
  });

  it("matches multi-word queries across title, detail, repoName, checkout, launcher, attention, attentionDetail, and status", () => {
    expect(filterDockAgents(rows, "auth gitpulse").map((r) => r.id)).toEqual(["tab-1"]);
    expect(filterDockAgents(rows, "alpha migration").map((r) => r.id)).toEqual(["reg-1"]);
    expect(filterDockAgents(rows, "antigravity waiting").map((r) => r.id)).toEqual(["reg-1"]);
    expect(filterDockAgents(rows, "fix/ast done").map((r) => r.id)).toEqual(["reg-2"]);
    expect(filterDockAgents(rows, "nonexistent")).toEqual([]);
  });
});

describe("filterDockAgentsByStatus", () => {
  const rows: DockAgentRow[] = [
    baseHere,
    { ...baseElse, id: "reg-att", attention: "Failed" },
    { ...baseElse, id: "reg-done", done: true },
    { ...baseElse, id: "reg-idle" },
  ];

  it("filters by all, running, attention, and done", () => {
    expect(filterDockAgentsByStatus(rows, "all")).toHaveLength(4);
    expect(filterDockAgentsByStatus(rows, "running").map((r) => r.id)).toEqual(["tab-1"]);
    expect(filterDockAgentsByStatus(rows, "attention").map((r) => r.id)).toEqual(["reg-att"]);
    expect(filterDockAgentsByStatus(rows, "done").map((r) => r.id)).toEqual(["reg-done"]);
  });
});

describe("dockRowSecondary", () => {
  it("prefers checkout and strips redundant repoName prefixes when grouped", () => {
    expect(dockRowSecondary(baseHere, true)).toBe("feat/login");
    expect(
      dockRowSecondary({ ...baseElse, checkout: null, detail: "Alpha · feat/wt", repoName: "Alpha" }, true),
    ).toBe("feat/wt");
    expect(
      dockRowSecondary({ ...baseElse, checkout: null, detail: "Alpha/wt-2", repoName: "Alpha" }, true),
    ).toBe("wt-2");
    expect(
      dockRowSecondary({ ...baseElse, checkout: null, detail: "Alpha", repoName: "Alpha" }, true),
    ).toBeNull();
    expect(
      dockRowSecondary({ ...baseElse, checkout: null, detail: "Alpha · main", repoName: "Alpha" }, false),
    ).toBe("Alpha · main");
  });
});

describe("collectDockAttentionAndDone", () => {
  it("collects attention and done items preserving isHere and sorting urgency-first then recency", () => {
    const olderDone: DockAgentRow = { id: "d-old", launcher: "claude", title: "Old done", done: true, lastActivityAt: 100 };
    const newerDone: DockAgentRow = { id: "d-new", launcher: "codex", title: "New done", done: true, lastActivityAt: 300 };
    const warnRow: DockAgentRow = { id: "w-1", launcher: "claude", title: "Waiting", attention: "Waiting", lastActivityAt: 200 };
    const failRow: DockAgentRow = { id: "f-1", launcher: "codex", title: "Failed", attention: "Failed", lastActivityAt: 50 };
    const cleanRow: DockAgentRow = { ...baseHere, id: "c-1" };

    const items = collectDockAttentionAndDone([olderDone, cleanRow, warnRow], [failRow, newerDone]);
    expect(items.map((item) => ({ id: item.row.id, isHere: item.isHere }))).toEqual([
      { id: "f-1", isHere: false },
      { id: "w-1", isHere: true },
      { id: "d-new", isHere: false },
      { id: "d-old", isHere: true },
    ]);
  });
});

describe("sortDockTriageRows", () => {
  it("orders failed -> attention -> done -> running -> idle while preserving tier order", () => {
    const idle: DockAgentRow = { id: "idle", launcher: "claude", title: "Idle" };
    const running: DockAgentRow = { id: "run", launcher: "claude", title: "Run", running: true };
    const done: DockAgentRow = { id: "done", launcher: "claude", title: "Done", done: true };
    const warn: DockAgentRow = { id: "warn", launcher: "claude", title: "Warn", attention: "Waiting" };
    const fail: DockAgentRow = { id: "fail", launcher: "claude", title: "Fail", attention: "Failed" };
    expect(sortDockTriageRows([idle, running, done, warn, fail]).map((r) => r.id)).toEqual([
      "fail",
      "warn",
      "done",
      "run",
      "idle",
    ]);
  });
});

describe("groupDockAgentsByRepo", () => {
  it("places current repo first and sorts other repos alphabetically with accurate counts", () => {
    const zebra: DockAgentRow = {
      id: "z-1",
      launcher: "claude",
      title: "Zebra task",
      repoPath: "/work/zebra",
      repoName: "Zebra",
      running: true,
    };
    const alpha1: DockAgentRow = {
      ...baseElse,
      id: "a-1",
      running: true,
    };
    const alpha2: DockAgentRow = {
      ...baseElse,
      id: "a-2",
      repoPath: "/work/alpha/",
      done: true,
      running: false,
    };
    const hereAtt: DockAgentRow = {
      ...baseHere,
      id: "tab-2",
      running: false,
      attention: "Needs input",
    };

    const groups = groupDockAgentsByRepo(
      [baseHere, hereAtt],
      [zebra, alpha1, alpha2],
      "/work/gitpulse",
      { pathOptions: { caseInsensitive: false }, collapsedKeys: new Set(["path:/work/alpha"]) },
    );

    expect(groups.map((g) => g.repoName)).toEqual(["GitPulse", "Alpha", "Zebra"]);
    expect(groups[0]).toMatchObject({
      isCurrent: true,
      runningCount: 1,
      attentionCount: 1,
      doneCount: 0,
      collapsed: false,
    });
    expect(groups[1]).toMatchObject({
      isCurrent: false,
      runningCount: 1,
      attentionCount: 0,
      doneCount: 1,
      collapsed: true,
    });
    expect(groups[1].items).toHaveLength(2);
    expect(groups[2]).toMatchObject({
      isCurrent: false,
      runningCount: 1,
      collapsed: false,
    });
  });

  it("handles case-insensitive path matching and legacy rows without repoPath", () => {
    const groups = groupDockAgentsByRepo(
      [{ id: "h-1", launcher: "claude", title: "Local" }],
      [{ id: "e-1", launcher: "codex", title: "Remote", repoPath: "/Work/Beta" }, { id: "e-2", launcher: "codex", title: "Remote 2", repoPath: "/work/beta/" }],
      "/work/main",
      { pathOptions: { caseInsensitive: true } },
    );
    expect(groups).toHaveLength(2);
    expect(groups[0].isCurrent).toBe(true);
    expect(groups[0].repoName).toBe("main");
    expect(groups[1].items).toHaveLength(2);
  });

  it("matches childAlias in filterDockAgents queries", () => {
    const child: DockAgentRow = {
      ...baseHere,
      id: "child-1",
      title: "Antigravity",
      parentSessionId: "parent-sid",
      childAlias: "schema-migrator",
    };
    expect(filterDockAgents([baseHere, child], "schema-migrator")).toEqual([child]);
    expect(filterDockAgents([baseHere, child], "nonexistent-alias")).toEqual([]);
  });
});

describe("OSC 7501 badge and attention (spec 004 T-41)", () => {
  it("keeps today's words for a status a local agent sent, or one not yet decided", () => {
    for (const local of [true, undefined]) {
      expect(oscStatusBadge({ state: "blocked", detail: null, local })).toEqual({ label: "Input", cls: "text-warn" });
      expect(oscAttentionLabel({ state: "blocked", detail: null, local })).toBe("Needs input");
      expect(oscAttentionLabel({ state: "error", detail: null, local })).toBe("Failed");
    }
  });

  it("says when no local agent was seen to send it", () => {
    expect(oscStatusBadge({ state: "blocked", detail: "Approve?", local: false })).toEqual({
      label: `Input (${NOT_LOCAL_AGENT_SUFFIX})`,
      cls: "text-warn",
    });
    expect(oscStatusBadge({ state: "working", detail: null, local: false })?.label).toBe(`Working (${NOT_LOCAL_AGENT_SUFFIX})`);
    expect(oscAttentionLabel({ state: "blocked", detail: null, local: false })).toBe(`Needs input (${NOT_LOCAL_AGENT_SUFFIX})`);
    expect(oscAttentionLabel({ state: "error", detail: null, local: false })).toBe(`Failed (${NOT_LOCAL_AGENT_SUFFIX})`);
  });

  it("asks for no attention and shows no badge where there is none", () => {
    expect(oscStatusBadge(null)).toBeNull();
    expect(oscAttentionLabel({ state: "working", detail: null, local: false })).toBeNull();
    expect(oscAttentionLabel(undefined)).toBeNull();
  });
});

describe("gate posture (spec 004 T-05)", () => {
  it("labels local Antigravity No gate and gives local Claude no new badge", () => {
    expect(sessionGatePosture("agy")).toBe("none");
    expect(gatePostureBadge("agy")?.label).toBe(NO_GATE_LABEL);
    expect(NO_GATE_LABEL).toBe("No gate");
    expect(sessionGatePosture("claude")).toBe("advisory");
    expect(gatePostureBadge("claude")).toBeNull();
  });

  it("badges only the launchers whose posture is none, and guesses for no other", () => {
    const kinds = [...SESSION_TYPES.map((s) => s.kind), "file" as const];
    expect(kinds).toContain("agy");
    for (const kind of kinds) {
      const badge = gatePostureBadge(kind);
      if (sessionGatePosture(kind) === "none") expect(badge?.label, kind).toBe(NO_GATE_LABEL);
      else expect(badge, kind).toBeNull();
    }
    expect(kinds.filter((kind) => gatePostureBadge(kind) !== null)).toEqual(["agy"]);
  });

  it("explains the badge without claiming the agent is checked", () => {
    const title = gatePostureBadge("agy")?.title ?? "";
    expect(title).toMatch(/command gate does not run/);
    expect(title).not.toMatch(/\bagy\b|PreToolUse/);
  });
});

describe("isolation reduced badge (O1)", () => {
  const asked: EffectiveIsolation = {
    owner: "waylode_seatbelt",
    posture: "contained",
    runtime: "auto",
    egress_mode: "allowlist",
    limits: { memory_mib: 4096, cpus: 2, pids_limit: 512 },
  };

  it("badges a session the spawn path reported degraded, with the backend's reason", () => {
    // A reason `IsolationSpawnSpec::effective` emits, verbatim.
    const reason = "Network allowlist not enforced: nothing in this session blocks connections that go around the egress proxy.";
    const badge = isolationReducedBadge({ ...asked, egress_mode: "open", degraded_reason: reason });
    expect(badge?.label).toBe(ISOLATION_REDUCED_LABEL);
    expect(badge?.title).toContain(reason);
  });

  it("shows nothing for a session running as asked, without isolation, or with a blank reason", () => {
    expect(isolationReducedBadge(asked)).toBeNull();
    expect(isolationReducedBadge(undefined)).toBeNull();
    expect(isolationReducedBadge(null)).toBeNull();
    expect(isolationReducedBadge({ ...asked, degraded_reason: "  " })).toBeNull();
  });
});

describe("hierarchical agent tree and command history", () => {
  it("nests child shells under their parentSessionId, preserves orphans at root, and guards cycles", () => {
    const parent: DockAgentRow = { ...baseHere, id: "tab-p", sessionId: "sess-parent", title: "Parent Claude" };
    const child: DockAgentRow = {
      ...baseHere,
      id: "tab-c",
      launcher: "shell",
      sessionId: "sess-child",
      parentSessionId: "sess-parent",
      childAlias: "worker",
      title: "Build shell",
    };
    const grandchild: DockAgentRow = {
      ...baseHere,
      id: "tab-gc",
      launcher: "shell",
      sessionId: "sess-gc",
      parentSessionId: "sess-child",
      title: "Nested shell",
    };
    const orphan: DockAgentRow = {
      ...baseHere,
      id: "tab-o",
      launcher: "shell",
      sessionId: "sess-orphan",
      parentSessionId: "sess-missing",
      title: "Headless completed shell",
    };

    const tree = buildDockAgentTree([
      { row: parent, isHere: true },
      { row: child, isHere: true },
      { row: grandchild, isHere: true },
      { row: orphan, isHere: true },
    ]);
    expect(tree.map((n) => n.item.row.id)).toEqual(["tab-p", "tab-o"]);
    expect(tree[0]?.depth).toBe(0);
    expect(tree[0]?.children.map((c) => [c.item.row.id, c.depth])).toEqual([["tab-c", 1]]);
    expect(tree[0]?.children[0]?.children.map((c) => [c.item.row.id, c.depth])).toEqual([["tab-gc", 2]]);

    // Cycle guard: two nodes referencing each other must not loop.
    const a: DockAgentRow = { ...baseHere, id: "a", sessionId: "a", parentSessionId: "b" };
    const b: DockAgentRow = { ...baseHere, id: "b", sessionId: "b", parentSessionId: "a" };
    const cyclic = buildDockAgentTree([{ row: a, isHere: true }, { row: b, isHere: true }]);
    expect(cyclic).toHaveLength(1);
    expect(cyclic[0]?.children).toHaveLength(1);
  });

  it("converts supervision and ledger events into command entries and merges in-flight results", () => {
    const started = supervisionEventToCommandEntry({
      seq: 1,
      ts_ms: 1000,
      kind: "command",
      repo_path: "/repo",
      parent_session_id: "p1",
      child_session_id: "c1",
      launcher: "shell",
      command: "npm test",
      gate_verdict: { decision: "allow", checked: true },
      outcome: "ok",
    });
    expect(started?.running).toBe(true);

    const finished = supervisionEventToCommandEntry({
      seq: 2,
      ts_ms: 1500,
      kind: "command_result",
      repo_path: "/repo",
      parent_session_id: "p1",
      child_session_id: "c1",
      launcher: "shell",
      command: "npm test",
      gate_verdict: { decision: "allow", checked: true },
      duration_ms: 500,
      exit_code: 0,
      outcome: "ok",
    });
    const merged = mergeCommandEntries(started ? [started] : [], finished ? [finished] : []);
    expect(merged).toHaveLength(1);
    expect(merged[0]).toMatchObject({ command: "npm test", running: false, exitCode: 0, durationMs: 500 });

    const fromLedger = ledgerEventToCommandEntry({
      id: 42,
      ulid: "01ABC",
      ts_utc: "1970-01-01T00:00:01.500Z",
      schema_version: 1,
      repo_path: "/repo",
      worktree_path: null,
      actor_kind: "agent",
      actor_id: "p1",
      session_id: "c1",
      task_id: null,
      action: "session.command",
      object: "npm test",
      argv_json: null,
      outcome: "ok",
      verdict_json: JSON.stringify({ decision: "allow", checked: true }),
      before_ref: null,
      after_ref: null,
      duration_ms: 500,
      detail_json: JSON.stringify({
        command: "npm test",
        exit_code: 0,
        gate_verdict: { decision: "allow", checked: true },
      }),
    });
    expect(fromLedger).not.toBeNull();
    // Deduplicates ledger row against already-merged broker entry.
    const deduped = mergeCommandEntries(merged, fromLedger ? [fromLedger] : []);
    expect(deduped).toHaveLength(1);

    // Search matches currentCommand and recentCommands text.
    const rowWithCmd: DockAgentRow = {
      ...baseHere,
      currentCommand: "cargo clippy --all",
      recentCommands: deduped,
    };
    expect(filterDockAgents([rowWithCmd], "clippy")).toHaveLength(1);
    expect(filterDockAgents([rowWithCmd], "npm test")).toHaveLength(1);
  });
});
