import { beforeEach, describe, expect, it, vi } from "vitest";
import { emptyThread } from "./reduce";
import { maviStore } from "./store.svelte";
import { findActiveThreadForWorktree, sendToMaviForWorktree } from "./navigate";
import type { ThreadRecord } from "./threads";
import type { MaviSummary } from "./types";

function makeRecord(overrides: Partial<ThreadRecord> & { key: string }): ThreadRecord {
  return {
    sessionId: `mavi-${overrides.key}`,
    title: `Thread ${overrides.key}`,
    target: { kind: "local", root: "/repos/demo" },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 10,
    seenAt: 10,
    movedToTerminalAt: null,
    ...overrides,
  };
}

function makeSummary(id: string, phase: MaviSummary["phase"]): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repos/demo" },
    mode: "ask",
    model: null,
    phase,
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 10,
    exit: null,
    exit_ok: true,
    last_turn: "ok",
  };
}

beforeEach(() => {
  vi.restoreAllMocks();
  maviStore.records = [];
  maviStore.summaries = {};
  maviStore.timelines = {};
  maviStore.drafts = {};
  maviStore.panes = [{ id: "p1", key: null }];
  maviStore.focusedPaneId = "p1";
  maviStore.composeRequest = null;
});

describe("mavi/navigate active worktree routing", () => {
  it("resolves the active local thread for the worktree and ignores ended or SSH threads", () => {
    const ended = makeRecord({ key: "ended", lastActivityAt: 100 });
    const ssh = makeRecord({ key: "ssh", target: { kind: "ssh", host: "dev", dir: "/repos/demo" }, lastActivityAt: 200 });
    const older = makeRecord({ key: "older", lastActivityAt: 20 });
    const newer = makeRecord({ key: "newer", lastActivityAt: 50 });
    maviStore.records = [ended, ssh, older, newer];
    maviStore.summaries = {
      "mavi-ended": makeSummary("mavi-ended", "ended"),
      "mavi-ssh": makeSummary("mavi-ssh", "idle"),
      "mavi-older": makeSummary("mavi-older", "idle"),
      "mavi-newer": makeSummary("mavi-newer", "idle"),
    };

    expect(findActiveThreadForWorktree("/repos/demo/")?.key).toBe("newer");

    // Prefers the currently focused thread when it matches.
    maviStore.panes = [{ id: "p1", key: "older" }];
    expect(findActiveThreadForWorktree("/repos/demo")?.key).toBe("older");
  });

  it("sends review comments directly to an idle active thread", async () => {
    const rec = makeRecord({ key: "t1" });
    maviStore.records = [rec];
    maviStore.summaries = { "mavi-t1": makeSummary("mavi-t1", "idle") };
    maviStore.timelines = { t1: emptyThread() };

    const openSpy = vi.spyOn(maviStore, "open").mockResolvedValue();
    const sendSpy = vi.spyOn(maviStore, "send").mockResolvedValue();

    const result = await sendToMaviForWorktree("Fix line 12", "/repos/demo");

    expect(result).toEqual({ mode: "sent", threadKey: "t1" });
    expect(openSpy).toHaveBeenCalledWith("t1");
    expect(sendSpy).toHaveBeenCalledWith("t1", "Fix line 12");
    expect(maviStore.composeRequest).toBeNull();
  });

  it("prefills the active thread draft when the agent is currently working", async () => {
    const rec = makeRecord({ key: "t1" });
    maviStore.records = [rec];
    maviStore.summaries = { "mavi-t1": makeSummary("mavi-t1", "working") };
    maviStore.timelines = { t1: emptyThread() };

    const openSpy = vi.spyOn(maviStore, "open").mockResolvedValue();
    const sendSpy = vi.spyOn(maviStore, "send").mockResolvedValue();

    const result = await sendToMaviForWorktree("Fix line 12", "/repos/demo");

    expect(result).toEqual({ mode: "prefilled", threadKey: "t1" });
    expect(openSpy).toHaveBeenCalledWith("t1");
    expect(sendSpy).not.toHaveBeenCalled();
    expect(maviStore.drafts.t1).toBe("Fix line 12");
  });

  it("falls back to composeMaviThread when no active thread matches the worktree", async () => {
    const rec = makeRecord({ key: "other", target: { kind: "local", root: "/repos/elsewhere" } });
    maviStore.records = [rec];
    maviStore.summaries = { "mavi-other": makeSummary("mavi-other", "idle") };

    const result = await sendToMaviForWorktree("Fix line 12", "/repos/demo");

    expect(result).toEqual({ mode: "composed" });
    expect(maviStore.composeRequest?.message).toBe("Fix line 12");
  });
});
