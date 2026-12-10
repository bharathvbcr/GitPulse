import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("./ptyBus.tauri", () => ({ ptyBus: { subscribe: () => () => {} } }));
vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

const { adoptDetachedSessions, handOverDetachedRun, keepDetached, parseListing, stopQuestion, DETACHED_STATUS, ENDING_STATUS } = await import("./detachedSessions");
const { createSessionRegistry } = await import("./sessionRegistry");
const { createHostedClaudeStore } = await import("./hostedClaude");
const { taskTerminalRequests, consumeTaskTerminalRequest } = await import("./taskLaunches");
import type { PtyBus, PtySessionHandlers } from "./ptyBus";
import type { TerminalListing } from "./runResult";
import type { EffectiveIsolation } from "../isolation/types";

const row = (patch: Partial<TerminalListing> = {}): TerminalListing => ({
  id: "term-1-a", shell: "/usr/local/bin/claude", cwd: "/repos/app", repo: "/repos/app",
  launcher: "claude", run_id: null, detached: true, ...patch,
});

function fakeBus() {
  const handlers = new Map<string, PtySessionHandlers>();
  const bus: PtyBus = {
    prepare: async () => () => {},
    subscribe(id, session) { handlers.set(id, session); return () => { if (handlers.get(id) === session) handlers.delete(id); }; },
    pendingCount: () => 0, openOutput: () => ({ channel: {}, bind: () => {}, release: () => {} }),
  };
  return { bus, handlers };
}

function setup(rows: unknown, answer = true) {
  const registry = createSessionRegistry();
  const asked: { title: string; message: string }[] = [];
  const confirm = async (options: { title: string; message: string }) => { asked.push(options); return answer; };
  const { bus, handlers } = fakeBus();
  const calls: { command: string; args?: Record<string, unknown> }[] = [];
  const invoke = async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
    calls.push({ command, args });
    return (command === "cmd_terminal_sessions" ? rows : null) as T;
  };
  return { registry, handlers, calls, asked, adopt: () => adoptDetachedSessions({ invoke, bus, registry, confirm }) };
}

afterEach(() => { for (const request of get(taskTerminalRequests)) consumeTaskTerminalRequest(request); });

