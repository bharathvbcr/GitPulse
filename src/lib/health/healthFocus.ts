import { get, writable } from "svelte/store";
import { healthSection } from "./sections";

/**
 * Valid section IDs a Health deep link can target.
 *
 * Kept in lockstep with `HEALTH_SECTIONS` in `./sections.ts` (enforced by
 * `healthFocus.test.ts`), so every deep link names a real section anchor
 * (`healthSectionDomId(id)`) rather than an arbitrary string.
 */
export const HEALTH_FOCUS_TARGETS = [
  "summary",
  "plan",
  "vulnerabilities",
  "dependabot",
  "code-scanning",
  "secrets",
  "issues",
  "outdated",
  "packages",
  "code-graph",
  "dead-code",
  "terminal-incidents",
  "host-load",
] as const;

export type HealthFocusTarget = (typeof HEALTH_FOCUS_TARGETS)[number];

/** True when `id` names a section registered in `HEALTH_SECTIONS`. */
export function isHealthFocusTarget(id: string): id is HealthFocusTarget {
  return healthSection(id) !== null;
}

/**
 * One pending deep link, handed from a global alert (status bar, interrupted
 * agent notice, GitHub security toast) to `HealthPanel.svelte`, which mounts
 * lazily and therefore cannot be called directly.
 */
const pendingFocus = writable<HealthFocusTarget | null>(null);

/** Read-only view for `HealthPanel.svelte` to watch pending focus requests. */
export const healthFocusRequest = { subscribe: pendingFocus.subscribe };

/**
 * Records a pending section focus request if `target` is in `HEALTH_SECTIONS`.
 * Keeps only the most recent request so rapid clicks land on the latest alert.
 */
export function requestHealthFocus(target: HealthFocusTarget): void {
  if (!isHealthFocusTarget(target)) return;
  pendingFocus.set(target);
}

/**
 * Takes the pending focus request and clears it. Clearing on read stops a
 * previous alert from re-scrolling Health on later unrelated visits.
 */
export function takeHealthFocus(): HealthFocusTarget | null {
  const requested = get(pendingFocus);
  if (requested !== null) pendingFocus.set(null);
  return requested;
}

/**
 * Clears any pending focus request without consuming it (for example when
 * navigation to Insights → Health is refused by Settings → Features).
 */
export function clearHealthFocus(): void {
  if (get(pendingFocus) !== null) pendingFocus.set(null);
}
