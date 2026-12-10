import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";

const openRepo = vi.fn();
const setTerminalOpen = vi.fn();
const setGlobalSurface = vi.fn();
const repoState = writable<{ currentPath: string | null; openTabs?: { id: string; path: string; trustRequired?: boolean; missing?: boolean; family?: string | null; familyRoot?: string | null }[] }>({ currentPath: "/work/current" });
// The repository family of a checkout, as repoStore.familyOf answers it. None by default: a checkout stands alone.
const familyOf = vi.fn();
const activateTab = vi.fn();
const trustTab = vi.fn();
const trustRepo = vi.fn();
// The store's capacity answer, as repoStore.openRefusal gives it for the published tabs.
const openRefusal = (path: string): string | null => {
  const tabs = (get(repoState) as { openTabs?: { path: string }[] }).openTabs ?? [];
  return tabs.length >= 24 && !tabs.some((tab) => tab.path === path)
    ? "Too many open repositories (max 24). Close a tab to open another."
    : null;
};
vi.mock("../stores/repoStore", () => ({ repoStore: { subscribe: repoState.subscribe, openRepo: (...args: unknown[]) => openRepo(...args), setTerminalOpen: (...args: unknown[]) => setTerminalOpen(...args), activateTab: (...args: unknown[]) => activateTab(...args), trustTab: (...args: unknown[]) => trustTab(...args), trustRepo: (...args: unknown[]) => trustRepo(...args), openRefusal: (path: string) => openRefusal(path), familyOf: (...args: unknown[]) => familyOf(...args) } }));
vi.mock("../stores/interfaceStore", () => ({ interfaceStore: { setGlobalSurface: (...args: unknown[]) => setGlobalSurface(...args) } }));
const findConversation = vi.fn();
vi.mock("./client", async (importOriginal) => ({ ...(await importOriginal<typeof import("./client")>()), findConversation: (...args: unknown[]) => findConversation(...args), explainError: (cause: unknown) => (cause instanceof Error ? cause.message : String(cause)), launchManagedRun: vi.fn() }));
const resolveGitRoot = vi.fn();
vi.mock("../desktop/nativeShell", () => ({ resolveGitRoot: (...args: unknown[]) => resolveGitRoot(...args) }));
// The approval read an attempt's start makes (`cmd_repository_trust`): what a
// person's approval covers, by checkout. Fully trusted unless a test says otherwise.
const trustScope = vi.fn((_path: string): string => "repository");
const invokeIpc = vi.fn(async (command: string, args?: { repoPath?: string }) => {
  if (command !== "cmd_repository_trust") throw new Error(`unexpected command ${command}`);
  return { path: args?.repoPath ?? "", git_dir: "/g", common_dir: "/g", identity: "i", scope: trustScope(args?.repoPath ?? ""), worktrees: 1 };
});
vi.mock("../ipc/invoke", async (importOriginal) => ({ ...(await importOriginal<typeof import("../ipc/invoke")>()), invoke: (...args: [string, { repoPath?: string }?]) => invokeIpc(...args) }));
const focusTerminalSession = vi.fn();
vi.mock("../terminal/sessionFocus", () => ({ focusTerminalSession: (...args: unknown[]) => focusTerminalSession(...args) }));

const { ATTEMPT_HOST_STEP_MS, openAttemptCheckout, queuedTerminalNote, resumeTaskConversation, showAttemptTerminal, showTaskTerminal, startPreparedAttempt, startTaskTerminal, trustAttemptCheckout } = await import("./taskTerminal");
const { consumeTaskTerminalRequest, taskTerminalRequests } = await import("../terminal/taskLaunches");
const { terminalSessions } = await import("../terminal/sessionRegistry");

const run = (id: string, cwd: string) => ({ id, cwd, provider: "claude" as const, task_title: `Task ${id}` });
const SESSION = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";

const slots: { release(): void }[] = [];
function liveSession(fields: { key: string; taskRunId?: string; continuesRunId?: string; reveal?: boolean }) {
  slots.push(terminalSessions.reserve({
    key: fields.key, repoPath: "/work/a", label: "Claude Code", status: "running", close: async () => {},
    ...(fields.taskRunId ? { taskRunId: fields.taskRunId } : {}),
    ...(fields.continuesRunId ? { continuesRunId: fields.continuesRunId } : {}),
    ...(fields.reveal === false ? {} : { reveal: () => {} }),
  }));
}

beforeEach(() => {
  repoState.set({ currentPath: "/work/current" });
  openRepo.mockReset(); activateTab.mockReset(); trustTab.mockReset(); trustRepo.mockReset(); setTerminalOpen.mockReset(); setGlobalSurface.mockReset(); findConversation.mockReset(); focusTerminalSession.mockReset();
  // A checkout root resolves to itself.
  resolveGitRoot.mockReset(); resolveGitRoot.mockImplementation(async (path: string) => path);
  familyOf.mockReset(); familyOf.mockResolvedValue(null);
  trustScope.mockReset(); trustScope.mockReturnValue("repository");
});
afterEach(() => {
  for (const request of get(taskTerminalRequests)) consumeTaskTerminalRequest(request);
  for (const slot of slots.splice(0)) slot.release();
});

