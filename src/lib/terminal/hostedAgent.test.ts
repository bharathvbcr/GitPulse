import { describe, expect, it } from "vitest";
import {
  MAX_HOSTED_AGENT,
  carriesSession,
  conversationForStart,
  createHostedAgentStore,
  createResumers,
  endedFromOutside,
  readHostedAgent,
  resolveTranscriptAnswer,
  settleConversation,
  withSessionId,
  type AgentProvider,
  type HostedStorage,
} from "./hostedAgent";

const ID = "6f0a6d1e-1111-4222-8333-444455556666";
const OTHER = "0a0a0a0a-2222-4333-8444-555566667777";

function memory(initial: Record<string, string> = {}): HostedStorage & { data: Record<string, string> } {
  const data = { ...initial };
  return {
    data,
    getItem: (key) => data[key] ?? null,
    setItem: (key, value) => {
      data[key] = value;
    },
  };
}

const launch = (sessionId: string, provider: AgentProvider = "claude", startedAt = 1) => ({
  sessionId,
  provider,
  repoPath: "/work/repo",
  startDir: null,
  mode: "edit" as const,
  startedAt,
});

describe("hostedAgent session flag detection and argument generation", () => {
  it("assigns a fresh Claude sessionId without injecting --session-id into args", () => {
    const { args, sessionId } = withSessionId(["--", "fix it"], () => ID.toUpperCase());
    expect(sessionId).toBe(ID);
    expect(args).toEqual(["--", "fix it"]);
  });

  it("does not assign a sessionId or alter args on a fresh Antigravity launch", () => {
    const { args, sessionId } = withSessionId(["--prompt-interactive", "fix bug"], () => ID.toUpperCase(), "agy");
    expect(sessionId).toBeNull();
    expect(args).toEqual(["--prompt-interactive", "fix bug"]);
  });

  it("gives a Claude launch with no arguments a generated sessionId while keeping args empty, while fresh Antigravity stays clean", () => {
    expect(withSessionId(undefined, () => ID, "claude")).toEqual({ args: [], sessionId: ID });
    expect(withSessionId(undefined, () => ID, "agy")).toEqual({ args: [], sessionId: null });
  });

  it("leaves a Claude launch that already names a conversation unchanged", () => {
    for (const given of [["--resume", OTHER], ["-r", OTHER], [`--resume=${OTHER}`], ["--session-id", OTHER]]) {
      const out = withSessionId(given, () => ID, "claude");
      expect(out.args).toEqual(given);
      expect(out.sessionId).toBe(OTHER);
    }
  });

  it("leaves an Antigravity launch that already names a conversation unchanged", () => {
    for (const given of [["--conversation", OTHER], [`--conversation=${OTHER}`]]) {
      const out = withSessionId(given, () => ID, "agy");
      expect(out.args).toEqual(given);
      expect(out.sessionId).toBe(OTHER);
    }
  });

  it("recognizes existing --continue or -c flag for Antigravity without adding another", () => {
    expect(carriesSession(["--continue"])).toBe(true);
    expect(carriesSession(["-c"])).toBe(true);
    expect(withSessionId(["--continue"], () => ID, "agy")).toEqual({ args: ["--continue"], sessionId: null });
    expect(withSessionId(["-c"], () => ID, "agy")).toEqual({ args: ["-c"], sessionId: null });
  });

  it("does not treat flags placed after the prompt boundary '--' as CLI session flags", () => {
    expect(carriesSession(["--", "--conversation", OTHER])).toBe(false);
    expect(carriesSession(["--", "--resume", OTHER])).toBe(false);
    const outClaude = withSessionId(["--", "--resume", OTHER], () => ID, "claude");
    expect(outClaude.args).toEqual(["--", "--resume", OTHER]);
    expect(outClaude.sessionId).toBe(ID);

    const outAgy = withSessionId(["--", "--conversation", OTHER], () => ID, "agy");
    expect(outAgy.args).toEqual(["--", "--conversation", OTHER]);
    expect(outAgy.sessionId).toBeNull();
  });

  it("does not mutate caller argument arrays", () => {
    const given = ["--prompt-interactive", "deploy"];
    withSessionId(given, () => ID, "agy");
    expect(given).toEqual(["--prompt-interactive", "deploy"]);
  });
});

