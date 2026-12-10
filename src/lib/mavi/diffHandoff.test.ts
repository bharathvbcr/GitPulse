import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { sendMock, openMock, setGlobalSurfaceMock, setActiveTabMock } = vi.hoisted(() => ({
  sendMock: vi.fn().mockResolvedValue(undefined),
  openMock: vi.fn().mockResolvedValue(undefined),
  setGlobalSurfaceMock: vi.fn(),
  setActiveTabMock: vi.fn(),
}));

vi.mock("./client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./client")>();
  return {
    ...actual,
    maviClient: {
      ...actual.maviClient,
      send: sendMock,
      events: vi.fn().mockResolvedValue({ entries: [], next_seq: 0, summary: null }),
      stop: vi.fn().mockResolvedValue(undefined),
    },
  };
});

vi.mock("../stores/interfaceStore", () => ({
  interfaceStore: {
    setGlobalSurface: setGlobalSurfaceMock,
  },
}));

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    setActiveTab: setActiveTabMock,
  },
}));

import { applyLine, emptyThread } from "./reduce";
import { maviStore } from "./store.svelte";
import { clearDiffMaviOrigin, sendToMaviThread, setDiffMaviOrigin } from "./navigate";
import type { MaviSummary } from "./types";
import type { ThreadRecord } from "./threads";

function makeRecord(overrides: Partial<ThreadRecord> = {}): ThreadRecord {
  return {
    key: "thread-1",
    sessionId: "mavi-sess-1",
    title: "Fix diff handoff",
    target: { kind: "local", root: "/repos/waylode" },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1000,
    lastActivityAt: 2000,
    seenAt: 2000,
    movedToTerminalAt: null,
    ...overrides,
  };
}

function makeSummary(overrides: Partial<MaviSummary> = {}): MaviSummary {
  return {
    id: "mavi-sess-1",
    backend: "claude",
    target: { kind: "local", root: "/repos/waylode" },
    mode: "ask",
    model: null,
    phase: "idle",
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1000,
    last_activity_ms: 2000,
    exit: null,
    exit_ok: true,
    last_turn: "ok",
    reconnecting: false,
    ...overrides,
  };
}

