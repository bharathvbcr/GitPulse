import { describe, expect, it } from "vitest";
import {
  applyAgentFilter,
  applyAgentTree,
  countAgentRows,
  flattenAgentTree,
  liveAgentCount,
  MAX_AGENT_ROWS,
  planeHeadline,
  projectAgentPlane,
  rollupSummary,
  scopeToRepository,
  type AgentRow,
  type PlaneInput,
  type PlaneInsightsSnapshot,
  type PlaneLiveSession,
  type PlaneProbe,
  type PlaneTask,
  type PlaneTerminal,
  type PlaneWorktreeSummary,
  type TaskProbe,
} from "../src/index";

const PATHS = { caseInsensitive: false };
const ALPHA = "/repo/.claude/worktrees/alpha";
const BETA = "/repo/.claude/worktrees/beta";

function worktree(fields: Partial<PlaneWorktreeSummary> = {}): PlaneWorktreeSummary {
  return {
    path: ALPHA,
    branch: "agent/alpha",
    is_detached: false,
    is_main: false,
    dirty_files: 0,
    agent_kind: "claude",
    session_slug: "alpha",
    operation_kind: "",
    operation_ok: true,
    ...fields,
  };
}

function snapshot(
  items: PlaneWorktreeSummary[] = [worktree()],
  liveWorktrees: { path: string; sessions: PlaneLiveSession[] }[] = [],
): PlaneInsightsSnapshot {
  const sessions = items.filter((item) => item.agent_kind !== "").length;
  return {
    worktrees: {
      ok: true,
      error: "",
      truncated: false,
      items,
    },
    agents: {
      ok: true,
      sessions,
      truncated: false,
      live: { worktrees: liveWorktrees },
    },
    collisions: {
      ok: true,
      error: "",
      unscanned_worktrees: 0,
      failed_worktrees: 0,
      truncated: false,
      items: [],
    },
  };
}

function probe(fields: Partial<PlaneProbe> = {}): PlaneProbe {
  return {
    path: "/repo",
    label: "Repo",
    snapshot: snapshot(),
    error: "",
    skipped: false,
    skipReason: "",
    ...fields,
  };
}

function terminal(fields: Partial<PlaneTerminal> = {}): PlaneTerminal {
  return {
    key: "t1",
    repoPath: "/repo",
    label: "Claude",
    title: "Claude",
    status: "running",
    sessionId: "s1",
    taskRunId: "",
    continuesRunId: "",
    cwd: null,
    attention: null,
    ...fields,
  };
}

function task(fields: Partial<PlaneTask> = {}): PlaneTask {
  return {
    runId: "run-1",
    title: "Fix the gate",
    repoPath: "/repo",
    cwd: ALPHA,
    provider: "claude",
    tone: "quiet",
    disconnected: false,
    unstarted: false,
    pendingCount: 0,
    pendingMore: false,
    ...fields,
  };
}

function tasks(fields: Partial<TaskProbe> = {}): TaskProbe {
  return {
    ok: true,
    unread: false,
    error: "",
    complete: true,
    tasks: [],
    ...fields,
  };
}

function project(fields: Partial<PlaneInput> = {}) {
  return projectAgentPlane({
    probes: [probe()],
    terminals: [],
    tasks: null,
    paths: PATHS,
    ...fields,
  });
}

function findRow(rows: readonly AgentRow[], predicate: (row: AgentRow) => boolean): AgentRow {
  const row = rows.find(predicate);
  if (!row) throw new Error("expected matching row");
  return row;
}