describe("startTaskTerminal", () => {
  it("queues the request before the checkout opens, and opens it in the background", async () => {
    openRepo.mockImplementation(async (_path: string, options: { activate?: boolean }) => {
      // The request is already waiting when the dock could first host it.
      expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["a"]);
      expect(options).toEqual({ activate: false, deferTrust: true });
      return true;
    });
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "started" });
  });

  it("never takes the reader off the task: no surface change, no dock opened", async () => {
    // The defect this module was rewritten for. A launch from a task sheet
    // used to switch to the repository surface and open its dock, which
    // took the reader off the sheet that launched it.
    openRepo.mockResolvedValue(true);
    await startTaskTerminal(run("a", "/work/a"));
    expect(setGlobalSurface).not.toHaveBeenCalled();
    expect(setTerminalOpen).not.toHaveBeenCalled();
    expect(openRepo).toHaveBeenCalledTimes(1);
    expect(openRepo.mock.calls[0][1]).not.toHaveProperty("onReady");
  });

  it("makes the checkout the active repository when none is, still without a surface change", async () => {
    // The dock only exists inside the repository view, which renders only
    // while some repository is current. A background tab with nothing active
    // would wait for a dock that never mounts: the agent would never start.
    repoState.set({ currentPath: null });
    openRepo.mockResolvedValue(true);
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "started" });
    expect(openRepo).toHaveBeenCalledWith("/work/a", { activate: true, deferTrust: true });
    expect(setGlobalSurface).not.toHaveBeenCalled();
    expect(setTerminalOpen).not.toHaveBeenCalled();
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "started" });
    expect(openRepo).toHaveBeenLastCalledWith("/work/a", { activate: true, deferTrust: true });
  });

  describe("resuming with a first prompt", () => {
    // A person who read a CI failure sends it to an attempt that has ended. The
    // text rides on the resume request and becomes one argv element of the
    // `claude --resume <id> -- <text>` the tab starts; it is data, never a
    // command line, so nothing in it may be read as a flag or a shell word.
    const A_PROMPT = "CI failed on `build`; $(rm -rf /) -- --settings {}\nRun: https://example.test/run/1";

    it("carries the prompt on the request, verbatim, and nothing else changes", async () => {
      findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
      openRepo.mockResolvedValue(true);
      expect(await resumeTaskConversation({ id: "a", task_title: "Fix" }, "background", A_PROMPT)).toEqual({ outcome: "started" });
      expect(get(taskTerminalRequests)).toEqual([{
        runId: "a", repoPath: "/work/a", provider: "claude", title: "Fix",
        resume: { sessionId: SESSION, mode: "ask", runId: "a", prompt: A_PROMPT },
      }]);
    });

    it("sends no prompt key at all when there is none", async () => {
      findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
      openRepo.mockResolvedValue(true);
      await resumeTaskConversation({ id: "a", task_title: "Fix" });
      expect(get(taskTerminalRequests)[0].resume).toEqual({ sessionId: SESSION, mode: "ask", runId: "a" });
    });

    it("refuses a prompt the agent launcher would refuse, before looking for the conversation", async () => {
      for (const bad of ["", "   ", "has\0nul", "x".repeat(16001)]) {
        const outcome = await resumeTaskConversation({ id: "a", task_title: "Fix" }, "background", bad);
        expect(outcome.outcome, JSON.stringify(bad.slice(0, 12))).toBe("unavailable");
      }
      expect(findConversation).not.toHaveBeenCalled();
      expect(get(taskTerminalRequests)).toEqual([]);
    });

    it("will not drop the prompt into a conversation that is already running or already waiting to open", async () => {
      liveSession({ key: "resumed", continuesRunId: "a" });
      const live = await resumeTaskConversation({ id: "a", task_title: "Fix" }, "show", A_PROMPT);
      expect(live).toEqual({ outcome: "unavailable", reason: expect.stringContaining("already running") });
      expect(focusTerminalSession).not.toHaveBeenCalled();
      expect(findConversation).not.toHaveBeenCalled();
    });

    it("will not queue a second prompted resume behind one that is waiting", async () => {
      findConversation.mockResolvedValue({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
      openRepo.mockResolvedValue(false);
      await resumeTaskConversation({ id: "a", task_title: "Fix" }, "background");
      const second = await resumeTaskConversation({ id: "a", task_title: "Fix" }, "background", A_PROMPT);
      expect(second.outcome).toBe("unavailable");
      expect(get(taskTerminalRequests)).toHaveLength(1);
      expect(get(taskTerminalRequests)[0].resume).not.toHaveProperty("prompt");
    });
  });

  it("keeps the terminal waiting, and says for which checkout, when an open is answered without a reason", async () => {
    openRepo.mockResolvedValueOnce(false);
    expect(await startTaskTerminal(run("c", "/work/c"))).toEqual({ kind: "waiting", reason: "checkout", checkout: "/work/c" });
    expect(get(taskTerminalRequests)).toEqual([{ runId: "c", repoPath: "/work/c", provider: "claude", title: "Task c" }]);
  });

  it("keeps each attempt's request when launches overlap", async () => {
    let release: (value: boolean) => void = () => {};
    openRepo.mockImplementationOnce(() => new Promise<boolean>((resolve) => { release = resolve; }));
    openRepo.mockResolvedValueOnce(true);
    const first = startTaskTerminal(run("a", "/work/a"));
    const second = startTaskTerminal(run("b", "/work/b"));
    // Both opens are in flight (each first resolves its checkout root).
    await vi.waitFor(() => expect(openRepo).toHaveBeenCalledTimes(2));
    release(false);
    expect(await first).toEqual({ kind: "waiting", reason: "checkout", checkout: "/work/a" });
    expect(await second).toEqual({ kind: "started" });
    expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["a", "b"]);
  });

  describe("never waits on the host without a bound", () => {
    // The start used to await the root walk, the family lookup and the open
    // with no limit; one host call that never answered held the launch — and
    // the sheet that made it — for good.
    afterEach(() => { vi.useRealTimers(); });
    const never = () => new Promise<never>(() => {});

    it("reports an open that never answers as waiting, and keeps the request", async () => {
      vi.useFakeTimers();
      openRepo.mockImplementationOnce(never);
      const outcome = startTaskTerminal(run("h", "/work/h"));
      await vi.advanceTimersByTimeAsync(ATTEMPT_HOST_STEP_MS);
      expect(await outcome).toEqual({ kind: "waiting", reason: "checkout", checkout: "/work/h" });
      // The checkout opening later still starts it.
      expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["h"]);
    });

    it("opens the checkout itself when its family never answers", async () => {
      vi.useFakeTimers();
      familyOf.mockImplementationOnce(never);
      openRepo.mockResolvedValueOnce(true);
      const outcome = startTaskTerminal(run("f", "/work/f"));
      await vi.advanceTimersByTimeAsync(ATTEMPT_HOST_STEP_MS);
      expect(await outcome).toEqual({ kind: "started" });
      expect(openRepo).toHaveBeenCalledWith("/work/f", expect.anything());
    });

    it("fails, queueing nothing, when the checkout walk never answers", async () => {
      vi.useFakeTimers();
      resolveGitRoot.mockImplementationOnce(never);
      const outcome = startTaskTerminal(run("w", "/work/w"));
      const settled = expect(outcome).rejects.toThrow(/\/work\/w/);
      await vi.advanceTimersByTimeAsync(ATTEMPT_HOST_STEP_MS);
      await settled;
      expect(get(taskTerminalRequests)).toEqual([]);
      expect(openRepo).not.toHaveBeenCalled();
    });

    it("absorbs an open that fails after the bound instead of leaving it unhandled", async () => {
      vi.useFakeTimers();
      let fail: (cause: Error) => void = () => {};
      openRepo.mockImplementationOnce(() => new Promise<boolean>((_, reject) => { fail = reject; }));
      const outcome = startTaskTerminal(run("l", "/work/l"));
      await vi.advanceTimersByTimeAsync(ATTEMPT_HOST_STEP_MS);
      expect(await outcome).toEqual({ kind: "waiting", reason: "checkout", checkout: "/work/l" });
      fail(new Error("late"));
      await vi.advanceTimersByTimeAsync(0);
    });
  });

  it("propagates a failed open rather than reporting a start", async () => {
    openRepo.mockRejectedValueOnce(new Error("trust prompt failed"));
    await expect(startTaskTerminal(run("d", "/work/d"))).rejects.toThrow("trust prompt failed");
    // The request stands: the checkout opening later still starts it.
    expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["d"]);
  });
});

