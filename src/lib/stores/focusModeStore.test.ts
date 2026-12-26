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

import { FOCUS_SNAPSHOT_KEY, createFocusModeStore, focusModeStore, readFocusSnapshot } from "./focusModeStore";
import { interfaceStore } from "./interfaceStore";
import { memoryStorage } from "../repos/persist";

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

describe("Agent Focus across a restart", () => {
  it("is still on afterwards, and leaving it restores the layout from before it", () => {
    const storage = memoryStorage();
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("insights", true);
    repo.setSession({ currentPath: "/work/app", activeTab: "history", terminalOpen: false });
    createFocusModeStore(storage).enter();
    expect([...get(interfaceStore).hiddenViews].sort()).toEqual(["code", "history", "insights"]);

    repo.setSession({ currentPath: "/work/app", activeTab: "work", terminalOpen: true });
    const restarted = createFocusModeStore(storage);
    expect(restarted.getState().active).toBe(true);
    expect(restarted.toggle().active).toBe(false);
    expect(get(interfaceStore).hiddenViews).toEqual(["insights"]);
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("history");
    expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(false);

    // Left for good: the next restart does not come back into focus.
    expect(storage.getItem(FOCUS_SNAPSHOT_KEY)).toBeNull();
    expect(createFocusModeStore(storage).getState().active).toBe(false);
  });

  it("is over after a restart when every view was shown again by hand meanwhile", () => {
    const storage = memoryStorage();
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("insights", true);
    createFocusModeStore(storage).enter();
    interfaceStore.showAllViews();
    expect(createFocusModeStore(storage).getState().active).toBe(false);
    expect(storage.getItem(FOCUS_SNAPSHOT_KEY)).toBeNull();
    // Showing only some of them back leaves focus on, so the rest can be restored.
    createFocusModeStore(storage).enter();
    interfaceStore.setViewHidden("code", false);
    expect(createFocusModeStore(storage).getState().active).toBe(true);
    interfaceStore.showAllViews();
  });

  it("starts out of focus when what was saved cannot be trusted", () => {
    for (const saved of ["{bad", "null", "[]", '"work"', '{"previousHiddenViews":[]}', '{"previousActiveTab":"work"}']) {
      expect(readFocusSnapshot(memoryStorage({ [FOCUS_SNAPSHOT_KEY]: saved })), saved).toBeNull();
    }
    expect(readFocusSnapshot(null)).toBeNull();
    const kept = { previousHiddenViews: ["code", "gone"], previousActiveTab: "mavi", previousDockExpanded: false };
    expect(readFocusSnapshot(memoryStorage({ [FOCUS_SNAPSHOT_KEY]: JSON.stringify(kept) }))).toEqual({
      ...kept,
      previousHiddenViews: ["code"],
    });
  });

  it("works for the session when nothing can be stored", () => {
    const refusing = {
      getItem: () => null,
      setItem: () => {
        throw new Error("quota");
      },
      removeItem: () => {
        throw new Error("denied");
      },
    };
    const store = createFocusModeStore(refusing);
    expect(store.enter().active).toBe(true);
    expect(store.exit().active).toBe(false);
  });
});
