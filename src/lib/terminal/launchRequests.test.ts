// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { runnerSessionIdFor } from "./runnerSessions";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { claimedFileOpen, createTerminalLaunchRequests, TERMINAL_NOT_TRUSTED, agentPromptArgs, parseAgentKickoffRequest, resumeArgs, PROMPT_LAUNCHERS, TERMINAL_SESSION_CANCELED } from "./launchRequests";
import { TERMINAL_SESSION_PENDING } from "./sessionMessages";
import { keepFileTabFor, openFileTab, setTabFile } from "./tabs";
import { PROVIDER_LABELS } from "../workbench/taskHandoff";

afterEach(() => vi.useRealTimers());

describe("resumeArgs", () => {
  const ID = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";

  it("returns empty prompt args with no prompt, leaving --resume / --conversation to the Rust owner", () => {
    expect(resumeArgs(ID)).toEqual([]);
    expect(resumeArgs(ID, undefined, "agy")).toEqual([]);
    expect(resumeArgs("__agy_continue__", undefined, "agy")).toEqual([]);
  });

  it("puts the prompt after `--` for Claude Code and `--prompt-interactive` for Antigravity, so no flag or shell word in it is read as one", () => {
    // Prompt delivery only; typed `resume: { session_id, fork }` carries the
    // conversation id so the Rust backend owns `--resume` / `--conversation`.
    for (const text of ["fix it", "--settings {}", "-p", "$(touch /tmp/x) `id` ; rm -rf ~", "multi\nline\ttext ✓"]) {
      expect(resumeArgs(ID, text)).toEqual(["--", text]);
      expect(resumeArgs(ID, text, "agy")).toEqual(["--prompt-interactive", text]);
    }
  });

  it("refuses what the initial-prompt path refuses, and a session id that is not one", () => {
    for (const bad of ["", "  \n", "a\0b", "x".repeat(16001)]) expect(() => resumeArgs(ID, bad)).toThrow();
    for (const id of ["", "../etc", "6f1c2a7e", `${ID}x`]) expect(() => resumeArgs(id, "hi")).toThrow();
    expect(() => resumeArgs("__agy_continue__", "hi", "claude")).toThrow();
    expect(() => resumeArgs("--settings")).toThrow();
  });
});