describe("an attempt whose directory is below its checkout's root", () => {
  // `openRepo` opens checkouts; the host refuses a directory with no `.git`
  // of its own. Opening the attempt's subdirectory failed every time, so the
  // launch reported "queued" and waited for a tab that could never open.
  const SUB = "/work/a/packages/web";

  it("opens the checkout that contains it, and queues the terminal for that checkout", async () => {
    resolveGitRoot.mockImplementation(async (path: string) => (path === SUB ? "/work/a" : path));
    openRepo.mockImplementation(async (path: string) => {
      expect(get(taskTerminalRequests)).toEqual([{ runId: "a", repoPath: "/work/a", provider: "claude", title: "Task a", startDir: "packages/web" }]);
      return path === "/work/a";
    });
    expect(await startTaskTerminal(run("a", SUB))).toEqual({ kind: "started" });
    expect(openRepo).toHaveBeenCalledWith("/work/a", { activate: false, deferTrust: true });
  });

  it("shows it the same way", async () => {
    resolveGitRoot.mockImplementation(async (path: string) => (path === SUB ? "/work/a" : path));
    openRepo.mockImplementation(async (path: string, options: { onReady: () => void }) => { if (path === "/work/a") options.onReady(); return path === "/work/a"; });
    expect(await showTaskTerminal(run("a", SUB))).toBe("opened");
  });

  it("resumes a conversation in the subdirectory it ran in, inside the checkout's tab", async () => {
    resolveGitRoot.mockImplementation(async (path: string) => (path === SUB ? "/work/a" : path));
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: SUB, mode: "ask", reason: "saved" });
    openRepo.mockImplementation(async (path: string) => path === "/work/a");
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "started" });
    expect(get(taskTerminalRequests)[0]).toMatchObject({ repoPath: "/work/a", startDir: "packages/web" });
  });

  it("resumes at the root when the host's canonical root spells the recorded checkout through a link", async () => {
    // find_git_root canonicalizes (/tmp -> /private/tmp). The recorded
    // directory naming the same checkout through the link is the root itself,
    // not a reason to refuse the resume.
    resolveGitRoot.mockResolvedValue("/private/tmp/repo");
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/tmp/repo", mode: "ask", reason: "saved" });
    openRepo.mockResolvedValue(true);
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "started" });
    expect(get(taskTerminalRequests)[0]).toMatchObject({ repoPath: "/private/tmp/repo" });
    expect(get(taskTerminalRequests)[0]).not.toHaveProperty("startDir");
  });

  it("says so, and queues nothing, when no checkout contains the directory", async () => {
    resolveGitRoot.mockRejectedValue(new Error("Not a Git repository: /tmp/loose"));
    await expect(startTaskTerminal(run("z", "/tmp/loose"))).rejects.toThrow(/No Git checkout contains \/tmp\/loose/);
    await expect(showTaskTerminal(run("z", "/tmp/loose"))).rejects.toThrow(/No Git checkout contains/);
    expect(openRepo).not.toHaveBeenCalled();
    // Never "queued": nothing would ever open it.
    expect(get(taskTerminalRequests)).toEqual([]);
  });
});