describe("conversationForStart provider routing", () => {
  const record = { repoPath: "/work/repo", startDir: null, mode: null, startedAt: 10 };

  it("handles conversationForStart for fresh Antigravity and Claude launches", () => {
    const store = createHostedAgentStore(null);

    const freshAgy = conversationForStart(store, {
      attach: null,
      resumeId: null,
      args: ["--mode", "default"],
      record,
      newId: () => ID,
      provider: "agy",
    });
    expect(freshAgy).toEqual({ args: ["--mode", "default"], sessionId: null, resume: null });
    expect(store.get(ID)).toBeUndefined();

    const freshClaude = conversationForStart(store, {
      attach: null,
      resumeId: null,
      args: ["--mode", "code"],
      record,
      newId: () => OTHER,
      provider: "claude",
    });
    expect(freshClaude).toEqual({ args: ["--mode", "code"], sessionId: OTHER, resume: null });
    expect(store.get(OTHER)?.provider).toBe("claude");
  });

  it("handles conversationForStart for resumed Antigravity and Claude sessions with typed resume payload", () => {
    const store = createHostedAgentStore(null);

    const resumedAgy = conversationForStart(store, {
      attach: null,
      resumeId: ID,
      args: undefined,
      record,
      newId: () => OTHER,
      provider: "agy",
    });
    expect(resumedAgy).toEqual({ args: undefined, sessionId: ID, resume: { session_id: ID, fork: false } });
    expect(store.get(ID)?.provider).toBe("agy");

    const resumedClaude = conversationForStart(store, {
      attach: null,
      resumeId: OTHER,
      args: undefined,
      record,
      newId: () => ID,
      provider: "claude",
    });
    expect(resumedClaude).toEqual({ args: undefined, sessionId: OTHER, resume: { session_id: OTHER, fork: false } });
    expect(store.get(OTHER)?.provider).toBe("claude");
  });

  it("keeps existing session id when attaching to an active terminal", () => {
    const store = createHostedAgentStore(null);
    store.begin({ ...record, provider: "agy", sessionId: ID });
    store.bind(ID, "term-1");

    const attached = conversationForStart(store, {
      attach: "term-1",
      resumeId: null,
      args: ["--mode", "code"],
      record,
      provider: "agy",
    });
    expect(attached).toEqual({ args: ["--mode", "code"], sessionId: ID, resume: null });
  });
});

