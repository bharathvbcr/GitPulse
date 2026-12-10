import { describe, expect, it } from "vitest";
import type { AgentRow } from "./plane";
import type { AgentInboxThread } from "./inboxTypes";
import type { ThreadRecord } from "../mavi/threads";
import {
  countUnifiedFilters,
  filterUnifiedRoster,
  projectUnifiedRoster,
} from "./unifiedRoster";

function makePlaneRow(over: Partial<AgentRow> = {}): AgentRow {
  return {
    id: "row-1",
    parentId: null,
    children: [],
    rollup: { descendants: 0, live: 0, attention: [], unobserved: 0, subagents: 0 },
    attentionObserved: true,
    repoPath: "/repos/GitPulse",
    repoLabel: "GitPulse",
    kind: "claude",
    session: "Fix the gate",
    checkout: "fix-gate",
    worktreePath: "/repos/GitPulse/.claude/worktrees/fix-gate",
    checkoutPath: "/repos/GitPulse/.claude/worktrees/fix-gate",
    origin: "checkout",
    presence: "live",
    presenceDetail: "Live terminal",
    attention: [],
    attentionLabel: "",
    attentionUrgency: null,
    attentionEvent: null,
    attentionChannel: null,
    attentionDetail: null,
    attentionAt: 1000,
    launcher: "claude",
    sessionId: "sess-1",
    fullyIdle: false,
    providerSessionId: null,
    parallelCount: 1,
    parallelFloor: false,
    dirtyFiles: 2,
    dirtyKnown: true,
    liveKey: "term-1",
    taskRunId: null,
    activeSubagents: [],
    outsideSessions: 0,
    ...over,
  };
}

function makeMaviRecord(over: Partial<ThreadRecord> = {}): ThreadRecord {
  return {
    key: "mavi-1",
    title: "Back off retries when the gateway times out",
    target: { kind: "local", root: "/repos/payments" },
    sessionId: "mavi-sess-1",
    conversationId: "conv-1",
    model: "claude-opus-5-5",
    createdAt: 1000,
    lastActivityAt: 2000,
    seenAt: 1000,
    movedToTerminalAt: null,
    ...over,
  };
}

function makeInboxThread(over: Partial<AgentInboxThread> = {}): AgentInboxThread {
  return {
    thread_key: "ask-42",
    status: "open",
    message_count: 1,
    created_at: "2026-12-09T10:00:00Z",
    updated_at: "2026-12-09T10:05:00Z",
    participants: ["claude-worker"],
    latest_msg: {
      id: "msg-1",
      thread_key: "ask-42",
      from_agent: "claude-worker",
      to_agent: "human",
      kind: "ask",
      subject: "Approve database migration",
      body: "Ready to run migration 0042?",
      created_at: "2026-12-09T10:05:00Z",
      ask: {
        kind: "review",
        prompt: "Approve database migration?",
      },
    },
    ...over,
  };
}

describe("unifiedRoster", () => {
  it("merges plane rows, Mavi threads, and open AgentInbox asks into one sorted list", () => {
    const runningRow = makePlaneRow({ id: "r-live", session: "Fix the gate", presence: "live" });
    const parkedRow = makePlaneRow({
      id: "r-parked",
      session: "gamma",
      presence: "on-disk",
      attention: ["blocked"],
      attentionLabel: "Git operation parked",
    });
    const idleRow = makePlaneRow({
      id: "r-idle",
      session: "cleanup",
      presence: "on-disk",
      attention: [],
    });
    const maviWaiting = makeMaviRecord({ key: "m-wait" });
    const inboxAsk = makeInboxThread({ thread_key: "ask-42" });

    const roster = projectUnifiedRoster({
      planeRows: [idleRow, runningRow, parkedRow],
      maviRecords: [maviWaiting],
      maviSummaryOf: () => ({ phase: "approval", touched: ["src/charge.test.ts"] }),
      maviStatusOf: () => "needs_you",
      inboxThreads: [inboxAsk],
      inboxRepoPath: "/repos/GitPulse",
    });

    expect(roster.map((item) => item.id)).toEqual([
      "inbox:ask-42",
      "mavi:m-wait",
      "plane:r-parked",
      "plane:r-live",
      "plane:r-idle",
    ]);

    const counts = countUnifiedFilters(roster);
    expect(counts).toEqual({
      all: 5,
      needs_action: 3,
      live: 2,
      idle: 1,
    });
  });

  it("filters by status pill and search query across all runtimes", () => {
    const roster = projectUnifiedRoster({
      planeRows: [
        makePlaneRow({ id: "r-live", session: "Fix the gate", presence: "live" }),
        makePlaneRow({ id: "r-idle", session: "Docs sweep", checkout: "docs-sweep", presence: "on-disk" }),
      ],
      maviRecords: [makeMaviRecord({ key: "m-1", title: "Back off retries" })],
      maviSummaryOf: () => ({ phase: "approval", touched: [] }),
      maviStatusOf: () => "needs_you",
      inboxThreads: [makeInboxThread({ thread_key: "ask-1" })],
      inboxRepoPath: "/repos/GitPulse",
    });

    expect(filterUnifiedRoster(roster, "needs_action").map((i) => i.id)).toEqual([
      "inbox:ask-1",
      "mavi:m-1",
    ]);
    expect(filterUnifiedRoster(roster, "live").map((i) => i.id)).toEqual([
      "mavi:m-1",
      "plane:r-live",
    ]);
    expect(filterUnifiedRoster(roster, "idle").map((i) => i.id)).toEqual(["plane:r-idle"]);
    expect(filterUnifiedRoster(roster, "all", "payments").map((i) => i.id)).toEqual(["mavi:m-1"]);
    expect(filterUnifiedRoster(roster, "all", "gate").map((i) => i.id)).toEqual(["plane:r-live"]);
  });

  it("scopes all runtimes to a repository when repoScope is set", () => {
    const roster = projectUnifiedRoster({
      planeRows: [
        makePlaneRow({ id: "r-gp", repoPath: "/repos/GitPulse", repoLabel: "GitPulse" }),
        makePlaneRow({ id: "r-pay", repoPath: "/repos/payments", repoLabel: "payments" }),
      ],
      maviRecords: [makeMaviRecord({ key: "m-pay", target: { kind: "local", root: "/repos/payments" } })],
      maviSummaryOf: () => ({ phase: "idle", touched: [] }),
      maviStatusOf: () => "idle",
      inboxThreads: [makeInboxThread({ thread_key: "ask-gp" })],
      inboxRepoPath: "/repos/GitPulse",
      repoScope: "/repos/payments",
    });

    expect(roster.map((i) => i.id).sort()).toEqual(["mavi:m-pay", "plane:r-pay"]);
  });
});
