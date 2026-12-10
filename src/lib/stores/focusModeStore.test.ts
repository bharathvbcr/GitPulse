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

const featureMock = vi.hoisted(() => ({
  disabled: [] as string[],
}));

vi.mock("../features/featureStore", () => ({
  disabledFeatures: () => featureMock.disabled,
}));

import {
  FOCUS_MODE_STORAGE_KEY,
  createFocusModeStore,
  focusModeStore,
} from "./focusModeStore";
import { interfaceStore } from "./interfaceStore";
import { memoryStorage } from "../repos/persist";

describe("focusModeStore drives the app layout", () => {
  beforeEach(() => {
    featureMock.disabled = [];
    repo.setSession({ currentPath: "/work/app", activeTab: "code", terminalOpen: false });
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

  it("persists the Agent Focus snapshot across reloads and restores exact pre-focus state on exit", () => {
    const storage = memoryStorage();
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("insights", true);
    repo.setSession({ currentPath: "/work/app", activeTab: "history", terminalOpen: false });

    const beforeReload = createFocusModeStore(storage);
    const entered = beforeReload.enter("work");
    expect(entered.active).toBe(true);
    expect(storage.getItem(FOCUS_MODE_STORAGE_KEY)).not.toBeNull();
    expect([...get(interfaceStore).hiddenViews].sort()).toEqual(["code", "history", "insights"]);

    // Simulate a window reload: a brand new store hydrates from the same storage.
    repo.setSession({ currentPath: "/work/app", activeTab: "work", terminalOpen: true });
    repo.setActiveTab.mockClear();
    repo.setTerminalOpen.mockClear();

    const afterReload = createFocusModeStore(storage);
    expect(afterReload.getState().active).toBe(true);
    expect(afterReload.getState().snapshot).toEqual({
      previousHiddenViews: ["insights"],
      previousActiveTab: "history",
      previousDockExpanded: false,
    });

    const exited = afterReload.toggle();
    expect(exited.active).toBe(false);
    expect(exited.snapshot).toBeNull();
    expect(storage.getItem(FOCUS_MODE_STORAGE_KEY)).toBeNull();
    expect(get(interfaceStore).hiddenViews).toEqual(["insights"]);
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("history");
    expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(false);
  });

  it("falls back to inactive state when persisted focus data is corrupted", () => {
    const badJson = memoryStorage({ [FOCUS_MODE_STORAGE_KEY]: "{not-valid-json" });
    expect(createFocusModeStore(badJson).getState().active).toBe(false);

    const missingSnapshot = memoryStorage({
      [FOCUS_MODE_STORAGE_KEY]: JSON.stringify({ active: true, snapshot: null }),
    });
    expect(createFocusModeStore(missingSnapshot).getState().active).toBe(false);
  });

  it("focuses work cleanly when view:mavi is disabled in featureStore", () => {
    featureMock.disabled = ["view:mavi"];
    const storage = memoryStorage();
    const store = createFocusModeStore(storage);

    repo.setSession({ currentPath: "/work/app", activeTab: "code", terminalOpen: false });
    const fromCode = store.enter("mavi");
    expect(fromCode.activeTab).toBe("work");
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("work");

    store.exit();
    repo.setActiveTab.mockClear();

    // Even if the current tab was mavi before clamping, entering focus lands on work.
    repo.setSession({ currentPath: "/work/app", activeTab: "mavi", terminalOpen: false });
    const fromMavi = store.enter("mavi");
    expect(fromMavi.activeTab).toBe("work");
    expect(fromMavi.snapshot?.previousActiveTab).toBe("mavi");
    expect(repo.setActiveTab).toHaveBeenLastCalledWith("work");
  });
});
