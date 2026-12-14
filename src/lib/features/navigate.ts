import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import type { ViewTab } from "../repos/persist";
import type { GlobalSurfaceName } from "./catalog";
import { sectionDisabled, surfaceDisabled, viewDisabled } from "./clamp";
import { disabledFeatures } from "./featureStore";

export type FeatureNavigationTarget =
  | { surface: GlobalSurfaceName }
  | { view: ViewTab; section?: string; keepSurface?: boolean };

/**
 * Centralized feature-gated navigation router.
 * Checks `featureStore` + `clamp.ts` before switching global surfaces or
 * repository views/sections, returning `false` without navigating when the
 * target feature is disabled.
 */
export function navigateToFeature(
  target: FeatureNavigationTarget,
  disabled: readonly string[] = disabledFeatures(),
): boolean {
  if ("surface" in target) {
    if (surfaceDisabled(target.surface, disabled)) return false;
    interfaceStore.setGlobalSurface(target.surface);
    return true;
  }

  if (viewDisabled(target.view, disabled)) return false;
  if (target.section !== undefined && sectionDisabled(target.view, target.section, disabled)) {
    return false;
  }
  if (!target.keepSurface) {
    interfaceStore.setGlobalSurface("repository");
  }
  repoStore.setActiveTab(target.view, target.section);
  return true;
}
