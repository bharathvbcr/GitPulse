// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { AgentRow } from "../agents/plane";
import type { BranchInfo } from "../branches/types";
import type { PullRequestInfo } from "../github/types";
import type { TaskCard } from "../workbench/client";
import {
  ageSegments, agentState, assignedTo, assigneeText, currentAgents, DEADLINE_DAYS, deadlineDays, ownedBy, prBucket, prDetail, prSegments, rankPullRequests,
  liveShortfall, rankTasks, recentBranches, recentIssues, segmentSummary, threadState, worktreeSegments,
} from "./dashboard";
import { readDashboardTasks } from "./dashboardTasks";
import type { WorkRow } from "./projection";

const pr = (over: Partial<PullRequestInfo>): PullRequestInfo => ({
  number: 1, title: "t", state: "OPEN", head_ref: "h", base_ref: "main", url: "u", is_draft: false, ci_status: "success",
  created_at: "", updated_at: "", review_decision: "", first_review_at: "", ...over,
});
const task = (over: Partial<TaskCard>): TaskCard => ({
  id: "t", revision: 1, updated_at: 0, title: "t", kind: "feature", status: "backlog", priority: 2, severity: null, owner: null, due_at: null,
  labels: [], repository_ids: [], primary_repository_id: "r", home_workspace_id: null, position: 0, archived: false, completed_at: null, ...over,
});
const countOf = (segments: { key: string; count: number }[]) => Object.fromEntries(segments.map((s) => [s.key, s.count]));

describe("pull requests", () => {
  it("is ready only when approved with checks that passed or do not exist", () => {
    expect(prBucket(pr({ review_decision: "APPROVED" }))).toBe("ready");
    expect(prBucket(pr({ review_decision: "APPROVED", ci_status: "none" }))).toBe("ready");
    expect(prBucket(pr({ review_decision: "APPROVED", ci_status: "pending" }))).toBe("review");
    expect(prBucket(pr({ review_decision: "APPROVED", ci_status: "unknown" }))).toBe("review");
    expect(prBucket(pr({ review_decision: "APPROVED", ci_status: "failure" }))).toBe("failing");
    expect(prBucket(pr({ is_draft: true, ci_status: "failure" }))).toBe("draft");
  });

  it("ranks what needs someone first, then the most recent", () => {
    const list = [
      pr({ number: 1, is_draft: true }),
      pr({ number: 2, updated_at: "2026-01-01T00:00:00Z" }),
      pr({ number: 3, updated_at: "2026-02-01T00:00:00Z" }),
      pr({ number: 4, review_decision: "CHANGES_REQUESTED" }),
      pr({ number: 5, ci_status: "failure" }),
    ];
    expect(rankPullRequests(list).map((p) => p.number)).toEqual([5, 4, 3, 2, 1]);
    expect(countOf(prSegments(list))).toEqual({ failing: 1, changes: 1, ready: 0, review: 2, draft: 1 });
  });

  it("puts the reader's own first, whatever case the login is in, and claims none without a login", () => {
    const list = [pr({ number: 1, ci_status: "failure", assignees: ["bob"] }), pr({ number: 2, assignees: ["bob", "Ada"] })];
    expect(rankPullRequests(list, "ada").map((p) => p.number)).toEqual([2, 1]);
    expect(rankPullRequests(list, null).map((p) => p.number)).toEqual([1, 2]);
    const issue = (number: number, updated_at: string, assignees?: string[]) =>
      ({ number, title: "t", state: "OPEN", url: "u", labels: [], author: "a", updated_at, assignees });
    const issues = [issue(1, "2026-02-01T00:00:00Z"), issue(2, "2026-01-01T00:00:00Z", ["ada"])];
    expect(recentIssues(issues, "ada").map((i) => i.number)).toEqual([2, 1]);
    expect(recentIssues(issues).map((i) => i.number)).toEqual([1, 2]);
    expect(assignedTo(list[1], null)).toBe(false);
    expect(assigneeText(list[1], "ada")).toBe("assigned to you and 1 more");
    expect(assigneeText(list[1], null)).toBe("assigned to bob and 1 more");
    expect(assigneeText({}, "ada")).toBe("");
  });

  it("does not call unknown checks passed", () => {
    expect(prDetail(pr({ ci_status: "weird" }))).toBe("checks unknown");
    expect(prDetail(pr({ review_decision: "APPROVED" }))).toBe("approved · checks passed");
  });
});

