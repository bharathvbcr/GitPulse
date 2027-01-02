// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Delegated threads and the choice of agent in the store, against a fake
 * host: what becomes a thread, what never takes the person's place on screen,
 * what a resume sends, and handing a conversation to another agent.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Delegation, DelegationList } from "./delegation";
import { delegation } from "./delegationFixture";
import type { MaviSummary } from "./types";

const host = vi.hoisted(() => ({
  status: null as null | ((summary: unknown) => void),
  events: new Map<string, (event: { payload: unknown }) => void>(),
  calls: [] as [string, unknown][],
  list: null as unknown,
  duringList: null as null | (() => void),
  listError: null as Error | null,
  started: [] as Record<string, unknown>[],
  startError: null as Error | null,
  stopped: [] as string[],
  ends: true,
  live: [] as unknown[],
  replays: new Map<string, { seq: number; line: string }[]>(),
  nextId: 0,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    host.events.set(name, handler);
    return () => {};
  },
}));

vi.mock("../ipc/invoke", async (original) => ({
  ...(await original<typeof import("../ipc/invoke")>()),
  invoke: vi.fn(async (cmd: string, args?: { request?: Record<string, unknown> }) => {
    host.calls.push([cmd, args]);
    if (cmd === "cmd_mavi_delegations") {
      host.duringList?.();
      if (host.listError) throw host.listError;
      return host.list;
    }
    if (cmd === "cmd_list_branches") return [{ name: "mavi/work", is_current: true, is_remote: false }];
    return null;
  }),
}));

vi.mock("./client", () => ({
  MAVI_MODES: [],
  onMaviEvents: async () => () => {},
  onMaviStatus: async (handler: (summary: unknown) => void) => {
    host.status = handler;
    return () => {};
  },
  maviClient: {
    list: async () => host.live,
    start: async (request: Record<string, unknown>) => {
      if (host.startError) throw host.startError;
      host.started.push(request);
      host.nextId += 1;
      return summary(`s${host.nextId}`, { target: { kind: "local", root: String(request.repoPath) } });
    },
    events: async (id: string) => ({ entries: host.replays.get(id) ?? [], next_seq: 99, summary: summary(id) }),
    send: async () => 1,
    stop: async (id: string) => {
      host.stopped.push(id);
      if (host.ends) host.status!(summary(id, { phase: "ended" }));
    },
  },
}));

vi.mock("./childTabs.svelte", () => ({ childTabs: { forget: () => {} }, closeThreadChildren: async () => ({ closed: 0, skippedProtected: 0 }) }));

function summary(id: string, extra: Record<string, unknown> = {}): MaviSummary {
  return {
    id, backend: "claude", target: { kind: "local", root: "/repo" }, mode: "ask", model: null, phase: "idle", conversation_id: null, pending: 0,
    turns: 0, cost_usd: 0, touched: ["src/a.ts"], background_tasks: 0, started_at_ms: 1, last_activity_ms: 1, exit: null, exit_ok: true, last_turn: null, ...extra,
  } as MaviSummary;
}
const list = (...delegations: Delegation[]): DelegationList => ({ delegations, agents: [], max_running: 4, max_unfinished: 16 });
const called = (cmd: string) => host.calls.filter(([name]) => name === cmd).map(([, args]) => args);
const emitDelegation = (d: Delegation) => host.events.get("mavi-delegation")!({ payload: d });

let map: Map<string, string>;
async function fresh() {
  vi.resetModules();
  const { maviStore } = await import("./store.svelte");
  await maviStore.init();
  return maviStore;
}
const parentStart = { target: { kind: "local" as const, repoPath: "/repo" }, mode: "ask" as const, firstMessage: "go" };

beforeEach(() => {
  map = new Map();
  vi.stubGlobal("localStorage", { getItem: (k: string) => map.get(k) ?? null, setItem: (k: string, v: string) => void map.set(k, v), removeItem: (k: string) => void map.delete(k) });
  host.events.clear();
  Object.assign(host, { calls: [], list: list(), duringList: null, listError: null, started: [], startError: null, stopped: [], ends: true, live: [], nextId: 0 });
  host.replays.clear();
});
afterEach(() => vi.unstubAllGlobals());

