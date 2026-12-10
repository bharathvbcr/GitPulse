/**
 * High-contrast mode preference and OS `prefers-contrast: more` integration.
 *
 * Three user-selectable values:
 * - `"auto"`: follows the operating system's `(prefers-contrast: more)` query
 * - `"standard"`: forces standard contrast even if OS `prefers-contrast: more` is active
 * - `"more"`: forces high-contrast mode (`data-contrast="more"`)
 *
 * Stamping `data-contrast` on `<html>`:
 * - Resolved `"more"` -> `data-contrast="more"`
 * - Explicit `"standard"` -> `data-contrast="standard"` (suppresses `@media (prefers-contrast: more)`)
 * - `"auto"` with OS standard -> removes `data-contrast`
 */

export const CONTRAST_PREFERENCES = ["auto", "standard", "more"] as const;
export type ContrastPreference = (typeof CONTRAST_PREFERENCES)[number];
export type ResolvedContrast = "standard" | "more";

export const CONTRAST_ATTRIBUTE = "data-contrast";
export const CONTRAST_MEDIA_QUERY = "(prefers-contrast: more)";

export function isContrastPreference(value: unknown): value is ContrastPreference {
  return value === "auto" || value === "standard" || value === "more";
}

export function systemPrefersMoreContrast(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia(CONTRAST_MEDIA_QUERY).matches;
}

export function resolveContrastMode(
  preference: ContrastPreference,
  systemMore: boolean = systemPrefersMoreContrast(),
): ResolvedContrast {
  if (preference === "more") return "more";
  if (preference === "standard") return "standard";
  return systemMore ? "more" : "standard";
}

/**
 * Attribute value to stamp on `<html>`, or `null` to remove `data-contrast`.
 */
export function contrastAttributeValue(
  preference: ContrastPreference,
  systemMore: boolean = systemPrefersMoreContrast(),
): "more" | "standard" | null {
  const resolved = resolveContrastMode(preference, systemMore);
  if (resolved === "more") return "more";
  if (preference === "standard") return "standard";
  return null;
}

/**
 * Subscribes to OS `(prefers-contrast: more)` changes. Returns an unsubscribe callback.
 */
export function watchSystemContrast(onChange: (more: boolean) => void): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const media = window.matchMedia(CONTRAST_MEDIA_QUERY);
  const listener = () => onChange(media.matches);
  if (typeof media.addEventListener === "function") {
    media.addEventListener("change", listener);
    return () => media.removeEventListener("change", listener);
  }
  if (typeof media.addListener === "function") {
    media.addListener(listener);
    return () => media.removeListener(listener);
  }
  return () => {};
}
