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

  it("persists Agent Focus state and snapshot across reloads and guards preferredTab against disabled features", async () => {
    const { createFocusModeStore, FOCUS_MODE_STORAGE_KEY } = await import("./focusModeStore");
    const { memoryStorage } = await import("../repos/persist");
    const { featureStore } = await import("../features/featureStore");

    const storage = memoryStorage();
    repo.setSession({ currentPath: "/work/app", activeTab: "code", terminalOpen: false });
    interfaceStore.showAllViews();
    interfaceStore.setViewHidden("history", true);

    // Disable view:mavi so entering focus must fall back to "work" instead of "mavi".
    const originalDisabled = get(featureStore).disabled;
    const disabledSpy = vi.spyOn(featureStore, "subscribe").mockImplementation((run) => {
      run({ disabled: ["view:mavi"], loaded: true, error: null });
      return () => {};
    });

    try {
      const store1 = createFocusModeStore({ storage });
      const entered = store1.enter("mavi");
      expect(entered.active).toBe(true);
      expect(entered.snapshot).toEqual({
        previousHiddenViews: ["history"],
        previousActiveTab: "code",
        previousDockExpanded: false,
      });
      expect(repo.setActiveTab).toHaveBeenLastCalledWith("work");
      expect(storage.getItem(FOCUS_MODE_STORAGE_KEY)).not.toBeNull();

      // Simulate reload by creating a fresh store instance backed by the same storage.
      const store2 = createFocusModeStore({ storage });
      expect(store2.getState().active).toBe(true);
      expect(store2.getState().snapshot).toEqual(entered.snapshot);

      const exited = store2.exit();
      expect(exited.active).toBe(false);
      expect(exited.snapshot).toBeNull();
      expect(get(interfaceStore).hiddenViews).toEqual(["history"]);
      expect(repo.setActiveTab).toHaveBeenLastCalledWith("code");
      expect(repo.setTerminalOpen).toHaveBeenLastCalledWith(false);
    } finally {
      disabledSpy.mockRestore();
      void originalDisabled;
    }
  });
});