describe("delegated threads", () => {
  it("become threads without taking a pane or focus, once they have a worktree", async () => {
    const store = await fresh();
    const parent = await store.create(parentStart);
    emitDelegation(delegation({ parent_key: parent, status: "queued", worktree: null, session_id: null }));
    expect(store.record("c1")).toBeUndefined();
    expect(store.delegationsFor(parent)).toHaveLength(1);
    expect(store.delegationsWithoutThread()).toHaveLength(1);

    emitDelegation(delegation({ parent_key: parent }));
    expect(store.record("c1")).toMatchObject({ parentKey: parent, delegationId: "d1", backend: "codex", sessionId: "s-c1", target: { root: "/repo-mavi-tests" } });
    expect(store.openKey).toBe(parent);
    expect(store.panes.map((p) => p.key)).toEqual([parent]);
    expect(store.delegationsWithoutThread()).toEqual([]);
  });

  it("keep an event that arrives while the list is being read", async () => {
    host.list = list(delegation({ status: "working" }));
    host.duringList = () => emitDelegation(delegation({ status: "completed", finished_at_ms: 9 }));
    const store = await fresh();
    expect(store.delegations.d1!.status).toBe("completed");
    expect(store.delegationsState).toBe("ready");
  });

  it("say when they could not be read, and threads work without them", async () => {
    host.listError = new Error("no such command");
    const store = await fresh();
    expect(store.delegationsState).toBe("failed");
    expect(store.delegationsError).toBe("no such command");
    expect(await store.create(parentStart)).toBeTruthy();
  });

  it("follow the host to a new session, but leave one the person resumed alone", async () => {
    const store = await fresh();
    emitDelegation(delegation({ status: "completed" }));
    emitDelegation(delegation({ status: "working", session_id: "s-next" }));
    expect(store.record("c1")!.sessionId).toBe("s-next");
    host.status!(summary("s-next", { phase: "ended" }));
    await store.resume("c1");
    expect(store.record("c1")!.sessionId).toBe("s1");
    emitDelegation(delegation({ status: "completed", session_id: "s-next", delivery: "delivered" }));
    expect(store.record("c1")!.sessionId).toBe("s1");

    // Nor once that session has ended: the host repeats the session it knew.
    await store.loadTimeline("c1");
    const timeline = store.timelines.c1;
    host.status!(summary("s1", { phase: "ended" }));
    host.list = list(delegation({ status: "completed", session_id: "s-next", delivery: "delivered" }));
    await store.refreshDelegations();
    emitDelegation(delegation({ status: "completed", session_id: "s-next", delivery: "acknowledged" }));
    expect(store.record("c1")!.sessionId).toBe("s1");
    expect(store.timelines.c1).toBe(timeline);
    // A move the host does make is still followed.
    emitDelegation(delegation({ status: "working", session_id: "s-later" }));
    expect(store.record("c1")!.sessionId).toBe("s-later");
  });

  it("come back when a finished one that was removed is put to work again", async () => {
    const store = await fresh();
    emitDelegation(delegation({ status: "completed", finished_at_ms: 9 }));
    store.forget("c1");
    emitDelegation(delegation({ status: "completed", finished_at_ms: 9, delivery: "delivered" }));
    expect(store.record("c1")).toBeUndefined();
    emitDelegation(delegation({ status: "queued" }));
    emitDelegation(delegation({ status: "needs_you", session_id: "s-next" }));
    expect(store.record("c1")).toMatchObject({ sessionId: "s-next", delegationId: "d1" });
  });

  it("are unknown, not none, for a local thread until the list is read, and its removal tells the host", async () => {
    host.listError = new Error("no answer");
    const store = await fresh();
    const parent = await store.create(parentStart);
    expect(store.delegationsUnknown(parent)).toBe(true);
    host.listError = null;
    await store.refreshDelegations();
    expect(store.delegationsUnknown(parent)).toBe(false);
    host.listError = new Error("no answer");
    await store.refreshDelegations();
    store.forget(parent);
    expect(called("cmd_mavi_delegations_forget")).toEqual([{ parentKey: parent }]);
  });

  it("end when their parent is removed, stay in the list, and are not brought back", async () => {
    const store = await fresh();
    const parent = await store.create(parentStart);
    emitDelegation(delegation({ parent_key: parent }));
    expect(store.unfinishedDelegations(parent)).toHaveLength(1);
    store.forget(parent);
    expect(called("cmd_mavi_delegations_forget")).toEqual([{ parentKey: parent }]);
    emitDelegation(delegation({ parent_key: parent, status: "stopped" }));
    expect(store.delegations).toEqual({});
    expect(store.records.map((r) => r.key)).toEqual(["c1"]);

    emitDelegation(delegation({ id: "d2", child_key: "c2", parent_key: "other" }));
    store.forget("c2");
    expect(called("cmd_mavi_delegation_stop")).toEqual([{ id: "d2" }]);
    emitDelegation(delegation({ id: "d2", child_key: "c2", parent_key: "other", status: "stopped" }));
    expect(store.record("c2")).toBeUndefined();
  });

  it("are listed as untracked after a restart, when the host knows none", async () => {
    const store = await fresh();
    const parent = await store.create(parentStart);
    emitDelegation(delegation({ parent_key: parent, session_id: null }));
    const again = await fresh();
    expect(again.delegationsFor(parent)).toEqual([]);
    expect(again.untrackedChildren(parent).map((r) => r.key)).toEqual(["c1"]);
  });
});