describe("openAttemptCheckout", () => {
  it("opens the attempt's checkout as the active tab, in front, without touching its terminal", async () => {
    resolveGitRoot.mockImplementation(async (path: string) => (path === "/work/a/pkg" ? "/work/a" : path));
    openRepo.mockImplementation(async (_path: string, options: { onReady: () => void }) => { options.onReady(); return true; });
    expect(await openAttemptCheckout({ cwd: "/work/a/pkg" })).toBe(true);
    expect(openRepo).toHaveBeenCalledWith("/work/a", expect.objectContaining({ activate: true }));
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    // Opening a checkout is not starting or showing an agent.
    expect(get(taskTerminalRequests)).toEqual([]);
    expect(setTerminalOpen).not.toHaveBeenCalled();
  });

  it("stays where it is when the checkout cannot be opened, and says why when none holds it", async () => {
    openRepo.mockResolvedValueOnce(false);
    expect(await openAttemptCheckout({ cwd: "/work/a" })).toBe(false);
    expect(setGlobalSurface).not.toHaveBeenCalled();
    resolveGitRoot.mockRejectedValueOnce(new Error("Not a Git repository: /gone"));
    await expect(openAttemptCheckout({ cwd: "/gone" })).rejects.toThrow(/No Git checkout contains \/gone/);
  });
});

describe("showTaskTerminal", () => {
  it("focuses the attempt's running session through the focus owner", async () => {
    liveSession({ key: "tab-1", taskRunId: "a" });
    focusTerminalSession.mockResolvedValueOnce({ ok: true, switchedRepo: true, openedDock: true });
    expect(await showTaskTerminal(run("a", "/work/a"))).toBe("opened");
    expect(focusTerminalSession.mock.calls[0][0]).toMatchObject({ key: "tab-1", taskRunId: "a" });
    expect(openRepo).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)).toEqual([]);
  });

  it("opens the checkout in front when the attempt has no session yet", async () => {
    openRepo.mockImplementation(async (_path: string, options: { onReady: (path: string) => void }) => {
      expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["a"]);
      options.onReady("/work/a");
      return true;
    });
    expect(await showTaskTerminal(run("a", "/work/a"))).toBe("opened");
    expect(focusTerminalSession).not.toHaveBeenCalled();
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(setTerminalOpen).toHaveBeenCalledWith(true);
  });

  it("falls back to the checkout when the session cannot be focused", async () => {
    liveSession({ key: "tab-1", taskRunId: "a" });
    focusTerminalSession.mockResolvedValueOnce({ ok: false, reason: "unavailable" });
    openRepo.mockImplementation(async (_path: string, options: { onReady: () => void }) => { options.onReady(); return true; });
    expect(await showTaskTerminal(run("a", "/work/a"))).toBe("opened");
    expect(openRepo).toHaveBeenCalledTimes(1);
  });

  it("never treats a session adopted after a reload as the attempt's own tab", async () => {
    // Its reveal hands the process to a new tab; focusing it would show nothing.
    liveSession({ key: "detached:term-1", taskRunId: "a" });
    openRepo.mockResolvedValueOnce(true);
    expect(await showTaskTerminal(run("a", "/work/a"))).toBe("queued");
    expect(focusTerminalSession).not.toHaveBeenCalled();
  });

  it("treats an open that reports success without becoming ready as queued", async () => {
    openRepo.mockResolvedValueOnce(true);
    expect(await showTaskTerminal(run("c", "/work/c"))).toBe("queued");
    expect(setTerminalOpen).not.toHaveBeenCalled();
  });

  it("says where the waiting terminal will start", () => {
    expect(queuedTerminalNote("/work/repo/.gitpulse/worktrees/fix-a1b2c3d4")).toMatch(/^Waiting for fix-a1b2c3d4 to open\./);
    expect(queuedTerminalNote("C:\\work\\repo\\")).toMatch(/^Waiting for repo to open\./);
  });
});

describe("resumeTaskConversation", () => {
  it("resumes the saved conversation in the background by default, in the attempt's mode", async () => {
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/work/a/.gitpulse/worktrees/fix-1", mode: "inspect", reason: "saved" });
    openRepo.mockResolvedValueOnce(true);
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "started" });
    expect(openRepo).toHaveBeenCalledWith("/work/a/.gitpulse/worktrees/fix-1", { activate: false, deferTrust: true });
    expect(setGlobalSurface).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)).toEqual([
      { runId: "a", repoPath: "/work/a/.gitpulse/worktrees/fix-1", provider: "claude", title: "Fix", resume: { sessionId: SESSION, mode: "inspect", runId: "a" } },
    ]);
  });

  it("shows the resumed conversation when asked to, focusing one already open", async () => {
    findConversation.mockResolvedValue({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
    openRepo.mockImplementation(async (_path: string, options: { onReady: () => void }) => { options.onReady(); return true; });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" }, "show")).toEqual({ outcome: "opened" });
    expect(setGlobalSurface).toHaveBeenCalledWith("repository");
    liveSession({ key: "tab-2", continuesRunId: "a" });
    focusTerminalSession.mockResolvedValueOnce({ ok: true, switchedRepo: false, openedDock: false });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" }, "show")).toEqual({ outcome: "opened" });
    expect(focusTerminalSession.mock.calls[0][0]).toMatchObject({ key: "tab-2" });
    expect(openRepo).toHaveBeenCalledTimes(1);
  });

  it("opens nothing when there is nothing to resume, and says why", async () => {
    findConversation.mockResolvedValueOnce({ resumable: false, reason: "Claude Code has no saved conversation for this attempt." });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "unavailable", reason: "Claude Code has no saved conversation for this attempt." });
    expect(openRepo).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)).toEqual([]);
  });

  it("resumes an ended Antigravity conversation with its saved provider and initial prompt", async () => {
    findConversation.mockResolvedValueOnce({ resumable: true, provider: "agy", sessionId: SESSION, cwd: "/work/a", mode: "edit", reason: "saved" });
    openRepo.mockResolvedValueOnce(true);
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" }, "background", "Please address CI failure")).toEqual({ outcome: "started" });
    expect(get(taskTerminalRequests)).toEqual([
      { runId: "a", repoPath: "/work/a", provider: "agy", title: "Fix", resume: { sessionId: SESSION, mode: "edit", runId: "a", prompt: "Please address CI failure" } },
    ]);
  });
});

