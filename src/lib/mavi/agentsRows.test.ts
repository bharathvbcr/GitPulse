import { describe, expect, it } from "vitest";
import { matchesMaviFilter, maviAgentRows, maviHeadline } from "./agentsRows";
import { countAgentFilters } from "../agents/viewModel";
import type { AgentFilter, AgentRow } from "../agents/plane";
import type { ThreadRecord, ThreadStatus } from "./threads";
import type { MaviPhase } from "./types";

const record = (key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key,
  sessionId: `s-${key}`,
  title: `Thread ${key}`,
  target: { kind: "local", root: "/code/app" },
  mode: "ask",
  model: null,
  conversationId: null,
  createdAt: 0,
  lastActivityAt: 0,
  seenAt: 0,
  movedToTerminalAt: null,
  ...extra,
});

const phases: Record<string, MaviPhase | null> = { a: "approval", b: "working", c: "ended", d: null, e: "idle" };
const statuses: Record<string, ThreadStatus> = { a: "needs_you", b: "working", c: "failed", d: "not_running", e: "idle" };
const records = [
  record("e", { lastActivityAt: 5 }),
  record("d", { conversationId: "x" }),
  record("c"),
  record("b"),
  record("a"),
  record("s", { target: { kind: "ssh", host: "gpu", dir: "~/x" } }),
];
const summaryOf = (r: ThreadRecord) => (phases[r.key] ? { phase: phases[r.key]!, touched: ["a.ts", "b.ts"] } : null);
const statusOf = (r: ThreadRecord) => statuses[r.key] ?? "not_running";
const same = (a: string, b: string) => a === b;

