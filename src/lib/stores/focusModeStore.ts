import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import { featureStore } from "../features/featureStore";
import {
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  parseFocusPresetState,
  serializeFocusPresetState,
  type FocusPresetState,
} from "../views/focusPreset";
import { browserStorage, VIEW_TABS, type StorageLike, type ViewTab } from "../repos/persist";

export const FOCUS_MODE_STORAGE_KEY = "waylode_agent_focus_v1";

export interface FocusModeStoreDeps {
  storage?: StorageLike | null;
}

export function createFocusModeStore(deps: FocusModeStoreDeps = {}) {
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;

  function loadInitial(): FocusPresetState {
    try {
      const restored = parseFocusPresetState(storage?.getItem(FOCUS_MODE_STORAGE_KEY) ?? null);
      if (restored) return restored;
    } catch {
      /* ignore corrupt or unavailable storage */
    }
    return createFocusPresetState({
      hiddenViews: get(interfaceStore).hiddenViews,
      activeTab: get(repoStore).activeTab,
      dockExpanded: get(repoStore).terminalOpen,
    });
  }

  function persistState(next: FocusPresetState) {
    if (!storage) return;
    try {
      const serialized = serializeFocusPresetState(next);
      if (serialized) {
        storage.setItem(FOCUS_MODE_STORAGE_KEY, serialized);
      } else {
        storage.removeItem(FOCUS_MODE_STORAGE_KEY);
      }
    } catch {
      /* ignore quota or private mode failures */
    }
  }

  const state = writable<FocusPresetState>(loadInitial());

  function applyToApp(next: FocusPresetState) {
    const hiddenSet = new Set(next.hiddenViews);
    for (const tab of VIEW_TABS) {
      interfaceStore.setViewHidden(tab, hiddenSet.has(tab));
    }
    if (get(repoStore).currentPath) {
      repoStore.setActiveTab(next.activeTab);
      repoStore.setTerminalOpen(next.dockExpanded);
    }
  }

  return {
    subscribe: state.subscribe,
    getState: () => get(state),
    enter(preferredTab: "work" | "mavi" = "work"): FocusPresetState {
      const iface = get(interfaceStore);
      const repo = get(repoStore);
      const current = get(state);
      const disabled = get(featureStore).disabled;
      const base: FocusPresetState = current.active
        ? current
        : createFocusPresetState({
            hiddenViews: iface.hiddenViews,
            activeTab: repo.activeTab as ViewTab,
            dockExpanded: repo.terminalOpen,
          });
      const next = enterAgentFocus(base, preferredTab, disabled);
      state.set(next);
      persistState(next);
      applyToApp(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const disabled = get(featureStore).disabled;
      const next = exitAgentFocus(current, disabled);
      state.set(next);
      persistState(next);
      applyToApp(next);
      return next;
    },
    toggle(preferredTab: "work" | "mavi" = "work"): FocusPresetState {
      return get(state).active ? this.exit() : this.enter(preferredTab);
    },
  };
}

export const focusModeStore = createFocusModeStore();
