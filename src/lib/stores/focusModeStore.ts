import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import {
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  type FocusPresetState,
} from "../views/focusPreset";
import type { ViewTab } from "../repos/persist";

/**
 * Computes the effective hidden-view list for the header bar by overlaying
 * transient Agent Focus visibility on top of persisted `interfaceStore.hiddenViews`
 * without ever mutating persisted preferences.
 */
export function effectiveFocusHiddenViews(
  persistedHiddenViews: readonly ViewTab[],
  focusState: Pick<FocusPresetState, "active" | "hiddenViews">,
): readonly ViewTab[] {
  if (!focusState.active) return persistedHiddenViews;
  return [...new Set<ViewTab>([...persistedHiddenViews, ...focusState.hiddenViews])];
}

function createFocusModeStore() {
  const state = writable<FocusPresetState>(
    createFocusPresetState({
      hiddenViews: get(interfaceStore).hiddenViews,
      activeTab: get(repoStore).activeTab,
      dockExpanded: get(repoStore).terminalOpen,
    }),
  );

  /**
   * Applies only transient session navigation (active tab + dock visibility).
   * Persisted `interfaceStore.hiddenViews` is intentionally NEVER mutated so
   * reloading during Agent Focus always restores the exact pre-focus workspace.
   */
  function applyTransientSession(next: FocusPresetState) {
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
      const base: FocusPresetState = current.active
        ? current
        : createFocusPresetState({
            hiddenViews: iface.hiddenViews,
            activeTab: repo.activeTab as ViewTab,
            dockExpanded: repo.terminalOpen,
          });
      const next = enterAgentFocus(base, preferredTab);
      state.set(next);
      applyTransientSession(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const next = exitAgentFocus(current);
      state.set(next);
      applyTransientSession(next);
      return next;
    },
    toggle(preferredTab: "work" | "mavi" = "work"): FocusPresetState {
      return get(state).active ? this.exit() : this.enter(preferredTab);
    },
  };
}

export const focusModeStore = createFocusModeStore();