describe("terminal agent launch requests", () => {
  it("delivers once to the requested repository and acknowledges tab creation", async () => {
    const requests = createTerminalLaunchRequests();
    const launched = requests.request("/a", "codex", "Generate coverage");
    expect(requests.take("/b")).toBeNull();
    expect(get(requests)?.repoPath).toBe("/a");
    const request = requests.take("/a");
    expect(request?.prompt).toBe("Generate coverage");
    expect(requests.take("/a")).toBeNull();
    request?.complete();
    await expect(launched).resolves.toBeUndefined();
    expect(get(requests)).toBeNull();
  });

  it("delivers to the panel whose checkout is the same one spelled differently", async () => {
    // Panels are bound to their tab's path; the palette asks with whatever
    // path it holds. One checkout spelled two ways must still be one.
    const requests = createTerminalLaunchRequests();
    const launched = requests.request("/Work/App/", "claude", "Look");
    expect(requests.take("/work/app", { caseInsensitive: false })).toBeNull();
    const request = requests.take("/work/app", { caseInsensitive: true });
    expect(request?.prompt).toBe("Look");
    request?.complete();
    await expect(launched).resolves.toBeUndefined();
  });

  it("carries a promptless launch for every launcher, so one channel serves 'new shell' too", async () => {
    // Widened rather than duplicated: adding a fourth request store beside
    // this one would mean a second copy of claim, capacity refusal and the
    // lazily-mounted-panel handoff.
    for (const kind of ["shell", "claude", "manvi", "codex"] as const) {
      const requests = createTerminalLaunchRequests();
      const launched = requests.request("/a", kind);
      const request = requests.take("/a");
      expect(request?.launcher).toBe(kind);
      expect(request?.prompt).toBeUndefined();
      request?.complete();
      await expect(launched).resolves.toBeUndefined();
    }
  });

  it("still refuses a prompt for a launcher that cannot take one", async () => {
    const requests = createTerminalLaunchRequests();
    // Validated at the boundary, before any panel is asked to open a tab.
    const refused = await requests
      .request("/a", "shell", "do the thing")
      .then(() => null, (error: unknown) => error as Error);
    expect(refused?.message).toContain("Initial prompts require");
    // Derived, not transcribed. The refusal hand-lists the prompt-capable
    // launchers beside PROMPT_LAUNCHERS itself, so the two drift apart
    // silently: adding Grok and Antigravity left this test asserting a
    // sentence naming only two of the four. Asserting that every launcher in
    // the list is named makes the next addition fail here instead.
    for (const launcher of PROMPT_LAUNCHERS) {
      expect(refused?.message).toContain(PROVIDER_LABELS[launcher]);
    }
    expect(get(requests)).toBeNull();
    expect(requests.take("/a")).toBeNull();
  });

  it("refuses a launch with no repository", async () => {
    const requests = createTerminalLaunchRequests();
    await expect(requests.request("   ", "shell")).rejects.toThrow("Open a repository");
    expect(get(requests)).toBeNull();
  });

  it("rejects duplicate pending launches and reports capacity refusal", async () => {
    const requests = createTerminalLaunchRequests();
    const launched = requests.request("/a", "claude", "Generate coverage");
    await expect(requests.request("/a", "codex", "Another")).rejects.toThrow(TERMINAL_SESSION_PENDING);
    requests.take("/a")?.complete("All terminal sessions are in use");
    await expect(launched).rejects.toThrow("All terminal sessions");
  });

  it("expires undelivered requests without launching later", async () => {
    vi.useFakeTimers();
    const requests = createTerminalLaunchRequests();
    const launched = requests.request("/a", "codex", "Generate coverage");
    const result = expect(launched).rejects.toThrow("did not open");
    await vi.advanceTimersByTimeAsync(10000);
    await result;
    expect(requests.take("/a")).toBeNull();
  });

  it("cancels when the source page leaves before a terminal accepts", async () => {
    const requests = createTerminalLaunchRequests();
    const controller = new AbortController();
    const launched = requests.request("/a", "codex", "Generate coverage", controller.signal);
    controller.abort();
    await expect(launched).rejects.toThrow(TERMINAL_SESSION_CANCELED);
    expect(requests.take("/a")).toBeNull();
  });

  it("passes hostile text as one literal CLI argument, with no shell or permission flags", () => {
    const prompt = "--bad\n$(touch /tmp/nope); `anything` \"quoted\" 世界";
    expect(agentPromptArgs("codex", prompt)).toEqual(["--", prompt]);
    expect(agentPromptArgs("claude", prompt)).toEqual(["--", prompt]);
    expect(agentPromptArgs("grok", prompt)).toEqual(["--", prompt]);
    expect(agentPromptArgs("agy", prompt)).toEqual(["--prompt-interactive", prompt]);
    expect(agentPromptArgs("shell")).toBeNull();
    expect(() => agentPromptArgs("shell", prompt)).toThrow("Claude Code, Codex, Grok, or Antigravity");
    expect(() => agentPromptArgs("manvi", prompt)).toThrow("Claude Code, Codex, Grok, or Antigravity");
  });

  it("refuses empty, NUL and oversized inputs before publishing a request", async () => {
    const requests = createTerminalLaunchRequests();
    for (const prompt of [" ", "a\0b", "界".repeat(6000)]) {
      await expect(requests.request("/a", "codex", prompt)).rejects.toThrow();
      expect(get(requests)).toBeNull();
    }
    await expect(requests.request("", "claude", "Generate")).rejects.toThrow("repository");
  });
});

it("retains the exact agent tab across page changes, updates its status, and forgets closed tabs", () => {
  const requests = createTerminalLaunchRequests();
  const revealA = vi.fn(), revealB = vi.fn();
  requests.remember({ id: "a", repoPath: "/a", launcher: "codex", status: "starting", reveal: revealA });
  requests.remember({ id: "b", repoPath: "/b", launcher: "claude", status: "starting", reveal: revealB });
  requests.update("a", "exited");
  const session = get(requests.sessions).find(row => row.repoPath === "/a");
  expect(session?.status).toBe("exited");
  session?.reveal();
  expect(revealA).toHaveBeenCalledTimes(1);
  expect(revealB).not.toHaveBeenCalled();
  requests.forget("a");
  expect(get(requests.sessions).map(row => row.id)).toEqual(["b"]);
  for (let i = 0; i < 30; i++) requests.remember({ id: `c${i}`, repoPath: "/c", launcher: "codex", status: "starting", reveal: revealA });
  expect(get(requests.sessions)).toHaveLength(16);
});

