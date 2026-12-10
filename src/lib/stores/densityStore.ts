import { derived, get } from "svelte/store";
import type { Density } from "../ui/appearance/density";
import { interfaceStore } from "./interfaceStore";

export type { DensityMode } from "../canvas/GraphRenderer";
export type { Density } from "../ui/appearance/density";

const DENSITY_CYCLE: readonly Density[] = ["compact", "comfortable", "spacious"];

/**
 * The three-step row and graph density every fixed-row surface indexes its
 * tables by (`compact` / `comfortable` / `spacious`).
 *
 * Mirrors `interfaceStore.density` directly (design language §7), which is
 * also what `html[data-density]` is stamped from. The old
 * `gitpulse_density_mode` value is migrated by `interfaceStore` on first read.
 */
export const densityStore = {
  subscribe: derived(interfaceStore, (prefs): Density => prefs.density).subscribe,
  /** Sets the preference to any three-step density value. */
  setDensity: (density: Density) => interfaceStore.setDensity(density),
  /** Cycles through compact -> comfortable -> spacious -> compact. */
  toggle: () => {
    const current = get(densityStore);
    const idx = DENSITY_CYCLE.indexOf(current);
    const next = DENSITY_CYCLE[(idx + 1) % DENSITY_CYCLE.length];
    interfaceStore.setDensity(next);
  },
};
