// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The Mavi store against a fake host. The host's own rules (one live thread
 * per worktree, phases, sequence numbers) are the Rust side's to test; this
 * pins down what the page does with them: replays, the queue, drafts kept
 * across a quit, resume and adopt, forget, and what counts as seen.
 */
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviAttachmentDraft, MaviAttachmentInput, MaviDiscoveredSession, MaviEntry, MaviSummary } from "./types";
import { MAX_SHARED_CONTEXTS as MAX_SHARES } from "./sharedContext";

/** Mirrors `MAX_MAVI_PANES`; the store module is imported fresh per test, so the constant is restated. */
const MAX_PANES = 4;

type Handler<T> = (value: T) => void;

const host = vi.hoisted(() => {
  const state = {
    entries: null as null | ((id: string, entries: { seq: number; line: string }[]) => void),
    status: null as null | ((summary: unknown) => void),
    live: [] as unknown[],
    replays: new Map<string, { entries: { seq: number; line: string }[] }>(),
    histories: new Map<string, { status: string; lines: string[]; turns: number; truncated: boolean; reason: string | null }>(),
    historyCalls: [] as unknown[],
    historyDeferred: null as null | (() => Promise<{ status: string; lines: string[]; turns: number; truncated: boolean; reason: string | null }>),
    nextId: 0,
    started: [] as unknown[],
    sent: [] as { id: string; text: string; attachments?: readonly MaviAttachmentInput[] }[],
    sendError: null as Error | null,
    steered: [] as { id: string; text: string; attachments?: readonly MaviAttachmentInput[] }[],
    steerError: null as Error | null,
    modes: new Map<string, string>(),
    efforts: new Map<string, string | null>(),
    setModes: [] as { id: string; mode: string; acknowledged: boolean }[],
    setModeError: null as Error | null,
    setModels: [] as { id: string; model: string | null }[],
    setModelError: null as Error | null,
    setEfforts: [] as { id: string; effort: string | null }[],
    setEffortError: null as Error | null,
    discovered: [] as unknown[],
    discoverPartial: false,
    discoverError: null as Error | null,
    discoverCalls: [] as unknown[],
  };
  return state;
});

vi.mock("./client", () => ({
  MAVI_MODES: [],
  onMaviEvents: async (handler: (id: string, entries: MaviEntry[]) => void) => {
    host.entries = handler;
    return () => {};
  },
  onMaviStatus: async (handler: Handler<MaviSummary>) => {
    host.status = handler as (summary: unknown) => void;
    return () => {};
  },
  maviClient: {
    list: vi.fn(async () => host.live),
    start: vi.fn(async (request: { repoPath?: string; host?: string; dir?: string; runnerId?: string; mode: string; effort?: string; resume?: string; backend?: string }) => {
      host.started.push(request);
      host.nextId += 1;
      const id = `s${host.nextId}`;
      host.modes.set(id, request.mode);
      host.efforts.set(id, request.effort ?? null);
      const target = request.repoPath ? { kind: "local", root: request.repoPath } : { kind: "ssh", host: request.host, dir: request.dir, runner_id: request.runnerId ?? null };
      return summary(id, { target, mode: request.mode, effort: request.effort ?? null, backend: request.backend ?? "claude", conversation_id: request.resume ?? null });
    }),
    events: vi.fn(async (id: string) => ({
      entries: host.replays.get(id)?.entries ?? [],
      summary: summary(id, { mode: host.modes.get(id) ?? "ask", effort: host.efforts.get(id) ?? null }),
    })),
    history: vi.fn(async (request: { conversationId: string; repoPath?: string; host?: string; dir?: string }) => {
      host.historyCalls.push(request);
      if (host.historyDeferred) return host.historyDeferred();
      return (
        host.histories.get(request.conversationId) ?? {
          status: "absent",
          lines: [],
          turns: 0,
          truncated: false,
          reason: "Claude Code saved no conversation with this id.",
        }
      );
    }),
    send: vi.fn(async (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) => {
      if (host.sendError) throw host.sendError;
      host.sent.push(attachments?.length ? { id, text, attachments } : { id, text });
      return 1;
    }),
    steer: vi.fn(async (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) => {
      if (host.steerError) throw host.steerError;
      host.steered.push(attachments?.length ? { id, text, attachments } : { id, text });
      return 1;
    }),
    answer: vi.fn(async () => {}),
    setMode: vi.fn(async (id: string, mode: string, acknowledged = false) => {
      if (host.setModeError) throw host.setModeError;
      host.setModes.push({ id, mode, acknowledged });
      host.modes.set(id, mode);
      return summary(id, { mode, phase: "idle" });
    }),
    setModel: vi.fn(async (id: string, model: string | null) => {
      if (host.setModelError) throw host.setModelError;
      host.setModels.push({ id, model });
      return summary(id, { model, phase: "idle" });
    }),
    setEffort: vi.fn(async (id: string, effort: string | null) => {
      if (host.setEffortError) throw host.setEffortError;
      host.setEfforts.push({ id, effort });
      host.efforts.set(id, effort);
      return summary(id, { effort, phase: "idle" });
    }),
    interrupt: vi.fn(async () => {}),
    scheduleResume: vi.fn(async (id: string) => summary(id, { resume: { at_ms: 9, attempt: 1, max: 3 } })),
    cancelResume: vi.fn(async (id: string) => summary(id)),
    stop: vi.fn(async () => {}),
    discoverSessions: vi.fn(async (request: unknown) => {
      host.discoverCalls.push(request);
      if (host.discoverError) throw host.discoverError;
      return { sessions: host.discovered, partial: host.discoverPartial };
    }),
  },
}));

const closed = vi.hoisted(() => ({ keys: [] as string[], waiting: {} as Record<string, number> }));
vi.mock("./childTabs.svelte", () => ({
  childTabs: { forget: () => {}, waiting: (key: string) => closed.waiting[key] ?? 0 },
  closeThreadChildren: vi.fn(async (key: string) => {
    closed.keys.push(key);
    return { closed: 0, skippedProtected: 0 };
  }),
}));

function summary(id: string, extra: Record<string, unknown> = {}): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    effort: null,
    phase: "ready",
    conversation_id: null,
    pending: 0,
    turns: 0,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
    thread_key: null,
    parent_key: null,
    launcher_id: null,
    ...extra,
  } as MaviSummary;
}

const line = (value: unknown) => JSON.stringify(value);

class MemoryStorage {
  map = new Map<string, string>();
  getItem(key: string) {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string) {
    this.map.set(key, value);
  }
  removeItem(key: string) {
    this.map.delete(key);
  }
}

let storage: MemoryStorage;

async function freshStore() {
  vi.resetModules();
  const { maviStore } = await import("./store.svelte");
  await maviStore.init();
  return maviStore;
}

