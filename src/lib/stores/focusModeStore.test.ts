// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";

interface RepoSession {
  currentPath: string | null;
  activeTab: string;
  terminalOpen: boolean;
}

const repo = vi.hoisted(() => ({
  setSession: (_session: RepoSession): void => {
    throw new Error("repoStore mock not built yet");
  },
  setActiveTab: vi.fn(),
  setTerminalOpen: vi.fn(),
}));

vi.mock("./repoStore", () => {
  const inner = writable<RepoSession>({ currentPath: "/work/app", activeTab: "code", terminalOpen: false });
  repo.setSession = inner.set;
  return {
    repoStore: {
      subscribe: inner.subscribe,
      setActiveTab: repo.setActiveTab,
      setTerminalOpen: repo.setTerminalOpen,
    },
  };
});

import { focusModeStore } from "./focusModeStore";
import { interfaceStore } from "./interfaceStore";

describe("focusModeStore drives the app layout", () => {
  beforeEach(() => {
    focusModeStore.exit();
    repo.setActiveTab.mockClear();
    repo.setTerminalOpen.mockClear();
  });

  it("enters Agent Focus: hides the secondary views and opens the dock on the preferred tab", () => {
    interfaceStore.setViewHidden("insights", true);
    const next = focusModeStore.enter("mavi");
    expect(next.active).toBe(true);
    expect(focusModeStore.getState()).toEqual(next);
    expect(get(focusModeStore).active).toBe(true);
    expect([...get(interfaceStore).hiddenViews].sort()).toEqual(["code", "history", "insights"]);
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("mavi");
    expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(true);
  });

  it("exits back to the exact pre-focus layout, and toggle alternates the two", () => {
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("history", true);
    const entered = focusModeStore.toggle();
    expect(entered.active).toBe(true);
    // Entering again while active keeps the first snapshot.
    expect(focusModeStore.enter().snapshot).toEqual(entered.snapshot);
    const exited = focusModeStore.toggle();
    expect(exited.active).toBe(false);
    expect(get(interfaceStore).hiddenViews).toEqual(["history"]);
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("code");
    expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(false);
    // Exiting when not in focus changes nothing.
    expect(focusModeStore.exit()).toBe(exited);
  });

  it("leaves the repository session alone when no repository is open", () => {
    repo.setSession({ currentPath: null, activeTab: "work", terminalOpen: true });
    focusModeStore.enter();
    expect(get(interfaceStore).hiddenViews).toContain("code");
    expect(repo.setActiveTab).not.toHaveBeenCalled();
    expect(repo.setTerminalOpen).not.toHaveBeenCalled();
  });
});