describe("the agent of a thread", () => {
  it("is sent on start and again on resume; an ACP agent is never asked for its old conversation", async () => {
    const store = await fresh();
    const codex = await store.create({ ...parentStart, backend: "codex" });
    host.status!(summary("s1", { phase: "ended", conversation_id: "t-1" }));
    await store.resume(codex);
    expect(host.started[1]).toMatchObject({ backend: "codex", resume: "t-1", threadKey: codex });

    const acp = await store.create({ ...parentStart, backend: "acp", launcherId: "goose" });
    expect(host.started[2]).toMatchObject({ backend: "acp", launcherId: "goose" });
    host.status!(summary("s3", { phase: "ended", conversation_id: "x" }));
    await store.resume(acp);
    expect(host.started[3]).toMatchObject({ backend: "acp", launcherId: "goose" });
    expect(host.started[3]).not.toHaveProperty("resume");

    await store.create(parentStart);
    expect(host.started[4]).not.toHaveProperty("backend");
  });

  it("refuses files before they are queued for an agent that takes none", async () => {
    const store = await fresh();
    const key = await store.create({ ...parentStart, backend: "manvi" });
    const file = { id: "f", kind: "file", name: "a.txt", path: "/a.txt" } as never;
    await expect(store.send(key, "look", [file])).rejects.toThrow("Manvi threads can't take attached files");
    expect(store.queuedAttachments[key] ?? []).toEqual([]);
  });

  it("never matches another agent's thread to a Claude Code conversation id", async () => {
    const store = await fresh();
    const key = await store.create({ ...parentStart, backend: "codex" });
    host.status!(summary("s1", { phase: "ended", conversation_id: "same" }));
    expect(await store.adopt({ root: "/repo", conversationId: "same", mode: "ask" })).not.toBe(key);
  });
});