it("enqueues repository-contained file split requests and rejects traversal paths", async () => {
  const requests = createTerminalLaunchRequests();
  await expect(requests.requestFile("/repo", "../secret.txt")).rejects.toThrow("repository-relative");
  const pending = requests.requestFile("/repo", "./src/lib/tabs.ts", 25, 3);
  const claimed = requests.take("/repo");
  expect(claimed).toMatchObject({ launcher: "file", filePath: "src/lib/tabs.ts", line: 25, column: 3 });
  expect(claimed?.fileKeep).toBeUndefined();
  claimed?.complete();
  await expect(pending).resolves.toBeUndefined();
});

it("carries a double-click's keep on a file request", async () => {
  const requests = createTerminalLaunchRequests();
  const pending = requests.requestFile("/repo", "src/a.ts", null, null, undefined, { mode: "tab", keep: true });
  const claimed = requests.take("/repo");
  expect(claimed).toMatchObject({ launcher: "file", filePath: "src/a.ts", fileOpenMode: "tab", fileKeep: true });
  claimed?.complete();
  await expect(pending).resolves.toBeUndefined();
});

describe("claimedFileOpen: which checkout a sidebar file request opens and keeps in", () => {
  // The sidebar names a repository, and the panel claims it by checkout
  // identity (`take`), so the file belongs to the panel's own checkout. The
  // active tab may be an agent hosted in another checkout of the repository
  // (`TerminalTab.checkout`); the file must not follow it there.
  const panelSource = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalPanel.svelte"),
    "utf8",
  );
  const request = (extra: Record<string, unknown>) =>
    ({ launcher: "file", filePath: "src/a.ts", line: 3, column: null, ...extra }) as Parameters<typeof claimedFileOpen>[0];

  const agentCheckout = "/repo/.claude/worktrees/agent";

  it("a visible file pane in an agent's checkout is repointed into the panel's own", () => {
    // `openFileTabFor` repoints any visible unkept file pane, whatever its
    // checkout, through `setTabFile`, which reads an absent checkout as "keep
    // the pane's". The plan's value must therefore be one `setTabFile` applies.
    const opened = openFileTab({ tabs: [], activeId: null }, { filePath: "src/old.ts", checkout: agentCheckout });
    expect(opened.id).not.toBeNull();
    for (const fileOpenMode of ["tab", "split"]) {
      const plan = claimedFileOpen(request({ fileOpenMode }))!;
      const repointed = setTabFile(opened.state, opened.id!, plan.filePath, plan.line, plan.column, { checkout: plan.checkout });
      expect(repointed.tabs[0]).toMatchObject({ filePath: "src/a.ts" });
      expect(repointed.tabs[0].checkout).toBeUndefined();
    }
  });

  it("a double-click keeps the panel's own pane, not the same file open in an agent's checkout", () => {
    const own = openFileTab({ tabs: [], activeId: null }, { filePath: "src/a.ts", reuseExisting: false });
    const both = openFileTab(own.state, { filePath: "src/a.ts", checkout: agentCheckout, reuseExisting: false });
    const plan = claimedFileOpen(request({ fileOpenMode: "split", fileKeep: true }))!;
    expect(plan.keep).toBe(true);
    const kept = keepFileTabFor(both.state, plan.filePath, plan.checkout);
    expect(kept.id).toBe(own.id);
    expect(kept.state.tabs.map((tab) => tab.kept === true)).toEqual([true, false]);
  });

  it("the panel's claim path takes the checkout from the plan, never from the active tab", () => {
    // The claim is a Svelte `$effect`, which vitest does not run, so the
    // wiring is pinned in the source: the active tab was where a tab-mode open
    // and a keep read their checkout before.
    const claimStart = panelSource.indexOf("const claimed = terminalLaunchRequests.take(here, pathOpts);");
    expect(claimStart).toBeGreaterThan(-1);
    const effect = panelSource.slice(claimStart, panelSource.indexOf("const createdId = newTab(", claimStart));
    expect(effect).toContain("claimedFileOpen(claimed)");
    expect(effect).not.toContain("activeTab");
    const tabOpener = panelSource.slice(
      panelSource.indexOf("function openFileTabFor("),
      panelSource.indexOf("function toggleExplorerSidebar()"),
    );
    expect(tabOpener).not.toContain("activeTab?.checkout");
  });

  it("carries the mode, the reveal position and the focus default of each mode", () => {
    expect(claimedFileOpen(request({ fileOpenMode: "tab" }))).toMatchObject({ mode: "tab", filePath: "src/a.ts", line: 3, column: null, focus: true, keep: false });
    expect(claimedFileOpen(request({}))).toMatchObject({ mode: "split", focus: false });
    expect(claimedFileOpen(request({ fileOpenMode: "split", fileFocus: true }))).toMatchObject({ focus: true });
    expect(claimedFileOpen(request({ fileOpenMode: "tab", fileFocus: false }))).toMatchObject({ focus: false });
  });

  it("is null for a request that is no file open", () => {
    expect(claimedFileOpen({ launcher: "shell" })).toBeNull();
    expect(claimedFileOpen({ launcher: "file" })).toBeNull();
  });
});