beforeEach(() => {
  storage = new MemoryStorage();
  vi.stubGlobal("localStorage", storage);
  host.entries = null;
  host.status = null;
  host.live = [];
  host.replays.clear();
  host.histories.clear();
  host.historyCalls = [];
  host.historyDeferred = null;
  host.nextId = 0;
  host.started = [];
  host.sent = [];
  host.sendError = null;
  host.steered = [];
  host.steerError = null;
  host.modes.clear();
  host.efforts.clear();
  host.setModes = [];
  host.setModels = [];
  host.setModelError = null;
  host.setEfforts = [];
  host.setEffortError = null;
  host.setModeError = null;
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("maviStore", () => {
  it("starts a thread, sends its first message and replays what the host kept", async () => {
    const store = await freshStore();
    host.replays.set("s1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "hello", turn: 1 }) }] });
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Fix the build" });
    expect(store.record(key)).toMatchObject({ sessionId: "s1", title: "Fix the build" });
    expect(host.sent).toEqual([{ id: "s1", text: "Fix the build" }]);
    expect(store.timelines[key]!.items.map((i) => i.kind)).toEqual(["user"]);
    expect(store.openKey).toBe(key);
    // Live lines go to the loaded timeline.
    host.entries!("s1", [{ seq: 2, line: line({ type: "mavi_user", text: "again", turn: 2 }) }]);
    expect(store.timelines[key]!.items).toHaveLength(2);
    expect(store.recordFor("s1")?.key).toBe(key);
  });

  describe("a replay that failed", () => {
    const user = (seq: number, text: string) => ({ seq, line: line({ type: "mavi_user", text, turn: seq }) });

    /** A thread whose agent still runs, found again by a page that has just started. */
    async function reopened() {
      const { THREADS_STORAGE_KEY } = await import("./threads");
      storage.setItem(
        THREADS_STORAGE_KEY,
        JSON.stringify([{ key: "k", sessionId: "mavi-1", title: "T", target: { kind: "local", root: "/repo" }, mode: "ask", createdAt: 1, lastActivityAt: 1, seenAt: 1 }]),
      );
      host.live = [summary("mavi-1", { phase: "idle" })];
      host.replays.set("mavi-1", { entries: [user(1, "one"), user(2, "two")] });
      const store = await freshStore();
      const { maviClient } = await import("./client");
      const events = vi.mocked(maviClient.events);
      events.mockClear();
      const texts = () => store.timelines.k!.items.map((i) => (i.kind === "user" ? i.text : i.kind));
      return { store, events, texts };
    }

    it("is tried again when the thread is opened again, from the first line", async () => {
      const { store, events, texts } = await reopened();
      events.mockRejectedValueOnce(new Error("The host is busy."));
      await store.open("k");
      expect(store.replayErrors.k).toBe("The host is busy.");
      expect(store.errors.k).toBeUndefined();
      // The thread is still live: what arrives now is shown, after a gap.
      host.entries!("mavi-1", [user(3, "three")]);
      expect(texts()).toEqual(["three"]);

      host.replays.set("mavi-1", { entries: [user(1, "one"), user(2, "two"), user(3, "three")] });
      await store.open("k");
      expect(events).toHaveBeenLastCalledWith("mavi-1", 0);
      expect(texts()).toEqual(["one", "two", "three"]);
      expect(store.replayErrors.k).toBeUndefined();
      // Loaded now: opening it once more reads nothing.
      await store.open("k");
      expect(events).toHaveBeenCalledTimes(2);
    });

    it("keeps what is on screen while a retry fails too, and says the newer reason", async () => {
      const { store, events, texts } = await reopened();
      events.mockRejectedValueOnce(new Error("first"));
      await store.open("k");
      host.entries!("mavi-1", [user(3, "three")]);
      events.mockImplementationOnce(async () => {
        host.entries!("mavi-1", [user(4, "four")]);
        throw new Error("second");
      });
      await store.reload("k");
      expect(store.replayErrors.k).toBe("second");
      expect(texts()).toEqual(["three", "four"]);
      store.forget("k");
      expect(store.replayErrors.k).toBeUndefined();
      await store.reload("k");
      expect(events).toHaveBeenCalledTimes(2);
    });

    it("keeps an earlier run's turns when the new session cannot be replayed", async () => {
      const store = await freshStore();
      const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
      host.entries!("s1", [user(1, "go")]);
      host.status!(summary("s1", { phase: "ended" }));
      const { maviClient } = await import("./client");
      vi.mocked(maviClient.events).mockRejectedValueOnce(new Error("no"));
      await store.resume(key);
      expect(store.errors[key]).toBe("no");
      expect(store.replayErrors[key]).toBeUndefined();
      expect(store.timelines[key]!.items[0]).toMatchObject({ kind: "user", text: "go" });
      store.clearError(key);
      expect(store.errors[key]).toBeUndefined();
    });
  });

  describe("live lines between frames", () => {
    const said = (seq: number, text: string) => ({ seq, line: line({ type: "assistant", message: { id: `m${seq}`, content: [{ type: "text", text }] } }) });

    async function streaming() {
      const frames: (() => void)[] = [];
      vi.stubGlobal("requestAnimationFrame", (cb: () => void) => frames.push(cb));
      vi.stubGlobal("cancelAnimationFrame", (id: number) => {
        frames[id - 1] = () => {};
      });
      const store = await freshStore();
      const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
      const texts = () => store.timelines[key]!.items.map((i) => ("text" in i ? i.text : i.kind));
      return { frames, store, key, texts };
    }

    it("applies every batch that arrived since the last frame at once, in order", async () => {
      const { frames, texts } = await streaming();
      host.entries!("s1", [said(1, "one")]);
      host.entries!("s1", [said(2, "two"), said(3, "three")]);
      expect(texts()).toEqual([]);
      expect(frames).toHaveLength(1);
      frames[0]!();
      expect(texts()).toEqual(["one", "two", "three"]);
      host.entries!("s1", [said(4, "four")]);
      expect(frames).toHaveLength(2);
      frames[1]!();
      expect(texts()).toEqual(["one", "two", "three", "four"]);
    });

    it("does not wait for a frame that never comes in a hidden window", async () => {
      vi.useFakeTimers();
      const { texts } = await streaming();
      host.entries!("s1", [said(1, "one")]);
      vi.advanceTimersByTime(100);
      expect(texts()).toEqual(["one"]);
    });

    it("applies waiting lines before the status that follows them", async () => {
      const { frames, texts } = await streaming();
      host.entries!("s1", [said(1, "one")]);
      host.status!(summary("s1", { phase: "idle" }));
      expect(texts()).toEqual(["one"]);
      frames[0]!();
      expect(texts()).toEqual(["one"]);
    });

    it("keeps the last lines of a session the thread moves on from, and shares them", async () => {
      const { store, key, texts } = await streaming();
      const other = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/x" }, mode: "ask", firstMessage: "go" });
      host.entries!("s1", [said(1, "one")]);
      expect(await store.shareContext(key, other)).toMatchObject({ ok: true, context: { text: "Assistant: one" } });
      host.entries!("s1", [said(2, "last words")]);
      await store.resume(key);
      expect(texts()).toEqual(["one", "last words", "Started a new agent for this thread."]);
    });
  });

  it("keeps the thread when its first message cannot be sent, with the message as its draft", async () => {
    const store = await freshStore();
    host.sendError = new Error("The agent has ended.");
    const key = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/x" }, mode: "ask", firstMessage: "Profile it" });
    expect(store.records).toHaveLength(1);
    expect(store.drafts[key]).toBe("Profile it");
    expect(store.errors[key]).toBe("The agent has ended.");
  });

  it("tells whoever asked once the first message is taken, and not when its send fails", async () => {
    const store = await freshStore();
    const taken = vi.fn();
    await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go", onFirstMessageSent: taken });
    expect(taken).toHaveBeenCalledTimes(1);
    host.sendError = new Error("The agent has ended.");
    const refused = vi.fn();
    await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/x" }, mode: "ask", firstMessage: "go", onFirstMessageSent: refused });
    expect(refused).not.toHaveBeenCalled();
  });

  it("counts a text placed twice and sent once a single time", async () => {
    const store = await freshStore();
    const first = vi.fn();
    const again = vi.fn();
    store.requestCompose("the batch", { onSent: first });
    store.requestCompose("the batch", { onSent: again });
    store.composeRequest?.onSent?.("the batch");
    expect(first.mock.calls.length + again.mock.calls.length).toBe(1);
  });

  it("still tells an earlier sender when more is added to the form", async () => {
    const store = await freshStore();
    const first = vi.fn();
    const second = vi.fn();
    store.requestCompose("first batch", { onSent: first });
    store.requestCompose("@src/a.ts ");
    store.requestCompose("second batch", { onSent: second });
    store.composeRequest?.onSent?.("first batch\n\nsecond batch");
    expect(first).toHaveBeenCalledWith("first batch\n\nsecond batch");
    expect(second).toHaveBeenCalledWith("first batch\n\nsecond batch");
  });

  it("hands a compose request's sent callback to the form that takes it", async () => {
    const store = await freshStore();
    const onSent = vi.fn();
    store.requestCompose("batch", { onSent });
    expect(store.composeRequest?.onSent).toBe(onSent);
    const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
    const pane = read("../components/mavi/MaviPane.svelte");
    expect(pane).toContain("composeSent = request.onSent;");
    expect(pane).toContain("onSent={composeSent}");
    // A form refilled for something else no longer answers to that request, only
    // to texts that are in what it sends: the draft it starts from may hold one.
    expect(pane.split("composeSent = maviStore.tellOwed;")).toHaveLength(3);
    expect(pane).not.toContain("composeSent = undefined;");
    const form = read("../components/mavi/MaviNewThread.svelte");
    // The callback is taken as the send starts: the pane can be refilled while
    // the worktree is still being made, and the prop is then another form's.
    const start = form.slice(form.indexOf("async function start() {"), form.indexOf("async function createWorktree("));
    expect(start.indexOf("const sent = onSent;")).toBeGreaterThan(-1);
    expect(start.indexOf("const sent = onSent;")).toBeLessThan(start.indexOf("await "));
    expect(start).not.toContain("onSent?.(");
    expect(start).toContain("onFirstMessageSent: () => sent?.(finalMessage),");
    expect(start).toMatch(/await opened;\s*sent\?\.\(finalMessage\);/);
  });

  it("places review text in a thread's draft once, and says so when a message carries it", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "idle" }));
    store.setDraft(key, "half typed");
    const onSent = vi.fn();
    expect(store.placeInDraft(key, "review $& one\n", onSent)).toBe(true);
    expect(store.placeInDraft(key, "review $& one, two", onSent)).toBe(true);
    expect(store.drafts[key]).toBe("half typed\n\nreview $& one, two");
    expect(store.placeInDraft("gone", "text", onSent)).toBe(false);

    await store.send(key, "something else");
    host.sendError = new Error("The agent has ended.");
    await expect(store.send(key, store.drafts[key]!)).rejects.toThrow("ended");
    expect(onSent).not.toHaveBeenCalled();
    host.sendError = null;

    // Written while a turn runs, it counts only when the queue goes out.
    host.status!(summary("s1", { phase: "working" }));
    await store.send(key, "half typed\n\nreview $& one, two");
    expect(onSent).not.toHaveBeenCalled();
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 60 }));
    await vi.waitFor(() => expect(onSent).toHaveBeenCalledTimes(1));
    expect(onSent).toHaveBeenCalledWith("half typed\n\nreview $& one, two");
    await store.send(key, "review $& one, two");
    expect(onSent).toHaveBeenCalledTimes(1);
  });

  it("counts placed text that waits in the queue when more is placed meanwhile", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    const first = vi.fn();
    const second = vi.fn();
    store.placeInDraft(key, "comment one", first);
    await store.send(key, "comment one");
    store.setDraft(key, "");
    store.placeInDraft(key, "comment two", second);
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 60 }));
    await vi.waitFor(() => expect(first).toHaveBeenCalledWith("comment one"));
    expect(second).not.toHaveBeenCalled();
    await store.send(key, store.drafts[key]!);
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).toHaveBeenCalledTimes(1);
  });

  it("does not repeat text a kept draft already holds", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    store.setDraft(key, "mine\n\ncomment one");
    store.placeInDraft(key, "comment one");
    expect(store.drafts[key]).toBe("mine\n\ncomment one");
    // A comment removed since is gone from the message too.
    store.placeInDraft(key, "comment");
    expect(store.drafts[key]).toBe("mine\n\ncomment");
  });

  it("offers the thread a diff came from only where a message can still reach it", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "idle" }));
    expect(store.diffThread("/repo")).toBeNull();
    store.diffOrigin = { key, root: "/repo/" };
    expect(store.diffThread("/repo")?.key).toBe(key);
    expect(store.diffThread("/other")).toBeNull();
    expect(store.diffThread(null)).toBeNull();

    host.status!(summary("s1", { phase: "ended" }));
    expect(store.diffThread("/repo")).toBeNull();
    store.record(key)!.conversationId = "c1";
    expect(store.diffThread("/repo")?.key).toBe(key);
    store.markMoved(key, true);
    expect(store.diffThread("/repo")).toBeNull();

    store.forget(key);
    expect(store.diffOrigin).toBeNull();
  });

  it("hands a compose request over once, however often the page is shown again", async () => {
    const store = await freshStore();
    store.requestCompose("Discuss #12");
    const taken = store.composeRequest!;
    store.takeCompose(taken.id);
    expect(store.composeRequest).toBeNull();
    // The next one is told apart from the one taken, and an old answer does not end it.
    store.requestCompose("Something else");
    expect(store.composeRequest!.id).toBe(taken.id + 1);
    store.takeCompose(taken.id);
    expect(store.composeRequest?.message).toBe("Something else");
    // The page keeps no memory of its own: that was lost whenever it unmounted.
    const view = readFileSync(new URL("../components/mavi/MaviView.svelte", import.meta.url), "utf8");
    expect(view).toMatch(/maviStore\.takeCompose\(request\.id\);\s*target\.compose\(request\);/);
    expect(view).not.toContain("handledCompose");
  });

  it("queues while a turn runs, sends the queue as one turn when idle, and restores it if refused", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    await store.send(key, "one");
    await store.send(key, "two");
    expect(store.queues[key]).toEqual(["one", "two"]);
    store.unqueue(key, 5);
    expect(store.queues[key]).toEqual(["one", "two"]);

    host.sendError = new Error("A turn is still running; send this when it ends.");
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 50 }));
    await vi.waitFor(() => expect(store.errors[key]).toContain("still running"));
    expect(store.queues[key]).toEqual(["one", "two"]);

    host.sendError = null;
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 60 }));
    await vi.waitFor(() => expect(host.sent.at(-1)).toEqual({ id: "s1", text: "one\n\ntwo" }));
    expect(store.queues[key]).toEqual([]);
    expect(store.errors[key]).toBeUndefined();
  });

  it("rewrites and reorders queued messages, each keeping its attachments, and sends them in the new order", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    const file: MaviAttachmentDraft = {
      id: "a1",
      path: "/repo/a.txt",
      relativePath: "a.txt",
      name: "a.txt",
      kind: "file",
      mimeType: "text/plain",
      sizeBytes: 3,
    };
    await store.send(key, "one");
    await store.send(key, "two", [file]);
    await store.send(key, "three");

    store.editQueued(key, 0, "  one, better ");
    expect(store.queues[key]).toEqual(["one, better", "two", "three"]);
    store.moveQueued(key, 1, 0);
    expect(store.queues[key]).toEqual(["two", "one, better", "three"]);
    expect(store.queuedAttachments[key]).toEqual([[file], [], []]);
    expect(JSON.parse(storage.getItem("gitpulse.mavi.unsent")!)).toEqual({ [key]: "two\n\none, better\n\nthree" });

    // Places that do not exist change nothing.
    store.moveQueued(key, 0, -1);
    store.moveQueued(key, 2, 3);
    store.editQueued(key, 3, "stray");
    expect(store.queues[key]).toEqual(["two", "one, better", "three"]);

    // Emptied words leave a message that still carries a file, and remove one that does not.
    store.editQueued(key, 0, " ");
    store.editQueued(key, 2, " ");
    expect(store.queues[key]).toEqual(["", "one, better"]);
    expect(store.queuedAttachments[key]).toEqual([[file], []]);

    host.status!(summary("s1", { phase: "idle", last_activity_ms: 50 }));
    await vi.waitFor(() => expect(host.sent.at(-1)).toMatchObject({ id: "s1", text: "one, better" }));
    expect(host.sent.at(-1)?.attachments).toHaveLength(1);
  });

  it("adds words from an unfinished edit after the draft, and after a queue the ended agent gave back", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    await store.send(key, "one");
    host.status!(summary("s1", { phase: "ended" }));
    store.addToDraft(key, " one, better ");
    expect(store.drafts[key]).toBe("one\n\none, better");
    store.addToDraft(key, "  ");
    store.addToDraft("gone", "stray");
    expect(store.drafts[key]).toBe("one\n\none, better");
    expect(store.drafts.gone).toBeUndefined();
  });

  it("shows a thread as waiting while a terminal tab it started waits, and its own status apart from that", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    const rec = store.record(key)!;
    expect(store.status(rec)).toBe("working");
    try {
      closed.waiting[key] = 1;
      expect(store.status(rec)).toBe("needs_you");
      expect(store.attention()).toMatchObject({ needsYou: 1, firstNeedsYou: key });
      expect(store.ownStatus(rec)).toBe("working");
    } finally {
      delete closed.waiting[key];
    }
    expect(store.status(rec)).toBe("working");
  });

  it("turns a queue left when the agent ends into the draft, and keeps drafts across a restart", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(summary("s1", { phase: "working" }));
    await store.send(key, "queued words");
    store.setDraft(key, "half typed");
    expect(JSON.parse(storage.getItem("gitpulse.mavi.unsent")!)).toEqual({ [key]: "queued words\n\nhalf typed" });
    host.status!(summary("s1", { phase: "ended", exit_ok: true }));
    expect(store.queues[key]).toBeUndefined();
    expect(store.drafts[key]).toBe("queued words\n\nhalf typed");

    // A relaunch: the host runs nothing, the record and its draft come back.
    const again = await freshStore();
    expect(again.record(key)?.sessionId).toBeNull();
    expect(again.drafts[key]).toBe("queued words\n\nhalf typed");
    again.setDraft(key, "");
    expect(storage.getItem("gitpulse.mavi.unsent")).toBeNull();
  });

  it("resumes a saved conversation from its replay, and a new one after this run's turns", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.entries!("s1", [{ seq: 1, line: line({ type: "mavi_user", text: "go", turn: 1 }) }]);
    host.status!(summary("s1", { phase: "ended" }));

    // No conversation saved: the next session's turn 1 follows this run's turn 1.
    await store.resume(key);
    expect(store.record(key)?.sessionId).toBe("s2");
    host.entries!("s2", [{ seq: 1, line: line({ type: "mavi_user", text: "next", turn: 1 }) }]);
    const turns = store.timelines[key]!.items.filter((i) => i.kind === "user").map((i) => i.turn);
    expect(turns).toEqual([1, 2]);

    // A saved conversation: the timeline is rebuilt from the host's replay.
    host.status!(summary("s2", { phase: "idle", conversation_id: "c-1" }));
    host.status!(summary("s2", { phase: "ended", conversation_id: "c-1" }));
    host.replays.set("s3", { entries: [{ seq: 1, line: line({ type: "mavi_history", available: true, turns: 2 }) }] });
    await store.resume(key, true);
    expect(host.started.at(-1)).toMatchObject({ resume: "c-1", acknowledged: true });
    expect(store.timelines[key]!.items.map((i) => i.kind)).toEqual(["notice"]);
  });

  it("resumes an ssh thread with the runner and the Mac sign-in it was started with", async () => {
    const store = await freshStore();
    const key = await store.create({
      target: { kind: "ssh", host: "gpu", dir: "~/app", runnerId: "r1", signinAccount: "work" },
      mode: "ask",
      firstMessage: "go",
    });
    // After a relaunch too, when only the saved record is left.
    const again = await freshStore();
    expect(again.record(key)?.signinAccount).toBe("work");
    await again.resume(key);
    expect(host.started.at(-1)).toMatchObject({ host: "gpu", runnerId: "r1", signinAccount: "work" });
  });

  it("keeps the runner the host found, and no account once the runner is gone", async () => {
    const store = await freshStore();
    const { maviClient } = await import("./client");
    const key = await store.create({
      target: { kind: "ssh", host: "gpu", dir: "~/app", runnerId: "r1", signinAccount: "work" },
      mode: "ask",
      firstMessage: "go",
    });
    const answers = (runner_id: string | null) => {
      const id = `s-${runner_id}`;
      vi.mocked(maviClient.start).mockImplementationOnce(async (request) => {
        host.started.push(request);
        return summary(id, { target: { kind: "ssh", host: "gpu", dir: "~/app", runner_id } });
      });
    };
    // Added again under a new id: that one is sent from now on.
    answers("r2");
    await store.resume(key);
    const again = await freshStore();
    expect(again.record(key)).toMatchObject({ target: { runner_id: "r2" }, signinAccount: "work" });

    // Removed: neither its id nor its account is asked for again.
    answers(null);
    await again.resume(key);
    expect(host.started.at(-1)).toMatchObject({ runnerId: "r2", signinAccount: "work" });
    await again.resume(key);
    expect(host.started.at(-1)).not.toHaveProperty("runnerId");
    expect(host.started.at(-1)).not.toHaveProperty("signinAccount");
  });

  it("shows a thread's first replay all at once, not a line at a time", async () => {
    const store = await freshStore();
    const record = { target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" } as const;
    let key = "";
    let seen: number[] = [];
    // Each line, as it is read, notes how much of the thread the page has so far.
    const lines = (count: number) =>
      Array.from({ length: count }, (_, i) => ({
        seq: i + 1,
        get line() {
          key ||= store.records[0]!.key;
          seen.push(store.timelines[key]?.items.length ?? 0);
          return line({ type: "mavi_user", text: `m${i}`, turn: i + 1 });
        },
      }));
    host.replays.set("s1", { entries: lines(4) });
    await store.create(record);
    expect(seen).toEqual([0, 0, 0, 0]);
    expect(store.timelines[key]!.items).toHaveLength(4);

    // A resumed conversation is built again from the new session's replay.
    host.status!(summary("s1", { phase: "ended", conversation_id: "c-1" }));
    seen = [];
    host.replays.set("s2", { entries: lines(3) });
    await store.resume(key);
    expect(seen).toEqual([0, 0, 0]);
    expect(store.timelines[key]!.items).toHaveLength(3);
  });

  it("adopts a terminal's conversation under its first prompt's title, and reuses the thread it came from", async () => {
    const store = await freshStore();
    host.replays.set("s1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "Refactor the parser", turn: 1 }) }] });
    const key = await store.adopt({ root: "/repo", conversationId: "ABC", mode: "ask" });
    expect(store.record(key)).toMatchObject({ title: "Refactor the parser", conversationId: "abc", sessionId: "s1" });

    store.markMoved(key, true);
    expect(store.record(key)?.movedToTerminalAt).not.toBeNull();
    host.status!(summary("s1", { phase: "ended", conversation_id: "abc" }));
    const back = await store.adopt({ root: "/repo", conversationId: "abc", mode: "edit", title: "Named" });
    expect(back).toBe(key);
    expect(store.record(key)).toMatchObject({ mode: "edit", movedToTerminalAt: null, sessionId: "s2" });
    expect(store.records).toHaveLength(1);
  });

  it("answers, interrupts, stops, renames and forgets", async () => {
    const store = await freshStore();
    const { maviClient } = await import("./client");
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    await store.answer(key, "r1", "deny", "no");
    expect(maviClient.answer).toHaveBeenCalledWith("s1", "r1", "deny", "no");
    await store.interrupt(key);
    expect(maviClient.interrupt).toHaveBeenCalledWith("s1");
    await store.stop(key);
    expect(maviClient.stop).toHaveBeenCalledWith("s1");

    store.rename(key, "  A better name  ");
    expect(store.record(key)?.title).toBe("A better name");
    store.rename(key, "   ");
    expect(store.record(key)?.title).toBe("A better name");

    store.setDraft(key, "draft");
    store.forget(key);
    expect(store.records).toEqual([]);
    expect(store.drafts[key]).toBeUndefined();
    expect(store.summaries.s1).toBeUndefined();
    expect(store.openKey).toBeNull();
    // Nothing to act on once forgotten.
    await store.answer(key, "r", "allow");
    await expect(store.send(key, "x")).rejects.toThrow("Resume");
  });

  it("names the owning thread to the host on create, resume and adopt, and closes its tabs only on forget", async () => {
    closed.keys = [];
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    expect(host.started[0]).toMatchObject({ threadKey: key });
    host.status!(summary("s1", { phase: "ended" }));
    await store.resume(key);
    expect(host.started[1]).toMatchObject({ threadKey: key });
    const adopted = await store.adopt({ root: "/other", conversationId: "abc", mode: "ask" });
    expect(host.started[2]).toMatchObject({ threadKey: adopted });
    expect(adopted).not.toBe(key);
    // Stopping or interrupting leaves the tabs: the person may still want them.
    await store.interrupt(key);
    await store.stop(key);
    expect(closed.keys).toEqual([]);
    store.forget(key);
    expect(closed.keys).toEqual([key]);
  });

  it("counts attention, lists touched files and marks a thread seen only while it is on screen", async () => {
    const store = await freshStore();
    const a = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "a" });
    const b = await store.create({ target: { kind: "local", repoPath: "/repo/" }, mode: "ask", firstMessage: "b" });
    host.status!(summary("s1", { phase: "approval", touched: ["src/a.ts"] }));
    host.status!(summary("s2", { phase: "ended", exit_ok: false, last_activity_ms: Date.now() + 10_000 }));
    expect(store.attention()).toEqual({ needsYou: 1, failed: 1, firstNeedsYou: a });
    expect(store.touchedIn("/repo/")).toEqual([{ path: "src/a.ts", key: a, title: "a", working: true }]);

    // Not on screen: opening a thread is not seeing it.
    vi.useFakeTimers({ toFake: ["Date"] });
    const before = store.record(b)!.seenAt;
    store.setViewing(false);
    vi.setSystemTime(before + 1_000);
    await store.open(b);
    expect(store.record(b)!.seenAt).toBe(before);
    vi.setSystemTime(before + 2_000);
    store.setViewing(true);
    expect(store.record(b)!.seenAt).toBeGreaterThan(before);
    expect(store.status(store.record(b)!)).not.toBe("failed");
  });

  it("follows edits to files in a local thread for the dock, and stops when asked", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    const seen: string[] = [];
    const off = store.onFileChanged((record, path) => seen.push(`${record.key}:${path}`));
    host.entries!("s1", [{ seq: 5, line: line({ type: "user", tool_use_result: { filePath: "/repo/src/a.ts" } }) }]);
    off();
    host.entries!("s1", [{ seq: 6, line: line({ type: "user", tool_use_result: { filePath: "/repo/src/b.ts" } }) }]);
    expect(seen).toEqual([`${key}:src/a.ts`]);
    // Lines for a session no record holds are ignored.
    host.entries!("nobody", [{ seq: 1, line: line({ type: "mavi_user", text: "x", turn: 1 }) }]);
  });

  it("waits for an agent to end, and gives up after the limit", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    expect(await store.waitForEnd(key, 0)).toBe(false);
    host.status!(summary("s1", { phase: "ended" }));
    expect(await store.waitForEnd(key)).toBe(true);
  });

  it("asks for the new-thread form with a message, each request distinct", async () => {
    const store = await freshStore();
    store.requestCompose("Look at the tests");
    const first = store.composeRequest!.id;
    store.requestCompose("And the docs", { newWorktree: true });
    expect(store.composeRequest).toEqual({ id: first + 1, message: "And the docs", newWorktree: true });
  });

  it("still tells who placed a text when the form comes back on the draft", async () => {
    const store = await freshStore();
    const onSent = vi.fn();
    store.requestCompose("Review these", { onSent });
    store.takeCompose(store.composeRequest!.id);
    // The page went away and came back: no request is left to fill the form
    // over what was typed since, and the draft still holds the placed text.
    expect(store.composeRequest).toBeNull();
    store.tellOwed("Something else");
    expect(onSent).not.toHaveBeenCalled();
    store.tellOwed("Review these\n\nand the tests");
    store.tellOwed("Review these\n\nand the tests");
    expect(onSent).toHaveBeenCalledTimes(1);
    expect(onSent).toHaveBeenCalledWith("Review these\n\nand the tests");
    const pane = readFileSync(new URL("../components/mavi/MaviPane.svelte", import.meta.url), "utf8");
    expect(pane).toContain("$state.raw<((message: string) => void) | undefined>(maviStore.tellOwed)");
  });

  it("keeps sessions as they were when the host cannot be asked, and can try again", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([{ key: "k", sessionId: "mavi-9", title: "t", target: { kind: "local", root: "/r" }, mode: "ask", model: null, conversationId: null, createdAt: 1, lastActivityAt: 1, seenAt: 1, movedToTerminalAt: null }]),
    );
    vi.resetModules();
    const { maviClient } = await import("./client");
    const { maviStore } = await import("./store.svelte");
    vi.mocked(maviClient.list).mockRejectedValueOnce(new Error("no host"));
    await expect(maviStore.init()).rejects.toThrow("no host");
    // Not called "not running": that would offer a second agent on it.
    expect(maviStore.record("k")?.sessionId).toBe("mavi-9");
    host.live = [summary("mavi-9", { target: { kind: "local", root: "/r" } })];
    await maviStore.init();
    expect(maviStore.record("k")?.sessionId).toBe("mavi-9");
    expect(maviStore.summaries["mavi-9"]?.phase).toBe("ready");
  });

  it("handles draft attachments, fallback thread titles, and send failures on create", async () => {
    const store = await freshStore();
    const img: MaviAttachmentDraft = {
      id: "att-1",
      path: "/repo/shot.png",
      relativePath: "shot.png",
      name: "shot.png",
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 1200,
      dataBase64: "SHOULD_BE_OMITTED",
      previewDataUrl: "data:image/png;base64,AAA",
    };

    const key1 = await store.create({
      target: { kind: "local", repoPath: "/repo" },
      mode: "ask",
      firstMessage: "",
      attachments: [img],
    });
    expect(store.record(key1)?.title).toBe("Attached shot.png");
    expect(host.sent[0]).toEqual({
      id: "s1",
      text: "",
      attachments: [{ path: "/repo/shot.png", name: "shot.png", kind: "image", mimeType: "image/png", sizeBytes: 1200 }],
    });

    host.sendError = new Error("Agent ended");
    const key2 = await store.create({
      target: { kind: "local", repoPath: "/repo" },
      mode: "ask",
      firstMessage: "",
      attachments: [img],
    });
    expect(store.drafts[key2]).toBeUndefined();
    expect(store.draftAttachments[key2]).toEqual([img]);
    expect(store.errors[key2]).toBe("Agent ended");

    store.setDraftAttachments(key2, []);
    expect(store.draftAttachments[key2]).toBeUndefined();
  });

  it("queues attachments in lockstep with queues, flushes, restores on failure, returns on end, and cleans up on forget", async () => {
    const store = await freshStore();
    const fileA: MaviAttachmentDraft = {
      id: "a",
      path: "/repo/a.ts",
      relativePath: "a.ts",
      name: "a.ts",
      kind: "file",
      mimeType: "text/typescript",
      sizeBytes: 10,
    };
    const fileB: MaviAttachmentDraft = {
      id: "b",
      path: null,
      relativePath: null,
      name: "paste.png",
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 20,
      dataBase64: "RAW64",
    };
    const fileC: MaviAttachmentDraft = {
      id: "c",
      path: "/repo/c.ts",
      relativePath: "c.ts",
      name: "c.ts",
      kind: "file",
      mimeType: "text/typescript",
      sizeBytes: 30,
    };

    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "start" });
    host.status!(summary("s1", { phase: "working" }));

    await store.send(key, "first", [fileA]);
    await store.send(key, "", [fileB]);
    await store.send(key, "third", [fileC, fileA]);
    expect(store.queues[key]).toEqual(["first", "", "third"]);
    expect(store.queuedAttachments[key]).toEqual([[fileA], [fileB], [fileC, fileA]]);

    // Unqueue index 0 removes both text and attachments at index 0.
    store.unqueue(key, 0);
    expect(store.queues[key]).toEqual(["", "third"]);
    expect(store.queuedAttachments[key]).toEqual([[fileB], [fileC, fileA]]);

    // Flush failure restores both queues and queuedAttachments in lockstep.
    host.sendError = new Error("Still busy");
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 50 }));
    await vi.waitFor(() => expect(store.errors[key]).toBe("Still busy"));
    expect(store.queues[key]).toEqual(["", "third"]);
    expect(store.queuedAttachments[key]).toEqual([[fileB], [fileC, fileA]]);

    // Flush success joins non-empty texts and merges deduplicated attachments.
    host.sendError = null;
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 60 }));
    await vi.waitFor(() => expect(host.sent).toHaveLength(2));
    expect(host.sent.at(-1)).toEqual({
      id: "s1",
      text: "third",
      attachments: [
        { path: null, name: "paste.png", kind: "image", mimeType: "image/png", dataBase64: "RAW64", sizeBytes: 20 },
        { path: "/repo/c.ts", name: "c.ts", kind: "file", mimeType: "text/typescript", sizeBytes: 30 },
        { path: "/repo/a.ts", name: "a.ts", kind: "file", mimeType: "text/typescript", sizeBytes: 10 },
      ],
    });
    expect(store.queues[key]).toEqual([]);
    expect(store.queuedAttachments[key]).toEqual([]);

    // Queued attachments when the agent ends merge back into draftAttachments.
    host.status!(summary("s1", { phase: "working" }));
    store.setDraftAttachments(key, [fileA]);
    await store.send(key, "", [fileB]);
    await store.send(key, "follow up", [fileA, fileC]);
    host.status!(summary("s1", { phase: "ended", exit_ok: true }));
    expect(store.queues[key]).toBeUndefined();
    expect(store.queuedAttachments[key]).toBeUndefined();
    expect(store.drafts[key]).toBe("follow up");
    expect(store.draftAttachments[key]).toEqual([fileA, fileB, fileC]);

    store.forget(key);
    expect(store.draftAttachments[key]).toBeUndefined();
    expect(store.queuedAttachments[key]).toBeUndefined();
  });

  it("shows at once whether a thread at its limit will continue", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    await store.setResume(key, true);
    expect(store.summaries.s1?.resume).toEqual({ at_ms: 9, attempt: 1, max: 3 });
    await store.setResume(key, false);
    expect(store.summaries.s1?.resume).toBeUndefined();
  });

  it("updates permission mode live on running threads, locally on ended threads, and syncs from mavi-status", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });

    // Same-mode call is a no-op.
    await store.setMode(key, "ask");
    expect(host.setModes).toEqual([]);

    // Live switch to edit and then bypass with explicit acknowledgement.
    await store.setMode(key, "edit");
    expect(host.setModes).toEqual([{ id: "s1", mode: "edit", acknowledged: false }]);
    expect(store.record(key)?.mode).toBe("edit");
    expect(store.summaries.s1?.mode).toBe("edit");

    await store.setMode(key, "bypass", true);
    expect(host.setModes.at(-1)).toEqual({ id: "s1", mode: "bypass", acknowledged: true });
    expect(store.record(key)?.mode).toBe("bypass");
    expect(JSON.parse(storage.getItem(THREADS_STORAGE_KEY)!)[0].mode).toBe("bypass");

    // Backend rejection leaves record.mode unchanged.
    host.setModeError = new Error("Rejected by agent");
    await expect(store.setMode(key, "inspect")).rejects.toThrow("Rejected by agent");
    expect(store.record(key)?.mode).toBe("bypass");
    host.setModeError = null;

    // Status update from host syncs summary.mode into record.mode and persists.
    host.status!(summary("s1", { phase: "idle", mode: "auto_review" }));
    expect(store.record(key)?.mode).toBe("auto_review");
    expect(JSON.parse(storage.getItem(THREADS_STORAGE_KEY)!)[0].mode).toBe("auto_review");

    // Ended thread updates record.mode locally without IPC, and resume uses the new mode.
    host.status!(summary("s1", { phase: "ended", mode: "auto_review", conversation_id: "c-9" }));
    const callsBeforeEnded = host.setModes.length;
    await store.setMode(key, "inspect");
    expect(host.setModes).toHaveLength(callsBeforeEnded);
    expect(store.record(key)?.mode).toBe("inspect");
    expect(JSON.parse(storage.getItem(THREADS_STORAGE_KEY)!)[0].mode).toBe("inspect");

    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({ mode: "inspect", resume: "c-9" });
  });

  it("switches a running thread's model, keeps it for the next start, and leaves it on a refusal", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    const saved = () => JSON.parse(storage.getItem(THREADS_STORAGE_KEY)!)[0].model;

    await store.setModel(key, null);
    expect(host.setModels).toEqual([]);

    await store.setModel(key, "opus");
    expect(host.setModels).toEqual([{ id: "s1", model: "opus" }]);
    expect(store.summaries.s1?.model).toBe("opus");
    expect(saved()).toBe("opus");

    host.setModelError = new Error("No such model");
    await expect(store.setModel(key, "sonnet")).rejects.toThrow("No such model");
    expect(store.record(key)?.model).toBe("opus");
    host.setModelError = null;

    // A change the host confirmed late arrives as a status.
    host.status!(summary("s1", { phase: "idle", model: "haiku" }));
    expect(saved()).toBe("haiku");

    // The next agent starts with it, and an ended thread asks no agent.
    host.status!(summary("s1", { phase: "ended", model: "haiku", conversation_id: "c-9" }));
    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({ model: "haiku", resume: "c-9" });
    host.status!(summary("s2", { phase: "ended", model: "haiku", conversation_id: "c-9" }));
    const asked = host.setModels.length;
    await store.setModel(key, null);
    expect(host.setModels).toHaveLength(asked);
    expect(saved()).toBeNull();
  });

  it("switches a running thread's reasoning effort, keeps it for the next start, and leaves it on a refusal", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    const saved = () => JSON.parse(storage.getItem(THREADS_STORAGE_KEY)!)[0].effort;

    await store.setEffort(key, null);
    expect(host.setEfforts).toEqual([]);

    await store.setEffort(key, "high");
    expect(host.setEfforts).toEqual([{ id: "s1", effort: "high" }]);
    expect(store.summaries.s1?.effort).toBe("high");
    expect(saved()).toBe("high");

    host.setEffortError = new Error("apply_flag_settings unsupported");
    await expect(store.setEffort(key, "max")).rejects.toThrow("apply_flag_settings unsupported");
    expect(store.record(key)?.effort).toBe("high");
    host.setEffortError = null;

    // A change the host confirmed late arrives as a status.
    host.status!(summary("s1", { phase: "idle", effort: "xhigh" }));
    expect(saved()).toBe("xhigh");

    // Ended thread updates record.effort locally without IPC, and resume uses the new value.
    host.status!(summary("s1", { phase: "ended", effort: "xhigh", conversation_id: "c-9" }));
    const asked = host.setEfforts.length;
    await store.setEffort(key, "low");
    expect(host.setEfforts).toHaveLength(asked);
    expect(store.record(key)?.effort).toBe("low");
    expect(saved()).toBe("low");

    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({ effort: "low", resume: "c-9" });

    // Clearing effort on an ended thread omits it from the next start.
    host.status!(summary("s2", { phase: "ended", effort: "low", conversation_id: "c-9" }));
    await store.setEffort(key, null);
    expect(store.record(key)?.effort).toBeUndefined();
    expect(saved()).toBeUndefined();
    await store.resume(key);
    expect(host.started.at(-1)).not.toHaveProperty("effort");
  });

  it("preserves pre-resume mode across ended summaries, ignores stale setMode replies, reconciles mismatched live modes, and normalizes unknown stored modes", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "stale-mode",
          sessionId: null,
          title: "Legacy",
          target: { kind: "local", root: "/repo" },
          mode: "unknown_legacy_mode",
          model: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 1,
          seenAt: 1,
          movedToTerminalAt: null,
        },
      ]),
    );
    const store = await freshStore();
    expect(store.record("stale-mode")?.mode).toBe("ask");

    const { maviClient } = await import("./client");
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });

    // 1. Late ended summary must NOT overwrite a user's pre-resume mode selection.
    host.status!(summary("s1", { phase: "ended", mode: "ask", last_activity_ms: 10 }));
    await store.setMode(key, "edit");
    expect(store.record(key)?.mode).toBe("edit");
    host.status!(summary("s1", { phase: "ended", mode: "ask", last_activity_ms: 20 }));
    expect(store.record(key)?.mode).toBe("edit");

    // Resume into s2 (mode "edit").
    await store.resume(key);
    expect(store.record(key)?.sessionId).toBe("s2");
    expect(store.record(key)?.mode).toBe("edit");

    // 2. Mismatched record.mode vs live summary.mode must NOT short-circuit setMode.
    store.summaries.s2 = summary("s2", { phase: "idle", mode: "ask", last_activity_ms: 30 });
    const beforeCalls = host.setModes.length;
    await store.setMode(key, "edit");
    expect(host.setModes).toHaveLength(beforeCalls + 1);
    expect(host.setModes.at(-1)).toEqual({ id: "s2", mode: "edit", acknowledged: false });

    // 3. Stale setMode IPC reply arriving after phase="ended" must NOT resurrect the session or overwrite mode.
    let resolveStale!: (value: MaviSummary) => void;
    vi.mocked(maviClient.setMode).mockImplementationOnce(
      () => new Promise<MaviSummary>((resolve) => { resolveStale = resolve; }),
    );
    const inFlight = store.setMode(key, "inspect");
    host.status!(summary("s2", { phase: "ended", mode: "edit", last_activity_ms: 50 }));
    await store.setMode(key, "auto_review");
    expect(store.record(key)?.mode).toBe("auto_review");
    resolveStale(summary("s2", { phase: "idle", mode: "inspect", last_activity_ms: 40 }));
    await inFlight;
    expect(store.summaries.s2?.phase).toBe("ended");
    expect(store.record(key)?.mode).toBe("auto_review");

    // 4. Stale setMode reply from an old session after resuming into s4 must NOT clobber s4's mode.
    await store.resume(key);
    expect(store.record(key)?.sessionId).toBe("s3");
    let resolveOldSession!: (value: MaviSummary) => void;
    vi.mocked(maviClient.setMode).mockImplementationOnce(
      () => new Promise<MaviSummary>((resolve) => { resolveOldSession = resolve; }),
    );
    const oldInFlight = store.setMode(key, "inspect");
    host.status!(summary("s3", { phase: "ended", mode: "auto_review", last_activity_ms: 60 }));
    await store.setMode(key, "edit");
    await store.resume(key);
    expect(store.record(key)?.sessionId).toBe("s4");
    expect(store.record(key)?.mode).toBe("edit");
    resolveOldSession(summary("s3", { phase: "idle", mode: "inspect", last_activity_ms: 55 }));
    await oldInFlight;
    expect(store.summaries.s3?.phase).toBe("ended");
    expect(store.record(key)?.sessionId).toBe("s4");
    expect(store.record(key)?.mode).toBe("edit");
  });

  it("includes attached filenames in buildClientTranscript for text and attachment-only user turns", async () => {
    const { buildClientTranscript } = await import("./store.svelte");
    const { emptyThread } = await import("./reduce");
    const tl = emptyThread();
    tl.items.push(
      {
        kind: "user",
        id: "u1",
        turn: 1,
        text: "",
        at: 1,
        attachments: [{ path: null, name: "clip.png", kind: "image", mimeType: "image/png", sizeBytes: 100 }],
      },
      {
        kind: "user",
        id: "u2",
        turn: 2,
        text: "Check this",
        at: 2,
        attachments: [
          { path: "/repo/a.ts", name: "a.ts", kind: "file", mimeType: "text/typescript", sizeBytes: 20 },
          { path: "/repo/docs", name: "docs", kind: "directory", mimeType: null, sizeBytes: null },
        ],
      },
    );
    expect(buildClientTranscript(tl)).toBe(
      "User: [attached: clip.png]\nUser: Check this [attached: a.ts, docs]",
    );
  });
});

