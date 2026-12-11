import { describe, expect, it } from "vitest";
import type { MaviAgentRow } from "../mavi/agentsRows";
import { emptyThread } from "../mavi/reduce";
import type { ThreadState } from "../mavi/types";
import { snapshot as makeSnapshot } from "./__tests__/fixtures";
import {
  countLiveFollowFilters,
  extractExecutionPlanFromRow,
  extractExecutionPlanFromTimeline,
  filterLiveFollowCards,
  projectLiveFollow,
} from "./liveFollow";
import type { AgentRow, PlaneProbe } from "./plane";

const PATH_OPTS = { caseInsensitive: false };

function makePlaneRow(overrides: Partial<AgentRow> = {}): AgentRow {
  return {
    id: overrides.id ?? "row-1",
    parentId: null,
    children: [],
    rollup: { descendants: 0, live: 0, attention: [], unobserved: 0, subagents: 0 },
    attentionObserved: true,
    repoPath: "/repo/app",
    repoLabel: "app",
    kind: "claude",
    launcher: "claude",
    session: "Refactor auth",
    checkout: "agent/auth",
    worktreePath: "/repo/app/.claude/worktrees/auth",
    checkoutPath: "/repo/app/.claude/worktrees/auth",
    origin: "checkout",
    presence: "live",
    presenceDetail: "A process this window started.",
    attention: [],
    attentionLabel: "",
    attentionUrgency: null,
    attentionEvent: null,
    attentionChannel: null,
    attentionDetail: null,
    attentionAt: 10_000,
    sessionId: "pty-auth",
    fullyIdle: false,
    providerSessionId: null,
    parallelCount: 2,
    parallelFloor: false,
    dirtyFiles: 2,
    dirtyKnown: true,
    liveKey: "tab-1",
    taskRunId: null,
    activeSubagents: [],
    outsideSessions: 0,
    ...overrides,
  };
}

function makeMaviRow(overrides: Partial<MaviAgentRow> = {}): MaviAgentRow {
  return {
    key: "mavi-1",
    title: "Add collision radar",
    where: "app",
    root: "/repo/app/.claude/worktrees/radar",
    ssh: false,
    live: true,
    presence: "Working",
    status: "working",
    attention: "",
    needsAction: false,
    edited: 1,
    lastActivityAt: 12_000,
    ...overrides,
  };
}

describe("extractExecutionPlanFromTimeline", () => {
  it("extracts structured steps from the latest TodoWrite tool call and tracks live updates", () => {
    const timeline: ThreadState = emptyThread();
    timeline.items.push({
      kind: "tool",
      id: "t1",
      turn: 1,
      name: "TodoWrite",
      input: {
        todos: [
          { id: "1", content: "Inspect agent plane", status: "in_progress", activeForm: "Inspecting agent plane" },
          { id: "2", content: "Add collision insights", status: "pending" },
        ],
      },
      partialInput: "",
      status: "ok",
      result: "",
      patch: null,
      parentId: null,
      approval: null,
      background: false,
      startedAt: 1000,
    });

    const initial = extractExecutionPlanFromTimeline(timeline);
    expect(initial.total).toBe(2);
    expect(initial.completed).toBe(0);
    expect(initial.inProgress).toBe(1);
    expect(initial.percent).toBe(0);
    expect(initial.activeStep?.activeLabel).toBe("Inspecting agent plane");

    // Newer TodoWrite supersedes earlier checklist
    timeline.items.push({
      kind: "tool",
      id: "t2",
      turn: 2,
      name: "TodoWrite",
      input: {
        todos: [
          { id: "1", content: "Inspect agent plane", status: "completed" },
          { id: "2", content: "Add collision insights", status: "in_progress", activeForm: "Adding collision insights" },
        ],
      },
      partialInput: "",
      status: "ok",
      result: "",
      patch: null,
      parentId: null,
      approval: null,
      background: false,
      startedAt: 2000,
    });

    const updated = extractExecutionPlanFromTimeline(timeline);
    expect(updated.completed).toBe(1);
    expect(updated.inProgress).toBe(1);
    expect(updated.percent).toBe(50);
    expect(updated.activeStep?.label).toBe("Add collision insights");
  });

  it("falls back to ExitPlanMode markdown plan steps when TodoWrite is absent", () => {
    const timeline: ThreadState = emptyThread();
    timeline.items.push({
      kind: "tool",
      id: "p1",
      turn: 1,
      name: "ExitPlanMode",
      input: {
        plan: "1. Build fingerprint engine\n2. Wire Live Follow UI\n3. Run vitest suite",
      },
      partialInput: "",
      status: "ok",
      result: "",
      patch: null,
      parentId: null,
      approval: null,
      background: false,
      startedAt: 1000,
    });

    const plan = extractExecutionPlanFromTimeline(timeline);
    expect(plan.total).toBe(3);
    expect(plan.steps[0].source).toBe("plan_doc");
    expect(plan.steps[0].status).toBe("in_progress");
    expect(plan.steps[1].label).toBe("Wire Live Follow UI");
  });
});

