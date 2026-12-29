// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  CONTEXT_NOT_CONNECTED, CONTEXT_STARTING, CONTEXT_TIMED_OUT, CONTEXT_UNKNOWN, busyWithOwnProgram, closeQuestion, contextReadOf, foregroundName, isProvablyIdle, parseTerminalContext, readSessionContext, startDirFrom,
  type ContextRead, type SessionVantage, type TerminalContext,
} from "./sessionContext";
import { terminalDeadline } from "./inputQueue";
import { closeTab, initialState, openTab, setTabStartDir } from "./tabs";

const idle: TerminalContext = { process: "zsh", busy: false, jobs: false, cwd: "/repo/crates/core", repo_dir: "crates/core" };
const known = (context: TerminalContext): ContextRead => ({ kind: "known", context });
const NONE: ContextRead = { kind: "none" };

describe("terminal context at the boundary", () => {
  it("accepts the backend's shape, unknowns included", () => {
    expect(parseTerminalContext(idle)).toEqual(idle);
    expect(parseTerminalContext({ process: null, busy: null, cwd: null, repo_dir: null }))
      .toEqual({ process: null, busy: null, cwd: null, repo_dir: null });
    expect(parseTerminalContext({})).toEqual({ process: null, busy: null, cwd: null, repo_dir: null });
  });

  it("refuses anything malformed rather than guessing", () => {
    for (const bad of [
      null, undefined, 7, "zsh", [],
      { ...idle, busy: "yes" },
      { ...idle, busy: 1 },
      { ...idle, process: 42 },
      { ...idle, cwd: {} },
      { ...idle, repo_dir: "a\0b" },
      { ...idle, cwd: "x".repeat(5000) },
    ]) {
      expect(parseTerminalContext(bad), JSON.stringify(bad)?.slice(0, 40)).toBeNull();
    }
  });
});

describe("a shell with a job that is not in the foreground", () => {
  it("is not idle, and closing it asks", () => {
    const backgrounded = { ...idle, busy: false, jobs: true };
    expect(parseTerminalContext(backgrounded)).toEqual(backgrounded);
    expect(closeQuestion(known(backgrounded), "Shell")?.message).toMatch(/background or stopped job/);
    expect(closeQuestion(known({ ...idle, jobs: false }), "Shell")).toBeNull();
    expect(parseTerminalContext({ ...idle, jobs: "yes" })).toBeNull();
  });
});

describe("where a tab opened beside another starts", () => {
  it("starts in the neighbour's directory when it is inside the repository", () => {
    expect(startDirFrom(known(idle))).toBe("crates/core");
  });

  it("starts at the root when the directory is the root, outside, unknown, or unsafe", () => {
    for (const repo_dir of ["", null, "/etc", "../up", "a/../../b", "..\\win"]) {
      expect(startDirFrom(known({ ...idle, repo_dir })), String(repo_dir)).toBeNull();
    }
    expect(startDirFrom(CONTEXT_UNKNOWN)).toBeNull();
    expect(startDirFrom(NONE)).toBeNull();
  });

  it("pins the directory on the new tab only", () => {
    const opened = openTab(initialState(), "shell");
    const id = opened.activeId!;
    const pinned = setTabStartDir(opened, id, "crates/core");
    expect(pinned.tabs.find((tab) => tab.id === id)?.startDir).toBe("crates/core");
    expect(pinned.tabs.filter((tab) => tab.startDir).length).toBe(1);
    expect(setTabStartDir(opened, id, null)).toBe(opened);
    expect(setTabStartDir(opened, "tab-missing", "x")).toBe(opened);
  });
});

describe("closing a terminal with a job in it", () => {
  it("asks only when the foreground is known to be a running job", () => {
    expect(closeQuestion(known({ ...idle, busy: true, process: "cargo" }), "Shell")).toEqual({
      title: "Close Shell?",
      message: "cargo is still running in this terminal. Closing it stops it.",
    });
    expect(closeQuestion(known({ ...idle, busy: true, process: null }), "Shell")?.message)
      .toBe("A program is still running in this terminal. Closing it stops that program.");
    expect(closeQuestion(known(idle), "Shell")).toBeNull();
    expect(closeQuestion(NONE, "Shell")).toBeNull();
  });

  // The defect: an agent tab's PTY child *is* the agent, so the foreground
  // leader is the root and `busy` reads false. Closing a working Claude Code
  // tab — or a task attempt's — killed it without a word.
  it("asks before stopping a running agent even though the OS reports it idle", () => {
    const claude = { name: "Claude", running: true, taskAttempt: false };
    const leaderIsTheAgent: TerminalContext = { process: "claude", busy: false, jobs: false, cwd: "/repo", repo_dir: "" };
    for (const context of [known(leaderIsTheAgent), CONTEXT_UNKNOWN, NONE, known({ ...leaderIsTheAgent, busy: null })]) {
      expect(closeQuestion(context, "Claude", claude)).toEqual({
        title: "Close Claude?",
        message: "Claude is still running in this tab. Closing it stops the agent.",
      });
    }
    const attempt = closeQuestion(known(leaderIsTheAgent), "Fix the importer", { ...claude, taskAttempt: true });
    expect(attempt?.title).toBe("Close Fix the importer?");
    expect(attempt?.message).toContain("ends this run");
    expect(attempt?.message).toContain("resumed");
  });

  it("closes an agent that has already ended without asking, and still asks for a busy shell job", () => {
    const ended = { name: "Claude", running: false, taskAttempt: true };
    expect(closeQuestion(known({ process: "claude", busy: false, jobs: false, cwd: "/repo", repo_dir: "" }), "Claude", ended)).toBeNull();
    expect(closeQuestion(known({ ...idle, busy: true, process: "cargo" }), "Claude", ended)?.message).toContain("cargo is still running");
  });
});

