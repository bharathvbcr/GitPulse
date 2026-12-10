/**
 * Pure sizing, preset, and announcement helpers for `SplitHandle.svelte`.
 *
 * Kept out of the component so unit tests can exercise boundary clamping,
 * preset generation, and live-region copy without mounting a DOM tree.
 */

export type SplitOrientation = "vertical" | "horizontal";

export interface SplitPreset {
  label: string;
  value: number;
}

/** Clamp a candidate pane size to `[min, max]`, guarding against inverted bounds. */
export function clampSplitValue(value: number, min: number, max: number): number {
  const lo = Math.min(min, max);
  const hi = Math.max(min, max);
  if (!Number.isFinite(value)) return lo;
  return Math.max(lo, Math.min(hi, Math.round(value)));
}

/**
 * Compute three single-click presets (`Compact`, `Default`, `Wide` or `Tall`)
 * inside `[min, max]` around `defaultValue`.
 */
export function defaultSplitPresets(
  orientation: SplitOrientation,
  min: number,
  max: number,
  defaultValue: number,
): SplitPreset[] {
  const lo = Math.min(min, max);
  const hi = Math.max(min, max);
  const mid = clampSplitValue(defaultValue, lo, hi);
  const span = hi - lo;
  const compact = clampSplitValue(
    mid > lo + 2 ? Math.round(lo + (mid - lo) * 0.4) : Math.round(lo + span * 0.2),
    lo,
    hi,
  );
  const wide = clampSplitValue(
    mid < hi - 2 ? Math.round(mid + (hi - mid) * 0.5) : Math.round(lo + span * 0.8),
    lo,
    hi,
  );
  return [
    { label: "Compact", value: compact },
    { label: "Default", value: mid },
    { label: orientation === "vertical" ? "Wide" : "Tall", value: wide },
  ];
}

/** True when `current` sits on the given preset (within 1 unit for rounded ratios). */
export function isPresetActive(current: number, presetValue: number): boolean {
  return Math.abs(Math.round(current) - Math.round(presetValue)) <= 1;
}

/** Format the polite live-region announcement emitted after a single-pointer step or preset click. */
export function formatSplitAnnouncement(label: string, value: number, unit: string): string {
  const cleanLabel = label.replace(/\s*\([^)]*\)\s*$/, "").trim() || "Pane";
  return `${cleanLabel}: ${Math.round(value)}${unit}`;
}