describe("sessions a reloaded page left running", () => {
  it("are listed, counted against the shared limit, and say they are still running", async () => {
    const { registry, adopt } = setup([row(), row({ id: "term-1-b", launcher: null, shell: "/bin/zsh", detached: false })]);
    expect(await adopt()).toBe(1);
    const [record] = get(registry);
    expect(get(registry)).toHaveLength(1);
    expect(record).toMatchObject({ repoPath: "/repos/app", label: "Claude", sessionId: "term-1-a", status: DETACHED_STATUS });
    // A session this page's own tab holds is not adopted twice, and neither
    // is one already adopted.
    expect(await adopt()).toBe(0);
    expect(get(registry)).toHaveLength(1);
  });

  it("are all adopted when the limit has been lowered below how many the host holds", async () => {
    // The defect: `reserve` threw on the first session above the limit and
    // aborted the loop, so the rest stayed running, unlisted and unstoppable.
    const { setTerminalSessionLimit } = await import("./sessionLimit");
    setTerminalSessionLimit(2);
    try {
      const rows = [1, 2, 3, 4].map((n) => row({ id: `term-${n}`, run_id: null }));
      const { registry, adopt } = setup(rows);
      expect(await adopt()).toBe(4);
      expect(get(registry).map((record) => record.sessionId)).toEqual(["term-1", "term-2", "term-3", "term-4"]);
      // The limit still governs new sessions.
      expect(() => registry.reserve({ key: "tab-new", repoPath: "/repos/app", label: "Shell", status: "starting", close: async () => {} })).toThrow(/in use/);
    } finally { setTerminalSessionLimit(undefined); }
  });

  it("lists a session whose terminal closed but whose process has not exited, stoppable and not showable", async () => {
    const { registry, calls, adopt } = setup([row({ ending: true })]);
    expect(await adopt()).toBe(1);
    const [record] = get(registry);
    expect(record.status).toBe(ENDING_STATUS);
    expect(record.reveal).toBeUndefined();
    await record.close();
    expect(calls.at(-1)).toEqual({ command: "cmd_terminal_kill", args: { sessionId: "term-1-a", origin: "sessions_list_stop" } });
    expect(get(registry)).toEqual([]);
  });

  it("stop for real, and leave the list only once the host has stopped them", async () => {
    const { registry, calls, adopt } = setup([row()]);
    await adopt();
    await get(registry)[0].close();
    expect(calls.at(-1)).toEqual({ command: "cmd_terminal_kill", args: { sessionId: "term-1-a", origin: "sessions_list_stop" } });
    expect(get(registry)).toEqual([]);
  });

  it("are handed to their repository's dock to be shown, and give up their slot to the tab", async () => {
    const { registry, handlers, adopt } = setup([row()]);
    await adopt();
    expect(handlers.has("term-1-a")).toBe(true);
    get(registry)[0].reveal?.();
    expect(get(registry)).toEqual([]);
    expect(handlers.has("term-1-a")).toBe(false);
    expect(get(taskTerminalRequests)).toEqual([
      { runId: "detached:term-1-a", repoPath: "/repos/app", provider: "claude", title: "Claude", attach: { sessionId: "term-1-a" } },
    ]);
  });

  it("a task attempt's is shown through its own launch path, which takes its session over", async () => {
    const { registry, adopt } = setup([row({ run_id: "run-1" })]);
    await adopt();
    expect(get(registry)[0]).toMatchObject({ taskRunId: "run-1", title: "Task run", launcher: "claude" });
    get(registry)[0].reveal?.();
    expect(get(taskTerminalRequests)).toEqual([{ runId: "run-1", repoPath: "/repos/app", provider: "claude", title: "Task run" }]);
  });

  it("leave the list when their process ends on its own", async () => {
    const { registry, handlers, adopt } = setup([row()]);
    await adopt();
    handlers.get("term-1-a")?.onExit({ id: "term-1-a", exit_code: 0, signal: "", error: null, reaped: true, ended_by_gitpulse: false } as never);
    expect(get(registry)).toEqual([]);
  });

  it("a list that cannot be read is an error, never \"none\"", async () => {
    await expect(setup({ nope: true }).adopt()).rejects.toThrow(/invalid session list/);
    // A malformed row is skipped; it cannot be named, stopped or shown.
    const { registry, adopt } = setup([{ id: "x" }, row({ id: "" }), row({ repo: "\0" }), row({ detached: "yes" as never })]);
    expect(await adopt()).toBe(0);
    expect(get(registry)).toEqual([]);
  });

  // The same class e27e6daf fixed for tabs: a running agent stopped from
  // the Sessions list without a word.
  it("ask before the Sessions list stops one, and stop nothing when declined", async () => {
    const { registry, calls, asked, adopt } = setup([row({ run_id: "run-1" })], false);
    await adopt();
    const record = get(registry)[0];
    expect(await record.confirmClose?.()).toBe(false);
    expect(asked[0]).toMatchObject({ ...stopQuestion({ run_id: "run-1" }, "Claude"), confirmLabel: "Stop", destructive: true });
    expect(asked[0].message).toContain("ends that run");
    expect(calls.some((call) => call.command === "cmd_terminal_kill")).toBe(false);
    expect(stopQuestion({ run_id: null }, "Shell").message).toContain("still running, not shown in any tab");
  });

  // The advisor's case: "Open terminal" takes a reloaded task session over
  // through the task's own launch path, never through the adopted record.
  it("a task tab that takes a session over leaves it listed once, by the tab", async () => {
    const { registry, adopt } = setup([row({ run_id: "run-1" })]);
    await adopt();
    const tab = registry.reserve({ key: "tab-7", repoPath: "/repos/app", label: "Claude", status: "starting", close: async () => {} });
    tab.identify("term-1-a");
    expect(get(registry).map((record) => record.key)).toEqual(["tab-7"]);
  });

  it("hand an adopted task session over to its task, freeing its slot first", async () => {
    const { registry, adopt } = setup([row({ run_id: "run-1" })]);
    await adopt();
    expect(handOverDetachedRun("run-2", registry)).toBe(false);
    expect(get(registry)).toHaveLength(1);
    expect(handOverDetachedRun("run-1", registry)).toBe(true);
    expect(get(registry)).toEqual([]);
    expect(get(taskTerminalRequests).map((request) => request.runId)).toEqual(["run-1"]);
  });

  it("parses only a well-formed row", () => {
    expect(parseListing(row())).toEqual(row());
    expect(parseListing(row({ launcher: null, run_id: null }))).toMatchObject({ launcher: null, run_id: null });
    for (const bad of [null, [], "x", { ...row(), id: 7 }, { ...row(), run_id: "r".repeat(129) }, { ...row(), cwd: "" }]) {
      expect(parseListing(bad)).toBeNull();
    }
  });
});

