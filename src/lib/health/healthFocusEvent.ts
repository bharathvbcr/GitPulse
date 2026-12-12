import { healthSection } from "./sections";

/**
 * Window event name used to focus a specific Health section from global alerts
 * without expanding `repoStore` or `viewNavigation` types.
 */
export const HEALTH_FOCUS_EVENT = "waylode:health-focus";

/**
 * How long a latched focus request survives while waiting for `HealthPanel` to
 * finish lazy-loading. If Health is disabled or never mounts, the latch expires
 * automatically so a later manual visit does not jump unexpectedly.
 */
export const HEALTH_FOCUS_TTL_MS = 5_000;

export interface HealthFocusDetail {
  readonly sectionId: string;
}

interface LatchedHealthFocus {
  readonly detail: HealthFocusDetail;
  readonly expiresAt: number;
}

let latched: LatchedHealthFocus | null = null;

/** True when `sectionId` is a known section in `HEALTH_SECTIONS`. */
export function isValidHealthSectionId(sectionId: unknown): sectionId is string {
  return typeof sectionId === "string" && healthSection(sectionId) !== null;
}

/**
 * Latches a validated Health section target for `HEALTH_FOCUS_TTL_MS` and
 * dispatches `waylode:health-focus` on `window` when running in a browser.
 *
 * Returns `false` and does nothing when `sectionId` is not in `HEALTH_SECTIONS`.
 */
export function dispatchHealthFocus(
  sectionId: string,
  now: () => number = Date.now,
): boolean {
  if (!isValidHealthSectionId(sectionId)) return false;
  const detail: HealthFocusDetail = { sectionId };
  latched = { detail, expiresAt: now() + HEALTH_FOCUS_TTL_MS };
  if (typeof window !== "undefined" && typeof CustomEvent !== "undefined") {
    window.dispatchEvent(new CustomEvent<HealthFocusDetail>(HEALTH_FOCUS_EVENT, { detail }));
  }
  return true;
}

/**
 * Drains and clears the latched Health focus payload, returning `null` if none
 * is pending or if its TTL has elapsed.
 */
export function consumeLatchedHealthFocus(
  now: () => number = Date.now,
): HealthFocusDetail | null {
  const current = latched;
  latched = null;
  if (!current || now() >= current.expiresAt) return null;
  return current.detail;
}

/** Clears any latched Health focus payload without reading it. */
export function clearLatchedHealthFocus(): void {
  latched = null;
}

/**
 * Extracts and validates the `HealthFocusDetail` payload from a window event.
 */
export function readHealthFocusEvent(event: Event): HealthFocusDetail | null {
  const detail = (event as CustomEvent<unknown>).detail;
  if (!detail || typeof detail !== "object") return null;
  const sectionId = (detail as { sectionId?: unknown }).sectionId;
  if (!isValidHealthSectionId(sectionId)) return null;
  return { sectionId };
}
