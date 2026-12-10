import { describe, expect, it } from "vitest";
import {
  MAX_HOSTED_CLAUDE,
  carriesSession,
  conversationForStart,
  createHostedClaudeStore,
  createResumers,
  endedFromOutside,
  readHostedClaude,
  resolveClaudeForkSource,
  resolveTranscriptAnswer,
  settleConversation,
  withSessionId,
  type HostedStorage,
} from "./hostedClaude";

const ID = "6f0a6d1e-1111-4222-8333-444455556666";
const OTHER = "0a0a0a0a-2222-4333-8444-555566667777";

function memory(
  initial: Record<string, string> = {},
): HostedStorage & { data: Record<string, string> } {
  const data = { ...initial };
  return {
    data,
    getItem: (key) => data[key] ?? null,
    setItem: (key, value) => {
      data[key] = value;
    },
  };
}

const launch = (sessionId: string, startedAt = 1) => ({
  sessionId,
  repoPath: "/work/repo",
  startDir: null,
  mode: "edit" as const,
  startedAt,
});

describe("withSessionId", () => {
  it("gives a fresh launch a sessionId without prepending --session-id into args", () => {
    const { args, sessionId } = withSessionId(["--", "fix it"], () => ID.toUpperCase());
    expect(sessionId).toBe(ID);
    expect(args).toEqual(["--", "fix it"]);
  });

  it("gives a launch with no arguments a sessionId too", () => {
    expect(withSessionId(undefined, () => ID)).toEqual({ args: [], sessionId: ID });
  });

  it("leaves a launch that already names a conversation exactly as it is", () => {
    for (const given of [
      ["--resume", OTHER],
      ["-r", OTHER],
      [`--resume=${OTHER}`],
      ["--session-id", OTHER],
    ]) {
      const out = withSessionId(given, () => ID);
      expect(out.args).toEqual(given);
      expect(out.sessionId).toBe(OTHER);
    }
  });

  it("knows no id for --continue or a resume by name, and does not add one", () => {
    expect(withSessionId(["--continue"], () => ID)).toEqual({
      args: ["--continue"],
      sessionId: null,
    });
    expect(withSessionId(["-c"], () => ID)).toEqual({ args: ["-c"], sessionId: null });
    expect(withSessionId(["--resume", "auth-refactor"], () => ID)).toEqual({
      args: ["--resume", "auth-refactor"],
      sessionId: null,
    });
    expect(withSessionId(["--resume"], () => ID).sessionId).toBeNull();
  });

  it("does not read a flag out of the prompt", () => {
    expect(carriesSession(["--", "--resume", OTHER])).toBe(false);
    const out = withSessionId(["--", "--resume", OTHER], () => ID);
    expect(out.args).toEqual(["--", "--resume", OTHER]);
    expect(out.sessionId).toBe(ID);
  });

  it("does not change the caller's array", () => {
    const given = ["--", "x"];
    withSessionId(given, () => ID);
    expect(given).toEqual(["--", "x"]);
  });
});

describe("the hosted conversation store", () => {
  it("keeps what a launch recorded across a restart of the app", () => {
    const storage = memory();
    const first = createHostedClaudeStore(storage);
    first.begin(launch(ID));
    first.bind(ID, "term-1");
    first.ended(ID, "Terminated: 15");
    const second = createHostedClaudeStore(storage);
    expect(second.get(ID)).toMatchObject({
      sessionId: ID,
      terminalId: "term-1",
      repoPath: "/work/repo",
      mode: "edit",
      endedSignal: "Terminated: 15",
    });
    expect(second.resumable().map((r) => r.sessionId)).toEqual([ID]);
  });

  it("finds a conversation by the PTY that ran it, taking the newest when an id repeats", () => {
    const store = createHostedClaudeStore(null);
    store.begin(launch(ID, 1));
    store.bind(ID, "term-1");
    store.begin(launch(OTHER, 2));
    store.bind(OTHER, "term-1");
    expect(store.byTerminal("term-1")?.sessionId).toBe(OTHER);
    expect(store.byTerminal("term-9")).toBeUndefined();
  });

  it("a conversation that ended cleanly is not resumable, and a resumed one stops being so", () => {
    const store = createHostedClaudeStore(null);
    store.begin(launch(ID));
    store.ended(ID, null);
    expect(store.resumable()).toEqual([]);
    store.ended(ID, "Killed: 9");
    expect(store.resumable()).toHaveLength(1);
    store.ended(ID, null);
    expect(store.resumable()).toEqual([]);
  });

  it("ignores a bind or end for a conversation it never recorded", () => {
    const store = createHostedClaudeStore(null);
    store.bind(ID, "term-1");
    store.ended(ID, "Terminated: 15");
    expect(store.list()).toEqual([]);
  });

  it("starts empty from storage that is corrupt, wrong-shaped or holds bad records", () => {
    for (const raw of [
      "{ nope",
      "{}",
      "null",
      JSON.stringify([null, 3, { sessionId: "x" }, { sessionId: ID }]),
    ]) {
      const store = createHostedClaudeStore(memory({ "gitpulse.hostedClaude.v1": raw }));
      expect(store.list()).toEqual([]);
    }
  });

  it("survives storage that throws", () => {
    const store = createHostedClaudeStore({
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("full");
      },
    });
    store.begin(launch(ID));
    expect(store.get(ID)?.sessionId).toBe(ID);
  });

  it("is bounded: the oldest conversations go first", () => {
    const storage = memory();
    const store = createHostedClaudeStore(storage);
    for (let i = 0; i < MAX_HOSTED_CLAUDE + 25; i++) {
      const id = `00000000-0000-4000-8000-${String(i).padStart(12, "0")}`;
      store.begin(launch(id, i));
    }
    expect(store.list()).toHaveLength(MAX_HOSTED_CLAUDE);
    expect(store.get("00000000-0000-4000-8000-000000000000")).toBeUndefined();
    expect(JSON.parse(storage.data["gitpulse.hostedClaude.v1"])).toHaveLength(MAX_HOSTED_CLAUDE);
  });

  it("reads a record's text fields with bounds", () => {
    expect(
      readHostedClaude({ sessionId: ID, repoPath: "x".repeat(5000), startedAt: 1 }),
    ).toBeNull();
    expect(readHostedClaude({ sessionId: ID, repoPath: "/r", startedAt: Number.NaN })).toBeNull();
    expect(readHostedClaude({ sessionId: ID, repoPath: "/r", startedAt: 1 })).toMatchObject({
      terminalId: null,
      startDir: null,
      mode: null,
      endedSignal: null,
    });
  });
});