describe("an attempt's session in a worktree, after a reload", () => {
  it("learns its repository family, so Go to and its reveal use an open checkout of that repository", async () => {
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const asked: string[] = [];
    const familyOf = async (path: string) => { asked.push(path); return "/repos/app/.git"; };
    const listing = row({ id: "term-2", repo: "/repos/app/.gitpulse/worktrees/a", cwd: "/repos/app/.gitpulse/worktrees/a", run_id: "run-7" });
    const invoke = async <T,>(command: string): Promise<T> => (command === "cmd_terminal_sessions" ? [listing, row({ id: "term-3" })] : null) as T;
    expect(await adoptDetachedSessions({ invoke, bus, registry, confirm: async () => true, familyOf })).toBe(2);
    // Only the attempt: a plain session is taken over in its own checkout.
    expect(asked).toEqual(["/repos/app/.gitpulse/worktrees/a"]);
    const record = get(registry).find((each) => each.sessionId === "term-2");
    expect(record).toMatchObject({ repoPath: "/repos/app/.gitpulse/worktrees/a", family: "/repos/app/.git", taskRunId: "run-7" });
    record?.reveal?.();
    expect(get(taskTerminalRequests)).toContainEqual(expect.objectContaining({ runId: "run-7", family: "/repos/app/.git" }));
    expect(get(registry).find((each) => each.sessionId === "term-3")).not.toHaveProperty("family");
  });

  it("is adopted without a family when the lookup fails, rather than not at all", async () => {
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const listing = row({ id: "term-4", run_id: "run-8" });
    const invoke = async <T,>(command: string): Promise<T> => (command === "cmd_terminal_sessions" ? [listing] : null) as T;
    expect(await adoptDetachedSessions({ invoke, bus, registry, confirm: async () => true, familyOf: async () => { throw new Error("deferred under load"); } })).toBe(1);
    expect(get(registry)[0]).not.toHaveProperty("family");
  });
});