describe("maviStore Codex and ACP threads", () => {
  const local = { kind: "local", repoPath: "/repo" } as const;
  const conversation = "0d235a3d-03cf-44a9-ad04-effb59321456";

  it("starts Claude Code without naming a backend", async () => {
    const store = await freshStore();
    const key = await store.create({ target: local, backend: "claude", launcherId: "stray", mode: "ask", firstMessage: "go" });
    expect(host.started.at(-1)).not.toHaveProperty("backend");
    expect(host.started.at(-1)).not.toHaveProperty("launcherId");
    expect(store.record(key)).not.toHaveProperty("backend");
  });

  it("starts a thread at a chosen effort and resumes it at the same one", async () => {
    const store = await freshStore();
    const plain = await store.create({ target: local, mode: "ask", firstMessage: "go" });
    expect(host.started.at(-1)).not.toHaveProperty("effort");
    expect(store.record(plain)).not.toHaveProperty("effort");

    const key = await store.create({ target: local, mode: "ask", effort: "xhigh", firstMessage: "think" });
    expect(host.started.at(-1)).toMatchObject({ effort: "xhigh" });
    const reloaded = await freshStore();
    await reloaded.resume(key);
    expect(host.started.at(-1)).toMatchObject({ effort: "xhigh", threadKey: key });
  });

  it("starts a Codex thread and resumes its conversation, keeping what the page showed", async () => {
    const store = await freshStore();
    host.replays.set("s1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "run codex", turn: 1 }) }] });
    const key = await store.create({ target: local, backend: "codex", launcherId: "stray", mode: "edit", model: "gpt-5", firstMessage: "run codex" });
    expect(host.started.at(-1)).toMatchObject({ repoPath: "/repo", backend: "codex", mode: "edit", model: "gpt-5" });
    expect(host.started.at(-1)).not.toHaveProperty("launcherId");
    expect(store.record(key)).toMatchObject({ backend: "codex" });
    host.status!(summary("s1", { backend: "codex", conversation_id: conversation, phase: "ended", exit_ok: true }));

    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({ repoPath: "/repo", backend: "codex", resume: conversation, model: "gpt-5" });
    // The host replays no Codex transcript, so the page's copy is not thrown away.
    expect(store.timelines[key]!.items.map((i) => i.kind)).toEqual(["user", "notice"]);
    expect(store.timelines[key]!.items.at(-1)).toMatchObject({ text: "Resumed this conversation." });

    const reloaded = await freshStore();
    expect(reloaded.record(key)).toMatchObject({ backend: "codex", conversationId: conversation });
  });

  it("starts an ACP thread with its launcher and resumes it as a new agent", async () => {
    const store = await freshStore();
    const key = await store.create({ target: local, backend: "acp", launcherId: "opencode", mode: "ask", firstMessage: "run acp" });
    expect(host.started.at(-1)).toMatchObject({ repoPath: "/repo", backend: "acp", launcherId: "opencode" });
    expect(store.record(key)).toMatchObject({ backend: "acp", launcherId: "opencode" });
    host.status!(summary("s1", { backend: "acp", conversation_id: conversation, phase: "ended", exit_ok: true }));

    const reloaded = await freshStore();
    expect(reloaded.record(key)).toMatchObject({ backend: "acp", launcherId: "opencode" });
    await reloaded.resume(key);
    expect(host.started.at(-1)).toMatchObject({ backend: "acp", launcherId: "opencode" });
    expect(host.started.at(-1)).not.toHaveProperty("resume");
  });
});

describe("maviStore panes and shared context", () => {
  const local = { kind: "local" as const, repoPath: "/repo" };

  it("splits into side-by-side panes, keeps a thread in at most one, and caps the count", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });
    expect(store.panes).toHaveLength(1);
    expect(store.openKey).toBe(b);

    const second = await store.split(a);
    expect(store.panes.map((p) => p.key)).toEqual([b, a]);
    expect(store.focusedPaneId).toBe(second);
    expect(store.openKey).toBe(a);

    // Opening a thread another pane shows focuses that pane instead of duplicating it.
    await store.open(b);
    expect(store.panes.map((p) => p.key)).toEqual([b, a]);
    expect(store.focusedPaneId).toBe(store.panes[0]!.id);
    expect(await store.split(a)).toBe(second);
    expect(store.panes).toHaveLength(2);

    expect(await store.split(null)).not.toBeNull();
    expect(await store.split(null)).not.toBeNull();
    expect(store.panes).toHaveLength(MAX_PANES);
    expect(await store.split(null)).toBeNull();
    expect(store.panes).toHaveLength(MAX_PANES);
  });

  it("closes a pane without ending its agent, moving focus to a neighbour, and empties the last instead", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    const right = await store.split(null);
    store.closePane(right!);
    expect(store.panes).toHaveLength(1);
    expect(store.openKey).toBe(a);
    expect(store.record(a)!.sessionId).toBe("s1");

    store.closePane(store.panes[0]!.id);
    expect(store.panes).toHaveLength(1);
    expect(store.openKey).toBeNull();
    expect(store.record(a)).toBeDefined();
  });

  it("empties every pane showing a forgotten thread", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    await store.split(null);
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });
    expect(store.panes.map((p) => p.key)).toEqual([a, b]);
    store.forget(a);
    expect(store.panes.map((p) => p.key)).toEqual([null, b]);
  });

  it("opens a new thread in the pane it was started from, even when focus moves while the agent starts", async () => {
    const store = await freshStore();
    const left = store.panes[0]!.id;
    const right = await store.split(null);
    store.focusPane(left);
    const started = store.create({ target: local, mode: "ask", firstMessage: "from the left" });
    store.focusPane(right!);
    const key = await started;
    expect(store.panes.find((p) => p.id === left)!.key).toBe(key);
    expect(store.panes.find((p) => p.id === right)!.key).toBeNull();
  });

  it("counts a thread in any pane as seen while the view is on screen", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    await store.split(null);
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });
    store.setViewing(true);
    expect(store.openKey).toBe(b);
    expect(store.isShown(a)).toBe(true);
    expect(store.isShown(b)).toBe(true);
    store.setViewing(false);
    expect(store.isShown(a)).toBe(false);

    vi.useFakeTimers({ toFake: ["Date"] });
    const before = store.record(a)!.seenAt;
    vi.setSystemTime(before + 5_000);
    store.setViewing(true);
    expect(store.record(a)!.seenAt).toBeGreaterThan(before);
    vi.useRealTimers();
  });

  it("keeps the pane layout across a restart and replays the restored threads", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const record = (key: string, sessionId: string) => ({
      key,
      sessionId,
      title: key,
      target: { kind: "local", root: "/r" },
      mode: "ask",
      model: null,
      conversationId: null,
      createdAt: 1,
      lastActivityAt: 1,
      seenAt: 1,
      movedToTerminalAt: null,
    });
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify([record("a", "mavi-1"), record("b", "mavi-2")]));
    host.live = [summary("mavi-1", { target: { kind: "local", root: "/r" } }), summary("mavi-2", { target: { kind: "local", root: "/r" } })];
    host.replays.set("mavi-1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "left", turn: 1 }) }] });
    host.replays.set("mavi-2", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "right", turn: 1 }) }] });

    let store = await freshStore();
    await store.open("a");
    await store.split("b");
    expect(store.panes.map((p) => p.key)).toEqual(["a", "b"]);

    store = await freshStore();
    expect(store.panes.map((p) => p.key)).toEqual(["a", "b"]);
    expect(store.openKey).toBe("b");
    // Both restored panes replay, not only the focused one: live lines reach only loaded timelines.
    await vi.waitFor(() => expect(store.timelines.a?.items.some((i) => i.kind === "user")).toBe(true));
    await vi.waitFor(() => expect(store.timelines.b?.items.some((i) => i.kind === "user")).toBe(true));
  });

  it("initMetadata issues zero cmd_mavi_events calls while Manvi is closed and setViewing(true) replays restored panes", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const record = (key: string, sessionId: string) => ({
      key,
      sessionId,
      title: key,
      target: { kind: "local", root: "/r" },
      mode: "ask",
      model: null,
      conversationId: null,
      createdAt: 1,
      lastActivityAt: 1,
      seenAt: 1,
      movedToTerminalAt: null,
    });
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify([record("a", "mavi-1"), record("b", "mavi-2")]));
    storage.setItem("gitpulse.mavi.panes", JSON.stringify({ keys: ["a", "b"], focused: 0 }));
    host.live = [
      summary("mavi-1", { target: { kind: "local", root: "/r" } }),
      summary("mavi-2", { target: { kind: "local", root: "/r" } }),
    ];
    host.replays.set("mavi-1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "left", turn: 1 }) }] });
    host.replays.set("mavi-2", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "right", turn: 1 }) }] });

    vi.resetModules();
    const { maviClient } = await import("./client");
    const eventsSpy = vi.spyOn(maviClient, "events");
    const { maviStore } = await import("./store.svelte");

    await maviStore.initMetadata();
    expect(maviStore.panes.map((p) => p.key)).toEqual(["a", "b"]);
    expect(eventsSpy).not.toHaveBeenCalled();
    expect(maviStore.timelines.a).toBeUndefined();
    expect(maviStore.timelines.b).toBeUndefined();

    maviStore.setViewing(true);
    await vi.waitFor(() => expect(maviStore.timelines.a?.items.some((i) => i.kind === "user")).toBe(true));
    await vi.waitFor(() => expect(maviStore.timelines.b?.items.some((i) => i.kind === "user")).toBe(true));
    expect(eventsSpy).toHaveBeenCalledTimes(2);
    eventsSpy.mockRestore();
  });

  it("restores a forgotten or duplicated thread in the layout as an empty pane", async () => {
    storage.setItem("gitpulse.mavi.panes", JSON.stringify({ keys: ["gone", "gone", 7], focused: 9 }));
    const store = await freshStore();
    expect(store.panes.map((p) => p.key)).toEqual([null, null, null]);
    expect(store.focusedPaneId).toBe(store.panes[0]!.id);
  });

  it("shares one thread's conversation into another's next message, and drops it once delivered", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "Map the parser" });
    host.entries!("s1", [{ seq: 1, line: line({ type: "mavi_user", text: "Map the parser", turn: 1 }) }]);
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });

    expect(await store.shareContext(b, b)).toEqual({ ok: false, reason: "A thread cannot share context with itself." });
    expect((await store.shareContext(a, b, "summary")).ok).toBe(false);

    const shared = await store.shareContext(a, b);
    expect(shared.ok).toBe(true);
    expect(store.sharedContext[b]).toHaveLength(1);
    expect(store.sharedContext[b]![0]).toMatchObject({ fromKey: a, fromTitle: "Map the parser", kind: "transcript" });
    // A second share from the same thread replaces the first.
    await store.shareContext(a, b);
    expect(store.sharedContext[b]).toHaveLength(1);

    // Refused: the share stays for the next try.
    host.sendError = new Error("The agent has ended.");
    await expect(store.send(b, "Use what the other thread found")).rejects.toThrow("ended");
    expect(store.sharedContext[b]).toHaveLength(1);

    host.sendError = null;
    await store.send(b, "Use what the other thread found");
    const sent = host.sent.at(-1)!;
    expect(sent.id).toBe("s2");
    expect(sent.text).toBe(
      '<shared-context from="Map the parser" kind="transcript">\nUser: Map the parser\n</shared-context>\n\nUse what the other thread found',
    );
    expect(store.sharedContext[b]).toBeUndefined();
  });

  it("holds a share while the message waits in the queue, and sends it with the flushed turn", async () => {
    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    store.record(a)!.workSummary = { text: "Parser mapped; tokenizer is the hot spot.", model: "m", engine: "claude", createdAt: 1 };
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });
    const shared = await store.shareContext(a, b);
    expect(shared.ok && shared.context.kind).toBe("summary");

    host.status!(summary("s2", { phase: "working" }));
    await store.send(b, "Go on");
    expect(store.queues[b]).toEqual(["Go on"]);
    expect(store.sharedContext[b]).toHaveLength(1);

    host.status!(summary("s2", { phase: "idle", last_activity_ms: 50 }));
    await vi.waitFor(() => expect(host.sent.at(-1)!.text).toContain("Go on"));
    expect(host.sent.at(-1)!.text).toBe(
      '<shared-context from="a" kind="summary">\nParser mapped; tokenizer is the hot spot.\n</shared-context>\n\nGo on',
    );
    expect(store.sharedContext[b]).toBeUndefined();
  });

  it("refuses a share past the limit and drops a forgotten thread's shares", async () => {
    const store = await freshStore();
    const target = await store.create({ target: local, mode: "ask", firstMessage: "target" });
    const sources: string[] = [];
    for (let i = 0; i < MAX_SHARES + 1; i++) {
      const key = await store.create({ target: { kind: "ssh", host: `h${i}`, dir: "~" }, mode: "ask", firstMessage: `s${i}` });
      store.record(key)!.workSummary = { text: `summary ${i}`, model: "m", engine: "claude", createdAt: 1 };
      sources.push(key);
    }
    for (const key of sources.slice(0, MAX_SHARES)) expect((await store.shareContext(key, target)).ok).toBe(true);
    const over = await store.shareContext(sources[MAX_SHARES]!, target);
    expect(over.ok).toBe(false);
    store.removeSharedContext(target, store.sharedContext[target]![0]!.id);
    expect(store.sharedContext[target]).toHaveLength(MAX_SHARES - 1);
    store.forget(target);
    expect(store.sharedContext[target]).toBeUndefined();
  });

  it("refuses a share that would push the message past what the host accepts", async () => {
    const store = await freshStore();
    const target = await store.create({ target: local, mode: "ask", firstMessage: "target" });
    // Three-byte characters: each share is clipped at 24k characters, ~72 KiB on the wire.
    const wide = "漢".repeat(30_000);
    const keys: string[] = [];
    for (let i = 0; i < 3; i++) {
      const key = await store.create({ target: { kind: "ssh", host: `w${i}`, dir: "~" }, mode: "ask", firstMessage: `w${i}` });
      store.record(key)!.workSummary = { text: wide, model: "m", engine: "claude", createdAt: 1 };
      keys.push(key);
    }
    expect((await store.shareContext(keys[0]!, target)).ok).toBe(true);
    expect((await store.shareContext(keys[1]!, target)).ok).toBe(true);
    const third = await store.shareContext(keys[2]!, target);
    expect(third.ok).toBe(false);
    expect(store.sharedContext[target]).toHaveLength(2);
  });

  it("names shared context in a transcript instead of nesting it", async () => {
    const { buildClientTranscript } = await import("./store.svelte");
    const tl = {
      items: [
        {
          kind: "user",
          id: "u1",
          turn: 1,
          text: '<shared-context from="Other" kind="transcript">\nUser: secret plan\n</shared-context>\n\nCarry on',
          at: null,
        },
      ],
    } as unknown as Parameters<typeof buildClientTranscript>[0];
    expect(buildClientTranscript(tl)).toBe("User: [shared context from “Other”] Carry on");
  });

  it("loads stopped local and SSH threads read-only without starting an agent, deduplicates loads, shares, and resumes cleanly", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    const localConv = "0d235a3d-03cf-44a9-ad04-effb59321456";
    const sshConv = "1e346b4e-14d0-45ba-be15-f00c60432567";
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "stopped-local",
          sessionId: null,
          title: "Stopped local",
          target: { kind: "local", root: "/repo" },
          mode: "ask",
          model: null,
          conversationId: localConv,
          createdAt: 1,
          lastActivityAt: 10,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "stopped-ssh",
          sessionId: null,
          title: "Stopped SSH",
          target: { kind: "ssh", host: "devbox", dir: "~/app" },
          mode: "ask",
          model: null,
          conversationId: sshConv,
          createdAt: 1,
          lastActivityAt: 9,
          seenAt: 1,
          movedToTerminalAt: null,
        },
      ]),
    );
    host.histories.set(localConv, {
      status: "found",
      turns: 1,
      truncated: false,
      reason: null,
      lines: [
        line({ type: "mavi_user", text: "Investigate timeout", turn: 1 }),
        line({ type: "assistant", message: { id: "a1", content: [{ type: "text", text: "Root cause is missing keepalive." }] } }),
      ],
    });
    host.histories.set(sshConv, {
      status: "found",
      turns: 1,
      truncated: false,
      reason: null,
      lines: [line({ type: "mavi_user", text: "Profile remote build", turn: 1 })],
    });

    const store = await freshStore();
    expect(host.started).toHaveLength(0);

    // Deduplicates concurrent opens on the same stopped thread.
    let release!: () => void;
    host.historyDeferred = () =>
      new Promise((resolve) => {
        release = () => resolve(host.histories.get(localConv)!);
      });
    const p1 = store.open("stopped-local");
    const p2 = store.open("stopped-local");
    release();
    await Promise.all([p1, p2]);
    host.historyDeferred = null;

    expect(host.historyCalls).toEqual([{ conversationId: localConv, repoPath: "/repo" }]);
    expect(host.started).toHaveLength(0);
    expect(store.record("stopped-local")?.sessionId).toBeNull();
    expect(store.historyStatus["stopped-local"]).toEqual({ status: "found", reason: null });
    expect(store.timelines["stopped-local"]!.items.map((i) => i.kind)).toEqual(["user", "assistant"]);

    // Sharing the stopped SSH thread hydrates it read-only and attaches its transcript.
    const activeKey = await store.create({ target: local, mode: "ask", firstMessage: "Active thread" });
    const shared = await store.shareContext("stopped-ssh", activeKey, "transcript");
    expect(shared.ok).toBe(true);
    expect(host.historyCalls.at(-1)).toEqual({ conversationId: sshConv, host: "devbox", dir: "~/app" });
    expect(store.sharedContext[activeKey]![0]!.text).toContain("User: Profile remote build");

    // Resuming the read-only hydrated local thread rebuilds cleanly from live replay without duplicating turns.
    host.replays.set("s2", {
      entries: [
        { seq: 1, line: line({ type: "mavi_user", text: "Investigate timeout", turn: 1 }) },
        { seq: 2, line: line({ type: "assistant", message: { id: "a1", content: [{ type: "text", text: "Root cause is missing keepalive." }] } }) },
      ],
    });
    await store.resume("stopped-local");
    expect(store.record("stopped-local")?.sessionId).toBe("s2");
    expect(store.historyStatus["stopped-local"]).toBeUndefined();
    expect(store.timelines["stopped-local"]!.items.filter((i) => i.kind === "user")).toHaveLength(1);
  });
});