it("validates fork resume options fail-closed and delivers resume and custom name on take", async () => {
  const requests = createTerminalLaunchRequests();
  const ID = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";
  await expect(
    requests.request("/repo", "agy", undefined, undefined, { resume: { sessionId: ID, mode: "edit", fork: true } }),
  ).rejects.toThrow("Claude Code");
  await expect(
    requests.request("/repo", "claude", undefined, undefined, { resume: { sessionId: "__agy_continue__", mode: null, fork: true } }),
  ).rejects.toThrow("Claude Code");
  await expect(
    requests.request("/repo", "codex", undefined, undefined, { resume: { sessionId: ID, mode: null, fork: true } }),
  ).rejects.toThrow("Claude Code");
  for (const [launcher, sessionId] of [["grok", ID], ["codex", "__agy_continue__"]] as const) {
    await expect(
      requests.request("/repo", launcher, undefined, undefined, { resume: { sessionId, mode: null, fork: false } }),
    ).rejects.toThrow("Claude Code, Codex or Antigravity");
  }
  const codex = requests.request("/repo-codex", "codex", undefined, undefined, { resume: { sessionId: ID, mode: "edit", fork: false } });
  const claimedCodex = requests.take("/repo-codex");
  expect(claimedCodex).toMatchObject({ launcher: "codex", resume: { sessionId: ID, mode: "edit", fork: false } });
  claimedCodex?.complete();
  await expect(codex).resolves.toBeUndefined();

  const pending = requests.request("/repo-fork", "claude", undefined, undefined, {
    resume: { sessionId: ID, mode: "edit", fork: true },
    name: "  lane-1 (forked)  ",
  });
  const claimed = requests.take("/repo-fork");
  expect(claimed).toMatchObject({
    repoPath: "/repo-fork",
    launcher: "claude",
    resume: { sessionId: ID, mode: "edit", fork: true },
    name: "lane-1 (forked)",
  });
  claimed?.complete();
  await expect(pending).resolves.toBeUndefined();
});

it("carries a commit purpose to the panel and leaves an ordinary launch without one", async () => {
  const requests = createTerminalLaunchRequests();
  const commit = requests.request("/repo", "claude", "Commit", undefined, { purpose: "commit" });
  const claimed = requests.take("/repo");
  expect(claimed?.purpose).toBe("commit");
  claimed?.complete();
  await commit;

  const plain = requests.request("/repo", "claude", "Hello");
  const plainClaimed = requests.take("/repo");
  expect(plainClaimed).not.toBeNull();
  expect("purpose" in (plainClaimed ?? {})).toBe(false);
  plainClaimed?.complete();
  await plain;
});