describe("continuing with another agent", () => {
  async function talked() {
    host.replays.set("s1", [{ seq: 1, line: JSON.stringify({ type: "mavi_user", text: "Fix the parser", turn: 1 }) }]);
    const store = await fresh();
    const { continueWithAgent, canContinueInTerminal } = await import("./handoff");
    const key = await store.create(parentStart);
    return { store, key, continueWithAgent, canContinueInTerminal };
  }
  const codex = { backend: "codex" as const, launcherId: null, mode: "ask" as const };

  it("ends the source, starts in the same worktree, and holds the recap instead of sending it", async () => {
    const { store, key, continueWithAgent, canContinueInTerminal } = await talked();
    store.setDraft(key, "half a thought");
    const attachment = { id: "img-1", kind: "image" as const, name: "shot.png", path: "/shot.png", relativePath: null, mimeType: null, sizeBytes: null };
    store.setDraftAttachments(key, [attachment]);
    const result = await continueWithAgent(key, codex);
    expect(result.ok).toBe(true);
    const next = result.key!;
    expect(host.stopped).toEqual(["s1"]);
    expect(host.started[1]).toMatchObject({ backend: "codex", repoPath: "/repo", threadKey: next });
    expect(store.record(next)).toMatchObject({ handedOffFrom: key, backend: "codex" });
    expect(store.record(key)).toMatchObject({ handedOffTo: next });
    const held = store.sharedContext[next]![0]!;
    expect(held.text).toContain("not a new request");
    expect(held.text).toContain("Branch: mavi/work");
    expect(held.text).toContain("src/a.ts");
    expect(held.text).toContain("Fix the parser");
    expect(store.drafts[next]).toBe("half a thought");
    expect(store.drafts[key] ?? "").toBe("");
    expect(store.draftAttachments[next]).toEqual([attachment]);
    expect(store.draftAttachments[key] ?? []).toEqual([]);
    expect(canContinueInTerminal(store.record(next)!)).toMatchObject({ ok: false });
  });

  it("preserves draft attachments when continuing with an ACP agent", async () => {
    const { store, key, continueWithAgent } = await talked();
    const attachment = { id: "log-1", kind: "file" as const, name: "trace.log", path: "/trace.log", relativePath: null, mimeType: null, sizeBytes: null };
    store.setDraftAttachments(key, [attachment]);
    const result = await continueWithAgent(key, { backend: "acp", launcherId: "goose", mode: "ask" });
    expect(result.ok).toBe(true);
    const next = result.key!;
    expect(store.draftAttachments[next]).toEqual([attachment]);
    expect(store.draftAttachments[key] ?? []).toEqual([]);
  });

  it("starts nothing while the source is still running", async () => {
    vi.useFakeTimers();
    try {
      const { store, key, continueWithAgent } = await talked();
      host.ends = false;
      const pending = continueWithAgent(key, codex);
      await vi.advanceTimersByTimeAsync(120_000);
      expect(await pending).toMatchObject({ ok: false, reason: expect.stringContaining("did not stop in time") });
      expect(host.started).toHaveLength(1);
      expect(store.records).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("leaves the source resumable, and says so, when the new agent does not start", async () => {
    const { store, key, continueWithAgent } = await talked();
    store.setDraft(key, "keep me");
    host.startError = new Error("codex is not installed.");
    const result = await continueWithAgent(key, codex);
    expect(result).toMatchObject({ ok: false, reason: expect.stringMatching(/codex is not installed\..*resume it here/) });
    expect(store.record(key)).not.toHaveProperty("handedOffTo");
    expect(store.drafts[key]).toBe("keep me");
  });

  it("refuses, ending nothing, with work queued, delegated or running, or nothing said yet", async () => {
    const { store, key, continueWithAgent } = await talked();
    host.status!(summary("s1", { phase: "working" }));
    expect(await continueWithAgent(key, codex)).toMatchObject({ ok: false, reason: expect.stringContaining("turn to end") });
    host.status!(summary("s1"));
    store.queues[key] = ["later"];
    expect(await continueWithAgent(key, codex)).toMatchObject({ ok: false, reason: expect.stringContaining("queued") });
    store.queues[key] = [];
    emitDelegation(delegation({ parent_key: key }));
    expect(await continueWithAgent(key, codex)).toMatchObject({ ok: false, reason: expect.stringContaining("still running") });
    emitDelegation(delegation({ parent_key: key, status: "completed" }));
    host.replays.clear();
    const silent = await store.create(parentStart);
    expect(await continueWithAgent(silent, codex)).toMatchObject({ ok: false, reason: expect.stringContaining("no messages") });
    expect(host.stopped).toEqual([]);
  });
});
