import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import {
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  type FocusPresetState,
} from "../views/focusPreset";
import { VIEW_TABS, type ViewTab } from "../repos/persist";

function createFocusModeStore() {
  const state = writable<FocusPresetState>(
    createFocusPresetState({
      hiddenViews: get(interfaceStore).hiddenViews,
      activeTab: get(repoStore).activeTab,
      dockExpanded: get(repoStore).terminalOpen,
    }),
  );

  function applyToApp(next: FocusPresetState) {
    const hiddenSet = new Set(next.hiddenViews);
    for (const tab of VIEW_TABS) {
      interfaceStore.setViewHidden(tab, hiddenSet.has(tab));
    }
    if (next.active && get(interfaceStore).globalSurface !== "repository") {
      interfaceStore.setGlobalSurface("repository");
    }
    if (get(repoStore).currentPath) {
      repoStore.setActiveTab(next.activeTab);
      repoStore.setTerminalOpen(next.dockExpanded);
    }
  }

  return {
    subscribe: state.subscribe,
    getState: () => get(state),
    enter(preferredTab: ViewTab = "work"): FocusPresetState {
      const iface = get(interfaceStore);
      const repo = get(repoStore);
      const current = get(state);
      const base: FocusPresetState = current.active
        ? current
        : createFocusPresetState({
            hiddenViews: iface.hiddenViews,
            activeTab: repo.activeTab as ViewTab,
            dockExpanded: repo.terminalOpen,
          });
      const next = enterAgentFocus(base, preferredTab);
      state.set(next);
      applyToApp(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const next = exitAgentFocus(current);
      state.set(next);
      applyToApp(next);
      return next;
    },
    toggle(preferredTab: ViewTab = "work"): FocusPresetState {
      return get(state).active ? this.exit() : this.enter(preferredTab);
    },
  };
}

export const focusModeStore = createFocusModeStore();