describe("an open the repository store will refuse", () => {
  const full = (paths: string[]) => paths.map((path, index) => ({ id: `t${index}`, path }));

  it("is a failure with the reason when every tab slot is taken, and queues nothing", async () => {
    // Pre-fix this was "queued": a request that waited for a tab the store
    // would refuse to open for as long as the slots stayed full.
    repoState.set({ currentPath: "/work/current", openTabs: full(Array.from({ length: 24 }, (_, i) => `/other/${i}`)) });
    openRepo.mockResolvedValue(false);
    const outcome = await startTaskTerminal(run("a", "/work/a"));
    expect(outcome).toMatchObject({ kind: "failed", checkout: "/work/a" });
    expect(outcome.kind === "failed" && outcome.reason).toMatch(/Too many open repositories \(max 24\)/);
    expect(get(taskTerminalRequests)).toEqual([]);
    expect(openRepo).not.toHaveBeenCalled();
    await expect(showTaskTerminal(run("a", "/work/a"))).rejects.toThrow(/Couldn't open a\. Too many open repositories/);
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: "/work/a", mode: "ask", reason: "saved" });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toMatchObject({ outcome: "unavailable" });
  });

  it("is not refused for capacity when the checkout already has a tab", async () => {
    repoState.set({ currentPath: "/work/current", openTabs: full(["/work/a", ...Array.from({ length: 23 }, (_, i) => `/other/${i}`)]) });
    openRepo.mockResolvedValue(true);
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "started" });
  });
});

describe("a checkout that opened waiting to be trusted", () => {
  it("is what the start waits for, and the trust button asks on its tab", async () => {
    openRepo.mockImplementation(async () => {
      repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: true }] });
      return true;
    });
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a" });
    expect(get(taskTerminalRequests).map((r) => r.runId)).toEqual(["a"]);
    await trustAttemptCheckout({ cwd: "/work/a" });
    // Trust is asked for in place: the repository behind the task sheet stays put.
    expect(trustTab).toHaveBeenCalledWith("tab-a");
    expect(activateTab).not.toHaveBeenCalled();
    // With no tab of its own the checkout is still asked about, by its own path.
    repoState.set({ currentPath: "/work/current", openTabs: [] });
    trustRepo.mockClear();
    await trustAttemptCheckout({ cwd: "/work/a" });
    expect(trustRepo).toHaveBeenCalledWith("/work/a");
  });

  // An inert checkout (Git and read tools only) is open and not blocked, so the
  // blocked-tab grant had nothing to do there: the button asked nothing.
  it("asks through the repository's trust prompt for a tab that is open but not approved", async () => {
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    await trustAttemptCheckout({ cwd: "/work/a" });
    expect(trustRepo).toHaveBeenCalledWith("/work/a");
    expect(trustTab).not.toHaveBeenCalled();
  });

  it("shows the same answer when the reader asks to see the terminal", async () => {
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: true }] });
    openRepo.mockResolvedValue(true);
    expect(await showAttemptTerminal(run("a", "/work/a"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a" });
  });
});

// An inert checkout is admitted, so its tab is not blocked, but a terminal in it
// is refused by the backend (an agent runs the repository's own code). The
// attempt's start used to queue it anyway: the dock hosted it, the spawn was
// refused with a bare code and message, and the row showed the raw sentence.
describe("a checkout that is admitted but not approved (inert)", () => {
  it("waits as 'Needs trust' and no panel may take its request", async () => {
    const { requestFor } = await import("../terminal/taskLaunches");
    trustScope.mockReturnValue("inert");
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    openRepo.mockResolvedValue(true);
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a" });
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "a", trustPending: true }]);
    expect(requestFor(get(taskTerminalRequests), "/work/a", { caseInsensitive: false })).toBeUndefined();
  });

  it("is the same answer when the reader asks to see the terminal", async () => {
    trustScope.mockReturnValue("inert");
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    openRepo.mockResolvedValue(true);
    expect(await showAttemptTerminal(run("a", "/work/a"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a" });
  });

  it("waits for a worktree hosted by another open checkout of an approved repository's inert sibling too", async () => {
    trustScope.mockImplementation((path) => (path === "/work/a/.wt/x" ? "inert" : "repository"));
    repoState.set({ currentPath: "/work/a", openTabs: [{ id: "main", path: "/work/a", family: "/work/a/.git", familyRoot: "/work/a" }] });
    familyOf.mockResolvedValue("/work/a/.git");
    resolveGitRoot.mockImplementation(async (path: string) => path);
    expect(await startTaskTerminal(run("w", "/work/a/.wt/x"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a/.wt/x" });
    expect(openRepo).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "w", trustPending: true }]);
  });

  it("treats a read that failed as not approved, never as approved", async () => {
    invokeIpc.mockRejectedValueOnce(new Error("boom"));
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    openRepo.mockResolvedValue(true);
    expect(await startTaskTerminal(run("a", "/work/a"))).toEqual({ kind: "waiting", reason: "trust", checkout: "/work/a" });
  });

  it("starts once the grant is confirmed, and not when the prompt was declined", async () => {
    trustScope.mockReturnValue("inert");
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    openRepo.mockResolvedValue(true);
    await startTaskTerminal(run("a", "/work/a"));
    // Declined: still inert, the request keeps waiting.
    await trustAttemptCheckout({ cwd: "/work/a" });
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "a", trustPending: true }]);
    // Granted: the approval now covers the checkout.
    trustScope.mockReturnValue("repository");
    await trustAttemptCheckout({ cwd: "/work/a" });
    expect(get(taskTerminalRequests)[0]).not.toHaveProperty("trustPending");
  });
});