describe("restarting a terminal", () => {
  it("asks what a close asks, in its own words", () => {
    expect(closeQuestion(known({ ...idle, busy: true, process: "cargo" }), "Shell", null, "restart")).toEqual({
      title: "Restart Shell?",
      message: "cargo is still running in this terminal. Restarting it stops it.",
    });
    const reads = [
      known({ ...idle, busy: true, process: null }), known({ ...idle, jobs: true }), known({ ...idle, busy: null }),
      CONTEXT_UNKNOWN, CONTEXT_STARTING, CONTEXT_TIMED_OUT, CONTEXT_NOT_CONNECTED,
    ];
    for (const read of reads) {
      const question = closeQuestion(read, "Shell", null, "restart");
      expect(question?.title, JSON.stringify(read)).toBe("Restart Shell?");
      expect(question?.message).toMatch(/Restart/);
      expect(question?.message).not.toMatch(/[Cc]los/);
    }
    const agent = { name: "Claude", running: true, taskAttempt: false };
    expect(closeQuestion(known(idle), "Claude", agent, "restart")?.message).toBe("Claude is still running in this tab. Restarting it stops the agent.");
    expect(closeQuestion(known(idle), "Shell", null, "restart")).toBeNull();
    expect(closeQuestion(NONE, "Shell", null, "restart")).toBeNull();
  });
});

describe("a session whose own process is not a shell", () => {
  it("is busy with that program, though the host sees nothing under it", () => {
    const read = busyWithOwnProgram(known({ ...idle, process: null }), "/usr/local/bin/some-agent");
    expect(closeQuestion(read, "Shell")?.message).toBe("some-agent is still running in this terminal. Closing it stops it.");
    expect(startDirFrom(read)).toBe(startDirFrom(known(idle)));
    expect(closeQuestion(busyWithOwnProgram(known({ ...idle, process: null }), ""), "Shell")?.message).toContain("A program is still running");
  });

  it("leaves a known job, an ended session and an unknown one as they are", () => {
    const busy = known({ ...idle, busy: true, process: "cargo" });
    for (const read of [busy, NONE, CONTEXT_UNKNOWN]) expect(busyWithOwnProgram(read, "/bin/agent")).toBe(read);
  });
});

describe("closing one half of a split", () => {
  it("shows the other half, not a neighbour", () => {
    let state = initialState();
    state = openTab(state, "shell");
    state = openTab(state, "shell");
    const [a, b, c] = state.tabs.map((tab) => tab.id);
    // Split shows a and c; b sits between them in the strip.
    state = { ...state, activeId: a };
    expect(closeTab(state, a).activeId).toBe(b);
    expect(closeTab(state, a, c).activeId).toBe(c);
    expect(closeTab(state, a, "tab-gone").activeId).toBe(b);
    expect(closeTab(state, a, a).activeId).toBe(b);
  });
});

