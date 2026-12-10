/**
 * How the sidebar and the terminal dock take their room (DESIGN_LANGUAGE §8.5).
 *
 * `docked` is the layout the app has always had: the panel owns a column or a
 * row, the workspace reflows around it, and a toggle animates the size once.
 * `overlay` keeps the workspace at its collapsed layout and floats the open
 * panel above it, sliding on the compositor (transform and opacity only).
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

/** Field-wise defensive parse: one bad field falls back alone. */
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
