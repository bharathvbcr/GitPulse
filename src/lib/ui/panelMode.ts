import { derived, type Readable } from "svelte/store";
import {
  createInterfaceStore,
  interfaceStore,
  type InterfaceStorageLike,
  type InterfaceStore,
} from "../stores/interfaceStore";
import {
  DEFAULT_PANEL_MODES,
  PANEL_MODE_STORAGE_KEY,
  isPanelMode,
  parsePanelModes,
  type PanelMode,
  type PanelModes,
} from "./panelModeSchema";

export {
  DEFAULT_PANEL_MODES,
  PANEL_MODE_STORAGE_KEY,
  isPanelMode,
  parsePanelModes,
  type PanelMode,
  type PanelModes,
};

export interface PanelModeStore extends Readable<PanelModes> {
  set(panel: keyof PanelModes, mode: PanelMode): void;
  toggle(panel: keyof PanelModes): void;
}

function createPanelModeFacade(backing: InterfaceStore): PanelModeStore {
  const modes = derived(backing, (prefs): PanelModes => prefs.panelModes);
  return {
    subscribe: modes.subscribe,
    set: (panel, mode) => backing.setPanelMode(panel, mode),
    toggle: (panel) => backing.togglePanelMode(panel),
  };
}

/**
 * Creates a `PanelModeStore` facade backed by an isolated `interfaceStore`
 * instance (for unit tests with injected storage). The module singleton
 * `panelModes` forwards directly to the canonical `interfaceStore`.
 */
export function createPanelModeStore(storage?: InterfaceStorageLike | null): PanelModeStore {
  return createPanelModeFacade(createInterfaceStore(storage));
}

export const panelModes = createPanelModeFacade(interfaceStore);
