export interface PaneResizePreset {
  id: "compact" | "default" | "wide";
  label: string;
  value: number;
}

/**
 * Clamp a pane size into `[min, max]`, handling degenerate bounds where
 * `max < min` (for example a narrow window where a ceiling collapses).
 */
export function clampPaneSize(value: number, min: number, max: number): number {
  const hi = Math.max(min, max);
  if (!Number.isFinite(value)) return min;
  return Math.min(hi, Math.max(min, Math.round(value)));
}

/**
 * Step a pane size smaller (`-1`) or larger (`+1`) by `step`, clamped to `[min, max]`.
 */
export function stepPaneSize(
  value: number,
  delta: -1 | 1,
  step: number,
  min: number,
  max: number,
): number {
  const hi = Math.max(min, max);
  const current = clampPaneSize(value, min, hi);
  return clampPaneSize(current + delta * Math.max(1, step), min, hi);
}

/**
 * Build Compact, Default, and Wide presets inside `[min, max]`.
 */
export function buildPaneResizePresets(options: {
  min: number;
  max: number;
  defaultValue: number;
  compactValue?: number;
  wideValue?: number;
}): PaneResizePreset[] {
  const min = Math.round(options.min);
  const max = Math.max(min, Math.round(options.max));
  const def = clampPaneSize(options.defaultValue, min, max);
  const compact = clampPaneSize(
    options.compactValue ?? Math.round(min + (def - min) * 0.25),
    min,
    max,
  );
  const wide = clampPaneSize(
    options.wideValue ?? Math.round(def + (max - def) * 0.5),
    min,
    max,
  );
  return [
    { id: "compact", label: "Compact", value: compact },
    { id: "default", label: "Default", value: def },
    { id: "wide", label: "Wide", value: wide },
  ];
}