describe("extractExecutionPlanFromRow", () => {
  it("projects activeSubagents on a PTY row into execution steps", () => {
    const row = makePlaneRow({
      activeSubagents: [
        { agentId: "sub-1", state: "completed", event: "subagent_stop", detail: "Audited store", changedMs: 1000 },
        { agentId: "sub-2", state: "running", event: "subagent_start", detail: "Running tests", changedMs: 2000 },
      ],
    });
    const plan = extractExecutionPlanFromRow(row);
    expect(plan.total).toBe(2);
    expect(plan.completed).toBe(1);
    expect(plan.inProgress).toBe(1);
    expect(plan.percent).toBe(50);
  });
});

describe("projectLiveFollow", () => {
  it("combines plane rows, Mavi threads, touched files, fingerprints, and collision insights", () => {
    const authRow = makePlaneRow({
      id: "auth",
      session: "Auth migration",
      sessionId: "pty-auth",
      worktreePath: "/repo/app/.claude/worktrees/auth",
      dirtyFiles: 3,
    });
    const maviTimeline = emptyThread();
    maviTimeline.items.push(
      {
        kind: "tool",
        id: "todo-1",
        turn: 1,
        name: "TodoWrite",
        input: {
          todos: [
            { id: "1", content: "Update shared router", status: "completed" },
            { id: "2", content: "Add unit tests", status: "in_progress" },
          ],
        },
        partialInput: "",
        status: "ok",
        result: "",
        patch: null,
        parentId: null,
        approval: null,
        background: false,
        startedAt: 1000,
      },
      {
        kind: "tool",
        id: "edit-1",
        turn: 1,
        name: "Edit",
        input: { file_path: "/repo/app/.claude/worktrees/radar/src/router.ts", old_string: "a", new_string: "b\nc" },
        partialInput: "",
        status: "ok",
        result: "",
        patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 2, lines: ["-a", "+b", "+c"] }],
        parentId: null,
        approval: null,
        background: false,
        startedAt: 1500,
      },
    );

    const maviRow = makeMaviRow({
      key: "mavi-radar",
      title: "Radar UI",
      root: "/repo/app/.claude/worktrees/radar",
    });

    const probe: PlaneProbe = {
      path: "/repo/app",
      label: "app",
      snapshot: makeSnapshot({ repo_path: "/repo/app" }),
      error: "",
      skipped: false,
      skipReason: "",
    };

    const result = projectLiveFollow({
      planeRows: [authRow],
      maviEntries: [{ row: maviRow, summary: null, timeline: maviTimeline }],
      probes: [probe],
      touchedBySession: {
        "pty-auth": [
          {
            path: "src/router.ts",
            repoPath: "/repo/app",
            artifact: false,
            touchCount: 2,
            firstTouchedAt: 9000,
            lastTouchedAt: 11_000,
          },
        ],
      },
      paths: PATH_OPTS,
    });

    expect(result.cards).toHaveLength(2);
    expect(result.summary.activeAgents).toBe(2);
    expect(result.summary.planCompleted).toBe(1);
    expect(result.summary.planTotal).toBe(2);
    expect(result.summary.totalModifiedFiles).toBe(1);

    // Cross-agent live overlap detected on src/router.ts
    expect(result.collisions).toHaveLength(1);
    expect(result.collisions[0].path).toBe("src/router.ts");
    expect(result.collisions[0].kind).toBe("live_overlap");
    expect(result.summary.collidingAgents).toBe(2);

    const authCard = result.cards.find((c) => c.id === "plane:auth")!;
    expect(authCard.unlistedDirtyCount).toBe(2); // dirtyFiles=3, 1 observed file -> 2 unlisted
    expect(authCard.collidingPaths.has("src/router.ts")).toBe(true);
    expect(authCard.fingerprint.digest).toMatch(/^fp-[0-9a-f]{8}$/);

    const maviCard = result.cards.find((c) => c.id === "mavi:mavi-radar")!;
    expect(maviCard.plan.completed).toBe(1);
    expect(maviCard.plan.total).toBe(2);
    expect(maviCard.fingerprint.totalAdded).toBe(2);
    expect(maviCard.fingerprint.totalRemoved).toBe(1);

    // Filtering and search
    const counts = countLiveFollowFilters(result.cards);
    expect(counts.all).toBe(2);
    expect(counts.colliding).toBe(2);
    expect(counts.plan).toBe(1);
    expect(filterLiveFollowCards(result.cards, "plan")).toHaveLength(1);
    expect(filterLiveFollowCards(result.cards, "all", "router.ts")).toHaveLength(2);
    expect(filterLiveFollowCards(result.cards, "all", maviCard.fingerprint.digest)).toHaveLength(1);
  });
});