describe("panes and the shell facade", () => {
  it("clearing a pane shows the new-thread form, leaves the agent running, and is remembered", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    const pane = store.focusedPane.id;
    store.clearPane("no-such-pane");
    expect(store.openKey).toBe(key);
    store.clearPane(pane);
    expect(store.openKey).toBeNull();
    expect(store.record(key)?.sessionId).toBe("s1");
    const { maviClient } = await import("./client");
    expect(maviClient.stop).not.toHaveBeenCalled();
    expect(JSON.parse(storage.getItem("gitpulse.mavi.panes")!)).toEqual({ keys: [null], focused: 0 });
  });

  it("feeds the shell the live threads by urgency, six at most, without ended ones", async () => {
    const store = await freshStore();
    const { maviSummary } = await import("./summaryFacade.svelte");
    const keys: string[] = [];
    for (let i = 0; i < 8; i++) {
      keys.push(await store.create({ target: { kind: "local", repoPath: `/repo${i}` }, mode: "ask", firstMessage: `task ${i}` }));
    }
    for (let i = 0; i < 8; i++) host.status!(summary(`s${i + 1}`, { phase: "working" }));
    host.status!(summary("s1", { phase: "ended" }));
    host.status!(summary("s8", { phase: "approval" }));

    const live = maviSummary.liveThreads();
    expect(live).toHaveLength(6);
    expect(live[0]).toEqual({ key: keys[7], title: "task 7", status: "needs_you" });
    expect(live.map((t) => t.key)).not.toContain(keys[0]);
    expect(maviSummary.summaries().map((s) => s.id).sort()).toEqual(["s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8"]);
    expect(maviSummary.attention()).toEqual({ needsYou: 1, failed: 0, firstNeedsYou: keys[7] });
  });

  it("leaves a thread this run holds no summary for out of the summaries", async () => {
    const first = await freshStore();
    await first.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    const again = await freshStore();
    const { maviSummary } = await import("./summaryFacade.svelte");
    expect(again.records).toHaveLength(1);
    expect(maviSummary.summaries()).toEqual([]);
    expect(maviSummary.liveThreads()).toEqual([]);
  });

  const stopped = (key: string, conversationId: string | null) => ({
    key,
    sessionId: null,
    title: "Stopped",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    conversationId,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
  });
  const conversation = "0d235a3d-03cf-44a9-ad04-effb59321456";
  const transcript = (text: string) => ({
    status: "found",
    turns: 1,
    truncated: false,
    reason: null,
    lines: [line({ type: "mavi_user", text, turn: 1 })],
  });

  it("says why a transcript could not be read, and reads it again the next time", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify([stopped("old", conversation), stopped("never", null)]));
    host.historyDeferred = () => Promise.reject(new Error("The host could not be reached."));
    const store = await freshStore();
    await store.open("old");
    expect(store.historyStatus.old).toEqual({ status: "unavailable", reason: "The host could not be reached." });
    expect(store.timelines.old!.items).toEqual([]);
    const refused = await store.shareContext("old", "never", "transcript");
    expect(refused).toEqual({ ok: false, reason: "“Stopped” has nothing to share: The host could not be reached." });

    host.historyDeferred = null;
    host.histories.set(conversation, transcript("Read at last"));
    await store.open("old");
    expect(store.historyStatus.old).toEqual({ status: "found", reason: null });
    expect(store.timelines.old!.items).toHaveLength(1);
    const asked = host.historyCalls.length;
    await store.open("old");
    expect(host.historyCalls).toHaveLength(asked);

    // A thread whose agent never saved a conversation has nothing to look for.
    await store.open("never");
    expect(host.historyCalls).toHaveLength(asked);
    expect(store.timelines.never!.items).toEqual([]);
  });

  it.each(["codex", "acp"] as const)("never looks for a Claude Code transcript of a stopped %s thread", async (backend) => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify([{ ...stopped("old", conversation), backend }]));
    const store = await freshStore();
    await store.open("old");
    expect(host.historyCalls).toEqual([]);
    expect(store.timelines.old!.items).toEqual([]);
    expect(store.historyStatus.old).toEqual({
      status: "absent",
      reason: "Saved transcripts can be read only for Claude Code threads.",
    });
  });

  it.each(["resume", "adopt"] as const)("a transcript still on its way never replaces the session %s starts", async (how) => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify([stopped("old", conversation)]));
    let release!: () => void;
    host.historyDeferred = () => new Promise((resolve) => (release = () => resolve(transcript("From the file"))));
    host.replays.set("s1", { entries: [{ seq: 1, line: line({ type: "mavi_user", text: "From the session", turn: 1 }) }] });
    const store = await freshStore();
    const opening = store.open("old");
    await vi.waitFor(() => expect(host.historyCalls).toHaveLength(1));
    if (how === "resume") await store.resume("old");
    else await store.adopt({ root: "/repo", conversationId: conversation, mode: "ask" });
    release();
    await opening;
    expect(store.historyStatus.old).toBeUndefined();
    expect(store.timelines.old!.items).toMatchObject([{ kind: "user", text: "From the session" }]);
  });
});