// A worktree hosted by another open checkout has no tab of its own, and its
// approval can be missing while the host's is complete. The wait that follows
// must have a way out: the button asks about the worktree itself, and a grant
// made anywhere lifts it.
describe("a worktree hosted by another checkout that is not approved", () => {
  const WT = "/work/a/.wt/x";
  const HOST = { id: "main", path: "/work/a", family: "/work/a/.git", familyRoot: "/work/a" };
  const arrange = () => {
    trustScope.mockImplementation((path) => (path === WT ? "inert" : "repository"));
    repoState.set({ currentPath: "/work/a", openTabs: [HOST] });
    familyOf.mockResolvedValue("/work/a/.git");
  };
  const opts = { caseInsensitive: false };

  it("is asked about by the Trust button on the worktree itself, and the wait lifts after the grant", async () => {
    const { requestFor } = await import("../terminal/taskLaunches");
    arrange();
    expect(await startTaskTerminal(run("w", WT))).toEqual({ kind: "waiting", reason: "trust", checkout: WT });
    trustRepo.mockImplementation(async (path: string) => {
      trustScope.mockImplementation(() => "repository");
      return path;
    });
    await trustAttemptCheckout({ cwd: WT });
    expect(trustRepo).toHaveBeenCalledWith(WT);
    expect(trustTab).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)[0]).not.toHaveProperty("trustPending");
    expect(requestFor(get(taskTerminalRequests), "/work/a", opts, [HOST])?.runId).toBe("w");
  });

  it("stays waiting when the prompt is declined", async () => {
    arrange();
    await startTaskTerminal(run("w", WT));
    trustRepo.mockResolvedValue(null);
    await trustAttemptCheckout({ cwd: WT });
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "w", trustPending: true }]);
  });

  it("is served once a grant made anywhere else is announced", async () => {
    const { announceTrustGranted } = await import("../repos/trustExtension");
    arrange();
    await startTaskTerminal(run("w", WT));
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "w", trustPending: true }]);
    trustScope.mockImplementation(() => "repository");
    announceTrustGranted(WT);
    await vi.waitFor(() => expect(get(taskTerminalRequests)[0]).not.toHaveProperty("trustPending"));
  });

  it("keeps waiting for a grant that did not cover it", async () => {
    const { announceTrustGranted } = await import("../repos/trustExtension");
    arrange();
    await startTaskTerminal(run("w", WT));
    announceTrustGranted("/somewhere/else");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "w", trustPending: true }]);
  });

  it("Show terminal after a grant made elsewhere queues it as servable, not still waiting", async () => {
    const { requestFor } = await import("../terminal/taskLaunches");
    arrange();
    await startTaskTerminal(run("w", WT));
    trustScope.mockImplementation(() => "repository");
    openRepo.mockResolvedValue(true);
    const outcome = await showAttemptTerminal(run("w", WT));
    expect(outcome).not.toMatchObject({ kind: "waiting", reason: "trust" });
    expect(get(taskTerminalRequests)).toHaveLength(1);
    expect(get(taskTerminalRequests)[0]).not.toHaveProperty("trustPending");
    expect(requestFor(get(taskTerminalRequests), "/work/a", opts, [HOST])?.runId).toBe("w");
  });

  it("Show terminal while unapproved does not claim the checkout opened, and says how to resolve it", async () => {
    const { attemptStartNote } = await import("./taskTerminal");
    arrange();
    openRepo.mockResolvedValue(true);
    const outcome = await showAttemptTerminal(run("w", WT));
    expect(outcome).toEqual({ kind: "waiting", reason: "trust", checkout: WT });
    expect(attemptStartNote(outcome)).not.toMatch(/opened without asking/);
    expect(attemptStartNote(outcome)).toMatch(/Trust checkout/);
  });
});

describe("an own-tab checkout trusted from somewhere other than the Trust button", () => {
  it("stops saying Needs trust once the grant is announced", async () => {
    const { announceTrustGranted } = await import("../repos/trustExtension");
    trustScope.mockReturnValue("inert");
    repoState.set({ currentPath: "/work/current", openTabs: [{ id: "tab-a", path: "/work/a", trustRequired: false }] });
    openRepo.mockResolvedValue(true);
    await startTaskTerminal(run("a", "/work/a"));
    expect(get(taskTerminalRequests)).toMatchObject([{ runId: "a", trustPending: true }]);
    trustScope.mockReturnValue("repository");
    announceTrustGranted("/work/a");
    await vi.waitFor(() => expect(get(taskTerminalRequests)[0]).not.toHaveProperty("trustPending"));
  });
});

