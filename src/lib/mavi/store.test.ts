/**
 * The Mavi store against a fake host. The host's own rules (one live thread
 * per worktree, phases, sequence numbers) are the Rust side's to test; this
 * pins down what the page does with them: replays, the queue, drafts kept
 * across a quit, resume and adopt, forget, and what counts as seen.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviAttachmentDraft, MaviAttachmentInput, MaviEntry, MaviReplay, MaviSummary } from "./types";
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
    cached: new Map<string, MaviEntry[]>(),
    forgottenCache: [] as string[],
    terminalHeld: new Set<string>(),
    startError: null as null | ((request: { repoPath?: string; host?: string; dir?: string; mode: string; resume?: string }) => Error | null),
    histories: new Map<string, { status: string; lines: string[]; turns: number; truncated: boolean; reason: string | null }>(),
    historyCalls: [] as unknown[],
    historyDeferred: null as null | (() => Promise<{ status: string; lines: string[]; turns: number; truncated: boolean; reason: string | null }>),
    nextId: 0,
    started: [] as unknown[],
    sent: [] as { id: string; text: string; attachments?: readonly MaviAttachmentInput[] }[],
    sendError: null as Error | null,
    steers: [] as { id: string; text: string; attachments?: readonly MaviAttachmentInput[] }[],
    failSteer: null as string | null,
    modes: new Map<string, string>(),
    backends: new Map<string, string>(),
    setModes: [] as { id: string; mode: string; acknowledged: boolean }[],
    setModeError: null as Error | null,
    statusError: null as Error | null,
    eventsUnlistens: 0,
    stopped: [] as string[],
    autoEndOnStop: false,
    models: new Map<string, string | null>(),
    setModels: [] as { id: string; model: string | null }[],
    setModelError: null as Error | null,
    efforts: new Map<string, string | null>(),
    setEfforts: [] as { id: string; effort: string }[],
    setEffortError: null as Error | null,
  };
  return state;
});

vi.mock("./client", () => ({
  MAVI_MODES: [],
  MAVI_SSH_MODES: ["inspect", "ask", "edit"],
  onMaviEvents: async (handler: (id: string, entries: MaviEntry[]) => void) => {
    host.entries = handler;
    return () => {
      host.eventsUnlistens += 1;
    };
  },
  onMaviStatus: async (handler: Handler<MaviSummary>) => {
    if (host.statusError) throw host.statusError;
    host.status = handler as (summary: unknown) => void;
    return () => {};
  },
  maviClient: {
    list: vi.fn(async () => host.live),
    start: vi.fn(async (request: { repoPath?: string; host?: string; dir?: string; mode: string; model?: string; effort?: string; resume?: string; backend?: string }) => {
      const err = host.startError?.(request);
      if (err) throw err;
      host.started.push(request);
      host.nextId += 1;
      const id = `s${host.nextId}`;
      host.modes.set(id, request.mode);
      if (request.backend) host.backends.set(id, request.backend);
      host.models.set(id, request.model ?? null);
      host.efforts.set(id, request.effort ?? null);
      const target = request.repoPath ? { kind: "local", root: request.repoPath } : { kind: "ssh", host: request.host, dir: request.dir };
      return summary(id, {
        backend: request.backend ?? "claude",
        target,
        mode: request.mode,
        model: request.model ?? null,
        effort: request.effort ?? null,
        conversation_id: request.resume ?? null,
      });
    }),
    events: vi.fn(async (id: string) => ({
      entries: host.replays.get(id)?.entries ?? [],
      summary: summary(id, {
        mode: host.modes.get(id) ?? "ask",
        backend: host.backends.get(id) ?? "claude",
        model: host.models.get(id) ?? null,
        effort: host.efforts.get(id) ?? null,
      }),
    })),
    cachedEvents: vi.fn(async (threadKey: string) => host.cached.get(threadKey) ?? []),
    forgetCache: vi.fn(async (threadKey: string) => {
      host.forgottenCache.push(threadKey);
      host.cached.delete(threadKey);
    }),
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
      host.models.set(id, model);
      return summary(id, { mode: host.modes.get(id) ?? "ask", model, effort: host.efforts.get(id) ?? null, phase: "idle" });
    }),
    setEffort: vi.fn(async (id: string, effort: string) => {
      if (host.setEffortError) throw host.setEffortError;
      host.setEfforts.push({ id, effort });
      host.efforts.set(id, effort);
      return summary(id, { mode: host.modes.get(id) ?? "ask", model: host.models.get(id) ?? null, effort, phase: "idle" });
    }),
    interrupt: vi.fn(async () => {}),
    resumeRateLimit: vi.fn(async (id: string) => summary(id, { phase: "working", rate_limit: null })),
    cancelRateLimit: vi.fn(async (id: string) => summary(id, { phase: "idle", rate_limit: null })),
    setAutoResume: vi.fn(async (id: string, enabled: boolean) =>
      summary(id, {
        phase: "rate_limited",
        rate_limit: {
          reset_at_ms: null,
          resume_at_ms: enabled ? 50_000 : null,
          attempt: 0,
          max_attempts: 3,
          auto_resume: enabled,
          message: null,
          status: "rejected",
        },
      }),
    ),
    steer: vi.fn(async (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) => {
      host.steers.push({ id, text, attachments });
      if (host.failSteer) throw new Error(host.failSteer);
    }),
    stop: vi.fn(async (id: string) => {
      host.stopped.push(id);
      if (host.autoEndOnStop) {
        host.status?.(summary(id, { phase: "ended", exit_ok: true }));
      }
    }),
  },
}));

const closed = vi.hoisted(() => ({ keys: [] as string[], waiting: new Map<string, number>() }));
vi.mock("./childTabs.svelte", () => ({
  childTabs: {
    forget: (key: string) => {
      closed.waiting.delete(key);
    },
    waiting: (key: string) => closed.waiting.get(key) ?? 0,
  },
  closeThreadChildren: vi.fn(async (key: string) => {
    closed.keys.push(key);
    return { closed: 0, skippedProtected: 0 };
  }),
}));

vi.mock("./terminalGuard", () => ({
  terminalHolding: vi.fn((convId: string) =>
    host.terminalHeld.has(convId.toLowerCase()) ? { id: "term-1" } : null,
  ),
}));

function summary(id: string, extra: Record<string, unknown> = {}): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    effort: null,
    per_turn_effort_active: true,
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
    reconnecting: false,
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
  host.cached.clear();
  host.forgottenCache = [];
  host.terminalHeld.clear();
  host.startError = null;
  host.histories.clear();
  host.historyCalls = [];
  host.historyDeferred = null;
  host.nextId = 0;
  host.started = [];
  host.sent = [];
  host.sendError = null;
  host.steers = [];
  host.failSteer = null;
  closed.waiting.clear();
  host.modes.clear();
  host.setModes = [];
  host.setModeError = null;
  host.statusError = null;
  host.eventsUnlistens = 0;
  host.stopped = [];
  host.autoEndOnStop = false;
  host.models.clear();
  host.setModels = [];
  host.setModelError = null;
  host.efforts.clear();
  host.setEfforts = [];
  host.setEffortError = null;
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

  it("keeps the thread when its first message cannot be sent, with the message as its draft", async () => {
    const store = await freshStore();
    host.sendError = new Error("The agent has ended.");
    const key = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/x" }, mode: "ask", firstMessage: "Profile it" });
    expect(store.records).toHaveLength(1);
    expect(store.drafts[key]).toBe("Profile it");
    expect(store.errors[key]).toMatchObject({
      scope: "send",
      detail: "The agent has ended.",
      retryable: false,
    });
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
    await vi.waitFor(() => expect(store.errors[key]?.detail).toContain("still running"));
    expect(store.queues[key]).toEqual(["one", "two"]);

    host.sendError = null;
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 60 }));
    await vi.waitFor(() => expect(host.sent.at(-1)).toEqual({ id: "s1", text: "one\n\ntwo" }));
    expect(store.queues[key]).toEqual([]);
    expect(store.errors[key]).toBeUndefined();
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

  it("carries optional dispatch hints on requestCompose and omits blank fields", async () => {
    const store = await freshStore();
    store.requestCompose("Implement task", {
      repoPath: "  /work/secondary-repo  ",
      newWorktree: true,
      baseBranch: " origin/main ",
      branchName: " feat/task-handoff ",
    });
    expect(store.composeRequest).toEqual({
      id: 1,
      message: "Implement task",
      newWorktree: true,
      repoPath: "/work/secondary-repo",
      baseBranch: "origin/main",
      branchName: "feat/task-handoff",
    });

    store.requestCompose("Plain prompt", {
      repoPath: "   ",
      baseBranch: "",
      branchName: "  ",
    });
    expect(store.composeRequest).toEqual({
      id: 2,
      message: "Plain prompt",
      newWorktree: false,
    });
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
    expect(store.errors[key2]).toMatchObject({
      scope: "send",
      detail: "Agent ended",
      retryable: false,
    });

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
    await vi.waitFor(() => expect(store.errors[key]?.detail).toBe("Still busy"));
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
    expect(store.summaries.s3).toBeUndefined();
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

  it("disposes partial event subscription when status listener setup fails so init retry does not duplicate listeners", async () => {
    vi.resetModules();
    const { maviStore } = await import("./store.svelte");
    host.statusError = new Error("status listener failed");
    await expect(maviStore.init()).rejects.toThrow("status listener failed");
    expect(host.eventsUnlistens).toBe(1);

    host.statusError = null;
    await maviStore.init();
    expect(host.eventsUnlistens).toBe(1);
    expect(host.status).not.toBeNull();
  });

  it("evicts least-recently-used off-pane timelines on pane replacement and transparently replays on reopen", async () => {
    const { MAX_OFF_PANE_TIMELINES } = await import("./store.svelte");
    const store = await freshStore();
    const keys: string[] = [];
    for (let i = 0; i < MAX_OFF_PANE_TIMELINES + 3; i++) {
      const k = await store.create({
        target: { kind: "ssh", host: `lru-${i}`, dir: "~" },
        mode: "ask",
        firstMessage: `msg-${i}`,
      });
      const sid = store.record(k)!.sessionId!;
      host.replays.set(sid, {
        entries: [{ seq: 1, line: line({ type: "mavi_user", text: `replayed-${i}`, turn: 1 }) }],
      });
      keys.push(k);
    }

    // Active pane holds keys[last]; at most MAX_OFF_PANE_TIMELINES off-pane timelines stay loaded.
    const activeKey = keys[keys.length - 1]!;
    expect(store.openKey).toBe(activeKey);
    expect(store.timelines[activeKey]).toBeDefined();
    // Oldest two off-pane timelines were evicted.
    expect(store.timelines[keys[0]!]).toBeUndefined();
    expect(store.timelines[keys[1]!]).toBeUndefined();
    const offPaneLoaded = keys.slice(0, -1).filter((k) => store.timelines[k] !== undefined);
    expect(offPaneLoaded).toHaveLength(MAX_OFF_PANE_TIMELINES);

    // Reopening an evicted thread replays from maviClient.events transparently.
    await store.open(keys[0]!);
    expect(store.timelines[keys[0]!]).toBeDefined();
    expect(store.timelines[keys[0]!]!.items.some((i) => i.kind === "user" && i.text === "replayed-0")).toBe(true);
  });

  it("evicts off-pane timelines on closePane, clearPane, and shareContext while protecting shown and loading threads", async () => {
    const { MAX_OFF_PANE_TIMELINES } = await import("./store.svelte");
    const store = await freshStore();
    const paneKeys: string[] = [];
    // Fill 4 split panes (all protected while shown).
    const first = await store.create({ target: local, mode: "ask", firstMessage: "p0" });
    paneKeys.push(first);
    for (let i = 1; i < MAX_PANES; i++) {
      await store.split(null);
      const k = await store.create({ target: { kind: "ssh", host: `p${i}`, dir: "~" }, mode: "ask", firstMessage: `p${i}` });
      paneKeys.push(k);
    }
    // Create 2 more threads in pane 0 so 2 threads go off-pane while 4 panes stay occupied.
    store.focusPane(store.panes[0]!.id);
    const extra1 = await store.create({ target: { kind: "ssh", host: "e1", dir: "~" }, mode: "ask", firstMessage: "e1" });
    const extra2 = await store.create({ target: { kind: "ssh", host: "e2", dir: "~" }, mode: "ask", firstMessage: "e2" });
    // Currently shown: [extra2, paneKeys[1], paneKeys[2], paneKeys[3]].
    // Off-pane: [paneKeys[0], extra1] (2 <= 4, all retained).
    expect(store.timelines[paneKeys[0]!]).toBeDefined();
    expect(store.timelines[extra1]).toBeDefined();

    // Closing and clearing panes moves those threads off-pane and evicts past the cap.
    store.closePane(store.panes[3]!.id);
    store.closePane(store.panes[2]!.id);
    store.clearPane(store.panes[1]!.id);
    // Now shown: [extra2]; off-pane candidates were 5 -> oldest (paneKeys[0]) evicted.
    expect(store.timelines[extra2]).toBeDefined();
    expect(store.timelines[paneKeys[0]!]).toBeUndefined();

    // Prepare an evicted thread's replay for shareContext (transcript mode).
    const sid0 = store.record(paneKeys[0]!)!.sessionId!;
    host.replays.set(sid0, {
      entries: [{ seq: 1, line: line({ type: "mavi_user", text: "from evicted thread", turn: 1 }) }],
    });
    const shared = await store.shareContext(paneKeys[0]!, extra2, "transcript");
    expect(shared.ok).toBe(true);
    // shareContext loaded paneKeys[0] (MRU) and ran eviction so off-pane count stays capped.
    const offPaneAfterShare = Object.keys(store.timelines).filter((k) => !store.paneShowing(k));
    expect(offPaneAfterShare.length).toBeLessThanOrEqual(MAX_OFF_PANE_TIMELINES);
    expect(store.timelines[paneKeys[0]!]).toBeDefined();
  });

  it("never evicts a thread currently replaying in #loading and handles sessionId === null cleanly on reopen", async () => {
    const { MAX_OFF_PANE_TIMELINES } = await import("./store.svelte");
    const { maviClient } = await import("./client");
    const store = await freshStore();

    // Create MAX_OFF_PANE_TIMELINES + 2 threads so thread 0 gets evicted.
    const keys: string[] = [];
    for (let i = 0; i < MAX_OFF_PANE_TIMELINES + 2; i++) {
      keys.push(
        await store.create({ target: { kind: "ssh", host: `load-${i}`, dir: "~" }, mode: "ask", firstMessage: `t-${i}` })
      );
    }
    expect(store.timelines[keys[0]!]).toBeUndefined();

    // Start replaying keys[0] via a deferred maviClient.events call, then switch away before it resolves.
    let resolveEvents!: (val: MaviReplay) => void;
    vi.mocked(maviClient.events).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveEvents = resolve;
        })
    );
    const loadingPromise = store.open(keys[0]!);
    // While keys[0] is in #loading, replace the pane with another thread and clear panes.
    await store.open(keys[keys.length - 1]!);
    store.clearPane(store.panes[0]!.id);
    // Resolve the deferred replay: it must still finish cleanly without throwing.
    resolveEvents({
      entries: [{ seq: 1, line: line({ type: "mavi_user", text: "slow replay", turn: 1 }) }],
      next_seq: 2,
      summary: summary(store.record(keys[0]!)!.sessionId!),
    });
    await loadingPromise;

    // A thread with sessionId === null that gets evicted recreates emptyThread() on reopen.
    const nullKey = keys[1]!;
    store.record(nullKey)!.sessionId = null;
    delete store.timelines[nullKey];
    await store.open(nullKey);
    expect(store.timelines[nullKey]).toBeDefined();
    expect(store.timelines[nullKey]!.items).toEqual([]);
  });

  it("keeps #announceFiles and threadStatus working when a thread timeline is evicted", async () => {
    const { MAX_OFF_PANE_TIMELINES } = await import("./store.svelte");
    const store = await freshStore();
    const localKey = await store.create({ target: local, mode: "ask", firstMessage: "edit files" });
    const localSession = store.record(localKey)!.sessionId!;

    // Push localKey out of the off-pane LRU cache.
    for (let i = 0; i < MAX_OFF_PANE_TIMELINES + 1; i++) {
      await store.create({ target: { kind: "ssh", host: `other-${i}`, dir: "~" }, mode: "ask", firstMessage: `o-${i}` });
    }
    expect(store.timelines[localKey]).toBeUndefined();

    // File-change announcements still fire for evicted threads.
    const announced: string[] = [];
    const unsub = store.onFileChanged((_rec, path) => announced.push(path));
    host.entries!(localSession, [
      { seq: 10, line: line({ type: "user", tool_use_result: { filePath: "/repo/src/app.ts" } }) },
    ]);
    unsub();
    expect(announced).toContain("src/app.ts");
    // Timeline remains evicted (not mutated back into memory).
    expect(store.timelines[localKey]).toBeUndefined();

    // threadStatus falls back to host MaviSummary when timeline is evicted.
    host.status!(summary(localSession, { phase: "approval", pending: 1 }));
    expect(store.status(store.record(localKey)!)).toBe("needs_you");
    host.status!(summary(localSession, { phase: "working", pending: 0 }));
    expect(store.status(store.record(localKey)!)).toBe("working");
  });

  it("queues messages while rate_limited, holds them on cancel, and flushes after resume", async () => {
    const store = await freshStore();
    const key = await store.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" });
    host.status!(
      summary("s1", {
        phase: "rate_limited",
        rate_limit: {
          reset_at_ms: 90_000,
          resume_at_ms: 91_000,
          attempt: 0,
          max_attempts: 3,
          auto_resume: true,
          message: "Usage limit reached",
          status: "rejected",
        },
      }),
    );

    await store.send(key, "follow-up while paused");
    expect(store.queues[key]).toEqual(["follow-up while paused"]);
    expect(host.sent).toHaveLength(1);

    // Toggling auto-resume updates summary without flushing the queue.
    await store.setAutoResume(key, false);
    expect(store.summaries["s1"]?.rate_limit?.auto_resume).toBe(false);
    expect(store.queues[key]).toEqual(["follow-up while paused"]);
    expect(host.sent).toHaveLength(1);

    // Cancelling transitions to idle but suppresses automatic flush of paused queue.
    await store.cancelRateLimit(key);
    expect(store.summaries["s1"]?.phase).toBe("idle");
    await Promise.resolve();
    expect(store.queues[key]).toEqual(["follow-up while paused"]);
    expect(host.sent).toHaveLength(1);

    // Re-entering rate_limited and clicking Resume now transitions to working, then idle flushes.
    host.status!(summary("s1", { phase: "rate_limited" }));
    await store.resumeRateLimit(key);
    expect(store.summaries["s1"]?.phase).toBe("working");
    host.status!(summary("s1", { phase: "idle", last_activity_ms: 99 }));
    await vi.waitFor(() => expect(host.sent.at(-1)).toEqual({ id: "s1", text: "follow-up while paused" }));
    expect(store.queues[key]).toEqual([]);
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

  it("forwards effort on create and resume, and switches model/effort in place via reconfigure", async () => {
    const store = await freshStore();
    host.autoEndOnStop = true;
    const convId = "0d235a3d-03cf-44a9-ad04-effb59321456";
    const key = await store.create({
      target: local,
      mode: "edit",
      model: "sonnet",
      effort: "medium",
      firstMessage: "Map the module",
    });
    expect(host.started[0]).toMatchObject({ mode: "edit", model: "sonnet", effort: "medium", threadKey: key });
    expect(store.record(key)).toMatchObject({ key, model: "sonnet", effort: "medium", sessionId: "s1" });

    // Refuses before conversationId is observed.
    await expect(store.reconfigure(key, { model: "opus", effort: "high" })).rejects.toThrow(/initialize/i);
    expect(host.stopped).toEqual([]);

    // Observe conversation id while still working -> refuses.
    host.status!(summary("s1", { phase: "working", conversation_id: convId, mode: "edit" }));
    await expect(store.reconfigure(key, { model: "opus", effort: "high" })).rejects.toThrow(/turn/i);
    expect(host.stopped).toEqual([]);

    // Waiting for approval -> refuses.
    host.status!(summary("s1", { phase: "approval", conversation_id: convId, mode: "edit" }));
    await expect(store.reconfigure(key, { model: "opus" })).rejects.toThrow(/turn/i);
    expect(host.stopped).toEqual([]);

    // Background task running while idle -> refuses.
    host.status!(summary("s1", { phase: "idle", conversation_id: convId, mode: "edit", background_tasks: 1 }));
    await expect(store.reconfigure(key, { model: "opus" })).rejects.toThrow(/background/i);
    expect(host.stopped).toEqual([]);

    // Idle with no background tasks -> stops old session and restarts with --resume, keeping key and timeline.
    host.status!(summary("s1", { phase: "idle", conversation_id: convId, mode: "edit", background_tasks: 0 }));
    host.replays.set("s2", {
      entries: [
        { seq: 1, line: line({ type: "mavi_history", available: true, turns: 1 }) },
        { seq: 2, line: line({ type: "mavi_user", text: "Map the module", turn: 1 }) },
      ],
    });
    await store.reconfigure(key, { model: "opus", effort: "high" });
    expect(host.stopped).toEqual(["s1"]);
    expect(host.started.at(-1)).toMatchObject({
      repoPath: "/repo",
      mode: "edit",
      model: "opus",
      effort: "high",
      resume: convId,
      threadKey: key,
    });
    expect(store.record(key)).toMatchObject({
      key,
      sessionId: "s2",
      conversationId: convId,
      model: "opus",
      effort: "high",
    });
    expect(store.timelines[key]!.items.map((i) => i.kind)).toEqual(["notice", "user"]);

    // Subsequent resume after ending carries the updated model and effort.
    host.status!(summary("s2", { phase: "ended", conversation_id: convId, mode: "edit" }));
    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({
      mode: "edit",
      model: "opus",
      effort: "high",
      resume: convId,
      threadKey: key,
    });
  });

  it("preserves queued turns during reconnecting and flushes them once idle or ready", async () => {
    const store = await freshStore();
    const key = await store.create({
      target: { kind: "ssh", host: "gpu", dir: "~/app" },
      mode: "ask",
      firstMessage: "start",
    });
    const sentBefore = host.sent.length;

    // Agent is working, user queues one turn, then SSH drops to reconnecting.
    host.status!(summary("s1", { target: { kind: "ssh", host: "gpu", dir: "~/app" }, phase: "working" }));
    await store.send(key, "queued while working");
    expect(store.queues[key]).toEqual(["queued while working"]);

    host.status!(summary("s1", { target: { kind: "ssh", host: "gpu", dir: "~/app" }, phase: "reconnecting" }));
    // Must not flush during reconnecting.
    expect(host.sent).toHaveLength(sentBefore);
    expect(store.errors[key]).toBeUndefined();

    // Typing another message while reconnecting also queues it.
    await store.send(key, "queued while reconnecting");
    expect(store.queues[key]).toEqual(["queued while working", "queued while reconnecting"]);
    expect(host.sent).toHaveLength(sentBefore);

    // Once reconnected and idle, queued messages flush automatically with no error banner.
    host.status!(summary("s1", { target: { kind: "ssh", host: "gpu", dir: "~/app" }, phase: "idle", last_activity_ms: 99 }));
    await vi.waitFor(() => expect(host.sent).toHaveLength(sentBefore + 1));
    expect(host.sent.at(-1)!.text).toBe("queued while working\n\nqueued while reconnecting");
    expect(store.queues[key]).toEqual([]);
    expect(store.errors[key]).toBeUndefined();
  });
  it("starts with effort, switches model and effort live, and replays both on resume", async () => {
    const store = await freshStore();
    const key = await store.create({
      target: local,
      mode: "ask",
      model: "opus",
      effort: "high",
      firstMessage: "Audit retries",
    });
    expect(host.started.at(-1)).toMatchObject({ model: "opus", effort: "high" });
    expect(store.record(key)).toMatchObject({ model: "opus", effort: "high" });

    await store.setModel(key, "sonnet");
    expect(host.setModels).toEqual([{ id: "s1", model: "sonnet" }]);
    expect(store.record(key)?.model).toBe("sonnet");
    expect(store.summaries["s1"]?.model).toBe("sonnet");

    await store.setEffort(key, "max");
    expect(host.setEfforts).toEqual([{ id: "s1", effort: "max" }]);
    expect(store.record(key)?.effort).toBe("max");
    expect(store.summaries["s1"]?.effort).toBe("max");

    // Refusals reject to the caller and leave the record unchanged.
    host.setEffortError = new Error("Effort switching is unavailable.");
    await expect(store.setEffort(key, "low")).rejects.toThrow("unavailable");
    expect(store.record(key)?.effort).toBe("max");
    host.setEffortError = null;

    // Ending the session and resuming replays the latest confirmed model & effort.
    host.status!(summary("s1", { phase: "ended", model: "sonnet", effort: "max", conversation_id: "c-9" }));
    await store.setModel(key, "haiku");
    await store.setEffort(key, "medium");
    expect(host.setModels).toHaveLength(1);
    expect(host.setEfforts).toHaveLength(1);
    expect(store.record(key)).toMatchObject({ model: "haiku", effort: "medium" });

    await store.resume(key);
    expect(host.started.at(-1)).toMatchObject({ resume: "c-9", model: "haiku", effort: "medium" });
  });
});

describe("maviStore rAF batching, LRU eviction, and summary cleanup", () => {
  const local = { kind: "local" as const, repoPath: "/repo" };

  it("batches concurrent multi-pane mavi-event entries into one animation frame while keeping onFileChanged immediate", async () => {
    const frames: FrameRequestCallback[] = [];
    const raf = vi.fn((cb: FrameRequestCallback) => {
      frames.push(cb);
      return frames.length;
    });
    const caf = vi.fn();
    vi.stubGlobal("requestAnimationFrame", raf);
    vi.stubGlobal("cancelAnimationFrame", caf);

    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    await store.split(null);
    const b = await store.create({ target: { kind: "ssh", host: "gpu", dir: "~/b" }, mode: "ask", firstMessage: "b" });

    const changedFiles: string[] = [];
    const off = store.onFileChanged((record, path) => changedFiles.push(`${record.key}:${path}`));

    // Multiple batches across two panes within the same frame.
    host.entries!("s1", [
      { seq: 1, line: line({ type: "mavi_user", text: "first", turn: 1 }) },
      { seq: 2, line: line({ type: "user", tool_use_result: { filePath: "/repo/src/a.ts" } }) },
    ]);
    host.entries!("s1", [{ seq: 3, line: line({ type: "mavi_user", text: "second", turn: 2 }) }]);
    host.entries!("s2", [{ seq: 1, line: line({ type: "mavi_user", text: "remote", turn: 1 }) }]);

    // File listeners fire immediately; timeline mutations wait for the single rAF flush.
    expect(changedFiles).toEqual([`${a}:src/a.ts`]);
    expect(raf).toHaveBeenCalledTimes(1);
    expect(store.timelines[a]!.items).toHaveLength(0);
    expect(store.timelines[b]!.items).toHaveLength(0);

    // Executing the single animation frame applies all buffered entries for both sessions.
    frames.shift()!(16);
    expect(store.timelines[a]!.items.filter((i) => i.kind === "user")).toHaveLength(2);
    expect(store.timelines[b]!.items.filter((i) => i.kind === "user")).toHaveLength(1);
    off();
  });

  it("flushes buffered entries via a fallback timer when document.hidden is true", async () => {
    vi.useFakeTimers();
    const raf = vi.fn(() => 1);
    vi.stubGlobal("requestAnimationFrame", raf);
    vi.stubGlobal("cancelAnimationFrame", vi.fn());

    const store = await freshStore();
    const a = await store.create({ target: local, mode: "ask", firstMessage: "a" });
    // The page goes hidden once the store is up: the store reads
    // `document.hidden` when entries arrive, and a bare `{ hidden }` stub in
    // place while its modules load would be taken for a real document by the
    // theme and appearance stores they import.
    vi.stubGlobal("document", { hidden: true });

    host.entries!("s1", [{ seq: 1, line: line({ type: "mavi_user", text: "hidden-tab", turn: 1 }) }]);
    expect(raf).not.toHaveBeenCalled();
    expect(store.timelines[a]!.items).toHaveLength(0);

    vi.advanceTimersByTime(20);
    expect(store.timelines[a]!.items.filter((i) => i.kind === "user")).toHaveLength(1);
  });

  it("evicts least-recently-used hidden timelines past the off-pane cap, pins visible panes and in-flight loads, and replays cleanly on reopen", async () => {
    const store = await freshStore();
    const { MAX_OFF_PANE_TIMELINES } = await import("./store.svelte");
    const offPane = () => Object.keys(store.timelines).filter((k) => !store.paneShowing(k));
    const { maviClient } = await import("./client");

    // Create MAX_OFF_PANE_TIMELINES + 3 threads in the single pane so older ones become hidden.
    const keys: string[] = [];
    for (let i = 0; i < MAX_OFF_PANE_TIMELINES + 3; i++) {
      const k = await store.create({
        target: { kind: "ssh", host: `h${i}`, dir: `~/d${i}` },
        mode: "ask",
        firstMessage: `thread ${i}`,
      });
      host.replays.set(`s${i + 1}`, {
        entries: [{ seq: 1, line: line({ type: "mavi_user", text: `replayed ${i}`, turn: 1 }) }],
      });
      keys.push(k);
    }

    // Off-pane timelines are bounded to MAX_OFF_PANE_TIMELINES; oldest hidden threads were evicted.
    expect(offPane()).toHaveLength(MAX_OFF_PANE_TIMELINES);
    expect(Object.keys(store.timelines)).toHaveLength(MAX_OFF_PANE_TIMELINES + 1);
    expect(store.timelines[keys[0]!]).toBeUndefined();
    expect(store.timelines[keys[1]!]).toBeUndefined();
    expect(store.timelines[keys[keys.length - 1]!]).toBeDefined();

    // Events for an evicted hidden thread do not recreate or mutate a timeline.
    host.entries!("s1", [{ seq: 2, line: line({ type: "mavi_user", text: "ignored while evicted", turn: 2 }) }]);
    expect(store.timelines[keys[0]!]).toBeUndefined();

    // Pin an in-flight load for keys[0] while opening another thread in a second pane.
    let resolveReplay!: () => void;
    vi.mocked(maviClient.events).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveReplay = () =>
            resolve({
              entries: host.replays.get("s1")!.entries,
              next_seq: 2,
              summary: summary("s1", { mode: "ask" }),
            });
        }),
    );

    const reopenPromise = store.open(keys[0]!);
    // While keys[0] is replaying in #loads, split and open keys[1] in a second pane.
    await store.split(keys[1]!);
    resolveReplay();
    await reopenPromise;

    // Reopened thread replayed cleanly and both visible panes remain loaded.
    expect(store.timelines[keys[0]!]?.items.some((i) => i.kind === "user")).toBe(true);
    expect(store.timelines[keys[1]!]?.items.some((i) => i.kind === "user")).toBe(true);
    expect(offPane().length).toBeLessThanOrEqual(MAX_OFF_PANE_TIMELINES);

    // clearPane and closePane keep the store within the LRU cap.
    store.clearPane(store.panes[0]!.id);
    store.closePane(store.panes[1]!.id);
    expect(offPane().length).toBeLessThanOrEqual(MAX_OFF_PANE_TIMELINES);
  });

  it("deletes replaced sessionId entries from summaries in resume, adopt, and #start", async () => {
    const store = await freshStore();
    const key = await store.create({ target: local, mode: "ask", firstMessage: "first" });
    expect(store.summaries.s1).toBeDefined();

    // resume replaces s1 with s2 and deletes s1 from summaries.
    host.status!(summary("s1", { phase: "ended", conversation_id: "conv-1" }));
    await store.resume(key);
    expect(store.record(key)?.sessionId).toBe("s2");
    expect(store.summaries.s1).toBeUndefined();
    expect(store.summaries.s2).toBeDefined();

    // adopt replaces s2 with s3 and deletes s2 from summaries.
    host.status!(summary("s2", { phase: "ended", conversation_id: "conv-1" }));
    await store.adopt({ root: "/repo", conversationId: "conv-1", mode: "edit" });
    expect(store.record(key)?.sessionId).toBe("s3");
    expect(store.summaries.s2).toBeUndefined();
    expect(store.summaries.s3).toBeDefined();

    // #start prunes dead sessionIds from summaries when host no longer lists them.
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "k-dead",
          sessionId: "dead-session",
          title: "Dead",
          target: { kind: "local", root: "/repo" },
          mode: "ask",
          model: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 1,
          seenAt: 1,
          movedToTerminalAt: null,
        },
      ]),
    );
    host.live = [];
    const restarted = await freshStore();
    expect(restarted.record("k-dead")?.sessionId).toBeNull();
    expect(restarted.summaries["dead-session"]).toBeUndefined();
  });

  it("forwards backend and launcherId on create and resume, and preserves them across reloads", async () => {
    const store = await freshStore();
    const codexKey = await store.create({
      target: local,
      backend: "codex",
      mode: "ask",
      firstMessage: "run codex",
    });
    expect(host.started.at(-1)).toMatchObject({
      repoPath: "/repo",
      backend: "codex",
      mode: "ask",
    });
    expect(store.record(codexKey)?.backend).toBe("codex");
    // Host reports an opaque non-UUID Codex thread id
    host.status!(summary("s1", { backend: "codex", conversation_id: "thr_codex_42", phase: "ended", exit_ok: true }));

    const acpKey = await store.create({
      target: local,
      backend: "acp",
      launcherId: "opencode",
      mode: "edit",
      firstMessage: "run acp",
    });
    expect(host.started.at(-1)).toMatchObject({
      repoPath: "/repo",
      backend: "acp",
      launcherId: "opencode",
      mode: "edit",
    });
    expect(store.record(acpKey)).toMatchObject({ backend: "acp", launcherId: "opencode" });
    host.status!(summary("s2", { backend: "acp", conversation_id: "acp-sess-7", phase: "ended", exit_ok: true }));

    // Reload store from storage and resume both threads
    const reloaded = await freshStore();
    expect(reloaded.record(codexKey)).toMatchObject({ backend: "codex", conversationId: "thr_codex_42" });
    expect(reloaded.record(acpKey)).toMatchObject({
      backend: "acp",
      launcherId: "opencode",
      conversationId: "acp-sess-7",
    });

    await reloaded.resume(acpKey);
    expect(host.started.at(-1)).toMatchObject({
      repoPath: "/repo",
      backend: "acp",
      launcherId: "opencode",
      resume: "acp-sess-7",
    });
  });
});

describe("SSH reconnect, disk replay cache, and opt-in auto-resume", () => {
  it("holds queued turns during SSH reconnect without error banners and flushes only after reconnected", async () => {
    const store = await freshStore();
    const key = await store.create({
      target: { kind: "ssh", host: "devbox", dir: "/srv/app" },
      mode: "ask",
      firstMessage: "first",
    });
    const sessionId = store.record(key)!.sessionId!;
    host.sent = [];

    // Turn is running, user queues a follow-up prompt.
    host.status!(summary(sessionId, { target: { kind: "ssh", host: "devbox", dir: "/srv/app" }, phase: "working", reconnecting: false }));
    await store.send(key, "queued before drop");
    expect(store.queues[key]).toEqual(["queued before drop"]);

    // Transient SSH disconnect: host sets phase="idle" AND reconnecting=true.
    host.status!(summary(sessionId, { target: { kind: "ssh", host: "devbox", dir: "/srv/app" }, phase: "idle", reconnecting: true }));
    await Promise.resolve();
    expect(host.sent).toHaveLength(0);
    expect(store.errors[key]).toBeUndefined();
    expect(store.queues[key]).toEqual(["queued before drop"]);

    // User queues another prompt while reconnecting: queued without error.
    await store.send(key, "queued during drop");
    expect(host.sent).toHaveLength(0);
    expect(store.errors[key]).toBeUndefined();
    expect(store.queues[key]).toEqual(["queued before drop", "queued during drop"]);

    // SSH reconnects: reconnecting becomes false -> queued turns flush as one turn.
    host.status!(summary(sessionId, { target: { kind: "ssh", host: "devbox", dir: "/srv/app" }, phase: "idle", reconnecting: false }));
    await vi.waitFor(() => expect(host.sent).toHaveLength(1));
    expect(host.sent[0]!.text).toBe("queued before drop\n\nqueued during drop");
    expect(store.queues[key]).toEqual([]);
    expect(store.errors[key]).toBeUndefined();
  });

  it("loads cached timeline entries and mavi_turn_files immediately on relaunch and deletes cache on forget", async () => {
    const store1 = await freshStore();
    const key = await store1.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Fix bug" });
    const convId = "11111111-2222-3333-4444-555555555555";
    host.status!(summary(store1.record(key)!.sessionId!, { conversation_id: convId, phase: "idle" }));

    // Simulate app restart: host has no live sessions, but disk cache has saved entries.
    host.live = [];
    host.cached.set(key, [
      { seq: 1, line: line({ type: "mavi_user", turn: 1, text: "Fix bug", at: 100 }), at_ms: 100 },
      {
        seq: 2,
        line: line({
          type: "mavi_turn_files",
          turn: 1,
          available: true,
          partial: false,
          moved: [{ path: "src/app.ts", code: " M" }],
        }),
        at_ms: 200,
      },
    ]);

    const store2 = await freshStore();
    await vi.waitFor(() => expect(store2.timelines[key]?.items.length).toBe(1));
    expect(store2.timelines[key]!.items[0]).toMatchObject({ kind: "user", text: "Fix bug" });
    expect(store2.timelines[key]!.turnFiles[1]?.moved).toEqual([{ path: "src/app.ts", code: " M" }]);

    // Forgetting the thread deletes its disk replay cache.
    store2.forget(key);
    expect(host.forgottenCache).toContain(key);
  });

  it("auto-resumes eligible saved threads on startup when opted in, skipping terminal-held, disallowed SSH modes, and untrusted repos", async () => {
    const convLocal = "11111111-1111-1111-1111-111111111111";
    const convSshOk = "22222222-2222-2222-2222-222222222222";
    const convSshBad = "33333333-3333-3333-3333-333333333333";
    const convTerminal = "44444444-4444-4444-4444-444444444444";
    const convUntrusted = "55555555-5555-5555-5555-555555555555";

    storage.setItem(
      "gitpulse.mavi.threads.v1",
      JSON.stringify([
        {
          key: "k-local",
          sessionId: null,
          title: "Local ok",
          target: { kind: "local", root: "/repo-a" },
          mode: "edit",
          model: null,
          conversationId: convLocal,
          createdAt: 1,
          lastActivityAt: 500,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "k-ssh-ok",
          sessionId: null,
          title: "SSH ok",
          target: { kind: "ssh", host: "devbox", dir: "/srv/app" },
          mode: "ask",
          model: null,
          conversationId: convSshOk,
          createdAt: 1,
          lastActivityAt: 400,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "k-ssh-bad",
          sessionId: null,
          title: "SSH disallowed mode",
          target: { kind: "ssh", host: "devbox", dir: "/srv/app2" },
          mode: "bypass",
          model: null,
          conversationId: convSshBad,
          createdAt: 1,
          lastActivityAt: 300,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "k-terminal",
          sessionId: null,
          title: "Held in terminal",
          target: { kind: "local", root: "/repo-b" },
          mode: "ask",
          model: null,
          conversationId: convTerminal,
          createdAt: 1,
          lastActivityAt: 200,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "k-untrusted",
          sessionId: null,
          title: "Untrusted repo",
          target: { kind: "local", root: "/untrusted" },
          mode: "ask",
          model: null,
          conversationId: convUntrusted,
          createdAt: 1,
          lastActivityAt: 100,
          seenAt: 1,
          movedToTerminalAt: null,
        },
      ]),
    );
    storage.setItem("gitpulse.mavi.prefs.v1", JSON.stringify({ autoResumeOnStartup: true }));
    host.terminalHeld.add(convTerminal);
    host.startError = (req) =>
      req.repoPath === "/untrusted" ? new Error("Repository is not trusted.") : null;

    await freshStore();
    await vi.waitFor(() => expect(host.started).toHaveLength(2));

    expect(host.started).toEqual([
      expect.objectContaining({ repoPath: "/repo-a", mode: "edit", resume: convLocal, threadKey: "k-local" }),
      expect.objectContaining({ host: "devbox", dir: "/srv/app", mode: "ask", resume: convSshOk, threadKey: "k-ssh-ok" }),
    ]);
  });
});

describe("maviStore queue drawer, steering, and child-tab triage", () => {
  const local = { kind: "local" as const, repoPath: "/repo" };

  it("edits, reorders, and steers queued prompts, restoring on steer failure", async () => {
    const store = await freshStore();
    const key = await store.create({ target: local, mode: "ask", firstMessage: "initial" });
    host.status!(summary("s1", { phase: "working", last_activity_ms: 10 }));

    const att: MaviAttachmentDraft = {
      id: "att-1",
      path: "/repo/a.txt",
      relativePath: "a.txt",
      name: "a.txt",
      kind: "file",
      mimeType: "text/plain",
      sizeBytes: 12,
    };

    await store.send(key, "first queued");
    await store.send(key, "second queued", [att]);
    expect(store.queues[key]).toEqual(["first queued", "second queued"]);

    store.updateQueued(key, 0, "first edited");
    expect(store.queues[key]).toEqual(["first edited", "second queued"]);

    store.moveQueued(key, 1, 0);
    expect(store.queues[key]).toEqual(["second queued", "first edited"]);
    expect(store.queuedAttachments[key]?.[0]).toEqual([att]);

    // Steer failure restores item and attachments at original index.
    host.failSteer = "steer timed out";
    await expect(store.steerQueued(key, 0)).rejects.toThrow("steer timed out");
    expect(store.queues[key]).toEqual(["second queued", "first edited"]);
    expect(store.queuedAttachments[key]?.[0]).toEqual([att]);

    // Steer success invokes maviClient.steer and removes item from queue.
    host.failSteer = null;
    host.steers = [];
    await store.steerQueued(key, 0);
    expect(host.steers).toHaveLength(1);
    expect(host.steers[0]).toMatchObject({
      id: "s1",
      text: "second queued",
    });
    expect(host.steers[0]?.attachments).toHaveLength(1);
    expect(store.queues[key]).toEqual(["first edited"]);
  });

  it("elevates thread status and attention count when a child tab is waiting", async () => {
    const store = await freshStore();
    const key = await store.create({ target: local, mode: "ask", firstMessage: "initial" });
    host.status!(summary("s1", { phase: "working", last_activity_ms: 10 }));
    const rec = store.record(key)!;
    expect(store.status(rec)).toBe("working");
    expect(store.attention().needsYou).toBe(0);

    closed.waiting.set(key, 1);
    expect(store.status(rec)).toBe("needs_you");
    expect(store.attention().needsYou).toBe(1);
    expect(store.attention().firstNeedsYou).toBe(key);

    closed.waiting.delete(key);
    expect(store.status(rec)).toBe("working");
    expect(store.attention().needsYou).toBe(0);
  });
});

describe("maviStore host retry coordinator and replay recovery", () => {
  it("retries host startup up to two bounded backoff attempts and clears error on recovery", async () => {
    vi.useFakeTimers();
    vi.resetModules();
    const { maviClient } = await import("./client");
    const { maviStore, HOST_RETRY_BASE_MS, MAX_HOST_AUTO_RETRIES } = await import("./store.svelte");

    expect(maviStore.hostStatus).toBe("idle");
    vi.mocked(maviClient.list)
      .mockRejectedValueOnce(new Error("host booting 1"))
      .mockRejectedValueOnce(new Error("host booting 2"))
      .mockResolvedValueOnce([]);

    await expect(maviStore.init()).rejects.toThrow("host booting 1");
    expect(maviStore.hostStatus).toBe("error");
    expect(maviStore.hostError).toMatchObject({ scope: "host", detail: "host booting 1", retryable: true });
    expect(maviStore.hostRetryAttempt).toBe(1);
    expect(maviClient.list).toHaveBeenCalledTimes(1);

    // First automatic retry fires after HOST_RETRY_BASE_MS (1000ms).
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS);
    expect(maviClient.list).toHaveBeenCalledTimes(2);
    expect(maviStore.hostStatus).toBe("error");
    expect(maviStore.hostError?.detail).toBe("host booting 2");
    expect(maviStore.hostRetryAttempt).toBe(MAX_HOST_AUTO_RETRIES);

    // Second automatic retry fires after HOST_RETRY_BASE_MS * 2 (2000ms) and recovers.
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS * 2);
    expect(maviClient.list).toHaveBeenCalledTimes(3);
    expect(maviStore.hostStatus).toBe("ready");
    expect(maviStore.hostError).toBeNull();
    expect(maviStore.hostRetryAttempt).toBe(0);
  });

  it("caps automatic host startup retries at two attempts when the host stays down", async () => {
    vi.useFakeTimers();
    vi.resetModules();
    const { maviClient } = await import("./client");
    const { maviStore, HOST_RETRY_BASE_MS } = await import("./store.svelte");

    vi.mocked(maviClient.list).mockClear();
    vi.mocked(maviClient.list)
      .mockRejectedValueOnce(new Error("still down"))
      .mockRejectedValueOnce(new Error("still down"))
      .mockRejectedValueOnce(new Error("still down"));
    await expect(maviStore.init()).rejects.toThrow("still down");

    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS);
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS * 2);
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS * 10);

    // 1 initial attempt + 2 bounded automatic retries = 3 total.
    expect(maviClient.list).toHaveBeenCalledTimes(3);
    expect(maviStore.hostStatus).toBe("error");
    expect(maviStore.hostRetryAttempt).toBe(0);
  });

  it("cancels pending automatic retries on manual retryHost() and on cancelHostRetry()", async () => {
    vi.useFakeTimers();
    vi.resetModules();
    const { maviClient } = await import("./client");
    const { maviStore, HOST_RETRY_BASE_MS } = await import("./store.svelte");

    vi.mocked(maviClient.list).mockClear();
    vi.mocked(maviClient.list)
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce([]);

    await expect(maviStore.init()).rejects.toThrow("offline");
    expect(maviStore.hostRetryAttempt).toBe(1);

    // Manual retry recovers immediately without waiting for the backoff timer.
    await maviStore.retryHost();
    expect(maviClient.list).toHaveBeenCalledTimes(2);
    expect(maviStore.hostStatus).toBe("ready");
    expect(maviStore.hostError).toBeNull();

    // Advancing timers does not trigger any stale retry.
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS * 5);
    expect(maviClient.list).toHaveBeenCalledTimes(2);

    // Unmount cancellation stops scheduled retries cleanly.
    vi.resetModules();
    const { maviClient: client2 } = await import("./client");
    const { maviStore: store2 } = await import("./store.svelte");
    vi.mocked(client2.list).mockClear();
    vi.mocked(client2.list).mockRejectedValueOnce(new Error("down"));
    await expect(store2.init()).rejects.toThrow("down");
    expect(store2.hostRetryAttempt).toBe(1);

    store2.cancelHostRetry();
    expect(store2.hostRetryAttempt).toBe(0);
    await vi.advanceTimersByTimeAsync(HOST_RETRY_BASE_MS * 10);
    expect(client2.list).toHaveBeenCalledTimes(1);
  });

  it("records a retryable MaviError without committing an empty timeline on initial replay failure, and recovers on retryReplay", async () => {
    const { THREADS_STORAGE_KEY } = await import("./threads");
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "k-replay",
          sessionId: "mavi-r1",
          title: "Replay test",
          target: { kind: "local", root: "/r" },
          mode: "ask",
          model: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 1,
          seenAt: 1,
          movedToTerminalAt: null,
        },
      ]),
    );
    host.live = [summary("mavi-r1", { target: { kind: "local", root: "/r" } })];

    vi.resetModules();
    const { maviClient } = await import("./client");
    const { maviStore } = await import("./store.svelte");
    await maviStore.init();

    vi.mocked(maviClient.events).mockRejectedValueOnce(new Error("IPC replay timeout"));
    await maviStore.open("k-replay");

    // Must not trap an empty timeline on initial replay failure.
    expect(maviStore.timelines["k-replay"]).toBeUndefined();
    expect(maviStore.errors["k-replay"]).toMatchObject({
      scope: "replay",
      headline: "Couldn't load this thread.",
      detail: "IPC replay timeout",
      retryable: true,
      isInternalFault: false,
    });

    // Retry replay succeeds, populates the timeline, and clears the error.
    host.replays.set("mavi-r1", {
      entries: [{ seq: 1, line: line({ type: "mavi_user", text: "Recovered turn", turn: 1 }) }],
    });
    await maviStore.retryReplay("k-replay");
    expect(maviStore.errors["k-replay"]).toBeUndefined();
    expect(maviStore.timelines["k-replay"]?.items.map((i) => i.kind)).toEqual(["user"]);

    // clearError dismisses thread errors cleanly.
    vi.mocked(maviClient.events).mockRejectedValueOnce(new TypeError("Cannot read properties of undefined"));
    await maviStore.retryReplay("k-replay");
    expect(maviStore.errors["k-replay"]?.isInternalFault).toBe(true);
    maviStore.clearError("k-replay");
    expect(maviStore.errors["k-replay"]).toBeUndefined();
  });
});

