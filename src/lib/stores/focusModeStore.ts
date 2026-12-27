// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import {
  AGENT_FOCUS_HIDDEN_VIEWS,
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  type FocusPresetSnapshot,
  type FocusPresetState,
} from "../views/focusPreset";
import { sanitizeHiddenViews } from "../views/viewVisibility";
import { browserStorage, isViewTab, VIEW_TABS, type StorageLike, type ViewTab } from "../repos/persist";

/** Set only while Agent Focus is on: the layout to go back to. */
export const FOCUS_SNAPSHOT_KEY = "waylode_agent_focus_v1";

/**
 * The saved layout to restore, or null when there is none to trust. Focus hides
 * views in the saved interface preferences, so without this a restart would
 * leave them hidden with the toggle off and nothing to bring them back.
 */
export function readFocusSnapshot(storage: StorageLike | null): FocusPresetSnapshot | null {
  try {
    const saved: unknown = JSON.parse(storage?.getItem(FOCUS_SNAPSHOT_KEY) ?? "null");
    if (typeof saved !== "object" || saved === null) return null;
    const { previousHiddenViews, previousActiveTab, previousDockExpanded } = saved as Record<string, unknown>;
    if (!Array.isArray(previousHiddenViews) || !isViewTab(previousActiveTab)) return null;
    return {
      previousHiddenViews: sanitizeHiddenViews(previousHiddenViews),
      previousActiveTab,
      previousDockExpanded: previousDockExpanded !== false,
    };
  } catch {
    return null;
  }
}

function writeFocusSnapshot(storage: StorageLike | null, snapshot: FocusPresetSnapshot | null) {
  try {
    if (snapshot) storage?.setItem(FOCUS_SNAPSHOT_KEY, JSON.stringify(snapshot));
    else storage?.removeItem(FOCUS_SNAPSHOT_KEY);
  } catch {
    // Storage is full or refused: focus still works for this session.
  }
}

/** Exported so a test can build a second store over the same storage, as a restart does. */
export function createFocusModeStore(storage: StorageLike | null = browserStorage()) {
  const initial = createFocusPresetState({
    hiddenViews: get(interfaceStore).hiddenViews,
    activeTab: get(repoStore).activeTab,
    dockExpanded: get(repoStore).terminalOpen,
  });
  let snapshot = readFocusSnapshot(storage);
  // The person showed every view again by hand: focus is over, and leaving it
  // later must not put an old layout over the one they made since.
  if (snapshot && !AGENT_FOCUS_HIDDEN_VIEWS.some((view) => initial.hiddenViews.includes(view))) {
    snapshot = null;
    writeFocusSnapshot(storage, null);
  }
  const state = writable<FocusPresetState>(snapshot ? { ...initial, active: true, snapshot } : initial);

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
      const base: FocusPresetState = current.active
        ? current
        : createFocusPresetState({
            hiddenViews: iface.hiddenViews,
            activeTab: repo.activeTab as ViewTab,
            dockExpanded: repo.terminalOpen,
          });
      const next = enterAgentFocus(base, preferredTab);
      state.set(next);
      writeFocusSnapshot(storage, next.snapshot);
      applyToApp(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const next = exitAgentFocus(current);
      state.set(next);
      writeFocusSnapshot(storage, null);
      applyToApp(next);
      return next;
    },
    toggle(preferredTab: "work" | "mavi" = "work"): FocusPresetState {
      return get(state).active ? this.exit() : this.enter(preferredTab);
    },
  };
}

export const focusModeStore = createFocusModeStore();
