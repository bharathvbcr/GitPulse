// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { reconnectRunnerSession, startRunnerSession } from "../runners/client";
import { buildRestoredStrip, buildTabStrip, composeWorkspaceWithStrip, parsePersistedTabStrip, planReloadRestore } from "./reloadRestore";
import { openAttachedChildTab } from "./tabs";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

afterEach(() => vi.unstubAllGlobals());

describe("a remote runner's tab across a page reload", () => {
  it("comes back without the hand-over that marked it, and is still known as the runner's", async () => {
    const stored = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => stored.get(key) ?? null,
      setItem: (key: string, value: string) => stored.set(key, value),
    });
    vi.mocked(invoke).mockResolvedValue({ id: "term-runner", shell: "ssh", cwd: "/r" });
    await reconnectRunnerSession({ sessionId: "s", bus: { openOutput: () => ({ channel: {} as never, bind() {}, release() {} }) } });

    const opened = openAttachedChildTab(
      { tabs: [], activeId: null },
      { sessionId: "term-runner", spawned: { id: "term-runner", shell: "ssh", cwd: "/r" }, launcher: "claude", title: "claude · box", focus: true },
    );
    const saved = composeWorkspaceWithStrip(null, buildTabStrip(opened.state.tabs, opened.id, (tab) => tab.attachSessionId, () => false));
    const plan = planReloadRestore({
      strip: parsePersistedTabStrip(saved),
      available: [{ sessionId: "term-runner", repoPath: "/r", launcher: "claude" }],
      belongsHere: () => true,
      splitLeafIds: new Set(),
      maxTabs: 8,
    });
    const restored = buildRestoredStrip(plan).state.tabs[0]!;
    expect(restored).toMatchObject({ attachSessionId: "term-runner", launcher: "claude" });
    expect(restored.attachSpawned).toBeUndefined();
    // The reload: a new module instance, with only what was stored.
    vi.resetModules();
    const reloaded = await import("./runnerSessions");
    expect(reloaded.isRunnerSession(restored.attachSessionId)).toBe(true);
    expect(reloaded.isRunnerSession("term-local")).toBe(false);
    // And the terminal view asks by that id.
    const view = readFileSync(new URL("../components/TerminalSession.svelte", import.meta.url), "utf8");
    expect(view).toContain("Boolean(attachSpawned) || isRunnerSession(attachSessionId)");
  });

  it("can still name its runner session, and an older plain id list still marks a runner's tab", async () => {
    const stored = new Map<string, string>([["gitpulse.terminal.runnerSessions", '["term-old"]']]);
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => stored.get(key) ?? null,
      setItem: (key: string, value: string) => stored.set(key, value),
    });
    vi.resetModules();
    const before = await import("./runnerSessions");
    before.rememberRunnerSession("term-new", "run-1");
    // Told again without the id, it keeps the one it had.
    before.rememberRunnerSession("term-new");
    vi.resetModules();
    const reloaded = await import("./runnerSessions");
    expect(reloaded.runnerSessionIdFor("term-new")).toBe("run-1");
    expect(reloaded.isRunnerSession("term-new")).toBe(true);
    expect(reloaded.isRunnerSession("term-old")).toBe(true);
    expect(reloaded.runnerSessionIdFor("term-old")).toBeNull();
    // The list an older build reads is still plain ids.
    expect(JSON.parse(stored.get("gitpulse.terminal.runnerSessions")!)).toEqual(["term-old", "term-new"]);
  });
});

/**
 * A reload while the start is still running: the page is gone before the reply
 * that names the terminal, so nothing was stored for it. The host detaches what
 * it holds as a page starts to load, and the new page adopts that for Sessions,
 * which opens it again by id alone.
 */
describe("a reload while a runner is still starting", () => {
  const listed = (patch: Record<string, unknown>) => ({
    id: "term-runner", shell: "/usr/bin/env", cwd: "/r", repo: "/r", launcher: null, run_id: null, detached: true, ...patch,
  });
  const bus = {
    prepare: async () => () => {},
    subscribe: () => () => {},
    pendingCount: () => 0,
    openOutput: () => ({ channel: {} as never, bind() {}, release() {} }),
  };

  async function reloadAndAdopt(rows: unknown[]) {
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
    vi.mocked(invoke).mockReturnValue(new Promise(() => {}));
    void startRunnerSession({ repoPath: "/r", runnerId: "box", launcher: "claude", bus, makeChannel: () => ({}) as never });
    // The reload: new module instances, and the start's reply reaches no one.
    vi.resetModules();
    const { adoptDetachedSessions } = await import("./detachedSessions");
    const { createSessionRegistry } = await import("./sessionRegistry");
    const registry = createSessionRegistry();
    await adoptDetachedSessions({
      invoke: async <T,>() => rows as T,
      bus,
      registry,
      confirm: async () => true,
    });
    return await import("./runnerSessions");
  }

  it("knows the terminal the host lists for it as a runner's", async () => {
    const reloaded = await reloadAndAdopt([
      listed({}),
      listed({ id: "term-runner-win", shell: "C:\\Windows\\System32\\OpenSSH\\ssh.exe" }),
    ]);
    expect(reloaded.isRunnerSession("term-runner")).toBe(true);
    expect(reloaded.isRunnerSession("term-runner-win")).toBe(true);
    // What makes the host's row enough: this is what a runner's tab is started as
    // on Unix (`/usr/bin/env`) and Windows (`env.ssh`).
    const service = readFileSync(new URL("../../../src-tauri/src/runner/service.rs", import.meta.url), "utf8");
    expect(service).toContain('("/usr/bin/env".into(), args, scrubbed)');
    expect(service).toContain("(env.ssh.to_string_lossy().into_owned(), ssh_args, scrubbed)");
  });

  it("takes no local session for one", async () => {
    const reloaded = await reloadAndAdopt([
      listed({ id: "term-shell", shell: "/bin/zsh" }),
      listed({ id: "term-agent", shell: "/opt/homebrew/bin/claude", launcher: "claude" }),
      // An agent's child and a task attempt are local whatever they run.
      listed({ id: "term-child", parent_session_id: "term-agent" }),
      listed({ id: "term-task", run_id: "run-1" }),
    ]);
    for (const id of ["term-shell", "term-agent", "term-child", "term-task"]) {
      expect(reloaded.isRunnerSession(id), id).toBe(false);
    }
  });
});