describe("saved sessions", () => {
  const saved = (over: Partial<MaviDiscoveredSession> = {}): MaviDiscoveredSession => ({
    resumeId: "11111111-2222-3333-4444-555555555555",
    backend: "claude",
    repoRoot: "/repo",
    title: "Add retry backoff",
    sourcePath: "/home/.claude/projects/-repo/1.jsonl",
    updatedAtMs: 5_000,
    turnCount: 4,
    model: null,
    ...over,
  });
  beforeEach(() => {
    host.discovered = [];
    host.discoverPartial = false;
    host.discoverError = null;
    host.discoverCalls = [];
  });

  it("reads none at start, and none at all while the index is off", async () => {
    const store = await freshStore();
    expect(store.conversationIndex).toBe(false);
    await store.listSaved("/repo");
    store.setConversationIndex(true);
    expect(host.discoverCalls).toEqual([]);
  });

  it("lists them when asked, says when some were not read, and forgets them when turned off", async () => {
    const store = await freshStore();
    store.setConversationIndex(true);
    host.discovered = [saved()];
    host.discoverPartial = true;
    await store.listSaved("/repo");
    expect(host.discoverCalls).toEqual([{ repoPath: "/repo", refresh: true }]);
    expect(store.savedSessions).toHaveLength(1);
    expect(store.savedState).toBe("partial");
    host.discoverError = new Error("The conversation index is off.");
    await store.listSaved("/repo");
    expect(store).toMatchObject({ savedState: "failed", savedError: "The conversation index is off.", savedSessions: [] });
    store.setConversationIndex(false);
    expect(store).toMatchObject({ savedFor: null, savedState: "ready", savedError: null });
  });

  it("shows one as a stopped thread without starting an agent, which only Resume does", async () => {
    const store = await freshStore();
    const started = host.started.length;
    const key = store.threadForSaved(saved())!;
    await store.open(key);
    expect(host.started).toHaveLength(started);
    expect(host.historyCalls.at(-1)).toEqual({ conversationId: saved().resumeId, repoPath: "/repo" });
    expect(store.record(key)).toMatchObject({ sessionId: null, title: "Add retry backoff", mode: "ask", conversationId: saved().resumeId });
    // The same conversation again is the same thread.
    expect(store.threadForSaved(saved({ title: "Later title" }))).toBe(key);
    await store.resume(key);
    expect(host.started).toHaveLength(started + 1);
    expect(host.started.at(-1)).toMatchObject({ repoPath: "/repo", mode: "ask", resume: saved().resumeId });
  });

  it("keeps a Codex one with its own id beyond 60 stored threads, without dropping history", async () => {
    const { THREADS_STORAGE_KEY, readThreadRecords } = await import("./threads");
    const seeded = Array.from({ length: 65 }, (_, i) => ({
      key: `existing-${i}`,
      sessionId: null,
      title: `Existing thread ${i}`,
      target: { kind: "local", root: "/repo" },
      mode: "ask",
      model: null,
      conversationId: `00000000-0000-4000-8000-${String(i).padStart(12, "0")}`,
      createdAt: i + 1,
      lastActivityAt: i + 1,
      seenAt: i + 1,
      movedToTerminalAt: null,
    }));
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify(seeded));
    const store = await freshStore();
    expect(store.records).toHaveLength(65);
    const key = store.threadForSaved(saved({ backend: "codex", resumeId: "codex-rollout-2026-01" }))!;
    const persisted = readThreadRecords(storage);
    expect(persisted).toHaveLength(66);
    expect(persisted.find((r) => r.key === key)).toMatchObject({ backend: "codex", conversationId: "codex-rollout-2026-01" });
  });
});

