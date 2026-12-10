/**
 * Pure configuration types, defaults, and defensive parsers for panel modes
 * (DESIGN_LANGUAGE §8.5).
 *
 * Kept separate from `panelMode.ts` so `interfaceStore.ts` can hydrate and
 * sanitize `panelModes` without creating a circular import with the store
 * facade.
 */
export type PanelMode = "docked" | "overlay";

export interface PanelModes {
  sidebar: PanelMode;
  dock: PanelMode;
}

export const PANEL_MODE_STORAGE_KEY = "gitpulse_panel_modes";

export const DEFAULT_PANEL_MODES: Readonly<PanelModes> = Object.freeze({
  sidebar: "docked",
  dock: "docked",
});

export function isPanelMode(value: unknown): value is PanelMode {
  return value === "docked" || value === "overlay";
}

/** Field-wise defensive sanitizer for an object value: one bad field falls back alone. */
export function sanitizePanelModes(value: unknown): PanelModes {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return { ...DEFAULT_PANEL_MODES };
  }
  const record = value as Record<string, unknown>;
  return {
    sidebar: isPanelMode(record.sidebar) ? record.sidebar : DEFAULT_PANEL_MODES.sidebar,
    dock: isPanelMode(record.dock) ? record.dock : DEFAULT_PANEL_MODES.dock,
  };
}

/** Field-wise defensive parse of legacy `gitpulse_panel_modes` JSON: one bad field falls back alone. */
export function parsePanelModes(raw: string | null): PanelModes {
  if (!raw) return { ...DEFAULT_PANEL_MODES };
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return { ...DEFAULT_PANEL_MODES };
  }
  return sanitizePanelModes(parsed);
}
