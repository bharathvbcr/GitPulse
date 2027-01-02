// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  collectDockAttentionAndDone,
  dockRowSecondary,
  filterDockAgents,
  filterDockAgentsByStatus,
  gatePostureBadge,
  maviGatePostureBadge,
  groupDockAgentsByRepo,
  isDockAgentRunning,
  isolationReducedBadge,
  ISOLATION_REDUCED_LABEL,
  NOT_LOCAL_AGENT_SUFFIX,
  oscAttentionLabel,
  NO_GATE_LABEL,
  oscStatusBadge,
  providerLacksPreEditHook,
  sessionGatePosture,
  sortDockTriageRows,
  tabOverlapWarningBadge,
  type DockAgentRow,
} from "./dockAgents";
import { SESSION_TYPES } from "./tabs";
import type { EffectiveIsolation } from "../isolation/types";
import type { CollisionRisk } from "../insights/types";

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
  it("labels local Antigravity No gate and gives local Claude, Codex, and Grok advisory posture", () => {
    expect(sessionGatePosture("agy")).toBe("none");
    expect(gatePostureBadge("agy")?.label).toBe(NO_GATE_LABEL);
    expect(NO_GATE_LABEL).toBe("No gate");
    expect(sessionGatePosture("claude")).toBe("advisory");
    expect(gatePostureBadge("claude")).toBeNull();
    expect(sessionGatePosture("codex")).toBe("advisory");
    expect(gatePostureBadge("codex")).toBeNull();
    expect(sessionGatePosture("grok")).toBe("advisory");
    expect(gatePostureBadge("grok")).toBeNull();
  });

  it("drops posture to none and shows No gate when shim injection fails, commands are unchecked, or session is SSH", () => {
    expect(sessionGatePosture("codex", { shellGateActive: false })).toBe("none");
    expect(gatePostureBadge("codex", { shellGateActive: false })?.label).toBe(NO_GATE_LABEL);
    expect(sessionGatePosture("grok", { commandsUnchecked: true })).toBe("none");
    expect(gatePostureBadge("grok", { commandsUnchecked: true })?.label).toBe(NO_GATE_LABEL);
    expect(sessionGatePosture("claude", { ssh: true })).toBe("none");
    const sshBadge = gatePostureBadge("claude", { ssh: true });
    expect(sshBadge?.label).toBe(NO_GATE_LABEL);
    expect(sshBadge?.title).toMatch(/SSH/);
  });

  it("badges unchecked or SSH Mavi thread summaries with No gate and leaves gated local threads clean", () => {
    expect(maviGatePostureBadge(null)).toBeNull();
    expect(maviGatePostureBadge({ target: { kind: "local" }, commands_unchecked: false })).toBeNull();
    const unchecked = maviGatePostureBadge({ target: { kind: "local" }, commands_unchecked: true });
    expect(unchecked?.label).toBe(NO_GATE_LABEL);
    expect(unchecked?.title).toMatch(/couldn't be attached/);
    const ssh = maviGatePostureBadge({ target: { kind: "ssh" }, commands_unchecked: true });
    expect(ssh?.label).toBe(NO_GATE_LABEL);
    expect(ssh?.title).toMatch(/SSH/);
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

describe("tab overlap warnings for providers lacking pre-edit hooks (A2)", () => {
  const emptyCollision: CollisionRisk = {
    ok: true,
    error: "",
    overlapping_files: 0,
    worktrees_involved: 0,
    scanned_worktrees: 2,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    truncated: false,
    items: [],
    shared_worktree_files: 0,
    shared_worktrees: [],
    sessions_ok: true,
    sessions_error: "",
  };

  const claimedCollision: CollisionRisk = {
    ...emptyCollision,
    file_claims: [
      {
        source: "observed",
        session_id: "peer-claude",
        path: "src/shared.rs",
        worktree: "/repo",
        ts_ms: 1700000000000,
      },
    ],
  };

  it("shows live overlap warning on Antigravity, Gemini CLI, and OpenCode tabs when another agent claims files", () => {
    expect(providerLacksPreEditHook("agy")).toBe(true);
    expect(providerLacksPreEditHook("shell", "Gemini CLI")).toBe(true);
    expect(providerLacksPreEditHook("shell", "OpenCode")).toBe(true);

    for (const [launcher, customLabel] of [
      ["agy", null],
      ["shell", "Gemini CLI"],
      ["shell", "OpenCode"],
    ] as const) {
      const badge = tabOverlapWarningBadge(launcher, claimedCollision, customLabel);
      expect(badge?.label).toBe("1 file overlap");
      expect(badge?.title).toContain("src/shared.rs");
      expect(badge?.title).toContain("local pre-push gate");
      expect(tabOverlapWarningBadge(launcher, emptyCollision, customLabel)).toBeNull();
    }
  });

  it("does not duplicate tab overlap warnings on providers with native pre-edit hooks", () => {
    expect(tabOverlapWarningBadge("claude", claimedCollision)).toBeNull();
    expect(tabOverlapWarningBadge("codex", claimedCollision)).toBeNull();
    expect(tabOverlapWarningBadge("shell", claimedCollision, "Cursor")).toBeNull();
  });

  it("does not warn a tab about its own claims, or about a lane's that cannot be told from them", () => {
    const claims = (...file_claims: NonNullable<CollisionRisk["file_claims"]>): CollisionRisk => ({
      ...emptyCollision,
      file_claims,
    });
    const at = { path: "src/a.rs", worktree: "/repo", ts_ms: 1 };
    const run = claims({ ...at, source: "declared", run_id: "run-1" });
    expect(tabOverlapWarningBadge("agy", run, null, { runId: "run-1" })).toBeNull();
    expect(tabOverlapWarningBadge("agy", run, null, { runId: "run-2" })?.label).toBe("1 file overlap");

    const session = claims({ ...at, source: "observed", session_id: "s-1" });
    expect(tabOverlapWarningBadge("agy", session, null, { sessionIds: [undefined, "s-1"] })).toBeNull();
    expect(tabOverlapWarningBadge("agy", session, null, { sessionIds: ["s-2"] })?.label).toBe("1 file overlap");

    const lane = claims({ ...at, source: "declared", run_id: "lane:agy-1", session_id: "s-9" });
    expect(tabOverlapWarningBadge("agy", lane)).toBeNull();
  });
});
