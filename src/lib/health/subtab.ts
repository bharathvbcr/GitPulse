import { get, writable } from "svelte/store";

/**
 * The two scopes inside Insights → Health: per-repository audits (`repository`)
 * and machine-wide host load / memory protection / terminal incidents (`host`).
 */
export type HealthSubtab = "repository" | "host";

/**
 * One pending subtab deep-link, handed from a caller outside Health (such as
 * `HostLoadSegment` in the status bar) to `HealthPanel`, which may either
 * mount lazily after the tab switch or already be mounted on `Repository`.
 */
const pendingSubtab = writable<HealthSubtab | null>(null);

/** Read-only view for `HealthPanel` to react when already mounted. */
export const healthSubtabRequest = { subscribe: pendingSubtab.subscribe };

/** Request that `HealthPanel` activate `subtab` on mount or immediately if mounted. */
export function requestHealthSubtab(subtab: HealthSubtab): void {
  pendingSubtab.set(subtab);
}

/**
 * Consume and clear any pending subtab request. Clearing on read ensures
 * later visits to Health through the normal tab bar open on the default
 * `Repository` subtab instead of replaying an earlier deep-link.
 */
export function takeHealthSubtab(): HealthSubtab | null {
  const requested = get(pendingSubtab);
  if (requested !== null) pendingSubtab.set(null);
  return requested;
}