describe("parseAgentKickoffRequest", () => {
  it("preserves branch and worktree_path so terminal kickoffs open in the isolated worktree", () => {
    const parsed = parseAgentKickoffRequest({
      repo: "/repo",
      provider: "claude",
      branch: "feat/lane-1",
      worktree_path: "/repo/.gitpulse/worktrees/feat-lane-1",
      prompt: "Implement feature",
      auto_wake: true,
    });
    expect(parsed).toEqual({
      repo: "/repo",
      provider: "claude",
      branch: "feat/lane-1",
      worktreePath: "/repo/.gitpulse/worktrees/feat-lane-1",
      prompt: "Implement feature",
      autoWake: true,
    });
  });

  it("omits absent optional branch/worktree_path and rejects malformed values", () => {
    expect(
      parseAgentKickoffRequest({
        repo: "/repo",
        provider: "agy",
        prompt: "Run checks",
      }),
    ).toEqual({
      repo: "/repo",
      provider: "agy",
      prompt: "Run checks",
      autoWake: false,
    });
    expect(
      parseAgentKickoffRequest({
        repo: "/repo",
        provider: "claude",
        branch: "bad\nbranch",
        prompt: "Run checks",
      }),
    ).toBeNull();
    expect(
      parseAgentKickoffRequest({
        repo: "/repo",
        provider: "claude",
        worktree_path: "/repo/\0bad",
        prompt: "Run checks",
      }),
    ).toBeNull();
  });

  it("forwards valid permission_mode values and ignores unknown modes", () => {
    expect(
      parseAgentKickoffRequest({
        repo: "/repo",
        provider: "agy",
        prompt: "Audit",
        permission_mode: "auto_review",
      })?.permissionMode,
    ).toBe("auto_review");
    expect(
      parseAgentKickoffRequest({
        repo: "/repo",
        provider: "agy",
        prompt: "Audit",
        permission_mode: "invalid-mode",
      })?.permissionMode,
    ).toBeUndefined();
  });
});