describe("age and branches", () => {
  it("puts an unknown date in its own segment", () => {
    const now = 1_000 * 86_400;
    const ago = (days: number) => now - days * 86_400;
    const segments = ageSegments([ago(0), ago(7), ago(8), ago(31), ago(91), 0], now);
    expect(countOf(segments)).toEqual({ week: 2, month: 1, quarter: 1, older: 1, undated: 1 });
    expect(segmentSummary(segments)).toContain("No date 1");
    expect(segmentSummary([])).toBe("Nothing to show");
  });

  it("splits by is_remote alone and sorts unknown dates last", () => {
    const branch = (name: string, is_remote: boolean, at: number) => ({ name, is_remote, last_commit_timestamp: at }) as BranchInfo;
    const all = [branch("a", false, 0), branch("b", false, 5), branch("origin/release/HEAD", true, 3), branch("c", false, 9)];
    expect(recentBranches(all, false).map((b) => b.name)).toEqual(["c", "b", "a"]);
    expect(recentBranches(all, true).map((b) => b.name)).toEqual(["origin/release/HEAD"]);
  });
});

describe("worktrees", () => {
  it("counts each checkout once and never calls an unscanned one clean", () => {
    const binding = (path: string, dirty: number | null, over = {}) => ({
      worktree: { path, dirty_files: dirty, is_bare: false }, taskId: "", operation: null, operationChecked: true, ...over,
    });
    const rows = [
      { worktrees: [binding("/a", 2), binding("/b", 0)] },
      { worktrees: [binding("/b", 0), binding("/c", null), binding("/d", 0, { operationChecked: false }), binding("/e", 3, { operation: {} })] },
      { worktrees: [binding("/bare", null, { worktree: { path: "/bare", dirty_files: null, is_bare: true } })] },
    ] as unknown as WorkRow[];
    expect(countOf(worktreeSegments(rows))).toEqual({ blocked: 1, changed: 1, clean: 1, unknown: 2 });
  });
});

describe("tasks", () => {
  it("orders by deadline, then the reader's own, then progress and priority", () => {
    const list = [
      task({ id: "low", priority: 3 }), task({ id: "mine", owner: "me" }), task({ id: "late", due_at: 10 }),
      task({ id: "later", due_at: 20 }), task({ id: "started", status: "in_progress" }), task({ id: "urgent", priority: 0 }),
    ];
    expect(rankTasks(list, (t) => t.owner === "me").map((t) => t.id)).toEqual(["late", "later", "mine", "started", "urgent", "low"]);
  });

  it("matches an owner to the Git identity, and to nothing when either is missing", () => {
    const me = { name: "Grace Hopper", email: "grace@example.com" };
    for (const owner of ["grace hopper", "@grace", " GRACE@example.com "]) expect(ownedBy(owner, me)).toBe(true);
    for (const owner of [null, "", "@", "hopper"]) expect(ownedBy(owner, me)).toBe(false);
    expect(ownedBy("grace", null)).toBe(false);
    expect(ownedBy("grace", { name: null, email: null })).toBe(false);
  });

  it("puts each deadline in exactly one place", () => {
    const now = new Date(2026, 2, 5, 12).getTime();
    const due = (day: number, hour: number) => Math.floor(new Date(2026, 2, 5 + day, hour).getTime() / 1000);
    const list = [due(0, 9), due(0, 17), due(3, 0), due(DEADLINE_DAYS - 1, 23), due(DEADLINE_DAYS, 0), due(-4, 9)].map((due_at, i) => task({ id: `${i}`, due_at }));
    const { days, overdue, later } = deadlineDays([...list, task({ id: "none" })], now);
    expect(days).toHaveLength(DEADLINE_DAYS);
    expect(new Set(days.map((d) => d.key)).size).toBe(DEADLINE_DAYS);
    expect([days[0].count, days[3].count, days[DEADLINE_DAYS - 1].count, overdue, later]).toEqual([1, 1, 1, 2, 1]);
  });
});