describe("a tab's process kept after its view went away", () => {
  it("takes the tab's own slot, so the limit never sees it free, and watches its exit", async () => {
    const registry = createSessionRegistry();
    const { bus, handlers } = fakeBus();
    const tabSlot = registry.reserve({ key: "tab-a", repoPath: "/repos/app", label: "Claude", status: "running", sessionId: "term-1-a", close: async () => {} });
    const calls: string[] = [];
    const invoke = async <T,>(command: string): Promise<T> => { calls.push(command); return null as T; };
    keepDetached(row(), tabSlot, { invoke, bus, confirm: async () => true });
    expect(get(registry).map((r) => r.key)).toEqual(["detached:term-1-a"]);
    expect(get(registry)[0]).toMatchObject({ status: DETACHED_STATUS, sessionId: "term-1-a", label: "Claude" });
    // The old slot handle is spent: it cannot release the record it gave away.
    tabSlot.release();
    expect(get(registry)).toHaveLength(1);
    expect(() => tabSlot.handOver({ key: "x", repoPath: "/r", label: "l", status: "s", close: async () => {} })).toThrow();
    // Exit removes it; Stop really stops it.
    handlers.get("term-1-a")?.onExit({ id: "term-1-a", exit_code: 0, signal: "", error: null, reaped: true, ended_by_gitpulse: false });
    expect(get(registry)).toHaveLength(0);
    expect(calls).toEqual([]);
  });

  // S2-02: the view going away is not an end; the process's end is.
  it("keeps its Claude conversation's record past the view, marks an outside signal, and forgets it on Stop", async () => {
    const conversation = "6f0a6d1e-1111-4222-8333-444455556666";
    const keep = (id: string) => {
      const registry = createSessionRegistry();
      const { bus, handlers } = fakeBus();
      const conversations = createHostedClaudeStore(null);
      conversations.begin({ sessionId: conversation, repoPath: "/repos/app", startDir: null, mode: null, startedAt: 1 });
      conversations.bind(conversation, id);
      const slot = registry.reserve({ key: "tab-a", repoPath: "/repos/app", label: "Claude", status: "running", sessionId: id, close: async () => {} });
      const invoke = async <T,>(): Promise<T> => null as T;
      keepDetached(row({ id }), slot, { invoke, bus, confirm: async () => true, conversations });
      return { registry, handlers, conversations };
    };

    const signalled = keep("term-1-a");
    // The next tab to show it finds the conversation by its PTY.
    expect(signalled.conversations.byTerminal("term-1-a")?.sessionId).toBe(conversation);
    signalled.handlers.get("term-1-a")?.onExit({ id: "term-1-a", exit_code: null, signal: "Terminated: 15", error: null, reaped: true, ended_by_gitpulse: false });
    expect(signalled.conversations.get(conversation)?.endedSignal).toBe("Terminated: 15");

    const stopped = keep("term-1-b");
    await get(stopped.registry)[0].close();
    expect(stopped.conversations.get(conversation)).toBeUndefined();

    const finished = keep("term-1-c");
    finished.handlers.get("term-1-c")?.onExit({ id: "term-1-c", exit_code: 0, signal: "", error: null, reaped: true, ended_by_gitpulse: false });
    expect(finished.conversations.get(conversation)).toBeUndefined();
  });

  it("is stopped for real from Sessions", async () => {
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const tabSlot = registry.reserve({ key: "tab-a", repoPath: "/repos/app", label: "Claude", status: "running", close: async () => {} });
    const calls: { command: string; args?: Record<string, unknown> }[] = [];
    const invoke = async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => { calls.push({ command, args }); return null as T; };
    keepDetached(row(), tabSlot, { invoke, bus, confirm: async () => true });
    await get(registry)[0].close();
    expect(calls).toEqual([{ command: "cmd_terminal_kill", args: { sessionId: "term-1-a", origin: "sessions_list_stop" } }]);
    expect(get(registry)).toHaveLength(0);
  });

  it("is not adopted a second time by a later page-wide adoption", async () => {
    const { registry, adopt } = setup([row()]);
    const { bus } = fakeBus();
    const tabSlot = registry.reserve({ key: "tab-a", repoPath: "/repos/app", label: "Claude", status: "running", close: async () => {} });
    keepDetached(row(), tabSlot, { bus, invoke: async <T,>() => null as T, confirm: async () => true });
    expect(await adopt()).toBe(0);
    expect(get(registry)).toHaveLength(1);
  });

  it("preserves live slot and host listing titles across keepDetached, adoptDetachedSessions, and reveal()", async () => {
    for (const request of get(taskTerminalRequests)) consumeTaskTerminalRequest(request);
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const tabSlot = registry.reserve({
      key: "tab-live",
      repoPath: "/repos/app",
      label: "Claude",
      title: "Auditing splitTree.ts",
      status: "running",
      sessionId: "term-live-1",
      close: async () => {},
    });
    keepDetached(row({ id: "term-live-1" }), tabSlot, {
      bus,
      invoke: async <T,>() => null as T,
      confirm: async () => true,
    });
    const detachedRecord = get(registry).find((r) => r.sessionId === "term-live-1");
    expect(detachedRecord?.title).toBe("Auditing splitTree.ts");
    detachedRecord?.reveal?.();
    expect(get(taskTerminalRequests)).toContainEqual(
      expect.objectContaining({
        runId: "detached:term-live-1",
        title: "Auditing splitTree.ts",
        attach: { sessionId: "term-live-1" },
      }),
    );

    // Cold-boot adoption from host listing with `title`
    for (const request of get(taskTerminalRequests)) consumeTaskTerminalRequest(request);
    const { registry: coldRegistry, adopt } = setup([
      row({ id: "term-cold-2", title: "Refactoring headerPlane" }),
    ]);
    expect(parseListing(row({ id: "term-cold-2", title: "  Refactoring headerPlane  " }))?.title).toBe(
      "Refactoring headerPlane",
    );
    expect(await adopt()).toBe(1);
    const coldRecord = get(coldRegistry)[0];
    expect(coldRecord?.title).toBe("Refactoring headerPlane");
    coldRecord?.reveal?.();
    expect(get(taskTerminalRequests)).toContainEqual(
      expect.objectContaining({
        runId: "detached:term-cold-2",
        title: "Refactoring headerPlane",
      }),
    );

    // Live slot rename/OSC title beats a stale host listing title on keepDetached
    for (const request of get(taskTerminalRequests)) consumeTaskTerminalRequest(request);
    const liveBeatsStaleRegistry = createSessionRegistry();
    const renamedSlot = liveBeatsStaleRegistry.reserve({
      key: "tab-renamed",
      repoPath: "/repos/app",
      label: "Claude",
      title: "User Pinned Name",
      status: "running",
      sessionId: "term-stale-3",
      close: async () => {},
    });
    keepDetached(row({ id: "term-stale-3", title: "Stale OSC Title" }), renamedSlot, {
      bus,
      invoke: async <T,>() => null as T,
      confirm: async () => true,
    });
    expect(get(liveBeatsStaleRegistry)[0]?.title).toBe("User Pinned Name");
  });
});