// A session start runs the repository's own code, which an inert repository
// (Git and read tools only) does not allow without an approval. The channel
// every start passes through asks before it hands a panel anything.
describe("a session start in a repository that is not trusted", () => {
  it("asks before any panel is handed the launch, and starts it once approved", async () => {
    const order: string[] = [];
    const requests = createTerminalLaunchRequests({
      ensureTrusted: async (path) => {
        order.push(`ask ${path}`);
        return path;
      },
    });
    const launched = requests.request("/inert", "shell");
    expect(requests.take("/inert")).toBeNull();
    await vi.waitFor(() => expect(get(requests)?.repoPath).toBe("/inert"));
    expect(order).toEqual(["ask /inert"]);
    requests.take("/inert")?.complete();
    await expect(launched).resolves.toBeUndefined();
  });

  it("starts nothing when the person declines", async () => {
    const requests = createTerminalLaunchRequests({ ensureTrusted: async () => null });
    await expect(requests.request("/inert", "claude", "Hello")).rejects.toThrow(TERMINAL_NOT_TRUSTED);
    expect(get(requests)).toBeNull();
    expect(requests.take("/inert")).toBeNull();
    expect(requests.busy).toBe(false);
  });

  it("does not ask for a file, a browser or a reference, which run nothing of the repository's", async () => {
    const ensureTrusted = vi.fn(async (path: string) => path);
    const requests = createTerminalLaunchRequests({ ensureTrusted });
    const file = requests.requestFile("/inert", "README.md");
    requests.take("/inert")?.complete();
    await file;
    expect(ensureTrusted).not.toHaveBeenCalled();
  });

  it("is visible as awaiting the moment request() returns, so a panel mounted right after it opens no tab of its own", async () => {
    let answer: (path: string | null) => void = () => {};
    const requests = createTerminalLaunchRequests({
      ensureTrusted: () => new Promise<string | null>((resolve) => { answer = resolve; }),
    });
    expect(requests.awaiting("/inert")).toBe(false);
    const launched = requests.request("/inert", "shell");
    // Synchronously, before any microtask turn: what the panel reads at mount.
    expect(requests.awaiting("/inert")).toBe(true);
    expect(requests.awaiting("/elsewhere")).toBe(false);
    answer("/inert");
    await vi.waitFor(() => expect(get(requests)?.repoPath).toBe("/inert"));
    expect(requests.awaiting("/inert")).toBe(false);
    requests.take("/inert")?.complete();
    await launched;
  });

  it("clears the awaiting mark on a decline and on an error, leaving nothing queued", async () => {
    const declined = createTerminalLaunchRequests({ ensureTrusted: async () => null });
    const first = declined.request("/inert", "shell");
    expect(declined.awaiting("/inert")).toBe(true);
    await expect(first).rejects.toThrow(TERMINAL_NOT_TRUSTED);
    expect(declined.awaiting("/inert")).toBe(false);
    expect(get(declined)).toBeNull();

    const failing = createTerminalLaunchRequests({ ensureTrusted: async () => { throw new Error("read failed"); } });
    const second = failing.request("/inert", "shell");
    expect(failing.awaiting("/inert")).toBe(true);
    await expect(second).rejects.toThrow("read failed");
    expect(failing.awaiting("/inert")).toBe(false);
  });

  it("is consulted by the panel when it decides whether a launch will open its first tab", () => {
    const panel = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalPanel.svelte"), "utf8");
    expect(panel).toMatch(/function requestWillOpenFirstTab[\s\S]*terminalLaunchRequests\.awaiting\(repoPath, pathOpts\)/);
  });

  it("does not ask for a browser pane, which runs nothing of the repository's", async () => {
    const ensureTrusted = vi.fn(async (path: string) => path);
    const requests = createTerminalLaunchRequests({ ensureTrusted });
    const launched = requests.request("/inert", "browser");
    requests.take("/inert")?.complete();
    await launched;
    expect(ensureTrusted).not.toHaveBeenCalled();
  });

  it("does not ask for a launch that was canceled before it began", async () => {
    const ensureTrusted = vi.fn(async (path: string) => path);
    const requests = createTerminalLaunchRequests({ ensureTrusted });
    const controller = new AbortController();
    controller.abort();
    await expect(requests.request("/inert", "shell", undefined, controller.signal)).rejects.toThrow(TERMINAL_SESSION_CANCELED);
    expect(ensureTrusted).not.toHaveBeenCalled();
  });

  it("hands the panel a session that is already running without asking, because it starts nothing here", async () => {
    const ensureTrusted = vi.fn(async (path: string) => path);
    const requests = createTerminalLaunchRequests({ ensureTrusted });
    const spawned = { id: "term-runner-1", shell: "ssh", cwd: "/repo" };
    const pending = requests.requestAttach("/repo", { terminal: spawned, launcher: "claude", title: " claude · Mac mini " });
    const claimed = requests.take("/repo");
    expect(claimed?.attachTerminal).toEqual(spawned);
    expect(claimed?.launcher).toBe("claude");
    expect(claimed?.name).toBe("claude · Mac mini");
    claimed?.complete();
    await pending;
    expect(ensureTrusted).not.toHaveBeenCalled();
    // A reconnect names the runner session and the ended tab it replaces.
    const again = requests.requestAttach("/repo", { terminal: { ...spawned, id: "term-runner-2" }, runnerSessionId: "run-1", replacesTabId: "tab-9" });
    const second = requests.take("/repo");
    expect(second?.replacesTabId).toBe("tab-9");
    expect(runnerSessionIdFor("term-runner-2")).toBe("run-1");
    second?.complete();
    await again;
    await expect(requests.requestAttach("/repo", { terminal: { ...spawned, id: " " } })).rejects.toThrow("needs the session");
    expect(requests.take("/repo")).toBeNull();
  });
});

it("carries a saved launcher to the panel, and only in place of a shell", async () => {
  const requests = createTerminalLaunchRequests();
  const customLauncher = { id: "goose", label: "Goose" };
  const launch = requests.request("/repo", "shell", undefined, undefined, { customLauncher });
  const claimed = requests.take("/repo");
  expect(claimed).toMatchObject({ launcher: "shell", customLauncher });
  claimed?.complete();
  await launch;

  await expect(requests.request("/repo", "claude", undefined, undefined, { customLauncher })).rejects.toThrow("custom launcher");
  expect(requests.take("/repo")).toBeNull();
});