describe("maviStore mid-turn steering", () => {
  it("steers a working Codex thread via maviClient.steer and handles shared context and failures", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", backend: "codex", firstMessage: "" });
    const sessionId = store.record(key)!.sessionId!;
    host.status!(summary(sessionId, { backend: "codex", phase: "working", turns: 1 }));

    store.holdContext(key, { fromKey: "other", fromTitle: "Other", kind: "summary", text: "Prior notes" });
    await store.steer(key, "Switch to vitest");
    expect(host.steered).toHaveLength(1);
    expect(host.steered[0]!.id).toBe(sessionId);
    expect(host.steered[0]!.text).toContain("Prior notes");
    expect(host.steered[0]!.text).toContain("Switch to vitest");
    expect(store.sharedContext[key]).toBeUndefined();

    // Preserves shared context and rethrows when RPC fails while still working.
    store.holdContext(key, { fromKey: "other2", fromTitle: "Other 2", kind: "summary", text: "Keep me" });
    host.steerError = new Error("turn/steer rejected");
    await expect(store.steer(key, "Try again")).rejects.toThrow("turn/steer rejected");
    expect(store.sharedContext[key]).toHaveLength(1);

    // Rejects during approval phase.
    host.steerError = null;
    host.status!(summary(sessionId, { backend: "codex", phase: "approval", turns: 1 }));
    await expect(store.steer(key, "Bypass?")).rejects.toThrow("pending approval");

    // Rejects attachments on Codex.
    host.status!(summary(sessionId, { backend: "codex", phase: "working", turns: 1 }));
    await expect(
      store.steer(key, "With file", [
        { id: "a1", name: "a.txt", kind: "file", path: "/repo/a.txt", relativePath: "a.txt", sizeBytes: 10, mimeType: "text/plain" },
      ]),
    ).rejects.toThrow("can't take attached files");

    // Rejects Claude and ACP backends.
    const claudeKey = await store.create({ target: { kind: "local", repoPath: "/repo-claude" }, mode: "ask", firstMessage: "" });
    const claudeId = store.record(claudeKey)!.sessionId!;
    host.status!(summary(claudeId, { backend: "claude", phase: "working", turns: 1 }));
    await expect(store.steer(claudeKey, "Redirect Claude")).rejects.toThrow("between turns");
  });

  it("promotes a queued Codex message via steerQueued and restores it in place on failure", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", backend: "codex", firstMessage: "" });
    const sessionId = store.record(key)!.sessionId!;
    host.status!(summary(sessionId, { backend: "codex", phase: "working", turns: 1 }));

    await store.send(key, "first queued");
    await store.send(key, "second queued");
    await store.send(key, "third queued");
    expect(store.queues[key]).toEqual(["first queued", "second queued", "third queued"]);

    // Promote middle item: remaining items stay in order.
    await store.steerQueued(key, 1);
    expect(host.steered).toEqual([{ id: sessionId, text: "second queued" }]);
    expect(store.queues[key]).toEqual(["first queued", "third queued"]);

    // On RPC failure, item is restored at its original index.
    host.steerError = new Error("turn/steer failed");
    await expect(store.steerQueued(key, 0)).rejects.toThrow("turn/steer failed");
    expect(store.queues[key]).toEqual(["first queued", "third queued"]);
    expect(store.errors[key]).toBe("turn/steer failed");
  });

  it("falls back to normal send if the turn finishes before or during steer", async () => {
    const store = await freshStore();
    const key = await store.create({
      target: { kind: "local", repoPath: "/repo" },
      mode: "ask",
      backend: "codex",
      firstMessage: "Start",
    });
    const sessionId = store.record(key)!.sessionId!;
    host.sent = [];
    host.status!(summary(sessionId, { backend: "codex", phase: "working", turns: 1 }));

    // Simulate steer failing right as the session transitions to idle.
    const { maviClient } = await import("./client");
    vi.mocked(maviClient.steer).mockImplementationOnce(async () => {
      host.status!(summary(sessionId, { backend: "codex", phase: "idle", turns: 1 }));
      throw new Error("no active turn");
    });

    await store.steer(key, "Raced with completion");
    expect(host.sent).toEqual([{ id: sessionId, text: "Raced with completion" }]);
  });
});