describe("agents", () => {
  const row = (over: Partial<AgentRow>) => ({ origin: "terminal", presence: "live", attention: [], fullyIdle: false, children: [], ...over }) as unknown as AgentRow;
  it("counts running or asking rows, nested ones too, and no checkout on disk", () => {
    expect(agentState(row({ fullyIdle: true }))).toBe("idle");
    expect(agentState(row({ presence: "exited", attention: ["error"] }))).toBe("needs");
    expect(agentState(row({ presence: "on-disk", attention: ["dirty"] }))).toBeNull();
    expect(agentState(row({ origin: "session" }))).toBeNull();
    const found = currentAgents([row({ presence: "on-disk", children: [row({}), row({ attention: ["needs-you"] })] })]);
    expect(found.map((entry) => entry.state)).toEqual(["running", "needs"]);
  });
});

describe("agents seen by a partial read", () => {
  it("calls a thread whose turn ended idle, read or not", () => {
    const state = (status: string, needsAction = false) => threadState({ status, needsAction });
    expect([state("working"), state("background"), state("done"), state("idle"), state("review", true)])
      .toEqual(["running", "running", "idle", "idle", "needs"]);
  });

  it("names what it could not see, and says nothing when it saw everything", () => {
    const kind = (over = {}) => ({ kind: "codex", ok: true, error: "", sessions: 0, unverified: 0, truncated: false, ...over });
    const read = (kinds: ReturnType<typeof kind>[], ok = false) =>
      liveShortfall({ ok, sessions: 0, kinds, worktrees: [] }, (name) => name.toUpperCase());
    expect(read([kind()], true)).toBeNull();
    expect(liveShortfall(null, String)).toBeNull();
    expect(read([kind({ ok: false })])).toContain("check for CODEX");
    expect(read([kind({ unverified: 1 })])).toContain("Some CODEX");
    expect(read([kind()])).toContain("matched to a checkout");
  });
});

describe("readDashboardTasks", () => {
  const page = <T,>(items: T[], over = {}) => ({ items, total: items.length, shown: items.length, has_more: false, next_cursor: null, ...over });
  const repository = (id: string, identity_key: string) => ({ id, identity_key, name: id, remote_url: null, revision: 1, updated_at: 0 });
  const exact = { caseInsensitive: false };

  it("asks for no tasks when the store does not know the repository", async () => {
    const listTasks = vi.fn();
    const read = await readDashboardTasks(["/r"], exact, { listRepositories: async () => page([repository("x", "local:/other/.git")]), listTasks });
    expect(read).toEqual({ registered: false, counts: { in_progress: 0, review: 0, ready: 0, backlog: 0 }, tasks: [], truncated: false });
    expect(listTasks).not.toHaveBeenCalled();
  });

  it("finds a linked worktree's repository on a later page, and reports totals beyond the page", async () => {
    const listRepositories = vi.fn(async (cursor?: string) =>
      cursor ? page([repository("r", "local:/main/.git")]) : page([repository("x", "local:/x/.git")], { has_more: true, next_cursor: "2" }));
    const moved = task({ id: "moved" });
    const read = await readDashboardTasks(["/lanes/one", "/main"], exact, {
      listRepositories,
      listTasks: async (scope, status) => {
        expect(scope).toEqual({ kind: "repository", id: "r" });
        return status === "backlog" ? page([moved], { total: 300, has_more: true }) : status === "ready" ? page([moved]) : page([]);
      },
    });
    expect(read.counts).toEqual({ in_progress: 0, review: 0, ready: 1, backlog: 300 });
    expect(read.tasks).toHaveLength(1);
    expect(read.truncated).toBe(true);
    expect(read.registered).toBe(true);
  });

  it("rejects rather than report no tasks when it could not look", async () => {
    await expect(readDashboardTasks(["/r"], exact, { listRepositories: async () => { throw new Error("busy"); }, listTasks: vi.fn() })).rejects.toThrow("busy");
    await expect(readDashboardTasks(["/r"], exact, { listRepositories: async () => page([], { has_more: true, next_cursor: "n" }), listTasks: vi.fn() })).rejects.toThrow();
  });
});