describe("isolation a reload would otherwise forget", () => {
  const isolation: EffectiveIsolation = {
    owner: "provider_codex",
    posture: "contained",
    runtime: "auto",
    egress_mode: "open",
    limits: { memory_mib: 4096, cpus: 2, pids_limit: 512 },
    degraded_reason: "Network allowlist not enforced: the provider sandbox has no egress proxy port.",
  };

  it("is parsed when well formed, and makes a malformed row no row", () => {
    expect(parseListing({ ...row(), isolation })?.isolation).toEqual(isolation);
    expect(parseListing({ ...row(), isolation: null })?.isolation).toBeUndefined();
    for (const bad of [
      "contained",
      [],
      { ...isolation, owner: 7 },
      { ...isolation, limits: null },
      { ...isolation, degraded_reason: "r".repeat(2049) },
      { ...isolation, degraded_reason: "bad\0reason" },
    ]) {
      expect(parseListing({ ...row(), isolation: bad })).toBeNull();
    }
  });

  it("is on the record a reloaded page adopts", async () => {
    const { registry, adopt } = setup([{ ...row(), isolation }]);
    expect(await adopt()).toBe(1);
    expect(get(registry)[0]?.isolation).toEqual(isolation);
  });

  it("survives a tab handing its process to Sessions, even from a host that lists none", () => {
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const tabSlot = registry.reserve({ key: "tab-iso", repoPath: "/repos/app", label: "Codex", status: "running", sessionId: "term-iso-1", close: async () => {} });
    tabSlot.setIsolation(isolation);
    keepDetached(row({ id: "term-iso-1" }), tabSlot, { bus, invoke: async <T,>() => null as T, confirm: async () => true });
    expect(get(registry).find((r) => r.sessionId === "term-iso-1")?.isolation).toEqual(isolation);
  });
});

describe("protection a reload would otherwise forget", () => {
  it("is read from the host listing, and the listing's absence of it clears it", async () => {
    const { protectedSessions } = await import("./protection");
    expect(parseListing({ ...row(), protected: true })?.protected).toBe(true);
    expect(parseListing({ ...row(), protected: "yes" })?.protected).toBeUndefined();
    const locked = setup([row({ protected: true }), row({ id: "term-1-b", detached: false })]);
    await locked.adopt();
    expect([...get(protectedSessions)]).toEqual(["term-1-a"]);
    await setup([row()]).adopt();
    expect(get(protectedSessions).size).toBe(0);
  });
});

describe("the adoption latches tell a failed listing from an empty one", () => {
  it("a failed listing does not settle, and says it failed; a later success settles", async () => {
    const { detachedAdoptionSettled, detachedAdoptionFailed } = await import("./detachedSessions");
    const { terminalSessions } = await import("./sessionRegistry");
    const bus = fakeBus().bus;
    const confirm = async () => true;
    const down = async <T,>(): Promise<T> => { throw new Error("host busy"); };
    await expect(adoptDetachedSessions({ invoke: down, bus, registry: terminalSessions, confirm })).rejects.toThrow("host busy");
    expect(get(detachedAdoptionSettled)).toBe(false);
    expect(get(detachedAdoptionFailed)).toBe(true);
    const up = async <T,>(): Promise<T> => [] as T;
    expect(await adoptDetachedSessions({ invoke: up, bus, registry: terminalSessions, confirm })).toBe(0);
    expect(get(detachedAdoptionSettled)).toBe(true);
    expect(get(detachedAdoptionFailed)).toBe(false);
  });
});

