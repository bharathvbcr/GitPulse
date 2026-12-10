import { derived, writable, type Readable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import {
  DEFAULT_PANEL_MODES,
  PANEL_MODE_STORAGE_KEY,
  isPanelMode,
  parsePanelModes,
  sanitizePanelModes,
  type PanelMode,
  type PanelModes,
} from "./panelModeConfig";

export {
  DEFAULT_PANEL_MODES,
  PANEL_MODE_STORAGE_KEY,
  isPanelMode,
  parsePanelModes,
  sanitizePanelModes,
  type PanelMode,
  type PanelModes,
};

function readStorage(): Storage | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

export interface PanelModeStore extends Readable<PanelModes> {
  set(panel: keyof PanelModes, mode: PanelMode): void;
  toggle(panel: keyof PanelModes): void;
}

/**
 * Standalone storage-backed panel mode store kept for unit tests and isolated
 * harnesses. Production consumers use `panelModes` below, which delegates to
 * `interfaceStore` so workspace presets and saved profiles own panel modes
 * alongside the rest of layout geometry.
 */
export function createPanelModeStore(storage: Pick<Storage, "getItem" | "setItem"> | null = readStorage()): PanelModeStore {
  const { subscribe, update } = writable<PanelModes>(parsePanelModes(storage?.getItem(PANEL_MODE_STORAGE_KEY) ?? null));

  function commit(next: PanelModes): PanelModes {
    try {
      storage?.setItem(PANEL_MODE_STORAGE_KEY, JSON.stringify(next));
    } catch {
      /* quota or private mode: keep the in-memory choice */
    }
    return next;
  }

  return {
    subscribe,
    set: (panel, mode) => update((current) => (current[panel] === mode ? current : commit({ ...current, [panel]: mode }))),
    toggle: (panel) =>
      update((current) => commit({ ...current, [panel]: current[panel] === "docked" ? "overlay" : "docked" })),
  };
}

export const panelModes: PanelModeStore = {
  subscribe: derived(interfaceStore, (prefs) => prefs.panelModes).subscribe,
  set: (panel, mode) => interfaceStore.setPanelMode(panel, mode),
  toggle: (panel) => interfaceStore.togglePanelMode(panel),
};