describe("an agent in a worktree of a repository that is already open", () => {
  // Every launch into a fresh worktree used to open that worktree as a
  // repository tab. Those share the reader's own bound (24), so about ten
  // agents in, every further launch failed with "Too many open repositories"
  // while the run and session limits stood mostly unused.
  const FAMILY = "/work/a/.git";
  const wt = (name: string) => `/work/a/.gitpulse/worktrees/${name}`;
  const fullStrip = () => [
    { id: "main", path: "/work/a", family: FAMILY, familyRoot: "/work/a" },
    ...Array.from({ length: 23 }, (_, i) => ({ id: `o${i}`, path: `/other/${i}`, family: `/other/${i}/.git`, familyRoot: `/other/${i}` })),
  ];

  it("starts in that repository's tab without opening one, even with every tab slot taken", async () => {
    repoState.set({ currentPath: "/work/a", openTabs: fullStrip() });
    familyOf.mockResolvedValue(FAMILY);
    for (let i = 0; i < 30; i += 1) {
      expect(await startTaskTerminal(run(`r${i}`, wt(`w${i}`)))).toEqual({ kind: "started" });
    }
    expect(openRepo).not.toHaveBeenCalled();
    const queued = get(taskTerminalRequests);
    expect(queued).toHaveLength(30);
    expect(queued[0]).toEqual({ runId: "r0", repoPath: wt("w0"), provider: "claude", title: "Task r0", family: FAMILY });
  });

  it("shows it in that repository's tab, never the worktree's", async () => {
    repoState.set({ currentPath: "/other/1", openTabs: fullStrip() });
    familyOf.mockResolvedValue(FAMILY);
    openRepo.mockImplementation(async (_path: string, options: { onReady: () => void }) => { options.onReady(); return true; });
    expect(await showAttemptTerminal(run("a", wt("w")))).toEqual({ kind: "opened" });
    expect(openRepo).toHaveBeenCalledTimes(1);
    expect(openRepo.mock.calls[0][0]).toBe("/work/a");
    expect(setTerminalOpen).toHaveBeenCalledWith(true);
  });

  it("resumes a conversation there too, carrying the worktree it ran in", async () => {
    repoState.set({ currentPath: "/work/a", openTabs: fullStrip() });
    familyOf.mockResolvedValue(FAMILY);
    findConversation.mockResolvedValueOnce({ resumable: true, sessionId: SESSION, cwd: wt("w"), mode: "edit", reason: "saved" });
    expect(await resumeTaskConversation({ id: "a", task_title: "Fix" })).toEqual({ outcome: "started" });
    expect(openRepo).not.toHaveBeenCalled();
    expect(get(taskTerminalRequests)[0]).toMatchObject({ repoPath: wt("w"), family: FAMILY, resume: { sessionId: SESSION } });
  });

  it("opens the worktree as before when no checkout of its repository is open, or its family is unknown", async () => {
    repoState.set({ currentPath: "/other/1", openTabs: [{ id: "o1", path: "/other/1", family: "/other/1/.git", familyRoot: "/other/1" }] });
    familyOf.mockResolvedValue(FAMILY);
    openRepo.mockResolvedValue(true);
    expect(await startTaskTerminal(run("a", wt("w")))).toEqual({ kind: "started" });
    expect(openRepo).toHaveBeenCalledWith(wt("w"), { activate: false, deferTrust: true });
    expect(get(taskTerminalRequests)[0]).not.toHaveProperty("family");

    openRepo.mockClear();
    repoState.set({ currentPath: "/work/a", openTabs: [{ id: "main", path: "/work/a", family: FAMILY, familyRoot: "/work/a" }] });
    familyOf.mockResolvedValue(null);
    expect(await startTaskTerminal(run("b", wt("v")))).toEqual({ kind: "started" });
    expect(openRepo).toHaveBeenCalledWith(wt("v"), { activate: false, deferTrust: true });
  });

  it("is not hosted by a sibling the reader has not trusted, or one deleted from disk", async () => {
    repoState.set({ currentPath: "/work/a", openTabs: [
      { id: "main", path: "/work/a", family: FAMILY, familyRoot: "/work/a", trustRequired: true },
      { id: "gone", path: wt("old"), family: FAMILY, familyRoot: "/work/a", missing: true },
    ] });
    familyOf.mockResolvedValue(FAMILY);
    openRepo.mockResolvedValue(true);
    await startTaskTerminal(run("a", wt("w")));
    expect(openRepo).toHaveBeenCalledWith(wt("w"), { activate: false, deferTrust: true });
  });

  it("asks nothing about the family when the worktree's own tab is open", async () => {
    repoState.set({ currentPath: "/work/a", openTabs: [{ id: "w", path: wt("w"), family: FAMILY, familyRoot: "/work/a" }] });
    openRepo.mockResolvedValue(true);
    await startTaskTerminal(run("a", wt("w")));
    expect(familyOf).not.toHaveBeenCalled();
  });
});