describe("hostedAgent store persistence, bounds, and migration", () => {
  it("persists both Claude and Antigravity records across store instances", () => {
    const storage = memory();
    const first = createHostedAgentStore(storage);
    first.begin(launch(ID, "agy", 100));
    first.bind(ID, "term-agy");
    first.ended(ID, "Terminated: 15");

    first.begin(launch(OTHER, "claude", 200));
    first.bind(OTHER, "term-claude");

    const second = createHostedAgentStore(storage);
    const loadedAgy = second.get(ID);
    expect(loadedAgy).toBeDefined();
    expect(loadedAgy?.sessionId).toBe(ID);
    expect(loadedAgy?.provider).toBe("agy");
    expect(loadedAgy?.terminalId).toBe("term-agy");
    expect(loadedAgy?.endedSignal).toBe("Terminated: 15");

    const loadedClaude = second.get(OTHER);
    expect(loadedClaude).toBeDefined();
    expect(loadedClaude?.sessionId).toBe(OTHER);
    expect(loadedClaude?.provider).toBe("claude");
    expect(loadedClaude?.terminalId).toBe("term-claude");
  });

  it("writes to both gitpulse.hostedAgent.v1 and legacy gitpulse.hostedClaude.v1 storage keys", () => {
    const storage = memory();
    const store = createHostedAgentStore(storage);
    store.begin(launch(ID, "agy", 50));

    expect(storage.data["gitpulse.hostedAgent.v1"]).toBeDefined();
    expect(storage.data["gitpulse.hostedClaude.v1"]).toBeDefined();
    expect(JSON.parse(storage.data["gitpulse.hostedAgent.v1"])).toHaveLength(1);
    expect(JSON.parse(storage.data["gitpulse.hostedClaude.v1"])).toHaveLength(1);
  });

  it("migrates from legacy gitpulse.hostedClaude.v1 if modern key is absent", () => {
    const legacyRecord = {
      sessionId: ID,
      repoPath: "/work/repo",
      startDir: null,
      mode: "edit",
      startedAt: 42,
    };
    const storage = memory({ "gitpulse.hostedClaude.v1": JSON.stringify([legacyRecord]) });
    const store = createHostedAgentStore(storage);

    const loaded = store.get(ID);
    expect(loaded).toBeDefined();
    expect(loaded?.sessionId).toBe(ID);
    expect(loaded?.provider).toBe("claude"); // defaults legacy to claude
  });

  it("is bounded: oldest conversations are pruned when MAX_HOSTED_AGENT is exceeded", () => {
    const storage = memory();
    const store = createHostedAgentStore(storage);
    for (let i = 0; i < MAX_HOSTED_AGENT + 15; i++) {
      const id = `00000000-0000-4000-8000-${String(i).padStart(12, "0")}`;
      const provider: AgentProvider = i % 2 === 0 ? "agy" : "claude";
      store.begin(launch(id, provider, i));
    }
    expect(store.list()).toHaveLength(MAX_HOSTED_AGENT);
    // Oldest 15 should have been pruned
    expect(store.get("00000000-0000-4000-8000-000000000000")).toBeUndefined();
    expect(store.get("00000000-0000-4000-8000-000000000014")).toBeUndefined();
    // Newer entry should remain
    expect(store.get("00000000-0000-4000-8000-000000000020")).toBeDefined();
  });

  it("validates and enforces input bounds on stored records", () => {
    expect(readHostedAgent({ sessionId: ID, repoPath: "x".repeat(5000), startedAt: 1 })).toBeNull();
    expect(readHostedAgent({ sessionId: ID, repoPath: "/r", startedAt: Number.NaN })).toBeNull();
    expect(readHostedAgent({ sessionId: "not-a-uuid", repoPath: "/r", startedAt: 1 })).toBeNull();
    expect(readHostedAgent({ sessionId: ID, repoPath: "/r", startedAt: 1, provider: "agy" })).toMatchObject({
      sessionId: ID,
      provider: "agy",
      terminalId: null,
      startDir: null,
      mode: null,
      endedSignal: null,
    });
  });

  it("survives corrupt storage JSON without throwing", () => {
    for (const raw of ["{ broken", "null", "123", JSON.stringify([{ bad: "record" }])]) {
      const store = createHostedAgentStore(memory({ "gitpulse.hostedAgent.v1": raw }));
      expect(store.list()).toEqual([]);
    }
  });
});

describe("settleConversation and exit handling", () => {
  const exit = (overrides: Partial<{ signal: string; ended_by_gitpulse: boolean; error: string | null }> = {}) => ({
    signal: "",
    ended_by_gitpulse: false,
    error: null,
    ...overrides,
  });

  it("identifies external signal terminations as resumable", () => {
    expect(endedFromOutside(exit({ signal: "Terminated: 15" }))).toBe(true);
    expect(endedFromOutside(exit({ signal: "Killed: 9" }))).toBe(true);
    expect(endedFromOutside(exit({ signal: "Hangup: 1", ended_by_gitpulse: true }))).toBe(false);
    expect(endedFromOutside(exit())).toBe(false);
    expect(endedFromOutside(exit({ ended_by_gitpulse: true }))).toBe(false);
    // GitPulse ended due to failure/error: should be resumable
    expect(endedFromOutside(exit({ signal: "Hangup: 1", ended_by_gitpulse: true, error: "Stalled output" }))).toBe(true);
  });

  it("forgets on clean close and preserves on outside signal", () => {
    const store = createHostedAgentStore(null);
    store.begin(launch(ID, "agy"));
    store.bind(ID, "term-1");

    expect(settleConversation(store, ID, exit({ signal: "Terminated: 15" }))).toBe(true);
    expect(store.byTerminal("term-1")?.endedSignal).toBe("Terminated: 15");
    expect(store.resumable().map((r) => r.sessionId)).toEqual([ID]);

    // Clean exit forgets session
    store.begin(launch(OTHER, "claude"));
    expect(settleConversation(store, OTHER, "closed")).toBe(false);
    expect(store.get(OTHER)).toBeUndefined();
  });
});

