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

import {
  FOCUS_MODE_STORAGE_KEY,
  createFocusModeStore,
  focusModeStore,
  parsePersistedFocusMode,
} from "./focusModeStore";
import { interfaceStore } from "./interfaceStore";
import { featureStore } from "../features/featureStore";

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

  it("persists active Agent Focus and restore snapshot across reloads and restores pre-focus state on exit", () => {
    const data: Record<string, string> = {};
    const storage = {
      getItem: (key: string) => data[key] ?? null,
      setItem: (key: string, value: string) => { data[key] = value; },
      removeItem: (key: string) => { delete data[key]; },
    };

    repo.setSession({ currentPath: "/work/app", activeTab: "history", terminalOpen: false });
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("insights", true);

    const beforeReload = createFocusModeStore(storage);
    const entered = beforeReload.enter("work");
    expect(entered.active).toBe(true);
    expect(data[FOCUS_MODE_STORAGE_KEY]).toBeTruthy();

    // Simulate app reload: fresh store instance reconciles active state & snapshot from storage.
    repo.setSession({ currentPath: "/work/app", activeTab: "work", terminalOpen: true });
    const afterReload = createFocusModeStore(storage);
    expect(afterReload.getState().active).toBe(true);
    expect(afterReload.getState().snapshot).toEqual({
      previousHiddenViews: ["insights"],
      previousActiveTab: "history",
      previousDockExpanded: false,
    });

    const exited = afterReload.exit();
    expect(exited.active).toBe(false);
    expect(data[FOCUS_MODE_STORAGE_KEY]).toBeUndefined();
    expect(get(interfaceStore).hiddenViews).toEqual(["insights"]);
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("history");
    expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(false);
  });

  it("respects featureStore.disabled and focuses work when view:mavi is disabled", () => {
    repo.setSession({ currentPath: "/work/app", activeTab: "code", terminalOpen: false });
    const subSpy = vi.spyOn(featureStore, "subscribe").mockImplementation((run) => {
      run({
        disabled: ["view:mavi"],
        unknown: [],
        unreadable: false,
        error: null,
        loaded: true,
      });
      return () => {};
    });
    try {
      const store = createFocusModeStore(null);
      const entered = store.enter("mavi");
      expect(entered.activeTab).toBe("work");
      expect(repo.setActiveTab).toHaveBeenLastCalledWith("work");
    } finally {
      subSpy.mockRestore();
    }
  });

  it("defensively parses corrupt persisted focus payloads", () => {
    expect(parsePersistedFocusMode(null)).toEqual({ active: false, snapshot: null });
    expect(parsePersistedFocusMode("{bad")).toEqual({ active: false, snapshot: null });
    expect(parsePersistedFocusMode('{"active":true}')).toEqual({ active: false, snapshot: null });
  });
});