describe("startPreparedAttempt for mavi runs", () => {
  it("starts a local Mavi thread, persists mavi_thread_key, and toasts with Open in Mavi", async () => {
    const createMaviThread = vi.fn().mockResolvedValue("local:mavi-thread-42");
    const maviRun = {
      ...run("run-mavi", "/work/a.wt-fix"),
      revision: 1,
      updated_at: 1000,
      task_id: "task-1",
      kind: "mavi" as const,
      source_revision: 3,
      repository_id: "repo-1",
      permission_mode: "ask" as const,
      state: "prepared" as const,
      created_at: 1000,
      expires_at: 2000,
      session_id: null,
      exit_code: null,
      reason: "",
      outcome_uncertain: false,
      worktree_path: "/work/a.wt-fix",
      branch_name: "feat/fix",
      start_point: "release/2.4",
    };
    const boundRun = { ...maviRun, state: "running" as const, mavi_thread_key: "local:mavi-thread-42" };
    const bindMaviThread = vi.fn().mockResolvedValue(boundRun);
    const getTaskBriefMarkdown = vi.fn().mockResolvedValue("# Task brief\nFix auth");
    const showMavi = vi.fn().mockResolvedValue(undefined);
    const toastSuccess = vi.fn().mockReturnValue("t-1");
    const remember = vi.fn();

    const result = await startPreparedAttempt(
      maviRun,
      { remember: { provider: "claude", kind: "mavi", permission: "bypass" } },
      {
        startTerminal: vi.fn(),
        launchManaged: vi.fn(),
        createMaviThread,
        bindMaviThread,
        getTaskBriefMarkdown,
        showMavi,
        remember,
        show: vi.fn(),
        toast: { info: vi.fn(), success: toastSuccess, error: vi.fn(), dismiss: vi.fn() },
        now: () => 1234,
        setTimer: vi.fn() as never,
        clearTimer: vi.fn(),
      },
    );

    expect(result).toEqual({ ok: true, run: boundRun });
    // Bypass is never remembered
    expect(remember).toHaveBeenCalledWith({ provider: "claude", kind: "mavi", permission: "ask" });
    expect(getTaskBriefMarkdown).toHaveBeenCalledWith(maviRun.task_id, 3);
    expect(createMaviThread).toHaveBeenCalledWith(
      expect.objectContaining({
        repoPath: "/work/a.wt-fix",
        firstMessage: "# Task brief\nFix auth",
      }),
    );
    expect(bindMaviThread).toHaveBeenCalledWith("run-mavi", "local:mavi-thread-42");
    expect(toastSuccess).toHaveBeenCalledWith(
      "Mavi thread started.",
      expect.objectContaining({ label: "Open in Mavi" }),
    );
    const openAction = toastSuccess.mock.calls[0][1];
    openAction.onClick();
    expect(showMavi).toHaveBeenCalledWith("local:mavi-thread-42");
  });
});

describe("startPreparedAttempt with remoteRunner", () => {
  it("invokes startRemote with the prepared attempt and opens the resulting terminal tab", async () => {
    const started = {
      session: {
        id: "rs-1",
        runner_id: "r-dev",
        runner_label: "Dev Box",
        repo_path: "/work/a",
        launcher: "claude",
        mode: "ask",
        created_at: "2026-01-01T00:00:00Z",
        head: "abc123",
        state: "active" as const,
        liveness: "live",
        brought_back: false,
        ungated: false,
        run_id: "run-remote-1",
      },
      terminal: { id: "pty-remote-1", shell: "ssh", cwd: "/work/a" },
    };
    const startRemote = vi.fn().mockResolvedValue(started);
    const openRemoteTab = vi.fn().mockResolvedValue(undefined);
    const toast = {
      info: vi.fn(() => "t-1"),
      success: vi.fn(() => "t-2"),
      error: vi.fn(() => "t-3"),
      dismiss: vi.fn(),
    };
    const taskRun = {
      id: "run-remote-1",
      kind: "external_terminal" as const,
      revision: 1,
      updated_at: 1,
      task_id: "task-1",
      source_revision: 2,
      task_title: "Ship remote runner",
      repository_id: "repo-1",
      provider: "claude" as const,
      permission_mode: "ask" as const,
      state: "prepared" as const,
      cwd: "/work/a",
      created_at: 1,
      expires_at: 9_999_999_999,
      session_id: null,
      exit_code: null,
      reason: "",
      outcome_uncertain: false,
    };

    const result = await startPreparedAttempt(
      taskRun,
      { remoteRunner: { runnerId: "r-dev", label: "Dev Box" } },
      {
        startTerminal: vi.fn(),
        startRemote,
        openRemoteTab,
        launchManaged: vi.fn(),
        remember: vi.fn(),
        show: vi.fn(),
        toast,
        now: () => 1000,
        setTimer: vi.fn() as never,
        clearTimer: vi.fn() as never,
      },
    );

    expect(result).toEqual({ ok: true, run: taskRun });
    expect(startRemote).toHaveBeenCalledWith(taskRun, { runnerId: "r-dev", label: "Dev Box" });
    expect(openRemoteTab).toHaveBeenCalledWith(started, taskRun);
    expect(toast.dismiss).toHaveBeenCalledWith("t-1");
    expect(toast.success).toHaveBeenCalledWith("Remote Claude Code started on Dev Box.");
  });

  it("records a failed attempt notice and error toast when remote start fails", async () => {
    const startRemote = vi.fn().mockRejectedValue(new Error("[runner_unreachable] Host unreachable"));
    const openRemoteTab = vi.fn();
    const toast = {
      info: vi.fn(() => "t-1"),
      success: vi.fn(() => "t-2"),
      error: vi.fn(() => "t-3"),
      dismiss: vi.fn(),
    };
    const taskRun = {
      id: "run-remote-fail",
      kind: "external_terminal" as const,
      revision: 1,
      updated_at: 1,
      task_id: "task-1",
      source_revision: 2,
      task_title: "Ship remote runner",
      repository_id: "repo-1",
      provider: "claude" as const,
      permission_mode: "ask" as const,
      state: "prepared" as const,
      cwd: "/work/a",
      created_at: 1,
      expires_at: 9_999_999_999,
      session_id: null,
      exit_code: null,
      reason: "",
      outcome_uncertain: false,
    };

    const result = await startPreparedAttempt(
      taskRun,
      { remoteRunner: { runnerId: "r-dev", label: "Dev Box" } },
      {
        startTerminal: vi.fn(),
        startRemote,
        openRemoteTab,
        launchManaged: vi.fn(),
        remember: vi.fn(),
        show: vi.fn(),
        toast,
        now: () => 1000,
        setTimer: vi.fn() as never,
        clearTimer: vi.fn() as never,
      },
    );

    expect(result.ok).toBe(false);
    expect(openRemoteTab).not.toHaveBeenCalled();
    expect(toast.dismiss).toHaveBeenCalledWith("t-1");
    expect(toast.error).toHaveBeenCalledWith(expect.stringContaining("Host unreachable"));
  });
});