describe("stale idle detached plain shell sweeper on reconnect", () => {
  const plainShell = (patch: Partial<TerminalListing> = {}) =>
    row({ launcher: null, run_id: null, shell: "/bin/zsh", ...patch });

  it("parses valid quiet_ms and rejects invalid values", () => {
    expect(parseListing(plainShell({ quiet_ms: 0 }))?.quiet_ms).toBe(0);
    expect(parseListing(plainShell({ quiet_ms: 900_001 }))?.quiet_ms).toBe(900_001);
    expect(parseListing(plainShell({ quiet_ms: null }))?.quiet_ms).toBeUndefined();
    for (const bad of [-1, Number.NaN, Number.POSITIVE_INFINITY, "900000"]) {
      expect(parseListing({ ...plainShell(), quiet_ms: bad })).toBeNull();
    }
  });

  it("closes stale provably idle unprotected plain shells instead of adopting them", async () => {
    const { DEFAULT_STALE_IDLE_SHELL_MS } = await import("./detachedSessions");
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const calls: { command: string; args?: Record<string, unknown> }[] = [];
    const listings: TerminalListing[] = [
      plainShell({ id: "term-stale-idle", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 1 }),
      plainShell({ id: "term-fresh-idle", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS }),
      plainShell({ id: "term-stale-busy", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 60_000 }),
      plainShell({ id: "term-stale-bg-job", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 60_000 }),
      plainShell({ id: "term-stale-protected", protected: true, quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 60_000 }),
      row({ id: "term-stale-agent", launcher: "claude", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 60_000 }),
      plainShell({ id: "term-stale-task", run_id: "run-9", quiet_ms: DEFAULT_STALE_IDLE_SHELL_MS + 60_000 }),
      plainShell({ id: "term-no-quiet" }),
    ];
    const invoke = async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
      calls.push({ command, args });
      if (command === "cmd_terminal_sessions") return listings as T;
      if (command === "cmd_terminal_context") {
        const id = args?.sessionId;
        if (id === "term-stale-idle") return { process: "zsh", busy: false, jobs: false, cwd: "/repos/app", repo_dir: "" } as T;
        if (id === "term-stale-busy") return { process: "cargo", busy: true, jobs: false, cwd: "/repos/app", repo_dir: "" } as T;
        if (id === "term-stale-bg-job") return { process: "zsh", busy: false, jobs: true, cwd: "/repos/app", repo_dir: "" } as T;
        throw new Error(`unexpected context read for ${String(id)}`);
      }
      if (command === "cmd_terminal_kill") return "killed" as T;
      return null as T;
    };

    const adopted = await adoptDetachedSessions({ invoke, bus, registry, confirm: async () => true });
    expect(adopted).toBe(7);
    expect(get(registry).map((r) => r.sessionId)).toEqual([
      "term-fresh-idle",
      "term-stale-busy",
      "term-stale-bg-job",
      "term-stale-protected",
      "term-stale-agent",
      "term-stale-task",
      "term-no-quiet",
    ]);
    expect(calls.filter((c) => c.command === "cmd_terminal_kill")).toEqual([
      { command: "cmd_terminal_kill", args: { sessionId: "term-stale-idle", origin: "idle_reaper" } },
    ]);
  });

  it("fails closed and adopts the session when context fails, is unreadable, or kill is skipped/fails", async () => {
    const registry = createSessionRegistry();
    const { bus } = fakeBus();
    const listings: TerminalListing[] = [
      plainShell({ id: "term-ctx-err", quiet_ms: 5_000 }),
      plainShell({ id: "term-ctx-unknown", quiet_ms: 5_000 }),
      plainShell({ id: "term-kill-skipped", quiet_ms: 5_000 }),
      plainShell({ id: "term-kill-err", quiet_ms: 5_000 }),
    ];
    const invoke = async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
      if (command === "cmd_terminal_sessions") return listings as T;
      if (command === "cmd_terminal_context") {
        if (args?.sessionId === "term-ctx-err") throw new Error("context failed");
        if (args?.sessionId === "term-ctx-unknown") return { process: "zsh", busy: false, jobs: null, cwd: "/repos/app", repo_dir: "" } as T;
        return { process: "zsh", busy: false, jobs: false, cwd: "/repos/app", repo_dir: "" } as T;
      }
      if (command === "cmd_terminal_kill") {
        if (args?.sessionId === "term-kill-skipped") return "skipped_protected" as T;
        throw new Error("kill failed");
      }
      return null as T;
    };

    const adopted = await adoptDetachedSessions({
      invoke,
      bus,
      registry,
      confirm: async () => true,
      staleIdleMs: 1_000,
    });
    expect(adopted).toBe(4);
    expect(get(registry).map((r) => r.sessionId)).toEqual([
      "term-ctx-err",
      "term-ctx-unknown",
      "term-kill-skipped",
      "term-kill-err",
    ]);
  });
});
