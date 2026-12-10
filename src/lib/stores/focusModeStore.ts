import { get, writable } from "svelte/store";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import { disabledFeatures } from "../features/featureStore";
import { viewDisabled } from "../features/clamp";
import {
  AGENT_FOCUS_HIDDEN_VIEWS,
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  type FocusPresetSnapshot,
  type FocusPresetState,
} from "../views/focusPreset";
import { sanitizeHiddenViews } from "../views/viewVisibility";
import {
  browserStorage,
  isViewTab,
  VIEW_TABS,
  type StorageLike,
  type ViewTab,
} from "../repos/persist";

/** Dedicated localStorage key so Agent Focus snapshots survive reloads. */
export const FOCUS_MODE_STORAGE_KEY = "gitpulse_focus_mode_v1";

function parsePersistedSnapshot(raw: unknown): FocusPresetSnapshot | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  if (!Array.isArray(record.previousHiddenViews)) return null;
  if (!isViewTab(record.previousActiveTab)) return null;
  if (typeof record.previousDockExpanded !== "boolean") return null;
  return {
    previousHiddenViews: sanitizeHiddenViews(record.previousHiddenViews),
    previousActiveTab: record.previousActiveTab,
    previousDockExpanded: record.previousDockExpanded,
  };
}

function hydrateFocusModeState(storage: StorageLike | null): FocusPresetState {
  const fallback = () =>
    createFocusPresetState({
      hiddenViews: get(interfaceStore).hiddenViews,
      activeTab: get(repoStore).activeTab,
      dockExpanded: get(repoStore).terminalOpen,
    });
  if (!storage) return fallback();
  try {
    const raw = storage.getItem(FOCUS_MODE_STORAGE_KEY);
    if (!raw) return fallback();
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return fallback();
    }
    const record = parsed as Record<string, unknown>;
    if (record.active !== true) return fallback();
    const snapshot = parsePersistedSnapshot(record.snapshot);
    if (!snapshot) return fallback();
    return {
      active: true,
      hiddenViews: Array.isArray(record.hiddenViews)
        ? sanitizeHiddenViews(record.hiddenViews)
        : [...AGENT_FOCUS_HIDDEN_VIEWS],
      activeTab: isViewTab(record.activeTab)
        ? record.activeTab
        : (get(repoStore).activeTab as ViewTab),
      dockExpanded:
        typeof record.dockExpanded === "boolean"
          ? record.dockExpanded
          : get(repoStore).terminalOpen,
      snapshot,
    };
  } catch {
    return fallback();
  }
}

function persistFocusModeState(
  storage: StorageLike | null,
  next: FocusPresetState,
): void {
  if (!storage) return;
  try {
    if (next.active && next.snapshot) {
      storage.setItem(FOCUS_MODE_STORAGE_KEY, JSON.stringify(next));
    } else {
      storage.removeItem(FOCUS_MODE_STORAGE_KEY);
    }
  } catch {
    // Quota or private mode: keep the in-memory focus state.
  }
}

export function createFocusModeStore(
  storage: StorageLike | null = browserStorage(),
) {
  const state = writable<FocusPresetState>(hydrateFocusModeState(storage));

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
      const disabled = disabledFeatures();
      const resolvedPreferred: "work" | "mavi" =
        preferredTab === "mavi" && viewDisabled("mavi", disabled)
          ? "work"
          : preferredTab;
      const base: FocusPresetState = current.active
        ? current
        : createFocusPresetState({
            hiddenViews: iface.hiddenViews,
            activeTab: repo.activeTab as ViewTab,
            dockExpanded: repo.terminalOpen,
          });
      const entered = enterAgentFocus(base, resolvedPreferred);
      const next: FocusPresetState = viewDisabled(entered.activeTab, disabled)
        ? { ...entered, activeTab: "work" }
        : entered;
      state.set(next);
      persistFocusModeState(storage, next);
      applyToApp(next);
      return next;
    },
    exit(): FocusPresetState {
      const current = get(state);
      if (!current.active) return current;
      const next = exitAgentFocus(current);
      state.set(next);
      persistFocusModeState(storage, next);
      applyToApp(next);
      return next;
    },
    toggle(preferredTab: "work" | "mavi" = "work"): FocusPresetState {
      return get(state).active ? this.exit() : this.enter(preferredTab);
    },
  };
}

export const focusModeStore = createFocusModeStore();
