// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../mavi/navigate", () => ({ composeMaviThread: vi.fn(), showMaviThread: vi.fn() }));
vi.mock("../desktop/menuCommands", () => ({ checkUpdatesFromMenu: vi.fn() }));
vi.mock("../terminal/resizeLogDiagnostics", () => ({ markTerminalFlicker: vi.fn() }));

import { composeMaviThread, showMaviThread } from "../mavi/navigate";
import { checkUpdatesFromMenu } from "../desktop/menuCommands";
import { markTerminalFlicker } from "../terminal/resizeLogDiagnostics";
import { maviStore } from "../mavi/store.svelte";
import { featureStore } from "../features/featureStore";
import { toastStore } from "../stores/toastStore";
import { repoStore, type RepoState } from "../stores/repoStore";
import { buildCommands } from "./catalog";

const state = (patch: Partial<RepoState> = {}) =>
  ({ ...get(repoStore), activeTabId: "t", currentPath: "/repo", isLoading: false, isBare: false, ...patch }) as RepoState;
const find = (id: string, patch: Partial<RepoState> = {}) => {
  const command = buildCommands(state(patch), () => {}).find((item) => item.id === id);
  expect(command, id).toBeDefined();
  return command!;
};

beforeEach(() => vi.clearAllMocks());
afterEach(() => {
  maviStore.records = [];
  featureStore.hydrate({ disabled: [] } as never);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Manvi entries", () => {
  it("starts a thread, about the open file when asked to", async () => {
    await find("mavi:new").action();
    expect(composeMaviThread).toHaveBeenLastCalledWith();
    await find("mavi:ask-file", { selectedFilePath: "src/a.ts" }).action();
    expect(composeMaviThread).toHaveBeenLastCalledWith("@src/a.ts ");
  });

  it("lists threads newest first and opens the one picked", async () => {
    vi.spyOn(maviStore, "status").mockReturnValue("idle" as never);
    const record = (key: string, lastActivityAt: number) =>
      ({ key, title: key, lastActivityAt, target: { kind: "local", root: "/repo" } }) as never;
    maviStore.records = [record("old", 1), record("new", 2)];
    const threads = buildCommands(state(), () => {}).filter((item) => item.id.startsWith("mavi:thread:"));
    expect(threads.map((item) => item.label)).toEqual(["Open Manvi thread: new", "Open Manvi thread: old"]);
    await threads[1]!.action();
    expect(showMaviThread).toHaveBeenCalledExactlyOnceWith("old");
  });
});

describe("settings and help entries", () => {
  it("marks a command whose view is switched off, rather than dropping it", () => {
    expect(find("mavi:new").disabledReason).toBeUndefined();
    featureStore.hydrate({ disabled: ["view:mavi"] } as never);
    expect(find("mavi:new").disabledReason).toEqual(expect.any(String));
  });

  it("checks for updates and opens the Updates settings", async () => {
    const events: CustomEvent[] = [];
    vi.stubGlobal("window", { dispatchEvent: (event: CustomEvent) => events.push(event) });
    await find("updates_check").action();
    expect(checkUpdatesFromMenu).toHaveBeenCalledTimes(1);
    await find("updates_settings").action();
    expect(events.map((e) => [e.type, e.detail])).toEqual([["waylode:open-settings", { section: "updates" }]]);
  });

  it.each([
    [() => Promise.resolve({ copied: true }), "success", "on the clipboard"],
    [() => Promise.resolve({ copied: false }), "warning", "clipboard refused"],
    [() => Promise.reject(new Error("no log")), "error", "was not marked: no log"],
  ])("says how marking a terminal flicker went (%#)", async (outcome, kind, text) => {
    vi.mocked(markTerminalFlicker).mockImplementation(outcome as never);
    const add = vi.spyOn(toastStore, "add").mockImplementation(() => "" as never);
    await find("terminal_flicker").action();
    expect(add).toHaveBeenCalledExactlyOnceWith({ kind, message: expect.stringContaining(text) });
  });
});