// The defect: a context read that timed out, failed or came back unreadable
// returned null, and null closed the tab without a word — so a shell with a
// running job was killed because the host happened to be slow for five
// seconds. "Could not tell" must never read as "nothing is running".
describe("closing when it cannot be told whether anything is running", () => {
  const COULD_NOT_TELL = {
    title: "Close Shell?",
    message: "Waylode couldn't tell whether something is still running in this terminal. Close it anyway?",
  };

  it("asks, and says it could not tell, when the read produced no answer", () => {
    expect(closeQuestion(CONTEXT_UNKNOWN, "Shell")).toEqual(COULD_NOT_TELL);
  });

  // The report of 2026-12-27: a blank tab that said only "couldn't tell", with
  // nothing about why. Each cause the tab knows is named, and each still asks.
  it("says why it could not tell when the tab knows", () => {
    const messages = [CONTEXT_STARTING, CONTEXT_TIMED_OUT, CONTEXT_NOT_CONNECTED].map((read) => closeQuestion(read, "Shell")?.message);
    expect(messages[0]).toContain("still starting");
    expect(messages[1]).toContain("didn't answer in time");
    expect(messages[2]).toContain("isn't connected");
    expect(startDirFrom(CONTEXT_NOT_CONNECTED)).toBeNull();
  });

  it("asks when the host answered but the foreground or the job list was unreadable", () => {
    for (const patch of [{ busy: null }, { jobs: null }, { jobs: undefined }, { busy: null, jobs: null }]) {
      const context = { ...idle, ...patch } as TerminalContext;
      expect(closeQuestion(known(context), "Shell"), JSON.stringify(patch)).toEqual(COULD_NOT_TELL);
    }
    // The host's all-null answer, which is also what it sends for a child that is already gone.
    expect(closeQuestion(known({ process: null, busy: null, cwd: null, repo_dir: null }), "Shell")).toEqual(COULD_NOT_TELL);
  });

  it("still names a job it does know about when another field is unreadable", () => {
    expect(closeQuestion(known({ ...idle, busy: true, jobs: null, process: "cargo" }), "Shell")?.message).toContain("cargo is still running");
    expect(closeQuestion(known({ ...idle, busy: null, jobs: true }), "Shell")?.message).toMatch(/background or stopped job/);
  });

  it("asks about an agent tab that has ended but whose shell cannot be read", () => {
    const ended = { name: "Claude", running: false, taskAttempt: false };
    expect(closeQuestion(CONTEXT_UNKNOWN, "Shell", ended)).toEqual(COULD_NOT_TELL);
    expect(closeQuestion(NONE, "Shell", ended)).toBeNull();
  });

  it("calls a shell idle only when both the foreground and the jobs are positively false", () => {
    expect(isProvablyIdle(idle)).toBe(true);
    expect(isProvablyIdle({ ...idle, busy: null })).toBe(false);
    expect(isProvablyIdle({ ...idle, jobs: null })).toBe(false);
    expect(isProvablyIdle({ process: "zsh", busy: false, cwd: null, repo_dir: null })).toBe(false);
  });
});

describe("reading a session's context", () => {
  const live: SessionVantage = { sessionId: "term-1", current: true, spawning: false, exited: false, holding: true };
  const answers = (raw: unknown) => async () => raw;

  it("is known when the host answers with a well-formed context", async () => {
    expect(await readSessionContext(live, answers(idle))).toEqual(known(idle));
  });

  it("is unknown when the host answers with something malformed", async () => {
    expect(contextReadOf({ ...idle, busy: "yes" })).toEqual(CONTEXT_UNKNOWN);
    expect(await readSessionContext(live, answers("zsh"))).toEqual(CONTEXT_UNKNOWN);
    expect(await readSessionContext(live, answers(null))).toEqual(CONTEXT_UNKNOWN);
  });

  it("is unknown when the read fails", async () => {
    expect(await readSessionContext(live, async () => { throw new Error("Terminal session 'term-1' not found"); })).toEqual(CONTEXT_UNKNOWN);
  });

  it("is unknown when the read never answers within its deadline", async () => {
    vi.useFakeTimers();
    try {
      const never = new Promise<unknown>(() => {});
      const pending = readSessionContext(live, () => terminalDeadline(never, 5_000, "Reading terminal context"));
      await vi.advanceTimersByTimeAsync(5_500);
      expect(await pending).toEqual(CONTEXT_TIMED_OUT);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not ask the host when the tab cannot vouch for the session, and does not say nothing is running", async () => {
    const read = vi.fn(answers(idle));
    expect(await readSessionContext({ ...live, current: false }, read)).toEqual(CONTEXT_UNKNOWN);
    expect(await readSessionContext({ ...live, sessionId: "", spawning: true }, read)).toEqual(CONTEXT_STARTING);
    expect(read).not.toHaveBeenCalled();
  });

  it("is none only on the tab's own evidence that no process exists", async () => {
    const read = vi.fn(answers(idle));
    expect(await readSessionContext({ ...live, holding: false, exited: true }, read)).toEqual(NONE);
    expect(await readSessionContext({ ...live, holding: false, sessionId: "" }, read)).toEqual(NONE);
    expect(read).not.toHaveBeenCalled();
  });

  it("is unknown, not none, while a process is held that the tab has no session for", async () => {
    const read = vi.fn(answers(idle));
    expect(await readSessionContext({ ...live, sessionId: "", current: false }, read)).toEqual(CONTEXT_UNKNOWN);
    expect(await readSessionContext({ ...live, exited: true }, read)).toEqual(CONTEXT_UNKNOWN);
    expect(read).not.toHaveBeenCalled();
  });
});

describe("foregroundName (spec 004 T-04/T-41)", () => {
  const base = { process: "2.1.332", busy: true, jobs: true, cwd: "/repo", repo_dir: "" };
  it("trusts the backend's classification when it sent one, null included", () => {
    expect(foregroundName(parseTerminalContext({ ...base, agent: "claude" }))).toBe("claude");
    // A host that classified the program and found no agent: its process name is not consulted.
    expect(foregroundName(parseTerminalContext({ ...base, process: "claude", agent: null }))).toBeNull();
  });

  it("falls back to the process name only for a host that predates the field", () => {
    expect(foregroundName(parseTerminalContext({ ...base, process: "agy" }))).toBe("agy");
    expect(foregroundName(null)).toBeNull();
  });

  it("refuses a malformed agent field", () => {
    expect(parseTerminalContext({ ...base, agent: 7 })).toBeNull();
  });
});
