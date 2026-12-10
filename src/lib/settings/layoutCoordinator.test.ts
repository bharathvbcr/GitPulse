import { beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { interfaceStore, type SavedInterfaceProfile } from "../stores/interfaceStore";
import { memoryStorage } from "../repos/persist";
import type { RepoState } from "../stores/repoStore";
import type { FeatureState } from "../features/featureStore";
import {
  GLOBAL_LAYOUT_DEFAULT_KEY,
  computeFeatureMismatch,
  createLayoutCoordinator,
  resolveProfileLayout,
} from "./layoutCoordinator";

interface FakeTab {
  id: string;
  path: string;
  profileId?: string | null;
}

function makeFakeRepoStore(initialTabs: FakeTab[], initialActiveId: string | null) {
  let tabs = initialTabs.map((t) => ({ ...t }));
  let activeId = initialActiveId;
  const inner = writable<Pick<RepoState, "openTabs" | "activeTabId">>({
    openTabs: tabs as unknown as RepoState["openTabs"],
    activeTabId: activeId,
  });

  const emit = () => {
    inner.set({
      openTabs: tabs.map((t) => ({ ...t })) as unknown as RepoState["openTabs"],
      activeTabId: activeId,
    });
  };

  return {
    subscribe: inner.subscribe as unknown as typeof import("../stores/repoStore").repoStore.subscribe,
    activate(id: string | null) {
      activeId = id;
      emit();
    },
    setTabProfile(id: string, profileId: string | null) {
      let changed = false;
      tabs = tabs.map((t) => {
        if (t.id !== id) return t;
        changed = true;
        return { ...t, profileId };
      });
      if (changed) emit();
      return changed;
    },
    clearProfileFromTabs(profileId: string) {
      let count = 0;
      tabs = tabs.map((t) => {
        if (t.profileId !== profileId) return t;
        count += 1;
        return { ...t, profileId: null };
      });
      if (count > 0) emit();
      return count;
    },
    getTabs() {
      return tabs;
    },
  };
}

function makeFakeFeatureStore(initialDisabled: string[] = []) {
  const inner = writable<FeatureState>({
    disabled: [...initialDisabled],
    loaded: true,
    error: null,
  });
  const save = vi.fn(async (next: readonly string[]) => {
    inner.set({ disabled: [...next], loaded: true, error: null });
    return { ok: true };
  });
  return {
    subscribe: inner.subscribe,
    setDisabled(next: string[]) {
      inner.set({ disabled: [...next], loaded: true, error: null });
    },
    save,
  };
}

describe("layoutCoordinator per-repository layout profiles", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("applies a pinned preset's layout geometry on repo switch and restores global default for unpinned repos", () => {
    const repo = makeFakeRepoStore(
      [
        { id: "tab-a", path: "/repos/a", profileId: null },
        { id: "tab-b", path: "/repos/b", profileId: null },
      ],
      "tab-a",
    );
    const features = makeFakeFeatureStore([]);
    const storage = memoryStorage();

    // Global default: right sidebar, right dock, spacious density, split diff.
    interfaceStore.applySettingsPatch({
      sidebarSide: "right",
      terminalDockPosition: "right",
      density: "spacious",
      diffLayout: "split",
      panelModes: { sidebar: "docked", dock: "docked" },
      statusBarMode: "full",
    });

    const coordinator = createLayoutCoordinator({
      interfaceStore,
      repoStore: repo,
      featureStore: features,
      storage,
    });
    const stop = coordinator.start();

    try {
      // Pin "minimal" preset to Repo A (sidebar left, bottom dock, compact, overlay panels, minimal status bar).
      expect(coordinator.pinProfileToActiveRepo("minimal")).toBe(true);
      expect(get(interfaceStore).sidebarSide).toBe("left");
      expect(get(interfaceStore).terminalDockPosition).toBe("bottom");
      expect(get(interfaceStore).density).toBe("compact");
      expect(get(interfaceStore).panelModes).toEqual({ sidebar: "overlay", dock: "overlay" });
      expect(get(interfaceStore).statusBarMode).toBe("minimal");
      expect(storage.getItem(GLOBAL_LAYOUT_DEFAULT_KEY)).not.toBeNull();

      // Switch to unpinned Repo B -> restores global default immediately.
      repo.activate("tab-b");
      expect(get(interfaceStore).sidebarSide).toBe("right");
      expect(get(interfaceStore).terminalDockPosition).toBe("right");
      expect(get(interfaceStore).density).toBe("spacious");
      expect(get(interfaceStore).diffLayout).toBe("split");
      expect(get(interfaceStore).panelModes).toEqual({ sidebar: "docked", dock: "docked" });
      expect(get(interfaceStore).statusBarMode).toBe("full");

      // Switch back to Repo A -> re-applies "minimal" layout geometry.
      repo.activate("tab-a");
      expect(get(interfaceStore).sidebarSide).toBe("left");
      expect(get(interfaceStore).density).toBe("compact");
      expect(get(interfaceStore).panelModes).toEqual({ sidebar: "overlay", dock: "overlay" });
      expect(get(interfaceStore).statusBarMode).toBe("minimal");
    } finally {
      stop();
    }
  });

  it("never silently mutates global featureStore.disabled on repo switch and surfaces featureMismatch instead", async () => {
    const repo = makeFakeRepoStore(
      [
        { id: "tab-a", path: "/repos/a", profileId: "pure-git" },
        { id: "tab-b", path: "/repos/b", profileId: null },
      ],
      "tab-a",
    );
    const features = makeFakeFeatureStore([]);
    const coordinator = createLayoutCoordinator({
      interfaceStore,
      repoStore: repo,
      featureStore: features,
      storage: memoryStorage(),
    });
    const stop = coordinator.start();

    try {
      // Switching to Repo A with pinned "pure-git" must NOT call featureStore.save.
      expect(features.save).not.toHaveBeenCalled();
      expect(get(features).disabled).toEqual([]);

      // Instead, featureMismatch describes the difference.
      const state = coordinator.getState();
      expect(state.pinnedProfileId).toBe("pure-git");
      expect(state.featureMismatch).not.toBeNull();
      expect(state.featureMismatch?.extraEnabled.length).toBeGreaterThan(0);

      // Explicit opt-in applies the pinned profile's feature set globally via Rust.
      const applied = await coordinator.applyPinnedFeaturesGlobally();
      expect(applied.ok).toBe(true);
      expect(features.save).toHaveBeenCalledTimes(1);
      expect(coordinator.getState().featureMismatch).toBeNull();
    } finally {
      stop();
    }
  });

  it("applies saved profiles per-repo and cleans up pins when a saved profile is deleted", () => {
    const saved: SavedInterfaceProfile = {
      id: "profile-review",
      name: "Review Mode",
      updatedAt: "2026-01-01T00:00:00.000Z",
      payload: {
        sidebarSide: "right",
        terminalDockPosition: "right",
        density: "compact",
        diffLayout: "split",
        panelModes: { sidebar: "overlay", dock: "docked" },
        statusBarMode: "compact",
      },
    };
    interfaceStore.saveProfile(saved);

    // Reset layout geometry to global default after saving the profile.
    interfaceStore.applySettingsPatch({
      sidebarSide: "left",
      terminalDockPosition: "bottom",
      density: "comfortable",
      diffLayout: "unified",
      panelModes: { sidebar: "docked", dock: "docked" },
      statusBarMode: "full",
    });

    const repo = makeFakeRepoStore(
      [
        { id: "tab-a", path: "/repos/a", profileId: saved.id },
        { id: "tab-b", path: "/repos/b", profileId: null },
      ],
      "tab-a",
    );
    const features = makeFakeFeatureStore([]);
    const coordinator = createLayoutCoordinator({
      interfaceStore,
      repoStore: repo,
      featureStore: features,
      storage: memoryStorage(),
    });
    const stop = coordinator.start();

    try {
      expect(get(interfaceStore).sidebarSide).toBe("right");
      expect(get(interfaceStore).terminalDockPosition).toBe("right");
      expect(get(interfaceStore).diffLayout).toBe("split");
      expect(get(interfaceStore).panelModes).toEqual({ sidebar: "overlay", dock: "docked" });

      // Deleting the saved profile unpins all tabs referencing it and restores global default.
      coordinator.deleteSavedProfile(saved.id);
      expect(get(interfaceStore).savedProfiles.some((p) => p.id === saved.id)).toBe(false);
      expect(repo.getTabs()[0].profileId).toBeNull();
      expect(get(interfaceStore).sidebarSide).toBe("left");
      expect(get(interfaceStore).diffLayout).toBe("unified");
    } finally {
      stop();
    }
  });

  it("applyProfileGlobally updates both interfaceStore and featureStore explicitly", async () => {
    const repo = makeFakeRepoStore([{ id: "tab-a", path: "/repos/a", profileId: null }], "tab-a");
    const features = makeFakeFeatureStore([]);
    const coordinator = createLayoutCoordinator({
      interfaceStore,
      repoStore: repo,
      featureStore: features,
      storage: memoryStorage(),
    });
    const stop = coordinator.start();

    try {
      const res = await coordinator.applyProfileGlobally("pure-git");
      expect(res.ok).toBe(true);
      expect(features.save).toHaveBeenCalledTimes(1);
      expect(get(interfaceStore).panelModes).toEqual({ sidebar: "docked", dock: "overlay" });
      expect(get(interfaceStore).activeProfileId).toBe("pure-git");
    } finally {
      stop();
    }
  });

  it("computes feature mismatch symmetrically", () => {
    const resolved = resolveProfileLayout("pure-git", []);
    expect(resolved).not.toBeNull();
    const mismatch = computeFeatureMismatch(resolved, []);
    expect(mismatch).not.toBeNull();
    expect(mismatch?.extraEnabled.length).toBeGreaterThan(0);
    expect(mismatch?.extraDisabled).toEqual([]);

    const matched = computeFeatureMismatch(resolved, resolved?.disabledFeatures ?? []);
    expect(matched).toBeNull();
  });
});
