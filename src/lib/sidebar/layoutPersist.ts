import { SIDEBAR_DEFAULT_WIDTH, clampSidebarWidth } from "./metrics";

export const SIDEBAR_LAYOUT_STORAGE_KEY = "gitpulse_sidebar_layout";

export interface SidebarLayout {
  width: number;
  collapsed: boolean;
}

export const DEFAULT_SIDEBAR_LAYOUT: Readonly<SidebarLayout> = Object.freeze({
  width: SIDEBAR_DEFAULT_WIDTH,
  collapsed: false,
});

/**
 * Pure parse of a persisted layout blob. Field-wise defensive: a valid width
 * survives a garbage `collapsed` and vice versa; anything unusable falls back
 * per-field to defaults. Widths always pass through clampSidebarWidth so an
 * out-of-range or non-finite number can never poison the shell.
 */
export function loadLayout(raw: string | null): SidebarLayout {
  if (!raw) return { ...DEFAULT_SIDEBAR_LAYOUT };
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw) as unknown;
  } catch {
    return { ...DEFAULT_SIDEBAR_LAYOUT };
  }
  return sanitizeSidebarLayout(parsed);
}

export function sanitizeSidebarLayout(value: unknown): SidebarLayout {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return { ...DEFAULT_SIDEBAR_LAYOUT };
  }
  const record = value as Record<string, unknown>;
  return {
    width:
      typeof record.width === "number"
        ? clampSidebarWidth(record.width)
        : DEFAULT_SIDEBAR_LAYOUT.width,
    collapsed:
      typeof record.collapsed === "boolean"
        ? record.collapsed
        : DEFAULT_SIDEBAR_LAYOUT.collapsed,
  };
}