describe("maviAgentRows", () => {
  it("lists every thread, most urgent first, with presence and attention words", () => {
    const rows = maviAgentRows(records, summaryOf, statusOf, { filter: "all", scope: null, sameRepo: same });
    expect(rows.map((r) => r.key)).toEqual(["a", "b", "c", "e", "d", "s"]);
    expect(rows[0]).toMatchObject({ presence: "Waiting for you", attention: "Needs you", live: true, needsAction: true, edited: 2 });
    expect(rows.find((r) => r.key === "d")).toMatchObject({ presence: "Not running (can resume)", live: false, edited: null });
    expect(rows.find((r) => r.key === "s")).toMatchObject({ ssh: true, where: "gpu:~/x", root: null });
  });

  it("applies the window's filters the way the plane means them", () => {
    const keys = (filter: "attention" | "live" | "parallel") =>
      maviAgentRows(records, summaryOf, statusOf, { filter, scope: null, sameRepo: same }).map((r) => r.key);
    expect(keys("attention")).toEqual(["a", "c"]);
    expect(keys("live")).toEqual(["a", "b", "e"]);
    expect(keys("parallel")).toEqual([]);
  });

  it("keeps a repository scope, which an SSH thread never matches", () => {
    const scoped = maviAgentRows(records, summaryOf, statusOf, { filter: "all", scope: "/code/other", sameRepo: same });
    expect(scoped).toEqual([]);
    expect(maviAgentRows(records, summaryOf, statusOf, { filter: "all", scope: "/code/app", sameRepo: same }).some((r) => r.ssh)).toBe(false);
  });

  it("says a moved conversation is in a terminal tab", () => {
    const [row] = maviAgentRows([record("m", { movedToTerminalAt: 1 })], () => ({ phase: "ended", touched: [] }), () => "not_running", {
      filter: "all",
      scope: null,
      sameRepo: same,
    });
    expect(row!.presence).toBe("In a terminal tab");
  });

  it("supports all six filter modes including notifications (done) and empty gaps/parallel", () => {
    const extraPhases: Record<string, MaviPhase | null> = {
      ...phases,
      f: "idle",
      g: "idle",
    };
    const extraStatuses: Record<string, ThreadStatus> = {
      ...statuses,
      f: "done",
      g: "review",
    };
    const allRecords = [
      ...records,
      record("f", { lastActivityAt: 10 }),
      record("g", { lastActivityAt: 8 }),
    ];
    const extraSummaryOf = (r: ThreadRecord) => (extraPhases[r.key] ? { phase: extraPhases[r.key]!, touched: [] } : null);
    const extraStatusOf = (r: ThreadRecord) => extraStatuses[r.key] ?? "not_running";
    const keys = (filter: AgentFilter) =>
      maviAgentRows(allRecords, extraSummaryOf, extraStatusOf, { filter, scope: null, sameRepo: same }).map((r) => r.key);

    expect(keys("all")).toEqual(["a", "b", "c", "g", "f", "e", "d", "s"]);
    expect(keys("attention")).toEqual(["a", "c", "g"]);
    expect(keys("notifications")).toEqual(["f"]);
    expect(keys("gaps")).toEqual([]);
    expect(keys("live")).toEqual(["a", "b", "g", "f", "e"]);
    expect(keys("parallel")).toEqual([]);

    const doneRow = maviAgentRows(allRecords, extraSummaryOf, extraStatusOf, { filter: "notifications", scope: null, sameRepo: same })[0]!;
    expect(doneRow).toMatchObject({ key: "f", status: "done", attention: "Done", needsAction: false });
    expect(matchesMaviFilter(doneRow, "notifications")).toBe(true);
    expect(matchesMaviFilter(doneRow, "gaps")).toBe(false);
    expect(matchesMaviFilter(doneRow, "parallel")).toBe(false);
  });

  it("contributes combined filter badge counts across all six filters", () => {
    const extraPhases: Record<string, MaviPhase | null> = { ...phases, f: "idle", g: "idle" };
    const extraStatuses: Record<string, ThreadStatus> = { ...statuses, f: "done", g: "review" };
    const allRecords = [...records, record("f"), record("g")];
    const scopedMavi = maviAgentRows(
      allRecords,
      (r) => (extraPhases[r.key] ? { phase: extraPhases[r.key]!, touched: [] } : null),
      (r) => extraStatuses[r.key] ?? "not_running",
      { filter: "all", scope: null, sameRepo: same },
    );
    const planeRow = (id: string, over: Partial<AgentRow>): AgentRow => ({
      id,
      parentId: null,
      children: [],
      rollup: { descendants: 0, live: 0, attention: [], unobserved: 0, subagents: 0 },
      attentionObserved: true,
      repoPath: "/code/app",
      repoLabel: "app",
      kind: "claude",
      launcher: "claude",
      session: id,
      checkout: `agent/${id}`,
      worktreePath: `/code/app/.claude/worktrees/${id}`,
      checkoutPath: `/code/app/.claude/worktrees/${id}`,
      origin: "checkout",
      presence: "live",
      presenceDetail: "Live",
      attention: [],
      attentionLabel: "",
      attentionUrgency: null,
      attentionEvent: null,
      attentionChannel: null,
      attentionDetail: null,
      attentionAt: null,
      sessionId: null,
      fullyIdle: false,
      providerSessionId: null,
      parallelCount: 1,
      parallelFloor: false,
      dirtyFiles: 0,
      dirtyKnown: true,
      liveKey: null,
      taskRunId: null,
      outsideSessions: 0,
      activeSubagents: [],
      ...over,
    });
    const scopedPlane = [
      planeRow("p-ask", { presence: "live", attention: ["needs-you"], parallelCount: 2 }),
      planeRow("p-gap", { presence: "on-disk", attention: ["unmeasured"], parallelCount: 2 }),
    ];

    expect(countAgentFilters(scopedPlane, scopedMavi)).toEqual({
      all: 10,
      attention: 5,
      notifications: 1,
      gaps: 1,
      live: 6,
      parallel: 2,
    });
  });
});

describe("maviHeadline", () => {
  it("counts threads, running ones and those waiting", () => {
    const rows = maviAgentRows(records, summaryOf, statusOf, { filter: "all", scope: null, sameRepo: same });
    expect(maviHeadline(rows)).toBe("6 Mavi threads, 3 running, 1 waiting for you");
    expect(maviHeadline([])).toBe("");
  });
});