describe("resumers", () => {
  it("offers a relaunch per dead tab until the tab takes it back", () => {
    const resumers = createResumers();
    resumers.register("term-1", async () => "started" as const);
    expect(resumers.has("term-1")).toBe(true);
    resumers.unregister("term-1");
    expect(resumers.has("term-1")).toBe(false);
    expect(resumers.size()).toBe(0);
  });
});

describe("what a PTY's end does to its conversation", () => {
  const exit = (
    overrides: Partial<{ signal: string; ended_by_gitpulse: boolean; error: string | null }> = {},
  ) => ({
    signal: "",
    ended_by_gitpulse: false,
    error: null,
    ...overrides,
  });

  // S2-08: GitPulse's own Close never offers Resume; a signal from outside does.
  it("only a signal GitPulse did not send counts as an end from outside", () => {
    expect(endedFromOutside(exit({ signal: "Terminated: 15" }))).toBe(true);
    expect(endedFromOutside(exit({ signal: "Hangup: 1", ended_by_gitpulse: true }))).toBe(false);
    expect(endedFromOutside(exit())).toBe(false);
    expect(endedFromOutside(exit({ ended_by_gitpulse: true }))).toBe(false);
    // GitPulse stopped a session it could not serve: not what the person asked for.
    expect(
      endedFromOutside(
        exit({
          signal: "Hangup: 1",
          ended_by_gitpulse: true,
          error: "Terminal output could not be read",
        }),
      ),
    ).toBe(true);
  });

  // S2-02: a Close or a clean exit ends the record; an outside signal keeps it, marked.
  it("forgets on a Close or a clean exit and keeps, marked, an end from outside", () => {
    const store = createHostedClaudeStore(null);
    store.begin(launch(ID));
    store.bind(ID, "term-1");
    expect(settleConversation(store, ID, exit({ signal: "Terminated: 15" }))).toBe(true);
    expect(store.byTerminal("term-1")?.endedSignal).toBe("Terminated: 15");
    expect(store.resumable().map((r) => r.sessionId)).toEqual([ID]);

    for (const end of [
      "closed",
      exit({ signal: "Hangup: 1", ended_by_gitpulse: true }),
      exit(),
    ] as const) {
      store.begin(launch(OTHER));
      expect(settleConversation(store, OTHER, end)).toBe(false);
      expect(store.get(OTHER)).toBeUndefined();
    }
  });
});

