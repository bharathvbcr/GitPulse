import type { DensityMode } from "../stores/densityStore";
import type { Density } from "./appearance/density";
import { normalizeUiScale } from "./uiScale";

/**
 * Row heights for every fixed-row surface, per density.
 *
 * The Compact/Spacious setting used to reach two surfaces: the branch list and
 * the commit table. The diff, the file tree, blame and coverage all carried
 * their own hard-coded row height and ignored it — so the setting under-
 * delivered on its name in exactly the panes where most of a session is spent,
 * and there was no single place to see what "compact" actually meant.
 *
 * Every value is the surface's previous constant under `comfortable`, so the
 * default density reproduces today's layout exactly, while `compact` tightens
 * rows and `spacious` adds breathing room. The numbers live together because
 * they have to agree about what one step of density is worth; scattered
 * constants is how the commit list ended up 10 px tighter per step than the
 * branch list.
 *
 * These feed VIRTUAL LISTS, whose windowing math positions row n at
 * n * rowHeight. A row that wraps breaks that, so callers that allow wrapping
 * turn virtualization off rather than changing the height here.
 */
export type DensitySurface =
  | "diff"
  | "code"
  | "fileTree"
  | "diffFileRail"
  | "blame"
  | "coverageFile"
  | "coverageSource"
  | "sidebarChange"
  | "diffHistoryRail"
  | "fleetRow";

const ROW_HEIGHTS: Record<DensitySurface, Record<DensityMode, number>> = {
  // Diff and code lines are monospace text at a fixed leading; one step down
  // is the tightest that keeps descenders off the row below.
  diff: { spacious: 20, compact: 17 },
  code: { spacious: 20, compact: 17 },
  // Interactive list rows (file tree, diff file rail, coverage files) carry a
  // 24px minimum target height in compact mode (WCAG 2.2 SC 2.5.8).
  // 26, not the 24 the old padding produced: the redrawn explorer rows
  // carry indent guides and a status mark, and stating the height is what
  // keeps a row inside the slot VirtualList placed it in.
  fileTree: { spacious: 26, compact: 24 },
  diffFileRail: { spacious: 26, compact: 24 },
  blame: { spacious: 24, compact: 20 },
  coverageFile: { spacious: 26, compact: 24 },
  coverageSource: { spacious: 24, compact: 20 },
  sidebarChange: { spacious: 30, compact: 26 },
  diffHistoryRail: { spacious: 26, compact: 22 },
  fleetRow: { spacious: 44, compact: 36 },
};

/**
 * Row height in CSS pixels for `surface` at `density`.
 *
 * Falls back to the comfortable value for an unrecognized density rather than
 * returning undefined: a NaN row height silently collapses a virtual list to
 * an empty window, which reads as "this file has no content".
 */
export const ROW_HEIGHTS_3STEP: Record<DensitySurface, Record<Density, number>> = {
  diff: { compact: 17, comfortable: 20, spacious: 23 },
  code: { compact: 17, comfortable: 20, spacious: 23 },
  fileTree: { compact: 24, comfortable: 26, spacious: 30 },
  diffFileRail: { compact: 24, comfortable: 26, spacious: 30 },
  blame: { compact: 20, comfortable: 24, spacious: 28 },
  coverageFile: { compact: 24, comfortable: 26, spacious: 30 },
  coverageSource: { compact: 20, comfortable: 24, spacious: 28 },
  sidebarChange: { compact: 26, comfortable: 30, spacious: 34 },
  diffHistoryRail: { compact: 22, comfortable: 26, spacious: 30 },
  fleetRow: { compact: 36, comfortable: 44, spacious: 52 },
};

export function rowHeight(surface: DensitySurface, density: DensityMode): number {
  const row = ROW_HEIGHTS[surface];
  if (!row) return ROW_HEIGHTS.diff.spacious;
  return row[density] ?? row.spacious;
}

/** 3-step row height (`compact` / `comfortable` / `spacious`). */
export function rowHeightFor(surface: DensitySurface, density: Density): number {
  const row = ROW_HEIGHTS_3STEP[surface];
  if (!row) return ROW_HEIGHTS_3STEP.diff.comfortable;
  return row[density] ?? row.comfortable;
}

/** Zoom stops the code viewer’s own controls already enforce. */
export const CODE_ZOOM_MIN = 70;
export const CODE_ZOOM_MAX = 160;

/**
 * Pixel height of one code row at `zoomPercent`.
 *
 * The virtual list places row n at n times this value, and the row box has
 * to be exactly that tall. A second leading (the old fixed `leading-5`) drew
 * a 20px line into the 17px compact slot, so neighbouring rows overlapped.
 * Non-finite zoom fails closed to the unscaled height. Anything outside the
 * control range clamps to it, so a hostile value cannot collapse the window
 * or stretch a row across the pane.
 */
export function scaledRowHeight(base: number, zoomPercent: number): number {
  if (!Number.isFinite(base) || base <= 0) return 0;
  const unscaled = Math.max(1, Math.round(base));
  if (!Number.isFinite(zoomPercent)) return unscaled;
  const clamped = Math.min(CODE_ZOOM_MAX, Math.max(CODE_ZOOM_MIN, zoomPercent));
  return Math.max(1, Math.round(base * (clamped / 100)));
}

/**
 * Resolves the final integer pixel row height for `surface` given the three-step
 * `density`, the active `cssScale` (`effectiveCssScale`, which is `1` under
 * native `webview-zoom` and normalized `uiFontScale` under `css-fallback`), and
 * an optional local zoom percentage (e.g. `CodeViewer`'s 70%–160% zoom).
 *
 * Always fails closed to a finite positive integer >= 1 so `VirtualList` never
 * collapses to an empty window on `NaN`, `Infinity`, or out-of-range inputs.
 */
export function resolveRowHeight(
  surface: DensitySurface,
  density: Density,
  cssScale: number = 1,
  localZoomPercent?: number,
): number {
  const base = rowHeightFor(surface, density);
  const safeScale = normalizeUiScale(cssScale);
  const zoomFactor =
    localZoomPercent === undefined || !Number.isFinite(localZoomPercent)
      ? 1
      : Math.min(CODE_ZOOM_MAX, Math.max(CODE_ZOOM_MIN, localZoomPercent)) / 100;
  return Math.max(1, Math.round(base * safeScale * zoomFactor));
}

/** Every surface this module sizes; used by the contract test. */
export const DENSITY_SURFACES = Object.keys(ROW_HEIGHTS_3STEP) as DensitySurface[];

/**
 * Interactive fixed-row list surfaces whose rows are stacked pointer buttons.
 * WCAG 2.2 SC 2.5.8 requires at least 24px target height even in compact mode.
 */
export const INTERACTIVE_LIST_SURFACES: readonly DensitySurface[] = [
  "fileTree",
  "diffFileRail",
  "coverageFile",
];