describe("Mavi thread-aware Diff handoff", () => {
  let openSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    vi.clearAllMocks();
    maviStore.records = [];
    maviStore.summaries = {};
    maviStore.timelines = {};
    maviStore.queues = {};
    maviStore.queuedAttachments = {};
    maviStore.drafts = {};
    maviStore.draftAttachments = {};
    maviStore.clearDiffOrigin();
    maviStore.panes = [{ id: "pane-test", key: null }];
    maviStore.focusedPaneId = "pane-test";
    openSpy = vi.spyOn(maviStore, "open").mockImplementation(openMock);
  });

  afterEach(() => {
    openSpy.mockRestore();
  });

  it("tracks and clears diffOrigin and clears it when forgetting the thread", () => {
    const rec = makeRecord();
    maviStore.records = [rec];
    setDiffMaviOrigin(rec.key, "/repos/waylode");
    expect(maviStore.diffOrigin).toEqual({ threadKey: "thread-1", repoPath: "/repos/waylode" });

    maviStore.forget(rec.key);
    expect(maviStore.diffOrigin).toBeNull();

    setDiffMaviOrigin("thread-2", "/repos/waylode");
    clearDiffMaviOrigin();
    expect(maviStore.diffOrigin).toBeNull();
  });

  it("findActiveThreadForRepo prefers the open pane thread, otherwise most recent live local match", () => {
    const older = makeRecord({ key: "t-old", sessionId: "s-old", lastActivityAt: 1000 });
    const newer = makeRecord({ key: "t-new", sessionId: "s-new", lastActivityAt: 5000 });
    const ended = makeRecord({ key: "t-end", sessionId: "s-end", lastActivityAt: 9000 });
    const otherRepo = makeRecord({
      key: "t-other",
      sessionId: "s-other",
      target: { kind: "local", root: "/repos/other" },
      lastActivityAt: 9999,
    });
    maviStore.records = [older, newer, ended, otherRepo];
    maviStore.summaries = {
      "s-old": makeSummary({ id: "s-old", phase: "idle" }),
      "s-new": makeSummary({ id: "s-new", phase: "working" }),
      "s-end": makeSummary({ id: "s-end", phase: "ended" }),
      "s-other": makeSummary({ id: "s-other", phase: "idle" }),
    };

    expect(maviStore.findActiveThreadForRepo("/repos/waylode/")?.key).toBe("t-new");

    maviStore.panes = [{ id: "pane-test", key: "t-old" }];
    expect(maviStore.findActiveThreadForRepo("/repos/waylode")?.key).toBe("t-old");
    expect(maviStore.findActiveThreadForRepo("/repos/none")).toBeNull();
  });

  it("sendToMaviThread navigates and sends immediately to a live idle thread", async () => {
    const rec = makeRecord();
    maviStore.records = [rec];
    maviStore.summaries[rec.sessionId!] = makeSummary({ phase: "idle" });

    const res = await sendToMaviThread(rec.key, "Please fix line 12");
    expect(res).toEqual({ ok: true, mode: "sent", queued: false });
    expect(setGlobalSurfaceMock).toHaveBeenCalledWith("repository");
    expect(setActiveTabMock).toHaveBeenCalledWith("mavi");
    expect(openMock).toHaveBeenCalledWith(rec.key);
    expect(sendMock).toHaveBeenCalledWith("mavi-sess-1", "Please fix line 12");
  });

  it("sendToMaviThread queues messages when the target thread is working", async () => {
    const rec = makeRecord();
    maviStore.records = [rec];
    maviStore.summaries[rec.sessionId!] = makeSummary({ phase: "working" });

    const res = await sendToMaviThread(rec.key, "Check edge case");
    expect(res).toEqual({ ok: true, mode: "sent", queued: true });
    expect(maviStore.queues[rec.key]).toEqual(["Check edge case"]);
    expect(sendMock).not.toHaveBeenCalled();
  });

  it("sendToMaviThread prefills the composer draft when the thread has ended or send fails", async () => {
    const rec = makeRecord();
    maviStore.records = [rec];
    maviStore.summaries[rec.sessionId!] = makeSummary({ phase: "ended" });

    const resEnded = await sendToMaviThread(rec.key, "Review note 1");
    expect(resEnded).toEqual({ ok: true, mode: "draft" });
    expect(maviStore.drafts[rec.key]).toBe("Review note 1");

    maviStore.summaries[rec.sessionId!] = makeSummary({ phase: "idle" });
    sendMock.mockRejectedValueOnce(new Error("agent disconnected"));
    const resFail = await sendToMaviThread(rec.key, "Review note 2");
    expect(resFail).toEqual({ ok: true, mode: "draft" });
    expect(maviStore.drafts[rec.key]).toBe("Review note 1\n\nReview note 2");
  });

  it("sendToMaviThread returns missing without navigating when thread does not exist", async () => {
    const res = await sendToMaviThread("nonexistent", "Hello");
    expect(res).toEqual({ ok: false, mode: "missing" });
    expect(setActiveTabMock).not.toHaveBeenCalled();
    expect(openMock).not.toHaveBeenCalled();
  });
});

describe("reduce mavi_turn_checkpoint", () => {
  it("records startRef and endRef per turn", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_turn_checkpoint",
        turn: 1,
        event: "turn_start",
        outcome: "captured",
        ref_name: "refs/gitpulse/turns/repo/001-start",
      }),
      1,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_turn_checkpoint",
        turn: 1,
        event: "turn_end",
        outcome: "captured",
        ref_name: "refs/gitpulse/turns/repo/002-end",
      }),
      2,
    );
    expect(state.turnCheckpoints?.[1]).toEqual({
      startRef: "refs/gitpulse/turns/repo/001-start",
      endRef: "refs/gitpulse/turns/repo/002-end",
    });
  });
});