// S2-01: what a start records, by how the process starts.
describe("the conversation a start records", () => {
  const record = { repoPath: "/r", startDir: null, mode: null, startedAt: 5 };

  it("a takeover of a PTY with a record keeps it, unchanged, and records nothing", () => {
    const store = createHostedClaudeStore(null);
    store.begin(launch(ID));
    store.bind(ID, "term-1");
    const before = store.list();
    const decided = conversationForStart(store, {
      attach: "term-1",
      resumeId: null,
      args: ["--model", "opus"],
      record,
      newId: () => OTHER,
    });
    expect(decided).toEqual({ args: ["--model", "opus"], sessionId: ID, resume: null });
    expect(store.list()).toEqual(before);
    expect(store.byTerminal("term-1")?.sessionId).toBe(ID);
  });

  it("a takeover of a PTY with no record names nothing and records nothing", () => {
    const store = createHostedClaudeStore(null);
    const decided = conversationForStart(store, {
      attach: "term-9",
      resumeId: null,
      args: undefined,
      record,
      newId: () => OTHER,
    });
    expect(decided.sessionId).toBeNull();
    expect(decided.resume).toBeNull();
    expect(store.list()).toEqual([]);
  });

  it("a fresh launch and a typed resume launch each record exactly one", () => {
    const store = createHostedClaudeStore(null);
    const fresh = conversationForStart(store, {
      attach: null,
      resumeId: null,
      args: ["--model", "opus"],
      record,
      newId: () => OTHER,
    });
    expect(fresh).toEqual({ args: ["--model", "opus"], sessionId: OTHER, resume: null });
    expect(store.list().map((r) => r.sessionId)).toEqual([OTHER]);
    const resumed = conversationForStart(store, {
      attach: null,
      resumeId: ID,
      args: undefined,
      record,
      newId: () => "unused",
    });
    expect(resumed).toEqual({
      args: undefined,
      sessionId: ID,
      resume: { session_id: ID, fork: false },
    });
    expect(
      store
        .list()
        .map((r) => r.sessionId)
        .sort(),
    ).toEqual([ID, OTHER].sort());
  });

  it("records a forked session as a distinct hosted record while keeping the source intact and verifies transcript gating", () => {
    const store = createHostedClaudeStore(null);
    store.begin(launch(ID));

    const forked = conversationForStart(store, {
      attach: null,
      resumeId: ID,
      fork: true,
      args: undefined,
      record,
      newId: () => OTHER,
    });
    expect(forked).toEqual({
      args: undefined,
      sessionId: OTHER,
      resume: { session_id: ID, fork: true },
    });
    expect(store.get(ID)?.forkedFrom).toBeNull();
    expect(store.get(OTHER)?.forkedFrom).toBe(ID);

    expect(resolveTranscriptAnswer(store, ID, "claude", { state: "found" })).toEqual({
      offer: ID,
      note: null,
    });
    expect(
      resolveTranscriptAnswer(store, ID, "claude", { state: "unknown", reason: "unreadable" })
        .offer,
    ).toBeNull();
    expect(resolveTranscriptAnswer(store, ID, "claude", { state: "absent" }).offer).toBeNull();
    expect(store.get(ID)).toBeUndefined();
    expect(store.get(OTHER)?.sessionId).toBe(OTHER);
  });
});

describe("resolveClaudeForkSource", () => {
  it("matches a hosted Claude session launched with repoPath + startDir pointing at the forked worktree", () => {
    const store = createHostedClaudeStore(null);
    store.begin({
      sessionId: ID,
      provider: "claude",
      repoPath: "/work/repo",
      startDir: ".gitpulse/worktrees/lane-a",
      mode: "edit",
      startedAt: 100,
    });
    const resolved = resolveClaudeForkSource(store, "/work/repo/.gitpulse/worktrees/lane-a", null, {
      caseInsensitive: false,
    });
    expect(resolved).toEqual({ sessionId: ID, mode: "edit" });
  });

  it("prefers the backend session id and never inherits bypass mode from an unrelated hosted session", () => {
    const store = createHostedClaudeStore(null);
    const bypassOther = "11111111-1111-4111-8111-111111111111";
    const agyId = "22222222-2222-4222-8222-222222222222";
    store.begin({
      sessionId: bypassOther,
      provider: "claude",
      repoPath: "/work/wt-src",
      startDir: null,
      mode: "bypass",
      startedAt: 200,
    });
    store.begin({
      sessionId: agyId,
      provider: "agy",
      repoPath: "/work/wt-src",
      startDir: null,
      mode: "bypass",
      startedAt: 300,
    });

    // Unhosted transcript discovered on disk by backend: must NOT borrow bypass mode from bypassOther.
    expect(
      resolveClaudeForkSource(store, "/work/wt-src", OTHER.toUpperCase(), {
        caseInsensitive: false,
      }),
    ).toEqual({ sessionId: OTHER, mode: null });

    // Non-claude record matching backend id must NOT inherit its mode as a claude mode.
    expect(
      resolveClaudeForkSource(store, "/work/wt-src", agyId, { caseInsensitive: false }),
    ).toEqual({ sessionId: agyId, mode: null });

    // Direct match on hosted claude record keeps its recorded mode.
    expect(
      resolveClaudeForkSource(store, "/work/wt-src", bypassOther, { caseInsensitive: false }),
    ).toEqual({ sessionId: bypassOther, mode: "bypass" });
  });
});
