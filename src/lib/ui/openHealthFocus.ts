import { sectionDisabled } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import {
  clearHealthFocus,
  requestHealthFocus,
  type HealthFocusTarget,
} from "../health/healthFocus";
import { repoStore } from "../stores/repoStore";

/**
 * Navigates to Insights → Health and asks `HealthPanel.svelte` to scroll and
 * focus `target`.
 *
 * Mirrors `openManviFocus.ts`: kept apart from `healthFocus.ts` so the focus
 * store stays free of `repoStore` and feature-store coupling. When Insights or
 * Health is turned off in Settings → Features, clears any pending focus request
 * while still calling `repoStore.setActiveTab("insights", "health")` so
 * `viewNavigation.ts` refuses navigation and shows its Features toast.
 */
export function openHealthFocus(target: HealthFocusTarget): void {
  if (sectionDisabled("insights", "health", disabledFeatures())) {
    clearHealthFocus();
    repoStore.setActiveTab("insights", "health");
    return;
  }
  requestHealthFocus(target);
  repoStore.setActiveTab("insights", "health");
}