describe("desktop plane parity against @waylode/core/agents", () => {
  describe("attribution and deduplication", () => {
    it("attributes terminals by subdirectory containment and isolates attention per terminal", () => {
      const plane = project({
        terminals: [
          terminal({
            key: "t1",
            sessionId: "s1",
            cwd: `${ALPHA}/src/lib`,
            title: "first",
            attention: "needs-you",
            attentionUrgency: "blocking",
            attentionEvent: "permission_prompt",
            attentionChannel: "hook",
            attentionLabel: "Needs your permission",
          }),
          terminal({
            key: "t2",
            sessionId: "s2",
            cwd: ALPHA,
            title: "second",
            attention: null,
          }),
        ],
      });

      expect(plane.rows).toHaveLength(2);
      const first = findRow(plane.rows, (r) => r.liveKey === "t1");
      const second = findRow(plane.rows, (r) => r.liveKey === "t2");
      expect(first.checkoutPath).toBe(ALPHA);
      expect(second.checkoutPath).toBe(ALPHA);
      expect(first.attention).toContain("needs-you");
      expect(second.attention).not.toContain("needs-you");
    });

    it("deduplicates probes of the same repository read through different checkouts", () => {
      const shared = snapshot([
        worktree({ path: "/repo", agent_kind: "", session_slug: "", is_main: true, branch: "main" }),
        worktree(),
        worktree({ path: BETA, session_slug: "beta", branch: "agent/beta" }),
      ]);
      const plane = project({
        probes: [
          probe({ path: "/repo", label: "Repo", snapshot: shared }),
          probe({ path: ALPHA, label: "Alpha", snapshot: shared }),
        ],
      });
      expect(plane.checkouts).toBe(2);
      expect(plane.rows).toHaveLength(2);
    });
  });

  describe("counts, bellAsks, and filters", () => {
    it("respects bellAsks opt-in for signalled terminals and tasks", () => {
      const input: Partial<PlaneInput> = {
        terminals: [
          terminal({ key: "t1", sessionId: "s1", cwd: ALPHA, attention: "signalled" }),
        ],
        tasks: tasks({
          tasks: [task({ runId: "run-sig", cwd: BETA, tone: "signalled" })],
        }),
      };

      const off = project({ ...input, bellAsks: false });
      expect(off.attention.needing).toBe(0);
      expect(off.notifications).toBe(0);

      const on = project({ ...input, bellAsks: true });
      expect(on.attention.needing).toBe(2);
      expect(applyAgentFilter(on.rows, "attention")).toHaveLength(2);
    });

    it("computes liveAgentCount consistently with plane.live", () => {
      const terms = [
        terminal({ key: "t1", status: "running", cwd: ALPHA }),
        terminal({ key: "t2", status: "exited", attention: "error", cwd: ALPHA }),
        terminal({ key: "t3", label: "Shell", status: "running", cwd: "/repo" }),
      ];
      const plane = project({ terminals: terms });
      expect(plane.live).toBe(liveAgentCount(terms));
      expect(plane.live).toBe(1);
    });
  });

  describe("scope and invariants", () => {
    it("scopes rows to a repository by repoPath or checkoutPath", () => {
      const plane = project({
        probes: [
          probe({ path: "/repo-a", label: "A", snapshot: snapshot([worktree({ path: "/repo-a/.claude/worktrees/a1" })]) }),
          probe({ path: "/repo-b", label: "B", snapshot: snapshot([worktree({ path: "/repo-b/.claude/worktrees/b1" })]) }),
        ],
      });
      const scoped = scopeToRepository(plane.rows, "/repo-a", PATHS);
      expect(scoped).toHaveLength(1);
      expect(scoped[0].repoPath).toBe("/repo-a");
      expect(scopeToRepository(plane.rows, null, PATHS)).toHaveLength(2);
    });

    it("preserves row cap, unique ids, and attention count invariants", () => {
      const manyWorktrees = Array.from({ length: MAX_AGENT_ROWS + 25 }, (_, i) =>
        worktree({ path: `/repo/.claude/worktrees/s-${i}`, session_slug: `s-${i}`, branch: `agent/s-${i}` }),
      );
      const plane = project({
        probes: [probe({ snapshot: snapshot(manyWorktrees) })],
      });
      expect(plane.total).toBe(MAX_AGENT_ROWS + 25);
      expect(plane.shown).toBe(MAX_AGENT_ROWS);
      expect(plane.truncated).toBe(true);
      expect(new Set(plane.rows.map((r) => r.id)).size).toBe(plane.rows.length);
      expect(plane.attention.needing + plane.attention.unread).toBe(
        applyAgentFilter(plane.rows, "attention").length,
      );
    });
  });

  describe("nesting parity", () => {
    it("nests continuation terminals and child processes, and keeps quiet parents under attention filter", () => {
      const snap = snapshot(
        [
          worktree({ path: "/repo", agent_kind: "", session_slug: "", is_main: true, branch: "main" }),
          worktree(),
        ],
        [
          {
            path: ALPHA,
            sessions: [
              { kind: "claude", pid: 100, status: "busy", cwd: ALPHA, tree: "session:s1" },
              { kind: "codex", pid: 101, status: "idle", cwd: ALPHA, tree: "session:s1", parent_pid: 100 },
            ],
          },
        ],
      );
      const plane = project({
        probes: [probe({ snapshot: snap })],
        tasks: tasks({ tasks: [task({ runId: "run-1" })] }),
        terminals: [
          terminal({ key: "t1", sessionId: "s1", taskRunId: "run-1", cwd: ALPHA }),
          terminal({ key: "t2", sessionId: "s2", continuesRunId: "run-1", cwd: ALPHA, attention: "needs-you" }),
        ],
      });

      const parent = findRow(plane.rows, (r) => r.liveKey === "t1");
      expect(parent.children).toHaveLength(2);
      expect(plane.childSessions).toBe(1);
      expect(countAgentRows(plane.roots)).toBe(plane.rows.length);
      expect(applyAgentTree(plane.roots, "attention")).toContain(parent);
      expect(flattenAgentTree(plane.roots, new Set()).map((e) => e.level)).toContain(2);
      expect(planeHeadline(plane, countAgentRows(plane.roots))).toContain("1 child session");
    });

    it("nests Option A child terminals under parentSessionId and resists cycles", () => {
      const nested = project({
        terminals: [
          terminal({ key: "p1", sessionId: "sid-parent", cwd: ALPHA }),
          terminal({ key: "c1", sessionId: "sid-child", parentSessionId: "sid-parent", cwd: ALPHA }),
        ],
      });
      const parent = findRow(nested.rows, (r) => r.sessionId === "sid-parent");
      const child = findRow(nested.rows, (r) => r.sessionId === "sid-child");
      expect(child.parentId).toBe(parent.id);
      expect(parent.children).toContain(child);
      expect(nested.roots).not.toContain(child);

      const looped = project({
        terminals: [
          terminal({ key: "a1", sessionId: "sid-a", parentSessionId: "sid-b", cwd: ALPHA }),
          terminal({ key: "b1", sessionId: "sid-b", parentSessionId: "sid-a", cwd: ALPHA }),
        ],
      });
      expect(looped.rows.some((r) => r.parentId === null)).toBe(true);
    });

    it("projects desktop hook-reported PlaneSubagent entries without promoting to child rows", () => {
      const plane = project({
        terminals: [
          terminal({
            key: "t-swarm",
            sessionId: "s-swarm",
            cwd: ALPHA,
            fullyIdle: false,
            activeSubagents: [
              { agentId: "sub-1", state: "working", event: "tool_finished", detail: "cargo check", changedMs: 100 },
              { agentId: "sub-2", state: "blocked", event: "permission_request", detail: "Bash: rm -rf", changedMs: 200 },
            ],
          }),
        ],
      });

      expect(plane.rows).toHaveLength(1);
      const row = plane.rows[0];
      expect(row.activeSubagents).toHaveLength(2);
      expect(row.children).toHaveLength(0);
      expect(row.fullyIdle).toBe(false);
      expect(row.rollup.subagents).toBe(2);
      expect(row.rollup.attention).toEqual(["needs-you"]);
      expect(rollupSummary(row)).toEqual({
        presence: "2 active subagents",
        attention: "Under it: Needs you",
      });
    });
  });
});
