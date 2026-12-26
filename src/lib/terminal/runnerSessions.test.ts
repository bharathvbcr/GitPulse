// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { reconnectRunnerSession } from "../runners/client";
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
