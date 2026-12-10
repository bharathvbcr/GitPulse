import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import { disabledFeatures } from "../features/featureStore";
import {
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  type FocusPresetSnapshot,
  type FocusPresetState,
} from "../views/focusPreset";
import { sanitizeHiddenViews } from "../views/viewVisibility";
import { isViewTab, VIEW_TABS, type ViewTab } from "../repos/persist";

export const FOCUS_MODE_STORAGE_KEY = "waylode_agent_focus_v1";

export interface PersistedFocusMode {
  readonly active: boolean;
  readonly snapshot: FocusPresetSnapshot | null;
}

type FocusStorage = Pick<Storage, "getItem" | "setItem"> & {
  removeItem?: (key: string) => void;
};

function readStorage(): FocusStorage | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

/**
 * Defensive parser for the persisted Agent Focus restore snapshot.
 * If the stored payload is missing, corrupt, or inactive without a valid
 * snapshot, falls back safely to inactive so startup never strands tabs.
 */
export function parsePersistedFocusMode(raw: string | null): PersistedFocusMode {
  if (!raw) return { active: false, snapshot: null };
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return { active: false, snapshot: null };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { active: false, snapshot: null };
  }
  const record = parsed as Record<string, unknown>;
  if (record.active !== true || !record.snapshot || typeof record.snapshot !== "object" || Array.isArray(record.snapshot)) {
    return { active: false, snapshot: null };
  }
  const snap = record.snapshot as Record<string, unknown>;
  const previousHiddenViews = sanitizeHiddenViews(snap.previousHiddenViews);
  const previousActiveTab: ViewTab = isViewTab(snap.previousActiveTab) ? snap.previousActiveTab : "work";
  const previousDockExpanded = typeof snap.previousDockExpanded === "boolean" ? snap.previousDockExpanded : true;
  return {
    active: true,
    snapshot: {
      previousHiddenViews,
      previousActiveTab,
      previousDockExpanded,
    },
  };
}

export function createFocusModeStore(storage: FocusStorage | null = readStorage()) {
  const persisted = parsePersistedFocusMode(storage?.getItem(FOCUS_MODE_STORAGE_KEY) ?? null);
  const ifaceInit = get(interfaceStore);
  const repoInit = get(repoStore);
  const initialState: FocusPresetState =
    persisted.active && persisted.snapshot
      ? {
          active: true,
          hiddenViews: sanitizeHiddenViews(ifaceInit.hiddenViews),
          activeTab: isViewTab(repoInit.activeTab) ? repoInit.activeTab : "work",
          dockExpanded: repoInit.terminalOpen,
          snapshot: persisted.snapshot,
        }
      : createFocusPresetState({
          hiddenViews: ifaceInit.hiddenViews,
          activeTab: repoInit.activeTab as ViewTab,
          dockExpanded: repoInit.terminalOpen,
        });

  const state = writable<FocusPresetState>(initialState);

  function persistState(next: FocusPresetState) {
    if (!storage) return;
    try {
      if (next.active && next.snapshot) {
        storage.setItem(
          FOCUS_MODE_STORAGE_KEY,
          JSON.stringify({ active: true, snapshot: next.snapshot } satisfies PersistedFocusMode),
        );
      } else if (typeof storage.removeItem === "function") {
        storage.removeItem(FOCUS_MODE_STORAGE_KEY);
      } else {
        storage.setItem(
          FOCUS_MODE_STORAGE_KEY,
          JSON.stringify({ active: false, snapshot: null } satisfies PersistedFocusMode),
        );
      }
    } catch {
      /* quota or private mode: keep in-memory state */
    }
  }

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
      const next = enterAgentFocus(base, preferredTab, disabledFeatures());
      state.set(next);
      persistState(next);
      applyToApp(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const next = exitAgentFocus(current);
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