describe("createResumers", () => {
  it("registers, tests, and unregisters resumer callbacks", () => {
    const registry = createResumers();
    registry.register("term-agy", async () => "started" as const);
    expect(registry.has("term-agy")).toBe(true);
    expect(registry.size()).toBe(1);
    registry.unregister("term-agy");
    expect(registry.has("term-agy")).toBe(false);
    expect(registry.size()).toBe(0);
  });
});

describe("resolveTranscriptAnswer and fresh Antigravity signal-exit recovery", () => {
  const exit = (overrides: Partial<{ signal: string; ended_by_gitpulse: boolean; error: string | null }> = {}) => ({
    signal: "",
    ended_by_gitpulse: false,
    error: null,
    ...overrides,
  });

  it("forgets stored conversation from memory and localStorage when transcript check answers absent", async () => {
    const mod = await import("./hostedAgent");
    const resolveTranscriptAnswer = (mod as Record<string, unknown>).resolveTranscriptAnswer as (
      store: ReturnType<typeof createHostedAgentStore>,
      conversation: string,
      provider: "claude" | "agy",
      answer: { state: "found" } | { state: "absent" } | { state: "unknown"; reason?: string },
    ) => { offer: string | null; note: string | null };
    expect(typeof resolveTranscriptAnswer).toBe("function");

    const storage = memory();
    const store = createHostedAgentStore(storage);
    store.begin(launch(ID, "claude"));
    store.bind(ID, "term-1");
    settleConversation(store, ID, exit({ signal: "Terminated: 15" }));
    expect(store.get(ID)).toBeDefined();

    const absent = resolveTranscriptAnswer(store, ID, "claude", { state: "absent" });
    expect(absent.offer).toBeNull();
    expect(absent.note).toContain("Claude Code saved no conversation");
    expect(store.get(ID)).toBeUndefined();
    expect(JSON.parse(storage.data["gitpulse.hostedAgent.v1"])).toEqual([]);

    // "unknown" keeps the stored record so a later check can still inspect it, without offering Resume
    store.begin(launch(OTHER, "agy"));
    settleConversation(store, OTHER, exit({ signal: "Hangup: 1" }));
    const unknown = resolveTranscriptAnswer(store, OTHER, "agy", { state: "unknown", reason: "disk busy" });
    expect(unknown.offer).toBeNull();
    expect(unknown.note).toContain("disk busy");
    expect(store.get(OTHER)).toBeDefined();
  });

  it("offers --continue recovery with --add-dir for fresh agy tabs ended by an external signal", async () => {
    const mod = await import("./hostedAgent");
    const sentinel = (mod as Record<string, unknown>).AGY_CONTINUE_SENTINEL as string;
    const unindexedExitOffer = (mod as Record<string, unknown>).unindexedExitOffer as (
      provider: "claude" | "agy" | null,
      hostedId: string | null,
      end: { signal: string; ended_by_gitpulse: boolean; error: string | null } | "closed",
    ) => string | null;
    expect(typeof sentinel).toBe("string");
    expect(typeof unindexedExitOffer).toBe("function");

    // External signal on fresh agy tab (hostedId === null) offers sentinel
    expect(unindexedExitOffer("agy", null, exit({ signal: "Terminated: 15" }))).toBe(sentinel);
    expect(unindexedExitOffer("agy", null, exit({ signal: "Hangup: 1" }))).toBe(sentinel);
    // Clean exit, GitPulse-owned close, explicit UUID session, or Claude never uses agy --continue sentinel
    expect(unindexedExitOffer("agy", null, "closed")).toBeNull();
    expect(unindexedExitOffer("agy", null, exit({ signal: "" }))).toBeNull();
    expect(unindexedExitOffer("agy", null, exit({ signal: "Terminated: 15", ended_by_gitpulse: true }))).toBeNull();
    expect(unindexedExitOffer("agy", ID, exit({ signal: "Terminated: 15" }))).toBeNull();
    expect(unindexedExitOffer("claude", null, exit({ signal: "Terminated: 15" }))).toBeNull();

    // conversationForStart passes typed resume sentinel without constructing --continue / --add-dir in TS
    const store = createHostedAgentStore(null);
    const continued = conversationForStart(store, {
      attach: null,
      resumeId: sentinel,
      args: ["--prompt-interactive", "initial prompt should not repeat"],
      record: { repoPath: "/work/repo", startDir: "packages/web", mode: "edit", startedAt: 10, provider: "agy" },
      provider: "agy",
    });
    expect(continued).toEqual({
      args: ["--prompt-interactive", "initial prompt should not repeat"],
      sessionId: null,
      resume: { session_id: sentinel, fork: false },
    });
    expect(store.list()).toEqual([]);

    // UUID-bound agy resume returns typed resume payload without constructing --conversation in TS
    const explicit = conversationForStart(store, {
      attach: null,
      resumeId: ID,
      args: [],
      record: { repoPath: "/work/repo", startDir: null, mode: "edit", startedAt: 20, provider: "agy" },
      provider: "agy",
    });
    expect(explicit).toEqual({
      args: [],
      sessionId: ID,
      resume: { session_id: ID, fork: false },
    });
  });

  it("binds live Antigravity SessionStart conversationId + artifactDir so signal-exit resumes the exact conversation", async () => {
    const { createAgentEventBus } = await import("./agentEvents");
    const storage = memory();
    const store = createHostedAgentStore(storage);

    const bound = store.bindAgentMeta({
      terminalId: "term-agy-live",
      sessionId: ID.toUpperCase(),
      provider: "agy",
      repoPath: "/work/repo",
      startDir: null,
      mode: "edit",
      artifactDir: "/Users/dev/.gemini/antigravity/brain/550e8400",
      startedAt: 123,
    });
    expect(bound).toMatchObject({
      sessionId: ID,
      provider: "agy",
      terminalId: "term-agy-live",
      artifactDir: "/Users/dev/.gemini/antigravity/brain/550e8400",
    });
    expect(store.byTerminal("term-agy-live")?.sessionId).toBe(ID);

    // Reloading from localStorage preserves artifactDir
    const reloaded = createHostedAgentStore(storage);
    expect(reloaded.get(ID)?.artifactDir).toBe("/Users/dev/.gemini/antigravity/brain/550e8400");

    // Rebinding the same terminalId to a new conversation unbinds the prior one
    store.bindAgentMeta({
      terminalId: "term-agy-live",
      sessionId: OTHER,
      provider: "agy",
      repoPath: "/work/repo",
      startDir: null,
      mode: "edit",
      artifactDir: "/Users/dev/.gemini/antigravity/brain/660e8400",
    });
    expect(store.byTerminal("term-agy-live")?.sessionId).toBe(OTHER);
    expect(store.get(ID)?.terminalId).toBeNull();

    // AgentEventBus delivers early-cached metadata and panel orchestration events
    const listeners = new Map<string, (event: { payload: unknown }) => void>();
    const bus = createAgentEventBus(async (event, handler) => {
      listeners.set(event, handler as (event: { payload: unknown }) => void);
      return () => {
        listeners.delete(event);
      };
    });
    const panelSeen: unknown[] = [];
    const stopPanel = bus.subscribePanelEvents({
      onOpenFile: (req) => panelSeen.push(req),
    });
    await new Promise((r) => setTimeout(r, 0));
    listeners.get("terminal-agent-meta")?.({
      payload: {
        id: "term-early",
        agent: "agy",
        conversation_id: ID,
        artifact_dir: "/tmp/brain",
      },
    });
    const metaSeen: unknown[] = [];
    const stopMeta = bus.subscribeAgentMeta("term-early", (m) => metaSeen.push(m));
    await new Promise((r) => setTimeout(r, 0));
    expect(metaSeen).toEqual([
      {
        id: "term-early",
        agent: "agy",
        conversation_id: ID,
        artifact_dir: "/tmp/brain",
      },
    ]);
    listeners.get("terminal-open-file-request")?.({
      payload: {
        caller_session_id: "term-early",
        repo_path: "/work/repo",
        path: "src/main.ts",
        line: 42,
        column: null,
      },
    });
    expect(panelSeen).toEqual([
      {
        caller_session_id: "term-early",
        repo_path: "/work/repo",
        path: "src/main.ts",
        line: 42,
        column: null,
      },
    ]);
    stopMeta();
    stopPanel();
    expect(listeners.size).toBe(0);
  });

  it("mints a distinct forked hosted record with forkedFrom and fail-closed validation when fork is true", () => {
    const record = { repoPath: "/work/repo", startDir: null, mode: null, startedAt: 10 };
    const storage = memory();
    const store = createHostedAgentStore(storage);
    store.begin({ ...record, provider: "claude", sessionId: ID, mode: "edit" });

    const forked = conversationForStart(store, {
      attach: null,
      resumeId: ID.toUpperCase(),
      fork: true,
      args: ["--", "try another angle"],
      record: { ...record, mode: "edit" },
      newId: () => OTHER,
      provider: "claude",
    });

    expect(forked).toEqual({
      args: ["--", "try another angle"],
      sessionId: OTHER,
      resume: { session_id: ID, fork: true },
    });
    expect(store.get(ID)?.forkedFrom).toBeNull();
    expect(store.get(OTHER)?.forkedFrom).toBe(ID);
    expect(store.get(OTHER)?.provider).toBe("claude");

    const reloaded = createHostedAgentStore(storage);
    expect(reloaded.get(OTHER)?.forkedFrom).toBe(ID);
    reloaded.bindAgentMeta({
      terminalId: "term-fork",
      sessionId: OTHER,
      provider: "claude",
      repoPath: "/work/repo",
      startDir: null,
      mode: "edit",
    });
    expect(reloaded.get(OTHER)?.forkedFrom).toBe(ID);

    expect(() =>
      conversationForStart(store, {
        attach: null,
        resumeId: ID,
        fork: true,
        args: [],
        record,
        provider: "agy",
      }),
    ).toThrow("Claude Code");
    expect(() =>
      conversationForStart(store, {
        attach: null,
        resumeId: "not-a-uuid",
        fork: true,
        args: [],
        record,
        provider: "claude",
      }),
    ).toThrow("UUID");
    expect(() =>
      conversationForStart(store, {
        attach: null,
        resumeId: ID,
        fork: true,
        args: [],
        record,
        newId: () => ID,
        provider: "claude",
      }),
    ).toThrow("distinct");
  });

  it("supports Codex lazy session binding, non-fork resume, and Codex absent-transcript messaging", () => {
    const storage = memory();
    const store = createHostedAgentStore(storage);
    const record = { repoPath: "/work/repo", startDir: null, mode: "edit" as const };

    // Fresh Codex launch assigns no pre-launch UUID.
    const fresh = conversationForStart(store, {
      attach: null,
      resumeId: null,
      args: [],
      record,
      provider: "codex",
    });
    expect(fresh.sessionId).toBeNull();
    expect(fresh.args).toEqual([]);

    // Live hook metadata binds the thread UUID with provider "codex".
    const bound = store.bindAgentMeta({
      terminalId: "term-codex-live",
      sessionId: ID.toUpperCase(),
      provider: "codex",
      repoPath: "/work/repo",
      startDir: null,
      mode: "edit",
      startedAt: 456,
    });
    expect(bound).toMatchObject({ sessionId: ID, provider: "codex", terminalId: "term-codex-live" });

    // Persisted provider survives reload.
    const reloaded = createHostedAgentStore(storage);
    expect(reloaded.get(ID)?.provider).toBe("codex");

    // Non-fork resume preserves the UUID; fork-resume stays Claude-only.
    const resumed = conversationForStart(reloaded, {
      attach: null,
      resumeId: ID,
      args: [],
      record,
      provider: "codex",
    });
    expect(resumed.sessionId).toBe(ID);
    expect(() =>
      conversationForStart(reloaded, {
        attach: null,
        resumeId: ID,
        fork: true,
        args: [],
        record,
        provider: "codex",
      }),
    ).toThrow("Claude Code");

    // Absent transcript answer uses Codex-specific wording.
    const absent = resolveTranscriptAnswer(reloaded, ID, "codex", { state: "absent", reason: null });
    expect(absent.offer).toBeNull();
    expect(absent.note).toContain("Codex saved no conversation");
  });
});
